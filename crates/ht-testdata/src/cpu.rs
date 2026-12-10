//! CPU time 量測 helper。
//!
//! 延遲預算測試量**CPU time**，不量 wall-clock：高負載（平行 nextest、其他
//! 程序搶 CPU）下 wall-clock 會被排程拉長，CPU time 才反映被測程式碼真正
//! 花掉多少計算。斷言失敗時建議兩個都印，方便分辨「真的算太久」與「只是
//! 被排隊」。
//!
//! - Unix：執行緒用 `clock_gettime(CLOCK_THREAD_CPUTIME_ID)`；程序用
//!   `getrusage(RUSAGE_SELF)` 的 utime＋stime。
//! - Windows：執行緒用 `GetThreadTimes`、程序用 `GetProcessTimes`，加總
//!   kernel 與 user time。
//! - 其他平台：退回 wall-clock，只求能編譯；實際 CI 與開發平台都在前三者。

use std::time::Duration;
#[cfg(not(any(unix, windows)))]
use std::time::Instant;

/// 一次量測的起點；[`now`] 取得，[`elapsed`] 結算。
#[derive(Clone, Copy)]
pub struct Start {
    #[cfg(any(unix, windows))]
    nanos: u64,
    #[cfg(not(any(unix, windows)))]
    instant: Instant,
}

