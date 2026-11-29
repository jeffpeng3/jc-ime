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

/// 一條連線專用的訊框讀取器。
///
/// 把「已讀幾個前綴 bytes／已讀幾個 payload bytes」保存在結構裡。收到
/// `WouldBlock`／`TimedOut` 時直接回錯，但進度留在原處；呼叫端下一次用同一個
/// `FrameReader` 再讀，就會從中斷處接續，不會把 payload 中間當成長度前綴。
pub struct FrameReader {
    header: [u8; HEADER_LEN],
    header_filled: usize,
    payload: Vec<u8>,
    payload_filled: usize,
    max_frame: usize,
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
        }
    }

    /// 讀出下一個訊框的原始內容。
    ///
    /// 回傳 `Ok(None)` 表示在訊框開頭遇到 EOF。前綴或內容只到一半就 EOF 會回
    /// [`ProtoError::Truncated`]。逾時會回 [`ProtoError::Io`]，但已讀進度保留。
    pub fn read_payload<R: Read>(&mut self, reader: &mut R) -> Result<Option<Vec<u8>>, ProtoError> {
        if self.header_filled < HEADER_LEN {
            fill(reader, &mut self.header, &mut self.header_filled)?;
            if self.header_filled == 0 {
                return Ok(None);
            }
            if self.header_filled < HEADER_LEN {
                return Err(ProtoError::Truncated);
            }

            let len = u32::from_le_bytes(self.header) as usize;
            // 先用 4 bytes 前綴驗 0 長度與上限，避免為超長訊框配置記憶體。
            frame::decode_with_limit(&self.header, self.max_frame)?;
            self.payload.clear();
            self.payload_filled = 0;
            // OOM 不可 abort：先 try_reserve，失敗就當成這個訊框太大。
            self.payload
                .try_reserve(len)
                .map_err(|_| ProtoError::FrameTooLarge {
                    len,
                    max: self.max_frame,
                })?;
            self.payload.resize(len, 0);
        }

        if self.payload_filled < self.payload.len() {
            fill(reader, &mut self.payload, &mut self.payload_filled)?;
            if self.payload_filled < self.payload.len() {
                return Err(ProtoError::Truncated);
            }
        }

        let payload = std::mem::take(&mut self.payload);
        self.header_filled = 0;
        self.payload_filled = 0;
        Ok(Some(payload))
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
