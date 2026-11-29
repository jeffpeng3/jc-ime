//! 引擎 pipe 名稱：TSF 與引擎共用 `jc-windows` 的同一份解析規則。
//!
//! 順序固定為 `JC_IME_PIPE` > `HKCU\Software\jc-ime\EnginePipe` >
//! `jc-ime-<SID 尾段>` > `jc-ime`。這裡不再自己讀環境變數或推 SID；只把
//! [`resolve_pipe_name`] 的結果加上 Win32 前綴，並把警告寫進 log。使用者只設
//! 機碼值時，兩端因此還是會算出同一個名稱。

use jc_windows::ResolvedPipeName;

use crate::log::zlog;

/// Win32 named pipe 的完整路徑前綴。
pub const PIPE_FULL_PREFIX: &str = r"\\.\pipe\";

/// 解析目前使用者的 pipe 名稱，並把 `jc-windows` 的警告寫進 log。
///
/// 找不到 SID、或註冊機碼讀取失敗時，`jc-windows` 會在 `warning` 說明原因與
/// 退回的名稱；這裡只負責輸出，兩端因此記錄同一件事。
pub fn resolve_pipe_name() -> ResolvedPipeName {
    let resolved = jc_windows::resolve_pipe_name();
    if let Some(warning) = &resolved.warning {
        zlog!("pipe: {warning}");
    }
    resolved
}

/// 把不含前綴的名稱轉成完整 Win32 路徑。
pub fn full_pipe_path(name: &str) -> String {
    format!("{PIPE_FULL_PREFIX}{name}")
}

/// 引擎 pipe 的完整 Win32 路徑：`\\.\pipe\<name>`。
pub fn server_pipe() -> String {
    let resolved = resolve_pipe_name();
    let full = full_pipe_path(&resolved.name);
    zlog!("server_pipe: name={} full={full}", resolved.name);
    full
}

#[cfg(test)]
mod tests {
    use super::*;
    use jc_windows::{choose_pipe_name, BASE_PIPE_NAME};
    use std::sync::Mutex;

    /// 只有需要動 `JC_IME_PIPE` 的測試拿這把鎖；`cargo test` 同一個 binary
    /// 內的測試會平行跑，環境變數是行程全域。
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// 引擎端：`jc-engine` 的 `default_supervisor_socket()` 取
    /// `resolve_pipe_name().name`，`pipe_listener` 再加 `\\.\pipe\`。
    fn engine_path(override_name: Option<&str>, sid: Option<&str>) -> String {
        full_pipe_path(&choose_pipe_name(override_name, sid).name)
    }

    /// TIP 端：與 production [`server_pipe`] 相同，交給 `jc-windows` 決策。
    fn tip_path(override_name: Option<&str>, sid: Option<&str>) -> String {
        full_pipe_path(&choose_pipe_name(override_name, sid).name)
    }

    /// 同一組覆寫（環境變數或 `HKCU\Software\jc-ime\EnginePipe`）與 SID，
    /// 兩端必須得到同一個完整名稱。這裡鎖的是 `jc-windows` 的決策，也是
    /// TIP 不再自帶 `server_pipe()` 規則的合約。
    #[test]
    fn tip_and_engine_agree_on_env_and_registry_inputs() {
        let sid = Some("S-1-5-21-1111-2222-3333-1001");
        let cases: &[(Option<&str>, &str)] = &[
            (None, r"\\.\pipe\jc-ime-1001"),
            (Some("registry-pipe"), r"\\.\pipe\registry-pipe"),
            (Some("  trimmed  "), r"\\.\pipe\trimmed"),
            (Some("   "), r"\\.\pipe\jc-ime-1001"),
        ];
        for &(override_name, expected) in cases {
            assert_eq!(
                tip_path(override_name, sid),
                engine_path(override_name, sid),
                "覆寫 {override_name:?} 時兩端名稱不同"
            );
            assert_eq!(tip_path(override_name, sid), expected);
        }
    }

    /// 取不到 SID：兩端退回同一個預設名稱，且只帶一個可記錄的警告。
    #[test]
    fn tip_and_engine_fall_back_to_the_same_default() {
        let tip = choose_pipe_name(None, None);
        let engine = choose_pipe_name(None, None);
        assert_eq!(tip, engine);
        assert_eq!(tip.name, BASE_PIPE_NAME);
        assert_eq!(full_pipe_path(&tip.name), r"\\.\pipe\jc-ime");
        assert!(tip.warning.is_some());
    }

    /// production 入口必須包著共用解析，而不是另寫一份規則。
    #[test]
    fn server_pipe_wraps_shared_resolution() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        assert_eq!(
            server_pipe(),
            full_pipe_path(&jc_windows::resolve_pipe_name().name)
        );
    }

    /// 實際入口收到 `JC_IME_PIPE` 時，與引擎端解析出的完整路徑相同。
    #[test]
    fn production_server_pipe_agrees_with_engine_env_override() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let previous = std::env::var_os(jc_windows::PIPE_ENV);
        std::env::set_var(jc_windows::PIPE_ENV, "shared-test-pipe");

        let tip = server_pipe();
        let engine = full_pipe_path(&jc_windows::resolve_pipe_name().name);

        match previous {
            Some(value) => std::env::set_var(jc_windows::PIPE_ENV, value),
            None => std::env::remove_var(jc_windows::PIPE_ENV),
        }

        assert_eq!(tip, r"\\.\pipe\shared-test-pipe");
        assert_eq!(tip, engine, "TIP 與引擎在環境覆寫下必須同名");
    }
}