/// 目前執行緒的 CPU time，單位奈秒。
#[cfg(unix)]
fn thread_nanos() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` 是有效的 timespec，clock id 是常數。
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    assert_eq!(
        rc,
        0,
        "clock_gettime(CLOCK_THREAD_CPUTIME_ID) 失敗：{}",
        std::io::Error::last_os_error()
    );
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

/// 目前執行緒的 CPU time，單位奈秒。
#[cfg(windows)]
fn thread_nanos() -> u64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};

    fn ticks(ft: &FILETIME) -> u64 {
        ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
    }

    let mut creation = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exit = creation;
    let mut kernel = creation;
    let mut user = creation;
    // SAFETY: 四個 FILETIME 都是有效可寫的區域；GetCurrentThread 回傳的
    // pseudo handle 不需要關閉。
    let ok = unsafe {
        GetThreadTimes(
            GetCurrentThread(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    assert_ne!(
        ok,
        0,
        "GetThreadTimes 失敗：{}",
        std::io::Error::last_os_error()
    );
    // FILETIME 的單位是 100ns，換成 ns。
    (ticks(&kernel) + ticks(&user)) * 100
}

/// 取得目前執行緒的 CPU time 起點。
pub fn now() -> Start {
    #[cfg(not(any(unix, windows)))]
    let instant = Instant::now();
    #[cfg(any(unix, windows))]
    let nanos = thread_nanos();
    Start {
        #[cfg(any(unix, windows))]
        nanos,
        #[cfg(not(any(unix, windows)))]
        instant,
    }
}

/// 從 [`now`] 的起點到目前執行緒經過的 CPU time。
pub fn elapsed(start: &Start) -> Duration {
    #[cfg(any(unix, windows))]
    {
        Duration::from_nanos(thread_nanos().saturating_sub(start.nanos))
    }
    #[cfg(not(any(unix, windows)))]
    {
        start.instant.elapsed()
    }
}

/// 程序層級的 CPU time（所有執行緒加總），給需要跨執行緒的量測使用。
///
/// 單鍵延遲這類「同一執行緒內的計算成本」用上層的 [`now`]／[`elapsed`] 即可；
/// 只有被測行為會分散到多個執行緒時才用這裡。
pub mod process {
    use std::time::Duration;
    #[cfg(not(any(unix, windows)))]
    use std::time::Instant;

    /// 一次量測的起點；[`now`] 取得，[`elapsed`] 結算。
    #[derive(Clone, Copy)]
    pub struct Start {
        #[cfg(any(unix, windows))]
        nanos: u64,
        #[cfg(not(any(unix, windows)))]
        instant: Instant,
    }

    /// 目前程序的 CPU time，單位奈秒。
    #[cfg(unix)]
    fn process_nanos() -> u64 {
        // SAFETY: `rusage` 是純整數的 POD 結構，全零是合法位樣式；
        // `getrusage` 只寫入它認得的欄位。
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        // SAFETY: `usage` 是有效的 rusage；RUSAGE_SELF 是常數。
        let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
        assert_eq!(
            rc,
            0,
            "getrusage(RUSAGE_SELF) 失敗：{}",
            std::io::Error::last_os_error()
        );
        let timeval_nanos =
            |tv: libc::timeval| tv.tv_sec as u64 * 1_000_000_000 + tv.tv_usec as u64 * 1_000;
        timeval_nanos(usage.ru_utime) + timeval_nanos(usage.ru_stime)
    }

    /// 目前程序的 CPU time，單位奈秒。
    #[cfg(windows)]
    fn process_nanos() -> u64 {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

        fn ticks(ft: &FILETIME) -> u64 {
            ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
        }

        let mut creation = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut exit = creation;
        let mut kernel = creation;
        let mut user = creation;
        // SAFETY: 四個 FILETIME 都是有效可寫的區域；GetCurrentProcess 回傳的
        // pseudo handle 不需要關閉。
        let ok = unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        };
        assert_ne!(
            ok,
            0,
            "GetProcessTimes 失敗：{}",
            std::io::Error::last_os_error()
        );
        // FILETIME 的單位是 100ns，換成 ns。
        (ticks(&kernel) + ticks(&user)) * 100
    }

    /// 取得目前程序的 CPU time 起點。
    pub fn now() -> Start {
        #[cfg(not(any(unix, windows)))]
        let instant = Instant::now();
        #[cfg(any(unix, windows))]
        let nanos = process_nanos();
        Start {
            #[cfg(any(unix, windows))]
            nanos,
            #[cfg(not(any(unix, windows)))]
            instant,
        }
    }

    /// 從 [`now`] 的起點到目前程序經過的 CPU time。
    pub fn elapsed(start: &Start) -> Duration {
        #[cfg(any(unix, windows))]
        {
            Duration::from_nanos(process_nanos().saturating_sub(start.nanos))
        }
        #[cfg(not(any(unix, windows)))]
        {
            start.instant.elapsed()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 做一段確定花時間的計算，回傳結果避免被最佳化掉。
    /// debug 一次約數百毫秒、release 約十幾毫秒，都遠大於 CPU clock 的解析度。
    fn busy_work() -> u64 {
        let iters = if cfg!(debug_assertions) {
            3_000_000u64
        } else {
            20_000_000u64
        };
        let mut sum = 0u64;
        for i in 1..iters {
            sum = sum.wrapping_add(i * i);
        }
        sum
    }

    #[test]
    fn thread_cpu_elapsed_grows_with_work() {
        let start = now();
        busy_work();
        let after = elapsed(&start);
        assert!(
            after > Duration::ZERO,
            "計算後 CPU time 應大於 0，得到 {after:?}"
        );
    }

    #[test]
    fn thread_cpu_elapsed_is_monotonic() {
        let start = now();
        let first = elapsed(&start);
        busy_work();
        let second = elapsed(&start);
        assert!(second >= first, "CPU time 不得倒退：{first:?} → {second:?}");
    }

    #[test]
    fn process_cpu_elapsed_grows_with_work() {
        let start = process::now();
        busy_work();
        let after = process::elapsed(&start);
        assert!(
            after > Duration::ZERO,
            "計算後程序 CPU time 應大於 0，得到 {after:?}"
        );
    }

    #[test]
    fn process_cpu_elapsed_is_monotonic() {
        let start = process::now();
        let first = process::elapsed(&start);
        busy_work();
        let second = process::elapsed(&start);
        assert!(
            second >= first,
            "程序 CPU time 不得倒退：{first:?} → {second:?}"
        );
    }
}
