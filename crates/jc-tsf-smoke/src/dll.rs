//! `jc-tsf.dll` 的載入與匯出呼叫。
//!
//! 只用 `LoadLibraryW` 與 `GetProcAddress`，不經過 COM 的註冊機制，因此不需要
//! 管理員、也不需要把 DLL 註冊進 `HKLM`。這正是「免管理員冒煙」的基礎。

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::core::{Interface, GUID, HRESULT, PCSTR, PCWSTR};
use windows::Win32::Foundation::{FreeLibrary, E_POINTER, FARPROC, HMODULE};
use windows::Win32::System::Com::IClassFactory;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

use crate::error::SmokeError;
use crate::report;

/// 預設的 DLL 檔名；只接受執行檔同目錄的路徑。
pub const DLL_NAME: &str = "jc-tsf.dll";

/// 指定 DLL 路徑的環境變數。
pub const DLL_ENV: &str = "JC_TSF_DLL";

/// `DllGetClassObject` 的函式型別（COM 規範固定）。
pub type DllGetClassObjectFn =
    unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;

/// `DllCanUnloadNow` 的函式型別。
pub type DllCanUnloadNowFn = unsafe extern "system" fn() -> HRESULT;

/// `jc_test_key` 的函式型別。
pub type TestKeyFn = extern "system" fn(u32) -> i32;

/// 已載入的 `jc-tsf.dll`；丟掉時自動 `FreeLibrary`。
pub struct Library {
    module: HMODULE,
}

impl Library {
    /// 以 `LoadLibraryW` 載入指定路徑的 DLL。
    pub fn load(path: &Path) -> Result<Self, SmokeError> {
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: wide 以 NUL 結尾，LoadLibraryW 只讀這塊緩衝。
        match unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) } {
            Ok(module) => Ok(Self { module }),
            Err(error) => Err(SmokeError::Load {
                path: path.display().to_string(),
                code: format!(
                    "{}（{}）",
                    report::hex(error.code().0 as u32),
                    error.message()
                ),
            }),
        }
    }

    /// 呼叫 `DllGetClassObject`，只接受 `IClassFactory`。
    pub fn get_class_object(&self, clsid: &GUID) -> Result<IClassFactory, SmokeError> {
        let address = self
            .proc(b"DllGetClassObject\0")
            .ok_or(SmokeError::MissingExport("DllGetClassObject"))?;
        // SAFETY: 匯出簽章由 COM 規範固定，DLL 與冒煙程式來自同一個 workspace。
        let function: DllGetClassObjectFn = unsafe { std::mem::transmute(address) };
        let mut raw: *mut c_void = std::ptr::null_mut();
        // SAFETY: clsid 是有效的 GUID；raw 是本機的有效輸出位置。
        let hr = unsafe { function(clsid, &IClassFactory::IID, &mut raw) };
        if hr.is_err() {
            return Err(SmokeError::hresult("DllGetClassObject", hr));
        }
        if raw.is_null() {
            return Err(SmokeError::hresult("DllGetClassObject", E_POINTER));
        }
        // SAFETY: 回 S_OK 且非空，所有權轉移給 IClassFactory。
        Ok(unsafe { IClassFactory::from_raw(raw) })
    }

    /// 呼叫 `DllCanUnloadNow` 並回傳原始 `HRESULT`。
    ///
    /// 找不到匯出回 [`SmokeError::MissingExport`]；這是檢查 1 的判定條件之一。
    pub fn can_unload_now(&self) -> Result<HRESULT, SmokeError> {
        let address = self
            .proc(b"DllCanUnloadNow\0")
            .ok_or(SmokeError::MissingExport("DllCanUnloadNow"))?;
        // SAFETY: 匯出沒有參數，回傳 HRESULT。
        let function: DllCanUnloadNowFn = unsafe { std::mem::transmute(address) };
        Ok(unsafe { function() })
    }

    /// 取得 `jc_test_key`；只有 debug 建置或開了 `test-export` feature 的 DLL 才有。
    pub fn test_key(&self) -> Option<TestKeyFn> {
        let address = self.proc(b"jc_test_key\0")?;
        // SAFETY: 簽章由 jc-tsf 的匯出定義固定。
        let function: TestKeyFn = unsafe { std::mem::transmute(address) };
        Some(function)
    }

    /// 找一個匯出函式。
    fn proc(&self, name: &'static [u8]) -> FARPROC {
        debug_assert!(name.ends_with(b"\0"), "匯出名稱要以 NUL 結尾");
        // SAFETY: name 是以 NUL 結尾的 ASCII；module 在 Drop 前都有效。
        unsafe { GetProcAddress(self.module, PCSTR(name.as_ptr())) }
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: module 由 LoadLibraryW 取得，這裡是唯一放手的地方。
        let _ = unsafe { FreeLibrary(self.module) };
    }
}

