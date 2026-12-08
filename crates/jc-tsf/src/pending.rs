//! 訊框讀寫與遲到回應的續讀邏輯。
//!
//! 這裡不碰 Windows HANDLE；正式路徑用 [`crate::ipc`] 的 `PipeIo`，測試用
//! 記憶體佇列直接覆蓋 pending／drain 的五個錯位情境。Linux 也能跑。
//!
//! 版本 6 起「逾時」與「斷線」解耦：請求逾時只放棄等這一鍵，連線與 session
//! 保留；遲到的回應由 [`PendingIdle`] 記住的請求 `id` 判斷，與目前等待不符
//! 就丟棄並記 log，不再被當成後續請求的答案。

// 正式的訊框讀寫只在 Windows 的 `ipc` 使用；Linux 建置靠測試使用同一份邏輯。
#![cfg_attr(not(windows), allow(dead_code))]

use std::time::Instant;

use crate::log::zlog_always;

/// 一則已送出、還沒讀到回應的請求狀態。
///
/// 自版本 6 起追蹤**所有**請求（按鍵與 idle）：按鍵逾時保留連線後，那一鍵
/// 的回應遲到時照樣進到這裡，由 `expect_id` 判斷成不成立。名稱沿用歷史。
#[derive(Default)]
pub(crate) struct PendingIdle {
    /// 已送出、還沒讀完回應的請求數。兩筆 idle 都在飛時是 2；按鍵插在
    /// 其間時，讀按鍵答案前要先跳過前面幾筆。
    outstanding: u32,
    /// 單調遞增的請求 id 計數器；0 不使用，從 1 開始。重連不歸零：
    /// 遲到回應的 id 一定小於新的請求，永遠不會對撞。
    next_id: u64,
    /// 目前等待回應的請求 id；0 代表不驗 id（沒有請求在飛）。
    expect_id: u64,
    header: [u8; 4],
    header_len: usize,
    body_len: Option<usize>,
    body: Vec<u8>,
    body_read: usize,
}

impl PendingIdle {
    /// 有沒有已送出、還沒讀完回應的請求。有，管線裡有資料就是正常的
    /// （逾時保留的遲到回應、非同步 idle 的回應），不算訊框錯位。
    pub(crate) fn has_pending_request(&self) -> bool {
        self.outstanding > 0 || self.header_len > 0 || self.body_len.is_some()
    }

    /// 配一個單調遞增的請求 id；從 1 開始，重連不歸零。
    pub(crate) fn next_request_id(&mut self) -> u64 {
        self.next_id = self.next_id.wrapping_add(1);
        self.next_id
    }

    /// 開始等這個 id 的回應；讀取時與它相符的訊框才算這則請求的答案。
    pub(crate) fn set_expect_id(&mut self, id: u64) {
        self.expect_id = id;
    }

    /// 目前等待的請求 id；0 代表沒有請求在飛。
    #[cfg(test)]
    pub(crate) fn expect_id(&self) -> u64 {
        self.expect_id
    }

    /// 請求已經送出：即使還沒讀到任何位元組，也要繼續等這一則回應。
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn expect_frame(&mut self) {
        self.outstanding = self.outstanding.saturating_add(1);
    }

    pub(crate) fn clear(&mut self) {
        self.outstanding = 0;
        self.expect_id = 0;
        self.clear_frame();
    }

    /// 只清掉手上這一則訊框的讀取進度，保留其他還沒讀的回應。
    fn clear_frame(&mut self) {
        self.header_len = 0;
        self.body_len = None;
        self.body.clear();
        self.body_read = 0;
    }

