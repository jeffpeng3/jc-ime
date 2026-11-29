//! 從 `Read` 讀完整訊息、把訊息寫到 `Write`。
//!
//! 讀取端會先讀滿 4 bytes 前綴，再依長度讀滿內容，所以資料分次到達也能
//! 正確組回一個訊息。開頭就遇到 EOF 回傳 `Ok(None)`，代表對端乾淨結束。
//!
//! socket 的接收逾時會讓 `Read` 回 `WouldBlock`／`TimedOut`。這種錯誤不是
//! 協定錯誤，呼叫端要保留 [`FrameReader`] 並重新 poll，已讀的前綴與 payload
//! 進度不能丟；否則下一輪會把 payload 中間當成長度前綴，整條串流失步。

use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::frame::{self, FrameError, HEADER_LEN};
use crate::ErrorCode;

/// 協定層錯誤。
#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    /// 底層讀寫失敗。
    #[error("讀寫失敗：{0}")]
    Io(#[from] io::Error),
    /// 訊框長度為 0。
    #[error("訊框長度為 0")]
    EmptyFrame,
    /// 訊框超過上限，或配置 payload 失敗。
    #[error("訊框 {len} 位元組超過上限 {max}")]
    FrameTooLarge {
        /// 內容長度。
        len: usize,
        /// 允許的上限。
        max: usize,
    },
    /// 資料流在訊框完成前就結束。
    #[error("訊框在完成前就結束")]
    Truncated,
    /// JSON 內容無法解碼。
    #[error("JSON 解碼失敗：{0}")]
    Json(#[from] serde_json::Error),
}

impl ProtoError {
    /// 這個錯誤對應的協定錯誤碼。
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Io(_) | Self::Json(_) | Self::Truncated => ErrorCode::BadFrame,
            Self::EmptyFrame => ErrorCode::BadFrame,
            Self::FrameTooLarge { .. } => ErrorCode::FrameTooLarge,
        }
    }

    /// 這個錯誤是否只是接收逾時；呼叫端應保留讀取進度並重新 poll。
    pub fn is_timeout(&self) -> bool {
        matches!(
            self,
            Self::Io(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                )
        )
    }
}

impl From<FrameError> for ProtoError {
    fn from(err: FrameError) -> Self {
        match err {
            FrameError::Empty => Self::EmptyFrame,
            FrameError::TooLarge { len, max } => Self::FrameTooLarge { len, max },
        }
    }
}

/// 已經發生的協定層致命錯誤。
///
/// `FrameReader` 不保存會配置的 `ProtoError`，只保存可重建錯誤的種類；重試時
/// 回同一個錯誤，避免把半個訊框當成下一個訊框。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminalError {
    EmptyFrame,
    FrameTooLarge { len: usize, max: usize },
    Truncated,
}

impl TerminalError {
    fn into_proto(self) -> ProtoError {
        match self {
            Self::EmptyFrame => ProtoError::EmptyFrame,
            Self::FrameTooLarge { len, max } => ProtoError::FrameTooLarge { len, max },
            Self::Truncated => ProtoError::Truncated,
        }
    }
}

/// 一條連線專用的訊框讀取器。
///
/// 把「已讀幾個前綴 bytes／已讀幾個 payload bytes」保存在結構裡。收到
/// `WouldBlock`／`TimedOut` 時直接回錯，但進度留在原處；呼叫端下一次用同一個
/// `FrameReader` 再讀，就會從中斷處接續，不會把 payload 中間當成長度前綴。
///
/// 遇到空訊框、超長訊框、配置失敗或訊框中途 EOF 後，這條串流已無法安全續讀；
/// `FrameReader` 會記住該錯誤，後續呼叫一律回同一個錯誤，呼叫端應關閉連線。
pub struct FrameReader {
    header: [u8; HEADER_LEN],
    header_filled: usize,
    payload: Vec<u8>,
    payload_filled: usize,
    max_frame: usize,
    /// 測試注入的配置上限；超過時走和 `try_reserve` 失敗相同的錯誤路徑。
    alloc_limit: Option<usize>,
    /// 致命錯誤；設定後不再讀取，重試回同一個錯誤。
    terminal: Option<TerminalError>,
}

