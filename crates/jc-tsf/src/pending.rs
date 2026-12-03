//! 訊框讀寫與遲到 idle 回應的續讀邏輯。
//!
//! 這裡不碰 Windows HANDLE；正式路徑用 [`crate::ipc`] 的 `PipeIo`，測試用
//! 記憶體佇列直接覆蓋 pending／drain 的五個錯位情境。Linux 也能跑。

// 正式的訊框讀寫只在 Windows 的 `ipc` 使用；Linux 建置靠測試使用同一份邏輯。
#![cfg_attr(not(windows), allow(dead_code))]

use std::time::Instant;

/// 一則讀到一半的回應。
///
/// idle 逾時時把已讀到的前綴與內容留在這裡；下一個請求先補讀完，才不會
/// 把遲到的 idle 回應當成下一個請求的答案。
#[derive(Default)]
pub(crate) struct PendingIdle {
    /// 有一次請求逾時但對方還活著；即使一個位元組都還沒讀到也算。
    waiting: bool,
    header: [u8; 4],
    header_len: usize,
    body_len: Option<usize>,
    body: Vec<u8>,
    body_read: usize,
}

impl PendingIdle {
    pub(crate) fn active(&self) -> bool {
        self.waiting || self.header_len > 0 || self.body_len.is_some()
    }

    /// 請求已經送出：即使還沒讀到任何位元組，也要繼續等這一則回應。
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn expect_frame(&mut self) {
        self.waiting = true;
    }

    pub(crate) fn clear(&mut self) {
        self.waiting = false;
        self.header_len = 0;
        self.body_len = None;
        self.body.clear();
        self.body_read = 0;
    }

    #[cfg(test)]
    fn header_len(&self) -> usize {
        self.header_len
    }

    #[cfg(test)]
    fn body_read(&self) -> usize {
        self.body_read
    }
}

/// 原始訊框讀寫；正式的 Windows HANDLE 與測試的記憶體佇列共用同一套
/// pending／drain 邏輯。
pub(crate) trait FrameIo {
    fn write(&mut self, data: &[u8], deadline: Instant, peer_alive: &dyn Fn() -> bool) -> bool;
    fn read(
        &mut self,
        buf: &mut [u8],
        deadline: Instant,
        peer_alive: &dyn Fn() -> bool,
    ) -> (bool, usize);
    /// 只讀目前拿得到的資料，不等待：`None` 代表對方關線，`Some(0)` 代表還沒到。
    fn read_some(&mut self, buf: &mut [u8]) -> Option<usize>;
}

#[allow(clippy::large_enum_variant)] // 一次只有一個在手上，不為此裝 Box
pub(crate) enum Exchange {
    Frame(Vec<u8>),
    /// idle 逾時但對方還活著；已讀進度留在 pending。
    Kept,
    /// 還在補讀上一個 idle 回應，這次請求完全沒送出。
    #[cfg_attr(not(test), allow(dead_code))] // 正式路徑直接處理 drain 失敗
    NotSent,
    Failed,
}

/// 讀完一則回應；逾時時已讀進度留在 `pending`，下一次呼叫可以續讀。
fn read_frame(
    io: &mut impl FrameIo,
    pending: &mut PendingIdle,
    deadline: Instant,
    peer_alive: &dyn Fn() -> bool,
) -> Result<Vec<u8>, Exchange> {
    while pending.header_len < 4 {
        let (ok, read) = io.read(
            &mut pending.header[pending.header_len..],
            deadline,
            peer_alive,
        );
        pending.header_len += read;
        if !ok {
            return Err(stalled(pending, peer_alive));
        }
    }
    let len = u32::from_le_bytes(pending.header) as usize;
    if len > jc_proto::frame::DEFAULT_MAX_FRAME {
        return Err(Exchange::Failed);
    }
    if pending.body_len != Some(len) {
        pending.body_len = Some(len);
        pending.body = vec![0u8; len];
        pending.body_read = 0;
    }
    while pending.body_read < len {
        let (ok, read) = io.read(&mut pending.body[pending.body_read..], deadline, peer_alive);
        pending.body_read += read;
        if !ok {
            return Err(stalled(pending, peer_alive));
        }
    }
    let body = std::mem::take(&mut pending.body);
    pending.clear();
    Ok(body)
}