/// 決定要載入哪一個 DLL。
///
/// 順序：`--dll`／位置參數 → 環境變數 [`DLL_ENV`] → 執行檔同目錄的完整路徑。
/// 找不到同目錄的檔案就回 [`SmokeError::MissingDll`]；不回裸檔名，避免
/// `LoadLibraryW` 搜尋目前工作目錄造成側載。
pub fn resolve_path(explicit: Option<&str>) -> Result<PathBuf, SmokeError> {
    resolve(
        explicit.map(PathBuf::from),
        std::env::var_os(DLL_ENV).map(PathBuf::from),
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf)),
    )
}

/// [`resolve_path`] 的純函式版本，供測試注入執行檔目錄與環境變數。
fn resolve(
    explicit: Option<PathBuf>,
    from_env: Option<PathBuf>,
    exe_dir: Option<PathBuf>,
) -> Result<PathBuf, SmokeError> {
    if let Some(path) = explicit {
        return Ok(path);
    }
    if let Some(path) = from_env {
        return Ok(path);
    }
    if let Some(directory) = exe_dir {
        let beside = directory.join(DLL_NAME);
        if beside.is_file() {
            return Ok(beside);
        }
    }
    Err(SmokeError::MissingDll)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jc-tsf-smoke-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn explicit_path_wins() {
        assert_eq!(
            resolve_path(Some(r"C:\tmp\jc-tsf.dll")).unwrap(),
            PathBuf::from(r"C:\tmp\jc-tsf.dll")
        );
    }

    #[test]
    fn env_path_is_used_before_exe_directory() {
        let exe_dir = temp_dir("env-exe");
        fs::write(exe_dir.join(DLL_NAME), b"dll").unwrap();
        assert_eq!(
            resolve(
                None,
                Some(PathBuf::from(r"C:\custom\jc-tsf.dll")),
                Some(exe_dir.clone())
            )
            .unwrap(),
            PathBuf::from(r"C:\custom\jc-tsf.dll")
        );
        fs::remove_dir_all(&exe_dir).ok();
    }

    #[test]
    fn finds_dll_beside_the_executable() {
        let dir = temp_dir("beside");
        fs::write(dir.join(DLL_NAME), b"dll").unwrap();
        let path = resolve(None, None, Some(dir.clone())).unwrap();
        assert_eq!(path, dir.join(DLL_NAME));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn missing_dll_is_an_error_not_a_bare_name() {
        let dir = temp_dir("missing");
        let error = resolve(None, None, Some(dir.clone())).unwrap_err();
        assert!(matches!(error, SmokeError::MissingDll), "{error}");
        let text = error.to_string();
        assert!(
            text.contains("同目錄"),
            "錯誤要說明找不到同目錄 DLL：{text}"
        );
        assert!(text.contains("--dll"), "錯誤要提示改用 --dll：{text}");
        fs::remove_dir_all(&dir).ok();
    }
}
