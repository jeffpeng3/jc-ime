//! 熱鍵按下時取得焦點文件的決策；Linux 也編、也測。
//!
//! 全域快捷鍵由系統直接送進訊息佇列，可能在 TSF 的焦點事件之間到達。
//! 0.1.33 在失焦時用 `ITfThreadMgr::SetFocus(None)` 清掉 thread focus，
//! 回到前景後 `GetFocus` 可能還是空的；這時不能直接放棄，要依序重取：
//! 當下的 `GetFocus`、事件快取的文件、列舉文件管理員比對前景焦點視窗。
//!
//! 決策本身沒有 Win32 相依，Windows 端只負責把三個來源的結果餵進來。

/// 焦點文件的來源；log 要能分辨是哪一條路徑救回來的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusSource {
    /// 熱鍵當下重新呼叫 `ITfThreadMgr::GetFocus`。
    GetFocus,
    /// `ITfThreadMgrEventSink::OnSetFocus` 留下的文件快取。
    Cache,
    /// `GetFocus` 沒文件時，列舉文件管理員比對前景焦點視窗。
    Enumerate,
    /// 改到前景視窗所屬執行緒重取 `ITfThreadMgr` 的 focus。
    ForegroundThread,
}

impl FocusSource {
    /// log 用的短標籤。
    pub fn label(self) -> &'static str {
        match self {
            Self::GetFocus => "GetFocus",
            Self::Cache => "快取",
            Self::Enumerate => "列舉文件",
            Self::ForegroundThread => "前景執行緒",
        }
    }
}

/// 一次熱鍵的焦點決策。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusDecision {
    /// 前景不是本行程：不動作（0.1.33 的前景安全檢查）。
    NotForeground,
    /// 狀態被外層借用：排回佇列，下一個入口再試。
    Busy,
    /// 有文件可用，來源供 log。
    Use(FocusSource),
    /// 前景是本行程，但三個來源都沒有文件。
    NoFocus,
}

impl FocusDecision {
    /// 是否要把熱鍵排回佇列重試。
    pub fn retry(self) -> bool {
        matches!(self, Self::Busy)
    }
}

/// 熱鍵當下前景視窗的診斷資訊；log 要能直接指出是哪個程式與執行緒。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForegroundInfo {
    /// 前景視窗 handle。
    pub hwnd: u64,
    /// 前景視窗所屬執行緒。
    pub thread_id: u32,
    /// 前景視窗所屬行程。
    pub process_id: u32,
    /// 行程執行檔名稱；取不到時是空字串。
    pub exe: String,
    /// 這個行程是不是 TSF 自己。
    pub same_process: bool,
}

impl ForegroundInfo {
    /// 一行式的 log 文字。
    pub fn line(&self) -> String {
        format!(
            "hwnd={:#x} tid={} pid={} exe={:?} 本行程={}",
            self.hwnd, self.thread_id, self.process_id, self.exe, self.same_process
        )
    }
}

/// 依序決定焦點文件：`GetFocus` → 事件快取 → 列舉 → 前景執行緒。
///
/// 前景執行緒是最後手段：前景屬於本行程但 `ITfThreadMgr` 的 focus 是空的
/// 時候，改到前景視窗所屬執行緒重取。呼叫端只有在真的拿到文件時才回報
/// 成功；這裡只決定嘗試順序。
pub fn decide_with_foreground_thread(
    foreground: bool,
    busy: bool,
    get_focus: bool,
    cached: bool,
    enumerate: bool,
    foreground_thread: bool,
) -> FocusDecision {
    if !foreground {
        return FocusDecision::NotForeground;
    }
    if busy {
        return FocusDecision::Busy;
    }
    if get_focus {
        return FocusDecision::Use(FocusSource::GetFocus);
    }
    if cached {
        return FocusDecision::Use(FocusSource::Cache);
    }
    if enumerate {
        return FocusDecision::Use(FocusSource::Enumerate);
    }
    if foreground_thread {
        return FocusDecision::Use(FocusSource::ForegroundThread);
    }
    FocusDecision::NoFocus
}

