//! 連線世代、重啟期限與失敗分類：`ipc::Client` 與測試 transport 共用的狀態機。
//!
//! 正式路徑的 `ipc` 只在 Windows 編；Linux 建置只靠測試使用同一份狀態機。
//!
//! T-08 之前 `session::Client` 與 `ipc::Client` 各存一份 generation／restart／
//! failure。現在正式路徑只有 `ipc::Client` 持有 [`ConnState`]；`session::Client`
//! 只把查詢與狀態轉移委派給 transport。測試 transport 也用同一份狀態機，Linux
//! 單元測試才驗得到和 Windows pipe 相同的分支。

#![cfg_attr(not(windows), allow(dead_code))]

use std::time::{Duration, Instant};

use serde_json::Value;

/// 引擎重啟時等新引擎可以服務的期限（#216）。全 crate 只留這一份。
pub const RESTART_WAIT: Duration = Duration::from_secs(5);

/// 上一次失敗的性質。只有真正成功的回覆或 ownership 解決才會清掉。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// 對端關線，或持有中的 handle 已死。
    PeerClosed,
    /// 請求在預算內沒有完成，對端可能還活著。
    Unresponsive,
    /// 引擎回了 `ok=false`，session 需要重新握手。
    Rejected,
}

/// [`ConnState::usable_step`] 的分支；真正呼叫 alive／connect 的副作用留給 transport。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UsableStep {
    /// 有 handle：先探測對端，死了就記 PeerClosed 並進入重啟等待。
    ProbeAlive,
    /// 重啟期限內，計時器不推動重啟。
    WaitNoStart,
    /// 重啟期限內、尚未失敗：留給按鍵路徑各試一次。
    WaitProbeKey,
    /// 重啟期限內、上次已失敗：入口先試一次連線。
    Connect,
    /// 沒有重啟期限、上次失敗：先重連。
    ConnectAfterFailure,
    /// 沒有重啟期限、只連已在執行的引擎。
    ConnectExisting,
    /// 可用，而且不需要先開連線。
    Ready,
}

/// 一條連線的世代、重啟期限與失敗狀態。
///
/// 欄位刻意保持私有：`Transport` 只透過方法回報 connected／closed／retryable，
/// 不讓上層直接改狀態。
#[derive(Default)]
pub struct ConnState {
    generation: u32,
    restart_until: Option<Instant>,
    closing_writer: bool,
    /// 上一次失敗是不是對方已關閉；`note_request_failure` 依它分類。
    peer_closed_failure: bool,
    last_failure: Option<Failure>,
    /// 上一次失敗是逾時／I/O（對端還活著），不是重啟。
    transport_failure: bool,
    /// 上一次失敗發生在送出請求之前，可以安全重送。
    request_not_sent: bool,
}

impl ConnState {
    pub(crate) fn generation(&self) -> u32 {
        self.generation
    }

    /// 真正開了一條新連線：session 屬於新的一代。
    pub(crate) fn bump_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    /// 引擎正在重啟，還在等新引擎的期限內。
    pub(crate) fn restart_pending(&self) -> bool {
        self.restart_until
            .is_some_and(|until| Instant::now() < until)
    }

    /// 有沒有設過期限（含已過期）。`connect` 用這個決定要不要先放棄舊期限。
    pub(crate) fn has_restart_deadline(&self) -> bool {
        self.restart_until.is_some()
    }

    pub(crate) fn set_restart_until(&mut self, until: Instant) {
        self.restart_until = Some(until);
    }

    /// 從現在起 [`RESTART_WAIT`] 內等它，已經在等就不延長。
    pub(crate) fn expect_restart(&mut self) {
        if self.restart_until.is_none() {
            self.restart_until = Some(Instant::now() + RESTART_WAIT);
        }
    }

    /// 呼叫端不再等：下一次按鍵照一般情況連線。
    pub(crate) fn abandon_restart(&mut self) {
        self.restart_until = None;
        self.closing_writer = false;
    }

    pub(crate) fn closing_writer(&self) -> bool {
        self.closing_writer
    }

    pub(crate) fn peer_closed_failure(&self) -> bool {
        self.peer_closed_failure
    }

    pub(crate) fn set_peer_closed_failure(&mut self, closed: bool) {
        self.peer_closed_failure = closed;
    }

    #[cfg(test)]
    pub(crate) fn last_failure(&self) -> Option<Failure> {
        self.last_failure
    }

    pub(crate) fn note_failure(&mut self, failure: Failure) {
        self.last_failure = Some(failure);
    }

    pub(crate) fn clear_failure(&mut self) {
        self.last_failure = None;
    }

    /// 依上一次失敗是不是關線，記成 PeerClosed 或 Unresponsive。
    pub(crate) fn note_request_failure(&mut self) {
        let failure = if self.peer_closed_failure {
            Failure::PeerClosed
        } else {
            Failure::Unresponsive
        };
        self.note_failure(failure);
    }

    pub(crate) fn take_transport_failure(&mut self) -> bool {
        std::mem::take(&mut self.transport_failure)
    }