impl FrameReader {
    /// 建立一個上限為 `max_frame` 的讀取器。
    pub fn new(max_frame: usize) -> Self {
        Self {
            header: [0u8; HEADER_LEN],
            header_filled: 0,
            payload: Vec::new(),
            payload_filled: 0,
            max_frame,
            alloc_limit: None,
            terminal: None,
        }
    }

    /// 讀出下一個訊框的原始內容。
    ///
    /// 回傳 `Ok(None)` 表示在訊框開頭遇到 EOF。前綴或內容只到一半就 EOF 會回
    /// [`ProtoError::Truncated`]。逾時會回 [`ProtoError::Io`]，但已讀進度保留。
    pub fn read_payload<R: Read>(&mut self, reader: &mut R) -> Result<Option<Vec<u8>>, ProtoError> {
        if let Some(err) = self.terminal {
            return Err(err.into_proto());
        }

        if self.header_filled < HEADER_LEN {
            fill(reader, &mut self.header, &mut self.header_filled)?;
            if self.header_filled == 0 {
                return Ok(None);
            }
            if self.header_filled < HEADER_LEN {
                return Err(self.truncated());
            }

            let len = u32::from_le_bytes(self.header) as usize;
            // 先用 4 bytes 前綴驗 0 長度與上限，避免為超長訊框配置記憶體。
            match frame::decode_with_limit(&self.header, self.max_frame) {
                Ok(_) => {}
                Err(FrameError::Empty) => {
                    self.terminal = Some(TerminalError::EmptyFrame);
                    return Err(ProtoError::EmptyFrame);
                }
                Err(FrameError::TooLarge { len, max }) => {
                    self.terminal = Some(TerminalError::FrameTooLarge { len, max });
                    return Err(ProtoError::FrameTooLarge { len, max });
                }
            }
            self.payload.clear();
            self.payload_filled = 0;
            if let Err(err) = self.reserve_payload(len) {
                self.terminal = Some(TerminalError::FrameTooLarge {
                    len,
                    max: self.max_frame,
                });
                return Err(err);
            }
            self.payload.resize(len, 0);
        }

        if self.payload_filled < self.payload.len() {
            fill(reader, &mut self.payload, &mut self.payload_filled)?;
            if self.payload_filled < self.payload.len() {
                return Err(self.truncated());
            }
        }

        let payload = std::mem::take(&mut self.payload);
        self.header_filled = 0;
        self.payload_filled = 0;
        Ok(Some(payload))
    }

    /// 訊框中途 EOF：記錄致命錯誤，後續重試都回 `Truncated`。
    fn truncated(&mut self) -> ProtoError {
        self.terminal = Some(TerminalError::Truncated);
        ProtoError::Truncated
    }

    /// 配置 payload 空間。OOM 不可 abort：`try_reserve` 失敗就當成這個訊框太大。
    ///
    /// `alloc_limit` 只供測試注入配置失敗；正常路徑一定是 `None`。
    fn reserve_payload(&mut self, len: usize) -> Result<(), ProtoError> {
        if self.alloc_limit.is_some_and(|limit| len > limit) {
            return Err(ProtoError::FrameTooLarge {
                len,
                max: self.max_frame,
            });
        }
        self.payload
            .try_reserve(len)
            .map_err(|_| ProtoError::FrameTooLarge {
                len,
                max: self.max_frame,
            })
    }

    /// 讀出下一個訊息並解成 `T`。
    pub fn read_message<R: Read, T: DeserializeOwned>(
        &mut self,
        reader: &mut R,
    ) -> Result<Option<T>, ProtoError> {
        match self.read_payload(reader)? {
            None => Ok(None),
            Some(payload) => Ok(Some(serde_json::from_slice(&payload)?)),
        }
    }
}