/// 讀取停住：對方還活著就留下進度等下一次補讀，真的關線才算失敗。
fn stalled(pending: &mut PendingIdle, peer_alive: &dyn Fn() -> bool) -> Exchange {
    if peer_alive() {
        pending.waiting = true;
        Exchange::Kept
    } else {
        Exchange::Failed
    }
}

/// 非阻塞讀取的結果。
pub(crate) enum Polled {
    /// 資料還沒到齊。
    Pending,
    Frame(Vec<u8>),
    Closed,
}

/// 用非阻塞讀取推進一則回應；不等待、不 sleep，讓 UI 執行緒可以每 tick 呼叫。
pub(crate) fn poll_frame(io: &mut impl FrameIo, pending: &mut PendingIdle) -> Polled {
    loop {
        if pending.header_len < 4 {
            match io.read_some(&mut pending.header[pending.header_len..]) {
                None => return Polled::Closed,
                Some(0) => return Polled::Pending,
                Some(n) => {
                    pending.header_len += n;
                    continue;
                }
            }
        }
        let len = u32::from_le_bytes(pending.header) as usize;
        if len > jc_proto::frame::DEFAULT_MAX_FRAME {
            return Polled::Closed;
        }
        if pending.body_len != Some(len) {
            pending.body_len = Some(len);
            pending.body = vec![0u8; len];
            pending.body_read = 0;
        }
        if pending.body_read < len {
            match io.read_some(&mut pending.body[pending.body_read..]) {
                None => return Polled::Closed,
                Some(0) => return Polled::Pending,
                Some(n) => {
                    pending.body_read += n;
                    continue;
                }
            }
        }
        let body = std::mem::take(&mut pending.body);
        pending.clear();
        return Polled::Frame(body);
    }
}

/// 補讀上一個 idle 的遲到回應；只在下一個請求前使用。
pub(crate) fn drain_pending(
    io: &mut impl FrameIo,
    pending: &mut PendingIdle,
    deadline: Instant,
    peer_alive: &dyn Fn() -> bool,
) -> bool {
    read_frame(io, pending, deadline, peer_alive).is_ok()
}

pub(crate) fn exchange(
    io: &mut impl FrameIo,
    pending: &mut PendingIdle,
    payload: &[u8],
    deadline: Instant,
    keep_on_timeout: bool,
    peer_alive: &dyn Fn() -> bool,
) -> Exchange {
    if !io.write(payload, deadline, peer_alive) {
        return Exchange::Failed;
    }
    match read_frame(io, pending, deadline, peer_alive) {
        Ok(body) => Exchange::Frame(body),
        Err(Exchange::Kept) if keep_on_timeout => Exchange::Kept,
        Err(_) => Exchange::Failed,
    }
}