/// 依序決定焦點文件：`GetFocus` → 事件快取 → 列舉。
///
/// 前景不是自己時一律拒絕，即使呼叫端已經拿到文件。狀態忙碌時要求重試，
/// 不把「還不知道」當成「沒有文件」。`GetFocus` 比快取新，兩者都有時用它。
pub fn decide(
    foreground: bool,
    busy: bool,
    get_focus: bool,
    cached: bool,
    enumerate: bool,
) -> FocusDecision {
    if !foreground {
        return FocusDecision::NotForeground;
    }
    if busy {
        return FocusDecision::Busy;
    }
    if get_focus {
        return FocusDecision::Use(FocusSource::GetFocus);
    }
    if cached {
        return FocusDecision::Use(FocusSource::Cache);
    }
    if enumerate {
        return FocusDecision::Use(FocusSource::Enumerate);
    }
    FocusDecision::NoFocus
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 前景不是本行程時，就算快取或 GetFocus 有東西也不能用。
    #[test]
    fn not_foreground_rejects_every_source() {
        assert_eq!(
            decide(false, false, true, true, true),
            FocusDecision::NotForeground
        );
        assert_eq!(
            decide(false, true, true, true, true),
            FocusDecision::NotForeground,
            "前景不是自己時不用重試"
        );
    }

    /// 快取空的時候要主動重取 GetFocus，不能直接當成沒有文件。
    #[test]
    fn empty_cache_refetches_with_get_focus() {
        assert_eq!(
            decide(true, false, true, false, false),
            FocusDecision::Use(FocusSource::GetFocus)
        );
    }

    /// GetFocus 與快取都有時用 GetFocus：快取可能還沒跟上文件切換。
    #[test]
    fn fresh_get_focus_wins_over_stale_cache() {
        assert_eq!(
            decide(true, false, true, true, true),
            FocusDecision::Use(FocusSource::GetFocus)
        );
    }

    /// GetFocus 回空但事件快取還有文件時，用快取開選單。
    #[test]
    fn cache_covers_get_focus_returning_nothing() {
        assert_eq!(
            decide(true, false, false, true, true),
            FocusDecision::Use(FocusSource::Cache)
        );
    }

    /// GetFocus 與快取都空時，退回列舉文件比對前景焦點視窗。
    #[test]
    fn enumeration_recovers_when_get_focus_and_cache_are_empty() {
        assert_eq!(
            decide(true, false, false, false, true),
            FocusDecision::Use(FocusSource::Enumerate)
        );
    }

    /// 三個來源都空才是真的沒有焦點文件。
    #[test]
    fn no_source_means_no_focus() {
        assert_eq!(
            decide(true, false, false, false, false),
            FocusDecision::NoFocus
        );
    }

    /// 狀態忙碌要排回佇列，不能當成「沒有焦點文件」丟掉。
    #[test]
    fn busy_is_retried_not_treated_as_no_focus() {
        let decision = decide(true, true, false, false, false);
        assert_eq!(decision, FocusDecision::Busy);
        assert!(decision.retry());
        assert!(!FocusDecision::NoFocus.retry());
    }

    /// 前景文件都取不到時，最後改到前景視窗所屬執行緒重取。
    #[test]
    fn foreground_thread_is_the_last_focus_source() {
        assert_eq!(
            decide_with_foreground_thread(true, false, false, false, false, true),
            FocusDecision::Use(FocusSource::ForegroundThread)
        );
        assert_eq!(
            decide_with_foreground_thread(true, false, false, false, true, true),
            FocusDecision::Use(FocusSource::Enumerate),
            "列舉優先於前景執行緒"
        );
        assert_eq!(
            decide_with_foreground_thread(true, false, false, false, false, false),
            FocusDecision::NoFocus
        );
    }

    /// 取不到焦點文件時，log 要寫出 hwnd、tid、pid 與 exe。
    #[test]
    fn foreground_info_logs_hwnd_thread_process_and_exe() {
        let info = ForegroundInfo {
            hwnd: 0x2a4,
            thread_id: 11060,
            process_id: 11060,
            exe: "Notepad.exe".into(),
            same_process: true,
        };
        assert_eq!(
            info.line(),
            "hwnd=0x2a4 tid=11060 pid=11060 exe=\"Notepad.exe\" 本行程=true"
        );
    }
}
