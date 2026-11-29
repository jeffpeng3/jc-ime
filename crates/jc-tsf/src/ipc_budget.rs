//! 一個 IPC 請求的整體預算分類。
//!
//! 單次 I/O 的逾時仍由 `ipc.rs` 的 [`crate::ipc::IO_TIMEOUT_MS`] 控制；這裡只決定
//! 「這個請求最多等多久」。兩者分開，才能讓收尾請求快速放行，按鍵路徑有嚴格上限。
//!
//! 分類刻意集中在 [`request_budget_ms`]，避免每個呼叫端各自記一組 op 清單。

use std::borrow::Cow;

use serde_json::Value;

use crate::session::{KEY_HINT, TEARDOWN_HINT};

/// 按鍵與互動請求的整體預算。
///
/// `OnKeyDown`／`OnTestKeyDown` 在宿主 UI 執行緒上等這個請求；引擎只要卡住，
/// 宿主就跟著凍結。150 ms 比模型硬上限（Jinen 180 ms）短，但讓「引擎忙」的
/// 代價從 10 秒降到一次按鍵的體感；逾時就放行按鍵，下一次按鍵或 timer 再重試。
pub const KEY_TIMEOUT_MS: u32 = 150;

/// 收尾／探測請求的整體預算。
///
/// `Session::drop`、切換視窗與 `display` 會送這些請求；引擎卡死時最多只等 1 秒，
/// 不讓宿主關窗或 TIP 卸載卡住。
pub const TEARDOWN_TIMEOUT_MS: u32 = 1_000;

/// 啟動／診斷請求的整體預算。
///
/// 只有不在按鍵回呼上的請求能用 10 秒：引擎第一次啟動要載入資料與模型，
/// 等久一點是合理的；按鍵路徑會帶 [`KEY_HINT`]，一律用 [`KEY_TIMEOUT_MS`]。
pub const STARTUP_TIMEOUT_MS: u32 = 10_000;

/// 這個請求要用哪一個整體預算（毫秒）。
///
/// - 帶 [`KEY_HINT`]：按鍵路徑，[`KEY_TIMEOUT_MS`]，優先於其他分類。
/// - `close`／`display`（含 [`TEARDOWN_HINT`]）：[`TEARDOWN_TIMEOUT_MS`]。
/// - `hello`、`open`、`health`：啟動或診斷，[`STARTUP_TIMEOUT_MS`]。
/// - 其餘沒有標記的請求：保守起見仍用 [`KEY_TIMEOUT_MS`]。
///
/// `display` 在協定上轉成 `snapshot`，所以由 `session` 帶 [`TEARDOWN_HINT`]
/// 標記，避免和互動用的 snapshot 混在一起。`health` 若從按鍵路徑送出，
/// `session` 會帶 [`KEY_HINT`]，不會拿到 10 秒。
pub fn request_budget_ms(request: &Value) -> u32 {
    if request[KEY_HINT].as_bool() == Some(true) {
        return KEY_TIMEOUT_MS;
    }
    let op = request["op"].as_str().unwrap_or("");
    let teardown =
        request[TEARDOWN_HINT].as_bool() == Some(true) || matches!(op, "close" | "display");
    if teardown {
        TEARDOWN_TIMEOUT_MS
    } else if matches!(op, "hello" | "open" | "health") {
        STARTUP_TIMEOUT_MS
    } else {
        KEY_TIMEOUT_MS
    }
}

/// 送訊框前拿掉內部預算標記；沒有標記時不複製請求。
pub fn strip_hints(request: &Value) -> Cow<'_, Value> {
    if request.get(TEARDOWN_HINT).is_none() && request.get(KEY_HINT).is_none() {
        return Cow::Borrowed(request);
    }
    let mut cleaned = request.clone();
    if let Some(map) = cleaned.as_object_mut() {
        map.remove(TEARDOWN_HINT);
        map.remove(KEY_HINT);
    }
    Cow::Owned(cleaned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn teardown_requests_get_one_second() {
        for op in ["close", "display"] {
            assert_eq!(
                request_budget_ms(&json!({"op": op})),
                TEARDOWN_TIMEOUT_MS,
                "{op}"
            );
        }
        // 0c 的 display 在線路上是 snapshot，靠內部標記維持短預算。
        assert_eq!(
            request_budget_ms(&json!({"op": "snapshot", TEARDOWN_HINT: true})),
            TEARDOWN_TIMEOUT_MS
        );
    }

    /// 按鍵路徑不得再等 10 秒：所有互動請求共用同一個短上限。
    #[test]
    fn interactive_requests_get_the_key_budget() {
        for op in ["key", "commit", "literal", "select", "snapshot", "idle"] {
            assert_eq!(
                request_budget_ms(&json!({"op": op, KEY_HINT: true})),
                KEY_TIMEOUT_MS,
                "{op}"
            );
        }
        assert_eq!(KEY_TIMEOUT_MS, 150);
    }

    /// 沒有標記的請求才是啟動／診斷；按鍵路徑帶標記後一律 150 ms。
    #[test]
    fn only_off_the_key_path_gets_ten_seconds() {
        for op in ["hello", "open", "health"] {
            assert_eq!(
                request_budget_ms(&json!({"op": op})),
                STARTUP_TIMEOUT_MS,
                "{op}"
            );
            assert_eq!(
                request_budget_ms(&json!({"op": op, KEY_HINT: true})),
                KEY_TIMEOUT_MS,
                "{op} 從按鍵路徑送出"
            );
        }
        assert_eq!(STARTUP_TIMEOUT_MS, 10_000);
        assert_eq!(TEARDOWN_TIMEOUT_MS, 1_000);
    }

    #[test]
    fn internal_hints_never_reach_the_engine() {
        let request = json!({"op": "snapshot", TEARDOWN_HINT: true, KEY_HINT: true});
        assert_eq!(request_budget_ms(&request), KEY_TIMEOUT_MS);
        let wire = strip_hints(&request);
        assert_eq!(wire.as_ref(), &json!({"op": "snapshot"}));
        assert!(wire.get(TEARDOWN_HINT).is_none());
        assert!(wire.get(KEY_HINT).is_none());
    }
}
