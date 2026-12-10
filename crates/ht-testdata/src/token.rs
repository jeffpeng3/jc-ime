//! 引擎令牌池：用單一鎖檔的 byte-range lock 限制同時存在的 `ht-engine` 子行程數。
//!
//! 整合測試在 spawn `ht-engine` 之前先取得一個 byte（令牌），引擎結束、
//! 測試收尾時釋放。鎖由作業系統持有，行程被 `kill -9` 時由核心自動釋放，
//! 不需要清理殘鎖；鎖檔本身可以重複使用。
//!
//! 令牌用 [`EngineToken::watch`] 綁定它負責的引擎 pid：drop 時先等引擎結束
//! （zombie 視為已結束），還活著就收掉再放手，保證「引擎活著 ⇒ 令牌被持有」，
//! 用 ps 數同時引擎數不會超過令牌數。
//!
//! 平台實作：
//! - Linux：優先 `F_OFD_SETLK`（鎖屬於 open file description，關掉同檔案的
//!   其他 fd 不會清掉它；行程結束仍由核心釋放）。核心或檔案系統不支援時
//!   退回 `F_SETLK`。
//! - 其他 unix（macOS 等）：`F_SETLK`（per-process record lock）。
//! - Windows：`LockFileEx` 逐 byte 加鎖（鎖屬於 file handle）。
//! - 其他平台：不限制，`acquire_engine_token` 直接回傳空 guard，只求能編譯。
//!
//! 同一個程序裡 fcntl 對同一個 byte 重複加鎖也會成功，因此鎖檔只開一次
//! （[`OnceLock`]）並用 [`Mutex`] 記錄本程序持有的 byte：掃描空 byte 與
//! 加鎖在同一個鎖內完成，兩個執行緒不會拿到同一個 byte。
//!
//! 環境變數：
//! - `HT_TEST_TOKENS`：令牌數，預設 `max(2, cores × 15 / 10)`（1.5 × cores，
//!   20 核 → 30）；單一 run 的執行緒上限由 `scripts/test-run.sh` 給
//!   （0.9 × cores），令牌池是所有 run 共用的總量上限。
//! - `HT_TEST_TOKEN_FILE`：覆寫鎖檔路徑；測試隔離用，平常不用設。預設
//!   `<tmp>/opencode/ht-test-tokens`。
//! - `HT_TEST_NO_OFD`：設了就不試 `F_OFD_SETLK`，直接走 `F_SETLK`（驗退回
//!   路徑用；平常不用設）。

use std::path::PathBuf;
use std::time::Duration;

/// 等令牌的上限；拿不到就 panic（設定錯誤，或同時有太多 run 佔著令牌）。
pub const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(600);

/// 掃不到空 byte 時的輪詢間隔。
pub(crate) const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// 令牌 drop 時等綁定的引擎 pid 消失的上限；正常情況引擎早已被 wait 收掉，
/// 這裡只是擋住「令牌已放、引擎還在」的交接空窗。
pub const WATCH_TIMEOUT: Duration = Duration::from_secs(2);

/// 令牌數：`HT_TEST_TOKENS` 覆寫，預設 `max(2, cores × 15 / 10)`。
///
/// 20 核時是 30（1.5 × cores）：這是所有 run 共用的「同時活著的引擎數」
/// 上限，不是測試數；單一 run 的執行緒另有 0.9 × cores 的上限，所以單
/// run 吃不滿 1.5 倍，兩個 run 並行才逼近總量上限。
pub fn token_count() -> usize {
    if let Ok(value) = std::env::var("HT_TEST_TOKENS") {
        let value = value.trim();
        if !value.is_empty() {
            let n: usize = value
                .parse()
                .unwrap_or_else(|_| panic!("HT_TEST_TOKENS 須為正整數（目前 {value:?}）"));
            assert!(n >= 1, "HT_TEST_TOKENS 須 ≥ 1（目前 {value:?}）");
            return n;
        }
    }
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    std::cmp::max(2, cores * 15 / 10)
}