    fn consumed(&mut self) {
        self.outstanding = self.outstanding.saturating_sub(1);
        self.clear_frame();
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

/// 一則回應訊框的 `id` 與目前等待請求的比對結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReplyVerdict {
    /// id 相符：這是目前請求的回應，正常處理。
    Match,
    /// id 較舊：先前逾時請求的遲到回應，丟棄並記 log。
    Stale(u64),
    /// id 不認得（比目前的大，或請求有 id 但回應沒有）：丟棄並記 log。
    Unknown,
}

/// 讀出訊框的 `id`，與 `expect_id` 比對。
///
/// `expect_id` 為 0 代表不驗 id（沒有請求在飛）；有等待中的請求時，只有
/// `id` 完全相符的訊框是答案，其餘一律丟棄。
fn reply_verdict(body: &[u8], expect_id: u64) -> ReplyVerdict {
    let frame_id = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| value["id"].as_u64());
    if expect_id == 0 {
        return ReplyVerdict::Match;
    }
    match frame_id {
        Some(id) if id == expect_id => ReplyVerdict::Match,
        Some(id) if id < expect_id => ReplyVerdict::Stale(id),
        _ => ReplyVerdict::Unknown,
    }
}

/// 丟棄一則不是目前請求答案的訊框，並記下原因。
fn discard_reply(verdict: ReplyVerdict, body: &[u8], pending: &PendingIdle) {
    match verdict {
        ReplyVerdict::Match => unreachable!("比對過的訊框不會送到丟棄"),
        ReplyVerdict::Stale(id) => {
            zlog_always!(
                "stale reply：丟棄遲到回應 id={id}（目前等待 id={}）",
                pending.expect_id
            );
        }
        ReplyVerdict::Unknown => {
            let frame_id = serde_json::from_slice::<serde_json::Value>(body)
                .ok()
                .and_then(|value| value["id"].as_u64());
            zlog_always!(
                "無法識別的回應：丟棄（id={frame_id:?}，目前等待 id={}）",
                pending.expect_id
            );
        }
    }
}

/// 幫請求 payload 配一個單調遞增的 `id` 並記進 pending，回傳這個 id。
///
/// 引擎在回應原樣回帶；外殼讀回應時與 `expect_id` 相符才處理，遲到的舊
/// 回應依 id 丟棄。每個送出的請求都要有 id，否則遲到回應無從辨認。
pub(crate) fn assign_request_id(payload: &mut serde_json::Value, pending: &mut PendingIdle) -> u64 {
    let id = pending.next_request_id();
    pending.set_expect_id(id);
    if let Some(map) = payload.as_object_mut() {
        map.insert("id".to_string(), serde_json::Value::from(id));
    }
    id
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
#[derive(Debug)]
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
            return Err(stalled(peer_alive));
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
            return Err(stalled(peer_alive));
        }
    }
    let body = std::mem::take(&mut pending.body);
    pending.consumed();
    Ok(body)
}

/// 讀取停住：對方還活著就留下進度等下一次補讀，真的關線才算失敗。
fn stalled(peer_alive: &dyn Fn() -> bool) -> Exchange {
    if peer_alive() {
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
        pending.consumed();
        return Polled::Frame(body);
    }
}

/// 只收已經到齊的回應，不等待；回傳 false 代表對方關線。
///
/// 按鍵前使用：管線裡已經有的遲到回應讀掉，沒有資料就直接讓新請求
/// 上路，不再用按鍵預算去等。還沒到齊的位元組留在 `pending`，按鍵的
/// 答案會在讀取時先跳過它。
///
/// 補讀到的都是先前請求的回應：依 `id` 比對，遲到的記 log 後丟棄。
/// 新請求還沒送出，正常不會讀到與 `expect_id` 相符的訊框。
pub(crate) fn drain_pending(io: &mut impl FrameIo, pending: &mut PendingIdle) -> bool {
    while pending.outstanding > 0 {
        match poll_frame(io, pending) {
            Polled::Frame(body) => {
                discard_reply(reply_verdict(&body, pending.expect_id), &body, pending);
            }
            Polled::Pending => return true,
            Polled::Closed => return false,
        }
    }
    true
}

/// 收最後一則送出的回應；前面幾筆（例如兩筆 idle）先讀掉丟棄。
///
/// 版本 6 起用 `id` 判斷：與 `expect_id` 相符的才是最後一筆送出的請求的
/// 回應；較舊的遲到回應記 log 後丟棄。
pub(crate) fn poll_response(io: &mut impl FrameIo, pending: &mut PendingIdle) -> Polled {
    loop {
        match poll_frame(io, pending) {
            Polled::Frame(body) => {
                let verdict = reply_verdict(&body, pending.expect_id);
                if verdict == ReplyVerdict::Match {
                    return Polled::Frame(body);
                }
                discard_reply(verdict, &body, pending);
            }
            other => return other,
        }
    }
}