#[cfg(test)]
mod pending_tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;

    enum ReadStep {
        Bytes(Vec<u8>),
        Timeout,
        Closed,
    }

    struct MemoryIo {
        sent: Vec<Vec<u8>>,
        reads: VecDeque<ReadStep>,
        closed: Arc<AtomicBool>,
    }

    impl MemoryIo {
        fn new(reads: Vec<ReadStep>) -> Self {
            Self {
                sent: Vec::new(),
                reads: reads.into(),
                closed: Arc::new(AtomicBool::new(false)),
            }
        }
    }

    impl FrameIo for MemoryIo {
        fn write(&mut self, data: &[u8], _deadline: Instant, _peer: &dyn Fn() -> bool) -> bool {
            if self.closed.load(Ordering::Relaxed) {
                return false;
            }
            self.sent.push(data.to_vec());
            true
        }

        fn read(
            &mut self,
            buf: &mut [u8],
            _deadline: Instant,
            _peer: &dyn Fn() -> bool,
        ) -> (bool, usize) {
            match self.reads.pop_front() {
                Some(ReadStep::Bytes(mut data)) => {
                    let n = data.len().min(buf.len());
                    buf[..n].copy_from_slice(&data[..n]);
                    if n < data.len() {
                        data.drain(..n);
                        self.reads.push_front(ReadStep::Bytes(data));
                    }
                    (true, n)
                }
                Some(ReadStep::Closed) => {
                    self.closed.store(true, Ordering::Relaxed);
                    (false, 0)
                }
                Some(ReadStep::Timeout) | None => (false, 0),
            }
        }

        fn read_some(&mut self, buf: &mut [u8]) -> Option<usize> {
            match self.reads.pop_front() {
                Some(ReadStep::Bytes(mut data)) => {
                    let n = data.len().min(buf.len());
                    buf[..n].copy_from_slice(&data[..n]);
                    if n < data.len() {
                        data.drain(..n);
                        self.reads.push_front(ReadStep::Bytes(data));
                    }
                    Some(n)
                }
                Some(ReadStep::Closed) => {
                    self.closed.store(true, Ordering::Relaxed);
                    None
                }
                Some(ReadStep::Timeout) | None => Some(0),
            }
        }
    }

    fn reply(text: &str) -> Vec<u8> {
        jc_proto::frame::encode(
            serde_json::to_vec(&serde_json::json!({ "ok": true, "text": text }))
                .unwrap()
                .as_slice(),
        )
        .unwrap()
    }

    fn attempt(
        io: &mut MemoryIo,
        pending: &mut PendingIdle,
        payload: &[u8],
        keep: bool,
    ) -> Exchange {
        let deadline = Instant::now() + Duration::from_secs(1);
        let closed = Arc::clone(&io.closed);
        let peer = move || !closed.load(Ordering::Relaxed);
        // 與 Client::call_with 相同：先補讀上一個遲到回應，才送新請求。
        if pending.active() && !drain_pending(io, pending, deadline, &peer) {
            return Exchange::NotSent;
        }
        exchange(io, pending, payload, deadline, keep, &peer)
    }

    /// idle 逾時 → 立刻按鍵：先讀掉遲到的 idle，再回按鍵自己的回應。
    #[test]
    fn idle_timeout_then_key_reads_key_reply() {
        let mut io = MemoryIo::new(vec![
            ReadStep::Timeout,
            ReadStep::Bytes(reply("idle")),
            ReadStep::Bytes(reply("key")),
        ]);
        let mut pending = PendingIdle::default();
        assert!(matches!(
            attempt(&mut io, &mut pending, b"idle-request", true),
            Exchange::Kept
        ));
        let Exchange::Frame(body) = attempt(&mut io, &mut pending, b"key-request", false) else {
            panic!("按鍵要拿到自己的回應");
        };
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["text"],
            "key"
        );
        assert_eq!(io.sent, [b"idle-request".to_vec(), b"key-request".to_vec()]);
    }

    /// 連續兩個 idle 都逾時，再按鍵：第二個 idle 補讀不到就不送出。
    #[test]
    fn two_idle_timeouts_then_key() {
        let mut io = MemoryIo::new(vec![
            ReadStep::Timeout,
            ReadStep::Timeout,
            ReadStep::Bytes(reply("idle-1")),
            ReadStep::Bytes(reply("key")),
        ]);
        let mut pending = PendingIdle::default();
        assert!(matches!(
            attempt(&mut io, &mut pending, b"idle-1", true),
            Exchange::Kept
        ));
        assert!(matches!(
            attempt(&mut io, &mut pending, b"idle-2", true),
            Exchange::NotSent
        ));
        let Exchange::Frame(body) = attempt(&mut io, &mut pending, b"key", false) else {
            panic!("按鍵要拿到自己的回應");
        };
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["text"],
            "key"
        );
        assert_eq!(
            io.sent,
            [b"idle-1".to_vec(), b"key".to_vec()],
            "第二個 idle 沒送出，不能多一則請求"
        );
    }

    /// 兩個 idle 都真的送出去、也都逾時：下一個請求依序讀掉兩則遲到回應，
    /// 再拿到按鍵自己的回應，不會把 idle 的回應當成按鍵的答案。
    #[test]
    fn both_idle_timeouts_then_key_reads_key_reply() {
        let mut io = MemoryIo::new(vec![
            ReadStep::Timeout,
            ReadStep::Bytes(reply("idle-1")),
            ReadStep::Timeout,
            ReadStep::Bytes(reply("idle-2")),
            ReadStep::Bytes(reply("key")),
        ]);
        let mut pending = PendingIdle::default();
        assert!(matches!(
            attempt(&mut io, &mut pending, b"idle-1", true),
            Exchange::Kept
        ));
        // 第二個 idle 前先補讀第一個的回應，再送出自己。
        assert!(matches!(
            attempt(&mut io, &mut pending, b"idle-2", true),
            Exchange::Kept
        ));
        let Exchange::Frame(body) = attempt(&mut io, &mut pending, b"key", false) else {
            panic!("按鍵要拿到自己的回應");
        };
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["text"],
            "key"
        );
        assert_eq!(
            io.sent,
            [b"idle-1".to_vec(), b"idle-2".to_vec(), b"key".to_vec()],
            "兩個 idle 都要真的送出"
        );
    }

    /// idle 只讀到 header 前 2 bytes 就逾時：下一請求續讀，不從頭。
    #[test]
    fn partial_header_is_resumed() {
        let full = reply("idle");
        let mut io = MemoryIo::new(vec![
            ReadStep::Bytes(full[..2].to_vec()),
            ReadStep::Timeout,
            ReadStep::Bytes(full[2..].to_vec()),
            ReadStep::Bytes(reply("key")),
        ]);
        let mut pending = PendingIdle::default();
        assert!(matches!(
            attempt(&mut io, &mut pending, b"idle", true),
            Exchange::Kept
        ));
        assert_eq!(pending.header_len(), 2);
        let Exchange::Frame(body) = attempt(&mut io, &mut pending, b"key", false) else {
            panic!("按鍵要拿到自己的回應");
        };
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["text"],
            "key"
        );
    }

    /// body 只讀到一部分就逾時：下一請求從斷點續讀。
    #[test]
    fn partial_body_is_resumed() {
        let full = reply("idle");
        let split = 4 + 2;
        let mut io = MemoryIo::new(vec![
            ReadStep::Bytes(full[..4].to_vec()),
            ReadStep::Bytes(full[4..split].to_vec()),
            ReadStep::Timeout,
            ReadStep::Bytes(full[split..].to_vec()),
            ReadStep::Bytes(reply("key")),
        ]);
        let mut pending = PendingIdle::default();
        assert!(matches!(
            attempt(&mut io, &mut pending, b"idle", true),
            Exchange::Kept
        ));
        assert_eq!(pending.body_read(), split - 4);
        let Exchange::Frame(body) = attempt(&mut io, &mut pending, b"key", false) else {
            panic!("按鍵要拿到自己的回應");
        };
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["text"],
            "key"
        );
    }

    /// 補讀時對方關線：這次請求完全沒送出，呼叫端可以安全重送。
    #[test]
    fn drain_failure_reports_not_sent() {
        let mut io = MemoryIo::new(vec![ReadStep::Timeout, ReadStep::Closed]);
        let mut pending = PendingIdle::default();
        assert!(matches!(
            attempt(&mut io, &mut pending, b"idle", true),
            Exchange::Kept
        ));
        assert!(matches!(
            attempt(&mut io, &mut pending, b"key", false),
            Exchange::NotSent
        ));
        assert_eq!(io.sent, [b"idle".to_vec()], "按鍵沒有寫出去");
    }

    /// 非阻塞輪詢：資料一段一段到，每次只讀拿得到的，等齊了才回完整訊框。
    #[test]
    fn poll_frame_never_waits_and_assembles_parts() {
        let full = reply("idle");
        let mut io = MemoryIo::new(vec![
            ReadStep::Bytes(full[..1].to_vec()),
            ReadStep::Timeout,
            ReadStep::Bytes(full[1..5].to_vec()),
            ReadStep::Bytes(full[5..].to_vec()),
        ]);
        let mut pending = PendingIdle {
            waiting: true,
            ..Default::default()
        };
        let mut body = None;
        for _ in 0..8 {
            match poll_frame(&mut io, &mut pending) {
                Polled::Pending => continue,
                Polled::Frame(b) => {
                    body = Some(b);
                    break;
                }
                Polled::Closed => panic!("不該當成關線"),
            }
        }
        let body = body.expect("資料到齊要回完整訊框");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["text"],
            "idle"
        );
        assert!(!pending.active());
    }

    /// 非阻塞輪詢時對方關線：回 Closed，連線由呼叫端重連。
    #[test]
    fn poll_frame_reports_closed() {
        let mut io = MemoryIo::new(vec![ReadStep::Closed]);
        let mut pending = PendingIdle {
            waiting: true,
            ..Default::default()
        };
        assert!(matches!(poll_frame(&mut io, &mut pending), Polled::Closed));
    }
}