    pub(crate) fn request_not_sent(&self) -> bool {
        self.request_not_sent
    }

    pub(crate) fn set_request_not_sent(&mut self, not_sent: bool) {
        self.request_not_sent = not_sent;
    }

    pub(crate) fn take_request_not_sent(&mut self) -> bool {
        std::mem::take(&mut self.request_not_sent)
    }

    /// 同步請求失敗後的共同處理：關線就等重啟，還活著就只丟重播紀錄。
    pub(crate) fn after_call_failure(&mut self, peer_closed: bool, request_not_sent: bool) {
        self.peer_closed_failure = peer_closed;
        self.request_not_sent = request_not_sent;
        if peer_closed {
            self.expect_restart();
        } else {
            self.transport_failure = true;
        }
    }

    /// 收到一則真正成功的回覆：清掉失敗與「尚未送出」標記。
    pub(crate) fn on_reply(&mut self) {
        self.transport_failure = false;
        self.request_not_sent = false;
        self.last_failure = None;
    }

    /// 收到 reply 後更新重啟期限；回傳 true 代表要關掉這條連線。
    ///
    /// 「引擎正在切換」表示請求完全未執行，重試不會重複提交。這裡是唯一
    /// 判斷這個錯誤字串的地方，上層只負責把 reply 交進來。
    pub(crate) fn note_reply(&mut self, reply: &Value) -> bool {
        if reply["ok"].as_bool() == Some(false) && reply["error"].as_str() == Some("引擎正在切換")
        {
            self.expect_restart();
            self.closing_writer = true;
            return true;
        }
        if reply["ok"].as_bool() == Some(true) {
            self.abandon_restart();
        }
        false
    }

    /// T-04 的可用性分支；副作用（alive／connect／close）由 transport 執行。
    pub(crate) fn usable_step(&self, connected: bool, may_start: bool) -> UsableStep {
        if connected {
            return UsableStep::ProbeAlive;
        }
        if self.restart_pending() {
            if !may_start {
                return UsableStep::WaitNoStart;
            }
            if self.last_failure.is_none() {
                return UsableStep::WaitProbeKey;
            }
            return UsableStep::Connect;
        }
        if may_start {
            if self.last_failure.is_some() {
                UsableStep::ConnectAfterFailure
            } else {
                UsableStep::Ready
            }
        } else {
            UsableStep::ConnectExisting
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usable_step_covers_every_t04_branch() {
        let mut state = ConnState::default();

        assert_eq!(state.usable_step(true, true), UsableStep::ProbeAlive);
        assert_eq!(state.usable_step(true, false), UsableStep::ProbeAlive);

        state.set_restart_until(Instant::now() + Duration::from_secs(1));
        assert_eq!(state.usable_step(false, false), UsableStep::WaitNoStart);
        assert_eq!(state.usable_step(false, true), UsableStep::WaitProbeKey);
        state.note_failure(Failure::Unresponsive);
        assert_eq!(state.usable_step(false, true), UsableStep::Connect);

        state.abandon_restart();
        state.clear_failure();
        assert_eq!(state.usable_step(false, true), UsableStep::Ready);
        state.note_failure(Failure::Unresponsive);
        assert_eq!(
            state.usable_step(false, true),
            UsableStep::ConnectAfterFailure
        );
        assert_eq!(state.usable_step(false, false), UsableStep::ConnectExisting);
    }

    #[test]
    fn switching_reply_sets_one_deadline_and_abandons_on_success() {
        let mut state = ConnState::default();
        assert!(state.note_reply(&serde_json::json!({
            "ok": false,
            "error": "引擎正在切換",
        })));
        assert!(state.restart_pending());
        assert!(state.closing_writer());
        let first = state.restart_until;
        assert!(state.note_reply(&serde_json::json!({
            "ok": false,
            "error": "引擎正在切換",
        })));
        assert_eq!(state.restart_until, first, "期限只設定一次");
        assert!(!state.note_reply(&serde_json::json!({"ok": true})));
        assert!(!state.restart_pending());
        assert!(!state.closing_writer());
    }

    #[test]
    fn failure_classification_follows_peer_closed() {
        let mut state = ConnState::default();
        state.set_peer_closed_failure(true);
        state.note_request_failure();
        assert_eq!(state.last_failure(), Some(Failure::PeerClosed));
        state.set_peer_closed_failure(false);
        state.note_request_failure();
        assert_eq!(state.last_failure(), Some(Failure::Unresponsive));
        state.note_failure(Failure::Rejected);
        assert_eq!(state.last_failure(), Some(Failure::Rejected));
        state.on_reply();
        assert_eq!(state.last_failure(), None);
    }

    #[test]
    fn call_failure_keeps_restart_and_retry_separate() {
        let mut state = ConnState::default();
        state.after_call_failure(false, false);
        assert!(state.take_transport_failure());
        assert!(!state.restart_pending());
        state.after_call_failure(true, false);
        assert!(state.restart_pending());
        assert!(!state.take_transport_failure());
    }
}
