//! 在讀改寫流程裡套用多個設定鍵。
//!
//! 對照前身 `internal/settings/change.go`。設定檔的單一 writer 是設定 UI；
//! 本 crate 不含跨 process 的鎖，也不提供未實作的鎖檔契約。

use std::path::Path;

use crate::paths;
use crate::settings::{read, save, Settings, SettingsError};

/// 讀出設定檔，依序套用鍵值，有改變才存檔；回傳是否寫了檔案。
///
/// 設定檔損毀或讀不到時不覆寫、回傳錯誤；來自較新版本時回
/// [`SettingsError::ReadOnly`]。
pub fn change(
    user_store: &Path,
    pairs: &[(&str, &str)],
    goos: &str,
) -> Result<bool, SettingsError> {
    let path = paths::settings_path_for_store(user_store);
    let report = read(&path, goos);
    if let Some(err) = report.error {
        return Err(err);
    }
    let mut settings = report.settings;
    if settings.read_only() {
        return Err(SettingsError::ReadOnly);
    }
    let mut changed = false;
    for (key, value) in pairs {
        let from = settings.value(key);
        settings.set(key, value, goos)?;
        let to = settings.value(key);
        changed = changed || from != to;
    }
    if !changed {
        return Ok(false);
    }
    save(&path, &settings)?;
    Ok(true)
}

/// 只讀地確認目前設定是否可寫。
pub fn writable(settings: &Settings) -> bool {
    !settings.read_only()
}
