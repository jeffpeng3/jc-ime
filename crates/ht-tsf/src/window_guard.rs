//! 視窗回呼的 panic 防護。
//!
//! `extern "system"` 是宿主（USER32）呼叫進來的邊界；panic 穿過邊界是未定義
//! 行為。`ui_window` 的 `window_proc` 經過 [`guard_callback`]：panic 先寫 log，
//! 再跑呼叫端指定的 fallback（通常是 `DefWindowProcW`）。fallback 自己也 panic
//! 時只再寫一行 log，回最後的保底值，保證不 unwind 出去。
//!
//! 這個模組在 Linux 也編譯，讓包裝層本身能在 CI 用 `catch_unwind` 驗證。

use std::any::Any;
use std::panic::{catch_unwind, AssertUnwindSafe};

/// 執行 `body`；panic 時寫 log 並改跑 `fallback`。
///
/// `fallback` 再 panic 時回 `last_resort`。兩層都包在 `catch_unwind` 裡，
/// 呼叫端拿到的結果不會是 unwind。
pub(crate) fn guard_callback<T>(
    what: &str,
    last_resort: T,
    fallback: impl FnOnce() -> T,
    body: impl FnOnce() -> T,
) -> T {
    match catch_unwind(AssertUnwindSafe(body)) {
        Ok(value) => value,
        Err(payload) => {
            log_panic(what, &*payload);
            match catch_unwind(AssertUnwindSafe(fallback)) {
                Ok(value) => value,
                Err(payload) => {
                    log_panic(&format!("{what} 的 fallback"), &*payload);
                    last_resort
                }
            }
        }
    }
}

/// 把 panic payload 轉成可讀文字；非字串 payload 不中斷流程。
fn panic_text(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "<非字串 panic>".to_string())
}

/// 寫 panic log；log 本身失敗也不讓例外穿出防護層。
fn log_panic(what: &str, payload: &(dyn Any + Send)) {
    let text = panic_text(payload);
    let _ = catch_unwind(AssertUnwindSafe(|| {
        crate::log::log(&format!("panic 已攔截：{what}（{text}）"));
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 注入的 panic（例如 `paint()` 內）不得穿出 `window_proc` 的包裝層。
    #[test]
    fn panicking_body_runs_fallback_without_unwinding() {
        let fallback_ran = std::cell::Cell::new(false);
        let value = catch_unwind(AssertUnwindSafe(|| {
            guard_callback(
                "WindowProcTest",
                -1,
                || {
                    fallback_ran.set(true);
                    7
                },
                || panic!("注入 paint panic"),
            )
        }));
        assert_eq!(value.expect("window_proc 不得 unwind 出去"), 7);
        assert!(
            fallback_ran.get(),
            "panic 後要跑 DefWindowProc 類的 fallback"
        );
    }

    /// fallback 自己 panic 時只能回保底值，不能再 unwind。
    #[test]
    fn panicking_fallback_returns_last_resort() {
        let value = catch_unwind(AssertUnwindSafe(|| {
            guard_callback(
                "WindowProcTest",
                0u32,
                || panic!("fallback panic"),
                || panic!("body panic"),
            )
        }));
        assert_eq!(value.expect("fallback panic 不得穿出防護層"), 0);
    }

    /// 正常路徑不該碰 fallback。
    #[test]
    fn normal_body_skips_fallback() {
        let fallback_ran = std::cell::Cell::new(false);
        let value = guard_callback(
            "WindowProcTest",
            0,
            || {
                fallback_ran.set(true);
                -1
            },
            || 42,
        );
        assert_eq!(value, 42);
        assert!(!fallback_ran.get());
    }
}
