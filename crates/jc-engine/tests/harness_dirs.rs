//! harness 暫存目錄的生命週期。
//!
//! `support::engine::EngineHandle` 每次 spawn 都在 `<tmp>` 建一個
//! `jc-engine-harness-<pid>-<n>-<tag>/`（`pid` 是建立它的測試行程）。這裡驗：
//!
//! 1. handle drop 後目錄不見（引擎先結束、才刪目錄）；
//! 2. spawn 時會掃掉「擁有者行程已死」的舊殘骸（kill -9 不會跑 Drop）；
//! 3. 擁有者還活著的目錄一律不動——包括 spawn 自己。
//!
//! 殘骸清掃是 best-effort，不看資料，`--allow-empty-data` 就夠跑。

mod support;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use support::engine::{pid_alive, sweep_stale_dirs, EngineConfig, EngineHandle, STALE_DIR_AGE};

/// 不載入資料的引擎設定：這些測試只看暫存目錄，不需要 lexicon／packs。
fn config(tag: &str) -> EngineConfig {
    let empty = std::env::temp_dir().join("jc-harness-dirs-empty-data");
    EngineConfig::data(&empty)
        .with_arg("--allow-empty-data")
        .with_tag(tag)
}

/// 每個測試一個沙箱目錄；drop 時 best-effort 刪掉。
struct Sandbox(PathBuf);

impl Sandbox {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "jc-harness-dirs-test-{}-{}-{tag}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("建立沙箱目錄");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    /// 在沙箱裡造一個 harness 目錄（`personal/` 加一個 marker，讓刪除不是空的）。
    fn harness_dir(&self, pid: u32, n: usize, tag: &str) -> PathBuf {
        let dir = self.0.join(format!("jc-engine-harness-{pid}-{n}-{tag}"));
        std::fs::create_dir_all(dir.join("personal")).expect("建立假 harness 目錄");
        std::fs::write(dir.join("settings.json"), b"{}").expect("寫 settings");
        std::fs::write(dir.join("personal").join("personal.json"), b"{}").expect("寫 personal");
        dir
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 一個確定不存在的 pid（行程表查得到的那一端之外）。
fn dead_pid() -> u32 {
    // 從一個一般 pid_max 之上的號碼往回找：一定有幾個 pid 是空的。
    for pid in (4_000_000u32..4_001_000).rev() {
        if !pid_alive(pid) {
            return pid;
        }
    }
    panic!("找不到不存在的 pid");
}

/// 甲：handle drop 後整個暫存目錄消失；活著期間 personal 目錄存在且可寫。
#[test]
fn drop_removes_handle_temp_dir() {
    let handle = EngineHandle::spawn(&config("drop"));
    let dir = handle.dir().to_path_buf();
    assert!(dir.is_dir(), "spawn 後應有暫存目錄 {}", dir.display());

    let personal = dir.join("personal");
    assert!(
        personal.is_dir(),
        "personal 目錄應存在 {}",
        personal.display()
    );
    std::fs::write(personal.join("probe.json"), b"{}").expect("handle 活著時 personal 必須可寫");

    drop(handle);
    assert!(
        !dir.exists(),
        "handle drop 後暫存目錄應被刪掉：{}",
        dir.display()
    );
}

/// 乙：死 pid 的舊目錄會被清掉（spawn 用的同一個清掃函式）。
#[test]
fn sweep_removes_stale_dir_of_dead_process() {
    let sandbox = Sandbox::new("dead");
    let stale = sandbox.harness_dir(dead_pid(), 0, "dead");

    // 年齡門檻給 0：這條測的是「pid 死了就清」，mtime 條件另有一條。
    let removed = sweep_stale_dirs(sandbox.path(), Duration::ZERO);
    assert_eq!(removed, 1, "應清掉 1 個殘骸");
    assert!(
        !stale.exists(),
        "死 pid 的舊目錄應被刪掉：{}",
        stale.display()
    );
}

/// 乙之二：剛建的目錄即使 pid 已死也不動（避免跟剛啟動、還沒登記的行程競爭）。
#[test]
fn sweep_keeps_recent_dir_even_if_process_gone() {
    let sandbox = Sandbox::new("recent");
    let recent = sandbox.harness_dir(dead_pid(), 0, "recent");

    let removed = sweep_stale_dirs(sandbox.path(), STALE_DIR_AGE);
    assert_eq!(removed, 0, "mtime 還很新的目錄不該被清");
    assert!(recent.is_dir(), "{} 應還在", recent.display());
}

/// 丙：活 pid 的目錄（用自己 process id）一律跳過。
#[test]
fn sweep_keeps_dir_of_live_process() {
    let sandbox = Sandbox::new("live");
    let live = sandbox.harness_dir(std::process::id(), 0, "live");

    // 門檻 0：就算目錄是「舊」的，擁有者活著就不動。
    let removed = sweep_stale_dirs(sandbox.path(), Duration::ZERO);
    assert_eq!(removed, 0, "活 pid 的目錄不該被清");
    assert!(live.is_dir(), "{} 應還在", live.display());
}

/// 丙之二：真的 spawn 一次，活 pid 的 harness 目錄還在（spawn 的清掃不動它）。
#[test]
fn spawn_keeps_dir_of_live_process() {
    let live = std::env::temp_dir().join(format!(
        "jc-engine-harness-{}-0-live-spawn",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&live);
    std::fs::create_dir_all(live.join("personal")).expect("建立活 pid 的假目錄");

    let handle = EngineHandle::spawn(&config("keep-live"));
    assert!(
        live.is_dir(),
        "spawn 不得清掉活著行程的目錄：{}",
        live.display()
    );
    drop(handle);
    let _ = std::fs::remove_dir_all(&live);
}