pub(crate) fn exchange(
    io: &mut impl FrameIo,
    pending: &mut PendingIdle,
    payload: &[u8],
    deadline: Instant,
    peer_alive: &dyn Fn() -> bool,
) -> Exchange {
    if !io.write(payload, deadline, peer_alive) {
        return Exchange::Failed;
    }
    pending.expect_frame();
    match read_response(io, pending, deadline, peer_alive) {
        Ok(body) => Exchange::Frame(body),
        // 讀取停住但對方還活著：版本 6 起一律保留連線，呼叫端放棄等這一鍵，
        // 遲到的回應由下一次讀取依 id 丟棄。
        Err(Exchange::Kept) => Exchange::Kept,
        Err(_) => Exchange::Failed,
    }
}

/// 讀這一則請求的答案；先前已送出、還沒讀完的回應依 `id` 視為遲到並丟棄。
fn read_response(
    io: &mut impl FrameIo,
    pending: &mut PendingIdle,
    deadline: Instant,
    peer_alive: &dyn Fn() -> bool,
) -> Result<Vec<u8>, Exchange> {
    loop {
        let body = read_frame(io, pending, deadline, peer_alive)?;
        let verdict = reply_verdict(&body, pending.expect_id);
        if verdict == ReplyVerdict::Match {
            return Ok(body);
        }
        discard_reply(verdict, &body, pending);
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

    /// 帶請求 `id` 的回應訊框；引擎原樣回帶，外殼依 id 比對。
    fn reply_with_id(id: u64, text: &str) -> Vec<u8> {
        jc_proto::frame::encode(
            serde_json::to_vec(&serde_json::json!({ "id": id, "ok": true, "text": text }))
                .unwrap()
                .as_slice(),
        )
        .unwrap()
    }

    fn attempt(
        io: &mut impl FrameIo,
        pending: &mut PendingIdle,
        payload: &[u8],
        expect_id: u64,
    ) -> Exchange {
        let deadline = Instant::now() + Duration::from_secs(1);
        let peer = || true;
        // 與 Client::call_with 相同：先配 id、記進 pending，再補讀上一個
        // 遲到回應，才送新請求。
        pending.set_expect_id(expect_id);
        if pending.has_pending_request() && !drain_pending(io, pending) {
            return Exchange::NotSent;
        }
        exchange(io, pending, payload, deadline, &peer)
    }

    /// 按鍵逾時（引擎還活著只是慢）：保留進度，下一次請求依 id 拿到自己的答案。
    #[test]
    fn idle_timeout_then_key_reads_key_reply() {
        let mut io = MemoryIo::new(vec![
            ReadStep::Timeout,
            ReadStep::Bytes(reply_with_id(1, "idle")),
            ReadStep::Bytes(reply_with_id(2, "key")),
        ]);
        let mut pending = PendingIdle::default();
        assert!(matches!(
            attempt(&mut io, &mut pending, b"idle-request", 1),
            Exchange::Kept
        ));
        let Exchange::Frame(body) = attempt(&mut io, &mut pending, b"key-request", 2) else {
            panic!("按鍵要拿到自己的回應");
        };
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["text"],
            "key"
        );
        assert_eq!(io.sent, [b"idle-request".to_vec(), b"key-request".to_vec()]);
    }

    /// 版本 6 驗收情境：第一鍵逾時放行，第二鍵帶新 id 送出；第一鍵的遲到
    /// 回應到達時依 id 丟棄（記 stale reply），不會被當成第二鍵的答案。
    #[test]
    fn timed_out_key_late_reply_is_discarded_by_id() {
        let mut io = MemoryIo::new(vec![
            // 第一鍵（id=1）讀取逾時。
            ReadStep::Timeout,
            // 第二鍵（id=2）送出後，第一鍵的遲到回應才到。
            ReadStep::Bytes(reply_with_id(1, "late-key-1")),
            ReadStep::Bytes(reply_with_id(2, "key-2")),
        ]);
        let mut pending = PendingIdle::default();
        let first = attempt(&mut io, &mut pending, b"key-1", 1);
        assert!(
            matches!(first, Exchange::Kept),
            "逾時保留：{first:?}，連線與 pending 不關"
        );
        assert!(pending.has_pending_request(), "遲到的回應還在飛");

        let writes_before = crate::log::test_write_count();
        let Exchange::Frame(body) = attempt(&mut io, &mut pending, b"key-2", 2) else {
            panic!("第二鍵要拿到自己的回應");
        };
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["text"],
            "key-2",
            "遲到的第一鍵回應不得當成第二鍵的答案"
        );
        assert!(
            crate::log::test_write_count() > writes_before,
            "丟棄遲到回應要記 stale reply log"
        );
    }

    /// 遲到回應在下一鍵送出前就已到：補讀時依 id 丟棄，照樣記 log。
    #[test]
    fn late_reply_arriving_before_drain_is_discarded() {
        let mut io = MemoryIo::new(vec![
            ReadStep::Timeout,
            // 第二鍵送出前，第一鍵的回應已經到齊。
            ReadStep::Bytes(reply_with_id(1, "late-key-1")),
            ReadStep::Bytes(reply_with_id(2, "key-2")),
        ]);
        let mut pending = PendingIdle::default();
        assert!(matches!(
            attempt(&mut io, &mut pending, b"key-1", 1),
            Exchange::Kept
        ));
        let writes_before = crate::log::test_write_count();
        let Exchange::Frame(body) = attempt(&mut io, &mut pending, b"key-2", 2) else {
            panic!("第二鍵要拿到自己的回應");
        };
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["text"],
            "key-2"
        );
        assert!(
            crate::log::test_write_count() > writes_before,
            "補讀時丟棄遲到回應也要記 log"
        );
    }

    /// id 不認得（比目前等待的大）：丟棄並記 log，繼續等自己的答案。
    #[test]
    fn unknown_reply_id_is_discarded() {
        let mut io = MemoryIo::new(vec![
            ReadStep::Bytes(reply_with_id(9, "from-the-future")),
            ReadStep::Bytes(reply_with_id(2, "key-2")),
        ]);
        let mut pending = PendingIdle::default();
        let writes_before = crate::log::test_write_count();
        let Exchange::Frame(body) = attempt(&mut io, &mut pending, b"key-2", 2) else {
            panic!("要拿到自己的回應");
        };
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["text"],
            "key-2"
        );
        assert!(
            crate::log::test_write_count() > writes_before,
            "不認得的 id 也要記 log"
        );
    }

    /// 請求 id 單調遞增，從 1 開始；重連（clear）不歸零。
    #[test]
    fn request_ids_are_monotonic_across_reconnects() {
        let mut pending = PendingIdle::default();
        assert_eq!(pending.next_request_id(), 1);
        assert_eq!(pending.next_request_id(), 2);
        pending.clear();
        assert_eq!(pending.next_request_id(), 3, "重連後 id 繼續遞增");
        assert!(!pending.has_pending_request());
    }

    /// 版本 6：每個請求的 payload 都帶新配發的 id，並記進 pending；
    /// 同 id 的回應才是這則請求的答案。
    #[test]
    fn request_payload_carries_the_new_id() {
        let mut pending = PendingIdle::default();
        let mut payload = serde_json::json!({"op": "key"});
        let id = assign_request_id(&mut payload, &mut pending);
        assert_eq!(id, 1);
        assert_eq!(payload["id"], serde_json::json!(1), "請求帶新 id");
        assert_eq!(pending.expect_id(), 1, "id 記進 pending");

        // 第二個請求拿到更大的 id；舊的遲到回應依 id 丟棄。
        let mut second = serde_json::json!({"op": "key"});
        let id2 = assign_request_id(&mut second, &mut pending);
        assert_eq!(id2, 2);
        assert_eq!(second["id"], serde_json::json!(2));

        let mut io = MemoryIo::new(vec![
            ReadStep::Bytes(reply_with_id(1, "late")),
            ReadStep::Bytes(reply_with_id(2, "key-2")),
        ]);
        let deadline = Instant::now() + Duration::from_secs(1);
        let peer = || true;
        let Exchange::Frame(body) = exchange(
            &mut io,
            &mut pending,
            br#"{"id":2,"op":"key"}"#,
            deadline,
            &peer,
        ) else {
            panic!("要拿到自己的回應");
        };
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["text"],
            "key-2",
            "帶新 id 的請求拿到同 id 的回應"
        );
    }

    /// 連續兩個 idle 都逾時，再按鍵：第二個 idle 不再等補讀，直接送出；
    /// 按鍵前只收已經到齊的回應，兩個 idle 的回應都不會當成按鍵答案。
    #[test]
    fn two_idle_timeouts_then_key_sends_both_idles() {
        let mut io = MemoryIo::new(vec![
            ReadStep::Timeout,
            ReadStep::Bytes(reply_with_id(1, "idle-1")),
            ReadStep::Timeout,
            ReadStep::Bytes(reply_with_id(2, "idle-2")),
            ReadStep::Bytes(reply_with_id(3, "key")),
        ]);
        let mut pending = PendingIdle::default();
        assert!(matches!(
            attempt(&mut io, &mut pending, b"idle-1", 1),
            Exchange::Kept
        ));
        assert!(matches!(
            attempt(&mut io, &mut pending, b"idle-2", 2),
            Exchange::Kept
        ));
        let Exchange::Frame(body) = attempt(&mut io, &mut pending, b"key", 3) else {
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

    /// 兩個 idle 都真的送出去、也都逾時：下一個請求依序讀掉兩則遲到回應，
    /// 再拿到按鍵自己的回應，不會把 idle 的回應當成按鍵的答案。
    #[test]
    fn both_idle_timeouts_then_key_reads_key_reply() {
        let mut io = MemoryIo::new(vec![
            ReadStep::Timeout,
            ReadStep::Bytes(reply_with_id(1, "idle-1")),
            ReadStep::Timeout,
            ReadStep::Bytes(reply_with_id(2, "idle-2")),
            ReadStep::Bytes(reply_with_id(3, "key")),
        ]);
        let mut pending = PendingIdle::default();
        assert!(matches!(
            attempt(&mut io, &mut pending, b"idle-1", 1),
            Exchange::Kept
        ));
        // 第二個 idle 前先補讀第一個的回應，再送出自己。
        assert!(matches!(
            attempt(&mut io, &mut pending, b"idle-2", 2),
            Exchange::Kept
        ));
        let Exchange::Frame(body) = attempt(&mut io, &mut pending, b"key", 3) else {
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
        let full = reply_with_id(1, "idle");
        let mut io = MemoryIo::new(vec![
            ReadStep::Bytes(full[..2].to_vec()),
            ReadStep::Timeout,
            ReadStep::Bytes(full[2..].to_vec()),
            ReadStep::Bytes(reply_with_id(2, "key")),
        ]);
        let mut pending = PendingIdle::default();
        assert!(matches!(
            attempt(&mut io, &mut pending, b"idle", 1),
            Exchange::Kept
        ));
        assert_eq!(pending.header_len(), 2);
        let Exchange::Frame(body) = attempt(&mut io, &mut pending, b"key", 2) else {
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
        let full = reply_with_id(1, "idle");
        let split = 4 + 2;
        let mut io = MemoryIo::new(vec![
            ReadStep::Bytes(full[..4].to_vec()),
            ReadStep::Bytes(full[4..split].to_vec()),
            ReadStep::Timeout,
            ReadStep::Bytes(full[split..].to_vec()),
            ReadStep::Bytes(reply_with_id(2, "key")),
        ]);
        let mut pending = PendingIdle::default();
        assert!(matches!(
            attempt(&mut io, &mut pending, b"idle", 1),
            Exchange::Kept
        ));
        assert_eq!(pending.body_read(), split - 4);
        let Exchange::Frame(body) = attempt(&mut io, &mut pending, b"key", 2) else {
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
            attempt(&mut io, &mut pending, b"idle", 1),
            Exchange::Kept
        ));
        assert!(matches!(
            attempt(&mut io, &mut pending, b"key", 2),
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
            outstanding: 1,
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
        assert!(!pending.has_pending_request());
    }

    /// 非阻塞輪詢時對方關線：回 Closed，連線由呼叫端重連。
    #[test]
    fn poll_frame_reports_closed() {
        let mut io = MemoryIo::new(vec![ReadStep::Closed]);
        let mut pending = PendingIdle {
            outstanding: 1,
            ..Default::default()
        };
        assert!(matches!(poll_frame(&mut io, &mut pending), Polled::Closed));
    }

    /// 兩筆 idle 都在飛：輪詢只回最後一筆（id 相符），前面遲到的依 id 丟棄。
    #[test]
    fn poll_response_skips_stale_idle_frames() {
        let mut io = MemoryIo::new(vec![
            ReadStep::Bytes(reply_with_id(1, "idle-1")),
            ReadStep::Bytes(reply_with_id(2, "idle-2")),
        ]);
        let mut pending = PendingIdle {
            outstanding: 2,
            expect_id: 2,
            ..Default::default()
        };
        let Polled::Frame(body) = poll_response(&mut io, &mut pending) else {
            panic!("第二筆 idle 應該到齊");
        };
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["text"],
            "idle-2"
        );
        assert!(!pending.has_pending_request(), "兩筆都收完");
    }

    /// idle 還沒回時按鍵：不等待補讀，直接送出按鍵；遲到的 idle 回應在
    /// 讀按鍵答案時才依 id 跳過，按鍵延遲要小於 10ms。
    #[test]
    fn key_after_idle_does_not_wait_for_idle_reply() {
        let mut io = GatedIo::new(reply_with_id(1, "idle"), reply_with_id(2, "key"));
        let mut pending = PendingIdle::default();

        assert!(matches!(
            attempt(&mut io, &mut pending, b"idle", 1),
            Exchange::Kept
        ));

        let started = Instant::now();
        let Exchange::Frame(body) = attempt(&mut io, &mut pending, b"key", 2) else {
            panic!("按鍵要拿到自己的回應");
        };
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(10),
            "按鍵不得等 idle 的 150ms 補讀：{elapsed:?}"
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["text"],
            "key"
        );
        assert_eq!(io.sent, [b"idle".to_vec(), b"key".to_vec()]);
    }

    /// 有回應要等時才阻塞；idle 的遲到回應在按鍵送出後才到，仍要跳過它。
    struct GatedIo {
        idle: Option<Vec<u8>>,
        key: Option<Vec<u8>>,
        queued: VecDeque<Vec<u8>>,
        key_written: bool,
        sent: Vec<Vec<u8>>,
    }

    impl GatedIo {
        fn new(idle: Vec<u8>, key: Vec<u8>) -> Self {
            Self {
                idle: Some(idle),
                key: Some(key),
                queued: VecDeque::new(),
                key_written: false,
                sent: Vec::new(),
            }
        }

        fn pop_into(&mut self, buf: &mut [u8]) -> Option<usize> {
            let mut data = self.queued.pop_front()?;
            let n = data.len().min(buf.len());
            buf[..n].copy_from_slice(&data[..n]);
            if n < data.len() {
                data.drain(..n);
                self.queued.push_front(data);
            }
            Some(n)
        }
    }

    impl FrameIo for GatedIo {
        fn write(&mut self, data: &[u8], _deadline: Instant, _peer: &dyn Fn() -> bool) -> bool {
            self.sent.push(data.to_vec());
            if data == b"key" {
                self.key_written = true;
                // idle 的回應排在按鍵的回應前面，模擬引擎先算完 idle。
                if let Some(idle) = self.idle.take() {
                    self.queued.push_back(idle);
                }
                if let Some(key) = self.key.take() {
                    self.queued.push_back(key);
                }
            }
            true
        }

        fn read(
            &mut self,
            buf: &mut [u8],
            _deadline: Instant,
            _peer: &dyn Fn() -> bool,
        ) -> (bool, usize) {
            if !self.key_written {
                return (false, 0);
            }
            match self.pop_into(buf) {
                Some(n) => (true, n),
                None => (false, 0),
            }
        }

        fn read_some(&mut self, buf: &mut [u8]) -> Option<usize> {
            if !self.key_written {
                return Some(0);
            }
            self.pop_into(buf).or(Some(0))
        }
    }
}