/// 讀出下一個訊框的原始內容。
///
/// 這是單次讀取；需要跨逾時保留進度的呼叫端要用 [`FrameReader`]。
pub fn read_payload<R: Read>(
    reader: &mut R,
    max_frame: usize,
) -> Result<Option<Vec<u8>>, ProtoError> {
    FrameReader::new(max_frame).read_payload(reader)
}

/// 讀出下一個訊息並解成 `T`。
///
/// 這是單次讀取；需要跨逾時保留進度的呼叫端要用 [`FrameReader`]。
pub fn read_message<R: Read, T: DeserializeOwned>(
    reader: &mut R,
    max_frame: usize,
) -> Result<Option<T>, ProtoError> {
    FrameReader::new(max_frame).read_message(reader)
}

/// 把 `message` 序列化成一個訊框寫出，並 flush。
///
/// 立即 flush 是必要的：stdio 與 socket 的對端要看到回應才算完成一次往返。
pub fn write_message<W: Write, T: Serialize>(
    writer: &mut W,
    message: &T,
    max_frame: usize,
) -> Result<(), ProtoError> {
    let payload = serde_json::to_vec(message)?;
    let bytes = frame::encode_with_limit(&payload, max_frame)?;
    writer.write_all(&bytes)?;
    writer.flush()?;
    Ok(())
}

/// 讀到 `buf` 滿或 EOF，回傳實際讀到的位元組數。
///
/// `filled` 由呼叫端持有，逾時回錯時不會被重設。
fn fill<R: Read>(reader: &mut R, buf: &mut [u8], filled: &mut usize) -> Result<(), ProtoError> {
    while *filled < buf.len() {
        match reader.read(&mut buf[*filled..]) {
            Ok(0) => break,
            Ok(n) => *filled += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(ProtoError::Io(err)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn encode_frame(payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::with_capacity(HEADER_LEN + payload.len());
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        frame.extend_from_slice(payload);
        frame
    }

    fn assert_frame_too_large(err: ProtoError, len: usize, max: usize) {
        match err {
            ProtoError::FrameTooLarge {
                len: got,
                max: got_max,
            } => {
                assert_eq!((got, got_max), (len, max));
            }
            other => panic!("應是 FrameTooLarge，得到 {other:?}"),
        }
    }

    /// 前綴長度超過上限後，同一個 FrameReader 重試必須回同一個錯誤，不能把
    /// 空 payload 當成下一個訊框。
    #[test]
    fn oversized_header_is_terminal_on_retry() {
        let mut reader = Cursor::new(200u32.to_le_bytes().to_vec());
        let mut frames = FrameReader::new(100);

        assert_frame_too_large(
            frames
                .read_payload(&mut reader)
                .expect_err("第一次應拒絕超長訊框"),
            200,
            100,
        );
        assert_frame_too_large(
            frames
                .read_payload(&mut reader)
                .expect_err("重試仍應回同一個 FrameTooLarge"),
            200,
            100,
        );
    }

    /// 配置失敗（用注入上限模擬 try_reserve 失敗）後，重試也必須回同一個
    /// 錯誤，且不能先消耗 payload。
    #[test]
    fn allocation_failure_is_terminal_on_retry() {
        let frame = encode_frame(b"hello");
        let mut reader = Cursor::new(frame);
        let mut frames = FrameReader::new(1024);
        frames.alloc_limit = Some(4);

        assert_frame_too_large(
            frames
                .read_payload(&mut reader)
                .expect_err("第一次配置應失敗"),
            5,
            1024,
        );
        assert_frame_too_large(
            frames
                .read_payload(&mut reader)
                .expect_err("重試仍應回同一個 FrameTooLarge"),
            5,
            1024,
        );
        assert_eq!(
            reader.position(),
            HEADER_LEN as u64,
            "配置失敗不應讀走 payload"
        );
    }
}