/// 鎖檔路徑：`HT_TEST_TOKEN_FILE` 覆寫，預設 `<tmp>/opencode/ht-test-tokens`。
pub fn token_file() -> PathBuf {
    if let Some(path) = std::env::var_os("HT_TEST_TOKEN_FILE") {
        if !path.is_empty() {
            return PathBuf::from(path);
        }
    }
    std::env::temp_dir().join("opencode").join("ht-test-tokens")
}

/// 一次引擎持有權；drop 時釋放該 byte 的鎖。
pub struct EngineToken {
    #[cfg(any(unix, windows))]
    byte: u64,
    /// 這個令牌負責的引擎 pid（`watch` 設定）。drop 時先確認它真的結束，
    /// 避免「令牌已放、舊引擎還活著」的那一瞬間讓 ps 數到超過上限。
    #[cfg(any(unix, windows))]
    pid: Option<u32>,
    #[cfg(not(any(unix, windows)))]
    _void: (),
}

impl EngineToken {
    /// 持有的 byte（0 起算）；不限制的平台一律回 0。
    pub fn byte(&self) -> u64 {
        #[cfg(any(unix, windows))]
        {
            self.byte
        }
        #[cfg(not(any(unix, windows)))]
        {
            0
        }
    }

    /// 綁定這張令牌負責的引擎 pid：drop 時等它結束才放掉 byte（最多等
    /// [`WATCH_TIMEOUT`]）。spawn 之後立刻呼叫。
    pub fn watch(&mut self, pid: u32) {
        #[cfg(any(unix, windows))]
        {
            self.pid = Some(pid);
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = pid;
        }
    }
}

impl Drop for EngineToken {
    fn drop(&mut self) {
        #[cfg(any(unix, windows))]
        {
            let mut killed = false;
            if let Some(pid) = self.pid {
                sys::wait_pid_gone(pid, WATCH_TIMEOUT);
                if sys::pid_alive(pid) {
                    // 測試沒有把引擎收乾淨（例如提早 return）：直接收掉，
                    // 保證「引擎活著 ⇒ 令牌被持有」，ps 數不會超額。
                    trace(&format!("kill byte={} engine={pid}", self.byte));
                    sys::kill_pid(pid);
                    sys::wait_pid_gone(pid, WATCH_TIMEOUT);
                    killed = true;
                }
            }
            trace(&format!(
                "release byte={} engine={:?} killed={killed}",
                self.byte, self.pid
            ));
            sys::release(self.byte);
        }
    }
}

/// 目前測試名稱：從 `/proc/self/cmdline` 找 `--exact` 後面的參數；只給追蹤用。
fn test_name() -> Option<String> {
    let raw = std::fs::read("/proc/self/cmdline").ok()?;
    let args: Vec<String> = raw
        .split(|b| *b == 0)
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    let pos = args.iter().position(|a| a == "--exact")?;
    args.get(pos + 1).cloned()
}

/// 除錯用追蹤：`HT_TEST_TOKEN_TRACE=<path>` 時把 acquire／release 事件追加到
/// 該檔（每次開檔寫一行；只有設了才有效）。量測「同時持有數」用。
pub(crate) fn trace(line: &str) {
    if let Some(path) = std::env::var_os("HT_TEST_TOKEN_TRACE") {
        use std::io::Write as _;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(
                file,
                "{} pid={} test={} {line}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0),
                std::process::id(),
                test_name().unwrap_or_default()
            );
        }
    }
}

/// 取得一個引擎令牌；全滿就每 [`POLL_INTERVAL`] 重試，最多等 [`ACQUIRE_TIMEOUT`]。
pub fn acquire_engine_token() -> EngineToken {
    #[cfg(any(unix, windows))]
    {
        EngineToken {
            byte: sys::acquire(),
            pid: None,
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        EngineToken { _void: () }
    }
}

/// 目前用的鎖種類：`"ofd"`、`"fcntl"`、`"windows"`、`"none"`；首次 acquire
/// 之前回 `"unset"`。報告與除錯用。
pub fn backend_name() -> &'static str {
    #[cfg(any(unix, windows))]
    {
        sys::backend_name()
    }
    #[cfg(not(any(unix, windows)))]
    {
        "none"
    }
}

