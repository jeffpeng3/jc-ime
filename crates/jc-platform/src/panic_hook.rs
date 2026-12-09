//! 出貨執行檔共用的 panic hook。
//!
//! workspace 的 release profile 是 panic = unwind：TSF DLL 要用 `catch_unwind`
//! 攔下 COM 邊界的 panic 回 HRESULT，不能改成 abort。執行檔不被任何宿主載入，
//! panic 就是內部錯誤，各 bin 的 `main` 最前面呼叫 [`install_panic_hook`]：印
//! 一行 log（程式名稱＋訊息＋位置）後 `std::process::abort()`，結束碼是
//! SIGABRT（134），stderr 不會印 backtrace。
//!
//! **`jc-tsf`（cdylib）不得裝這個 hook**：DLL 靠 `catch_unwind` 保護宿主程式
//! （explorer、Office 等），abort 會把宿主一起拖走。DLL 自己的 panic 處理在
//! `crates/jc-tsf/src/log.rs`：只把位置記進 tsf.log，不中斷行程。兩邊別「統一」。

use std::io::Write;

/// 在 `main` 最前面呼叫一次：panic 時印一行 log 後 abort。
///
/// `program` 是程式名稱（例如 `"jc-engine"`），印在 log 行開頭。
pub fn install_panic_hook(program: &str) {
    let program = program.to_string();
    std::panic::set_hook(Box::new(move |info| {
        let message = panic_message(info.payload());
        let location = info
            .location()
            .map(|loc| format!("{}:{}", loc.file(), loc.line()))
            .unwrap_or_else(|| "?".to_string());
        // 寫入失敗（例如 windows subsystem 沒有 stderr）不換成第二次 panic：
        // 接下來一定 abort。
        let _ = writeln!(
            std::io::stderr(),
            "{program}: panic: {message}（{location}）"
        );
        std::process::abort();
    }));
}

/// panic payload 轉成一行文字；非 `&str`／`String` 時不猜內容。
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "panic payload 不是文字".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::panic_message;

    #[test]
    fn extracts_str_payload() {
        let payload: &(dyn std::any::Any + Send) = &"炸了";
        assert_eq!(panic_message(payload), "炸了");
    }

    #[test]
    fn extracts_string_payload() {
        let owned = String::from("炸了");
        let payload: &(dyn std::any::Any + Send) = &owned;
        assert_eq!(panic_message(payload), "炸了");
    }

    #[test]
    fn non_text_payload_is_described() {
        let number = 42u32;
        let payload: &(dyn std::any::Any + Send) = &number;
        assert_eq!(panic_message(payload), "panic payload 不是文字");
    }
}