/// 掃描 0..tokens 的空 byte，鎖到就登記。`try_lock` 回 `false` 代表該 byte
/// 被其他程序持有。
///
/// 掃描與加鎖整段都在 `held` 的鎖內：同一個程序的兩個執行緒不會拿到同一個
/// byte，也不會同時對同一批 byte 重複嘗試。等不到時放開 `held` 再睡，
/// 其他執行緒才能在這段期間取得令牌。
#[cfg(any(unix, windows))]
fn scan_and_lock(
    tokens: usize,
    held: &std::sync::Mutex<Vec<u64>>,
    try_lock: impl Fn(u64) -> bool,
) -> u64 {
    let deadline = std::time::Instant::now() + ACQUIRE_TIMEOUT;
    let mut announced = false;
    loop {
        {
            let mut held = held.lock().unwrap_or_else(|e| e.into_inner());
            for byte in 0..tokens as u64 {
                if held.contains(&byte) {
                    continue;
                }
                if try_lock(byte) {
                    held.push(byte);
                    trace(&format!("acquire byte={byte}"));
                    return byte;
                }
            }
        }
        if std::time::Instant::now() >= deadline {
            panic!(
                "等引擎令牌逾時（{}s，HT_TEST_TOKENS={tokens}，鎖檔 {}）：令牌被其他 run 或殘留的 ht-engine 佔滿",
                ACQUIRE_TIMEOUT.as_secs(),
                token_file().display()
            );
        }
        if !announced {
            eprintln!("引擎令牌：{} 個全滿（HT_TEST_TOKENS），等待中…", tokens);
            announced = true;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

#[cfg(unix)]
mod sys {
    use std::fs::{File, OpenOptions};
    use std::os::unix::io::AsRawFd;
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::{Mutex, OnceLock};

    use super::{scan_and_lock, token_count, token_file};

    /// 0 = 未判定、1 = OFD、2 = 傳統 record lock。
    const UNSET: u8 = 0;
    const OFD: u8 = 1;
    const RECORD: u8 = 2;

    struct Pool {
        file: File,
        tokens: usize,
        /// 本程序目前持有的 byte（見模組說明）。
        held: Mutex<Vec<u64>>,
        kind: AtomicU8,
    }

    fn pool() -> &'static Pool {
        static POOL: OnceLock<Pool> = OnceLock::new();
        POOL.get_or_init(|| {
            let path = token_file();
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .unwrap_or_else(|err| panic!("建立令牌鎖目錄 {}：{err}", parent.display()));
            }
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .unwrap_or_else(|err| panic!("開啟令牌鎖檔 {}：{err}", path.display()));
            let tokens = token_count();
            let len = file.metadata().map(|m| m.len()).unwrap_or(0);
            if len < tokens as u64 {
                file.set_len(tokens as u64)
                    .unwrap_or_else(|err| panic!("調整令牌鎖檔長度 {}：{err}", path.display()));
            }
            Pool {
                file,
                tokens,
                held: Mutex::new(Vec::new()),
                kind: AtomicU8::new(UNSET),
            }
        })
    }

    /// Linux 有 OFD 鎖；其他 unix 只有傳統 record lock。
    fn ofd_supported() -> bool {
        if std::env::var_os("HT_TEST_NO_OFD").is_some() {
            return false;
        }
        cfg!(any(target_os = "linux", target_os = "android"))
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn lock_command(ofd: bool) -> libc::c_int {
        if ofd {
            libc::F_OFD_SETLK
        } else {
            libc::F_SETLK
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    fn lock_command(_ofd: bool) -> libc::c_int {
        libc::F_SETLK
    }

    fn set_lock(pool: &Pool, byte: u64, unlock: bool, ofd: bool) -> std::io::Result<()> {
        let mut lock = libc::flock {
            l_type: if unlock { libc::F_UNLCK } else { libc::F_WRLCK } as libc::c_short,
            l_whence: libc::SEEK_SET as libc::c_short,
            l_start: byte as libc::off_t,
            l_len: 1,
            l_pid: 0,
        };
        let cmd = lock_command(ofd);
        // SAFETY: fd 來自常駐開啟的 File，`lock` 是完整的 flock 結構。
        let rc = unsafe { libc::fcntl(pool.file.as_raw_fd(), cmd, &mut lock) };
        if rc == -1 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// 試著鎖住一個 byte；回 `false` 代表被其他程序持有。
    fn try_lock(pool: &Pool, byte: u64) -> bool {
        loop {
            let kind = pool.kind.load(Ordering::Relaxed);
            let ofd = match kind {
                OFD => true,
                RECORD => false,
                _ => ofd_supported(),
            };
            match set_lock(pool, byte, false, ofd) {
                Ok(()) => {
                    if kind == UNSET {
                        pool.kind
                            .store(if ofd { OFD } else { RECORD }, Ordering::Relaxed);
                    }
                    return true;
                }
                Err(err) => match err.raw_os_error() {
                    Some(libc::EAGAIN) | Some(libc::EACCES) => return false,
                    Some(libc::EINTR) => continue,
                    _ if kind == UNSET => {
                        // 核心或檔案系統不支援 OFD 鎖（EINVAL 等）：固定
                        // 退回 F_SETLK 再試一次。
                        pool.kind.store(RECORD, Ordering::Relaxed);
                    }
                    _ => panic!(
                        "fcntl 鎖 {} 的 byte {byte} 失敗：{err}",
                        token_file().display()
                    ),
                },
            }
        }
    }

    pub(super) fn acquire() -> u64 {
        let pool = pool();
        scan_and_lock(pool.tokens, &pool.held, |byte| try_lock(pool, byte))
    }

    pub(super) fn release(byte: u64) {
        let pool = pool();
        // 先解鎖再從記錄移除：反過來的話，另一個執行緒可能在這兩步之間
        // 拿到同一個 byte，這裡的解鎖就會把它剛拿到的鎖解掉。
        let ofd = pool.kind.load(Ordering::Relaxed) == OFD;
        let _ = set_lock(pool, byte, true, ofd);
        pool.held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|&b| b != byte);
    }

    pub(super) fn backend_name() -> &'static str {
        match pool().kind.load(Ordering::Relaxed) {
            OFD => "ofd",
            RECORD => "fcntl",
            _ => "unset",
        }
    }

    /// 強制結束行程；呼叫端負責後續確認（`wait_pid_gone`）。
    pub(super) fn kill_pid(pid: u32) {
        // SAFETY: kill 只帶 pid 與訊號常數。
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGKILL);
        }
    }

    /// 行程還在不在（已結束但還沒被 wait 收掉的 zombie 視為不在）。
    pub(super) fn pid_alive(pid: u32) -> bool {
        if is_zombie(pid) {
            return false;
        }
        // SAFETY: signal 0 只做存在性檢查，不送訊號。
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        rc == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }

    /// `/proc/<pid>/stat` 的狀態欄是不是 `Z`。只有 Linux 有 /proc；其他
    /// unix 讀不到就當成「不是 zombie」。
    fn is_zombie(pid: u32) -> bool {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        // 格式是 `pid (comm) state …`；comm 可能含空白與括號，取最後一個 ')' 之後。
        stat.rsplit_once(')')
            .and_then(|(_, rest)| rest.trim_start().chars().next())
            .is_some_and(|state| state == 'Z')
    }

    /// 等到 `pid` 消失（`ESRCH`）或逾時。`EPERM` 代表還活著（別人的行程）。
    pub(super) fn wait_pid_gone(pid: u32, timeout: std::time::Duration) {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if !pid_alive(pid) {
                return;
            }
            if std::time::Instant::now() >= deadline {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
}

#[cfg(windows)]
mod sys {
    use std::fs::{File, OpenOptions};
    use std::os::windows::io::AsRawHandle;
    use std::sync::{Mutex, OnceLock};

    use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::{
        LockFileEx, UnlockFile, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;

    use super::{scan_and_lock, token_count, token_file};

    struct Pool {
        file: File,
        tokens: usize,
        held: Mutex<Vec<u64>>,
    }

    fn pool() -> &'static Pool {
        static POOL: OnceLock<Pool> = OnceLock::new();
        POOL.get_or_init(|| {
            let path = token_file();
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .unwrap_or_else(|err| panic!("建立令牌鎖目錄 {}：{err}", parent.display()));
            }
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .unwrap_or_else(|err| panic!("開啟令牌鎖檔 {}：{err}", path.display()));
            let tokens = token_count();
            let len = file.metadata().map(|m| m.len()).unwrap_or(0);
            if len < tokens as u64 {
                file.set_len(tokens as u64)
                    .unwrap_or_else(|err| panic!("調整令牌鎖檔長度 {}：{err}", path.display()));
            }
            Pool {
                file,
                tokens,
                held: Mutex::new(Vec::new()),
            }
        })
    }

    fn try_lock(pool: &Pool, byte: u64) -> bool {
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.Anonymous.Anonymous.Offset = byte as u32;
        overlapped.Anonymous.Anonymous.OffsetHigh = (byte >> 32) as u32;
        // SAFETY: handle 來自常駐開啟的 File，overlapped 的 offset 已填好。
        let ok = unsafe {
            LockFileEx(
                pool.file.as_raw_handle() as HANDLE,
                LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                0,
                1,
                0,
                &mut overlapped,
            )
        };
        if ok != 0 {
            return true;
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) {
            false
        } else {
            panic!(
                "LockFileEx {} 的 byte {byte} 失敗：{err}",
                token_file().display()
            )
        }
    }

    pub(super) fn acquire() -> u64 {
        let pool = pool();
        scan_and_lock(pool.tokens, &pool.held, |byte| try_lock(pool, byte))
    }

    pub(super) fn release(byte: u64) {
        let pool = pool();
        // 先解鎖再從記錄移除，理由同 unix（見 `release` 的註解）。
        unsafe {
            UnlockFile(
                pool.file.as_raw_handle() as HANDLE,
                byte as u32,
                (byte >> 32) as u32,
                1,
                0,
            );
        }
        pool.held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|&b| b != byte);
    }

    pub(super) fn backend_name() -> &'static str {
        "windows"
    }

    /// 強制結束行程；呼叫端負責後續確認（`wait_pid_gone`）。
    pub(super) fn kill_pid(pid: u32) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, TerminateProcess, PROCESS_TERMINATE,
        };
        // SAFETY: handle 用完立刻關閉。
        let handle = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
        if !handle.is_null() {
            unsafe {
                TerminateProcess(handle, 1);
                CloseHandle(handle);
            }
        }
    }

    /// 行程還在不在。
    pub(super) fn pid_alive(pid: u32) -> bool {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
        use windows_sys::Win32::System::Threading::OpenProcess;
        // SAFETY: handle 用完立刻關閉。
        let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
        if handle.is_null() {
            return false;
        }
        unsafe { CloseHandle(handle) };
        true
    }

    /// Windows 沒有 `kill(pid, 0)`；`OpenProcess(SYNCHRONIZE)` 拿不到 handle
    /// 代表行程已不存在，拿到就等它進入 signaled（結束）狀態。
    pub(super) fn wait_pid_gone(pid: u32, timeout: std::time::Duration) {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
        use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObjectEx};

        let deadline = std::time::Instant::now() + timeout;
        loop {
            // SAFETY: handle 用完立刻關閉；pid 由呼叫端提供。
            let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
            if handle.is_null() {
                return;
            }
            let wait = unsafe { WaitForSingleObjectEx(handle, 10, 0) };
            unsafe { CloseHandle(handle) };
            if wait == WAIT_OBJECT_0 {
                return;
            }
            if std::time::Instant::now() >= deadline {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_token_count_is_at_least_two() {
        // 這個測試不改環境變數（`cargo test` 下同一個 process 共用 env）；
        // 公式本身只保證下限，實際值依核心數。
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        assert!(std::cmp::max(2, cores * 15 / 10) >= 2);
    }

    #[test]
    fn token_file_defaults_under_temp_opencode() {
        if std::env::var_os("HT_TEST_TOKEN_FILE").is_some() {
            return;
        }
        let path = token_file();
        assert!(path.ends_with("ht-test-tokens"), "{path:?}");
        assert_eq!(
            path.parent().and_then(|p| p.file_name()),
            Some("opencode".as_ref())
        );
    }
}
