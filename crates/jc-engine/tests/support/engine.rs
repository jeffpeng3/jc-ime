//! 引擎整合測試共用的 spawn harness。
//!
//! 每個 test binary 對同一個 [`EngineConfig`] 只啟動一次 `jc-engine` 子行程
//! （`OnceLock` 快取），子行程跑完整握手後常駐；每個測試用
//! [`EngineHandle::session`] 開自己的 session、結束時 `Close`，不共用 session。
//! 這樣全量資料（lexicon／lm／packs）只載入一次，而不是每個測試載入一次。
//!
//! 隔離契約：
//! - stdio 模式只有一條連線；`Close` 收掉目前 session 後，下一次 `Hello` 會
//!   配置新的 session id（`open_session`），所以每個測試拿到全新的 `Session`。
//! - `session()` 在握手後立刻送 [`Request::ResetPersonal`]：清空共用的個人
//!   學習資料并用 factory 重建 session。每個測試因此都從空白學習資料開始，
//!   與 CI（沒有 personal.json）及 in-process 測試一致，不會被前一個測試的
//!   學習影響候選順序。
//! - 子行程的 stdin／stdout 由一把 [`Mutex`] 保護；一個 session 從 `Hello` 到
//!   `Close` 全程持鎖，同一時間只有一個測試在用這條管線。
//!
//! 管線協定：`jc_proto::write_message` 每個訊框都立即 flush，所以
//! request/response 是一對一的往返；[`Session`] 的每個方法送一個請求、讀一個
//! 回應，不會殘留未讀回應。
//!
//! 引擎令牌：[`EngineHandle::spawn`] 與 [`spawn_engine`] 都在 spawn 前取得
//! `jc_testdata::token` 的引擎令牌，令牌與引擎生命週期綁定（drop 時確認引擎
//! 真的結束），同時活著的引擎數因此不會超過 `JC_TEST_TOKENS`；行程被
//! `kill -9` 時鎖由作業系統釋放。細節見 `docs/port/testing.md`。
//!
//! 暫存目錄的生命週期：每次 [`EngineHandle::spawn`] 都建一個
//! `<tmp>/jc-engine-harness-<pid>-<n>-<tag>/`（`pid` 是建立它的測試行程）。
//! [`EngineHandle::drop`] 依序關 stdin（引擎 EOF 自己收線）→ drop 令牌（等
//! 引擎真的結束）→ 才 `remove_dir_all`，所以不會刪到引擎還在寫的 personal。
//! 測試把 handle 放進 `static OnceLock`（`static` 不會 drop），這部分由行程
//! 結束時的 atexit 收掉；被 `kill -9` 的殘骸則由下一次 spawn 順手清掃
//! （只清 pid 已死且 mtime 超過 [`STALE_DIR_AGE`] 的）。
//!
//! 這個模組會被所有 `mod support;` 的測試 binary 編譯；沒用到它的測試檔會
//! 留下未使用了項，所以整體 allow(dead_code)。

#![allow(dead_code)]

use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, Once};
use std::time::{Duration, SystemTime};

use jc_core::{Key, KeyCode};
use jc_proto::message::{read_message, write_message};
use jc_proto::{Request, Response, DEFAULT_MAX_FRAME, PROTOCOL_VERSION};
use jc_testdata::token::{acquire_engine_token, EngineToken};

/// 先取得全域引擎令牌，再啟動 `jc-engine`。
///
/// 給自帶 spawn helper 的測試檔用（沒走 [`EngineHandle`] 的）：`command` 由
/// 呼叫端組好（參數、stdin／stdout 設定）；回傳的子行程與令牌要一起活到測試
/// 結束。[`EngineHandle::spawn`] 已自帶令牌，不用這個函式。
pub fn spawn_engine(command: &mut Command) -> (Child, EngineToken) {
    let mut token = acquire_engine_token();
    let child = command.spawn().expect("啟動 jc-engine");
    // 令牌 drop 時會等這顆引擎真的結束才放手，交接空窗不會多算一顆。
    token.watch(child.id());
    (child, token)
}

/// 子行程啟動次數；量測用。每個 test binary 是獨立行程，各自計數。
static SPAWNS: AtomicUsize = AtomicUsize::new(0);

/// 這個 test binary 已啟動的引擎子行程次數。
pub fn spawns() -> usize {
    SPAWNS.load(Ordering::Relaxed)
}

/// 引擎啟動設定。
///
/// 資料根目錄必給；設定檔、neural 開關可選。personal 目錄一律由 harness 建在
/// 暫存目錄（不碰使用者 HOME 的 personal.json），並保持空白。
#[derive(Clone)]
pub struct EngineConfig {
    data: PathBuf,
    settings_json: Option<String>,
    neural: Option<String>,
    tag: String,
    extra: Vec<String>,
}

impl EngineConfig {
    /// 只給資料根目錄的預設設定。
    pub fn data(root: &Path) -> Self {
        Self {
            data: root.to_path_buf(),
            settings_json: None,
            neural: None,
            tag: "default".to_string(),
            extra: Vec::new(),
        }
    }

    /// 附帶一份 settings.json（harness 寫到暫存檔並傳 `--settings`）。
    pub fn with_settings(mut self, json: &str) -> Self {
        self.settings_json = Some(json.to_string());
        self
    }

    /// 附帶 `--neural on|off`。
    pub fn with_neural(mut self, neural: &str) -> Self {
        self.neural = Some(neural.to_string());
        self
    }

    /// 命名這組設定；暫存 settings／personal 目錄用它區分。
    pub fn with_tag(mut self, tag: &str) -> Self {
        self.tag = tag.to_string();
        self
    }

    /// 附加一個原樣參數。
    pub fn with_arg(mut self, arg: &str) -> Self {
        self.extra.push(arg.to_string());
        self
    }

    /// 組出列啟動參數（不含 `--personal-dir`，由 [`EngineHandle::spawn`] 補）。
    fn args(&self, settings_path: Option<&Path>) -> Vec<String> {
        let mut args = vec![
            "--data".to_string(),
            self.data.to_string_lossy().into_owned(),
        ];
        if let Some(path) = settings_path {
            args.push("--settings".to_string());
            args.push(path.to_string_lossy().into_owned());
        }
        if let Some(neural) = &self.neural {
            args.push("--neural".to_string());
            args.push(neural.clone());
        }
        args.extend(self.extra.iter().cloned());
        args
    }
}

/// 一條子行程的 stdin／stdout；由 [`EngineHandle`] 的 Mutex 保護。
struct Pipe {
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

/// 一個常駐的 `jc-engine` 子行程。同一個 config 只啟動一次。
pub struct EngineHandle {
    /// `None` 代表 [`EngineHandle::drop`] 已經關掉管線（先關 stdin 才能等引擎收線）。
    pipe: Mutex<Option<Pipe>>,
    // 暫存目錄裡的 personal 路徑（除錯時可以查）；整個目錄在 drop 時清掉。
    personal_dir: PathBuf,
    /// 引擎令牌：持有到這個 handle drop，限制同時活著的引擎數。`Option` 是為了
    /// 在 [`EngineHandle::drop`] 裡顯式 `take()`：欄位 drop 在 `Drop::drop` 之後，
    /// 留在欄位上的令牌來不及擋在刪目錄之前。
    _token: Option<EngineToken>,
}

impl EngineHandle {
    /// 啟動子行程。
    ///
    /// personal 目錄建在暫存目錄且保持空白；`settings_json` 有值時寫成暫存檔。
    /// spawn 前先取得引擎令牌；令牌放進 [`EngineHandle`](Self) 持有到 drop，
    /// drop 時確認引擎真的結束才釋放。spawn 前也會 best-effort 清掉舊殘骸
    /// （見 [`sweep_stale_dirs`]）。
    pub fn spawn(config: &EngineConfig) -> Self {
        // kill -9 來不及跑 Drop；每次 spawn 順手掃掉「擁有者行程已死」且夠舊的
        // 舊目錄。失敗一律忽略：清不掉不影響這次測試。
        let _ = sweep_stale_dirs(&std::env::temp_dir(), STALE_DIR_AGE);
        install_exit_cleanup();

        let dir = std::env::temp_dir().join(format!(
            "jc-engine-harness-{}-{}-{}",
            std::process::id(),
            SPAWNS.fetch_add(1, Ordering::Relaxed),
            config.tag
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建立引擎暫存目錄");

        let settings_path = config.settings_json.as_ref().map(|json| {
            let path = dir.join("settings.json");
            std::fs::write(&path, json).expect("寫入暫存設定");
            path
        });
        let personal_dir = dir.join("personal");
        std::fs::create_dir_all(&personal_dir).expect("建立空白個人資料目錄");

        let mut args = config.args(settings_path.as_deref());
        args.push("--personal-dir".to_string());
        args.push(personal_dir.to_string_lossy().into_owned());

        // spawn 前取令牌：令牌綁定引擎 pid，drop 時確認引擎真的結束才釋放，
        // 同時活著的引擎數不會超過 JC_TEST_TOKENS；kill -9 由 OS 釋放鎖。
        let mut token = acquire_engine_token();
        let mut child = Command::new(env!("CARGO_BIN_EXE_jc-engine"))
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("啟動 jc-engine");
        token.watch(child.id());
        if std::env::var_os("JC_HARNESS_DEBUG").is_some() {
            eprintln!(
                "JC_HARNESS_SPAWN pid={} tag={} args={:?}",
                std::process::id(),
                config.tag,
                args
            );
        }
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        // 子行程不 wait：測試 binary 結束時 stdin 關成 EOF，引擎自己收線。
        // 令牌取代 wait 的角色：drop 時等這顆引擎結束才釋放 byte。`Child` 交給
        // [`LIVE`]：大多數測試把 handle 放進 `static OnceLock`，static 不會
        // drop，所以行程結束時由 atexit 依「kill → wait → 刪目錄」收尾。
        LIVE.lock()
            .unwrap_or_else(|err| err.into_inner())
            .push((dir.clone(), child));

        Self {
            pipe: Mutex::new(Some(Pipe { stdin, stdout })),
            personal_dir,
            _token: Some(token),
        }
    }

    /// 這個 handle 的暫存目錄：`settings.json` 與 `personal/` 的上層。
    pub fn dir(&self) -> &Path {
        self.personal_dir.parent().expect("personal 目錄一定有上層")
    }

    /// 開一個新的 session：握手、清空學習資料、重建 session。
    ///
    /// 回傳的 [`Session`] 全程持有管線鎖；drop 時送 `Close` 收掉 session。
    /// 同一時間只有一個 session 在用這條管線，測試之間不會交錯。
    pub fn session(&self) -> Session<'_> {
        let mut guard = self.pipe.lock().unwrap_or_else(|err| err.into_inner());
        let pipe = guard.as_mut().expect("引擎管線在 handle 活著期間一定還在");
        let session_id = handshake(pipe);
        // 清空共用學習資料並用 factory 重建這個 session，讓每個測試都從空白
        // 開始；ResetPersonal 需要已完成握手，所以放在 handshake 之後。
        let reply = request_on(pipe, Request::ResetPersonal);
        assert!(
            matches!(reply, Response::Acknowledged { .. }),
            "ResetPersonal 應回 Acknowledged，得到 {reply:?}"
        );
        Session { guard, session_id }
    }
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        // 順序不能換：Drop::drop 跑完才輪到欄位 drop，所以三件事都在這裡
        // 顯式做，而不是靠欄位順序。
        //
        // 1. 關掉 stdin：引擎讀到 EOF 會自己收線（各 session 已經 Close）。
        if let Ok(slot) = self.pipe.get_mut() {
            let _ = slot.take();
        }
        // 2. 令牌 drop 會等這顆引擎真的結束（等不到就收掉），才放掉 byte。
        drop(self._token.take());
        // 3. 引擎結束後才刪目錄；引擎還在寫 personal 時就刪會讓它出錯。
        if let Some(mut child) = forget_live(self.dir()) {
            // 引擎已由令牌確認結束，wait 只是回收 zombie，失敗忽略。
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(self.dir());
    }
}

/// 殘骸的年齡門檻：mtime 比這還新的一律不動，避免跟剛結束、引擎還沒收完的
/// 目錄（或剛啟動、還沒跑完的行程）競爭。
pub const STALE_DIR_AGE: Duration = Duration::from_secs(60 * 60);

/// 清掉 `root` 下「建立它的行程已死」且 mtime 比 `min_age` 還舊的
/// `jc-engine-harness-*` 目錄，回傳刪掉的數量。
///
/// 目錄名是 `<pid>-<n>-<tag>`，`pid` 是建立它的測試行程（spawn 時就是自己）。
/// pid 還活著的一律跳過——那是別人（或自己）還在用的目錄。這是 best-effort：
/// 讀不到、刪不掉都只跳過，不 panic。
pub(crate) fn sweep_stale_dirs(root: &Path, min_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(rest) = name.strip_prefix("jc-engine-harness-") else {
            continue;
        };
        let Some((pid, _)) = rest.split_once('-') else {
            continue;
        };
        let Ok(pid) = pid.parse::<u32>() else {
            continue;
        };
        if pid_alive(pid) {
            continue;
        }
        // mtime 拿不到、或比門檻還新：保守跳過，不確定就不刪。
        let Ok(modified) = entry.metadata().and_then(|meta| meta.modified()) else {
            continue;
        };
        if now.duration_since(modified).unwrap_or_default() < min_age {
            continue;
        }
        if std::fs::remove_dir_all(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// `pid` 這個行程還在不在；已結束的 zombie 視為不在（殘骸才清得掉）。
#[cfg(unix)]
pub(crate) fn pid_alive(pid: u32) -> bool {
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        // 格式 `pid (comm) state …`；comm 可能含空白與括號，取最後一個 ')' 之後。
        if stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.trim_start().chars().next())
            == Some('Z')
        {
            return false;
        }
    }
    // SAFETY: signal 0 只做存在性檢查，不送訊號。
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// Windows 沒有 `kill(pid, 0)`；`OpenProcess(SYNCHRONIZE)` 拿不到 handle 代表
/// 行程已不存在。
#[cfg(windows)]
pub(crate) fn pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
    use windows_sys::Win32::System::Threading::OpenProcess;
    // SAFETY: handle 用完立刻關閉；pid 由呼叫端提供。
    let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        return false;
    }
    unsafe { CloseHandle(handle) };
    true
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn pid_alive(_pid: u32) -> bool {
    // 無法判斷就當活著：寧可不清，也不刪別人的目錄。
    true
}

/// 還活著的 harness 目錄與引擎子行程。
///
/// 大部分測試把 handle 放進 `static OnceLock`；`static` 在行程結束時不會
/// drop，所以 [`EngineHandle::drop`] 不會跑。`Child` 登記在這裡，行程結束時
/// 由 atexit 依「kill → wait → 刪目錄」收掉：先讓引擎結束，才刪目錄。
static LIVE: Mutex<Vec<(PathBuf, Child)>> = Mutex::new(Vec::new());

/// atexit 只註冊一次。
static EXIT_CLEANUP: Once = Once::new();

/// 把 `dir` 從 [`LIVE`] 拿掉：handle 正常 drop 時呼叫，行程結束就不會再收一次
/// （也避免 pid 被別人重用後誤殺）。
fn forget_live(dir: &Path) -> Option<Child> {
    let mut live = LIVE.lock().unwrap_or_else(|err| err.into_inner());
    let pos = live.iter().position(|(path, _)| path == dir)?;
    Some(live.swap_remove(pos).1)
}

fn install_exit_cleanup() {
    #[cfg(any(unix, windows))]
    EXIT_CLEANUP.call_once(|| {
        // SAFETY: atexit 只登記一個不 panic 的 extern "C" 回呼。
        unsafe {
            atexit(cleanup_at_exit);
        }
    });
}

/// 行程結束時收掉 static 持有的引擎：先讓引擎結束，再刪目錄。
extern "C" fn cleanup_at_exit() {
    let live = std::mem::take(&mut *LIVE.lock().unwrap_or_else(|err| err.into_inner()));
    for (dir, mut child) in live {
        // SIGKILL 之後 wait 回收，確保引擎真的結束才刪目錄。
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(any(unix, windows))]
unsafe extern "C" {
    // 標準 C runtime 的 atexit：正常結束（含 Unix 的 process::exit）都會跑；
    // Windows 走 ExitProcess 的失敗路徑不會跑，殘骸留給下一次 spawn 清。
    fn atexit(callback: extern "C" fn()) -> std::os::raw::c_int;
}

/// 送 `Hello` 並回傳配置到的 session id。
fn handshake(pipe: &mut Pipe) -> u64 {
    write_message(
        &mut pipe.stdin,
        &Request::Hello {
            protocol: PROTOCOL_VERSION,
            client: "harness".into(),
        },
        DEFAULT_MAX_FRAME,
    )
    .expect("寫入握手");
    pipe.stdin.flush().expect("flush 握手");
    let reply: Response = read_message(&mut pipe.stdout, DEFAULT_MAX_FRAME)
        .expect("讀取握手回應")
        .expect("要有握手回應");
    match reply {
        Response::Ready { session, .. } => session,
        other => panic!("握手失敗：{other:?}"),
    }
}

/// 在管線上送一個 [`Request`] 並讀回一個回應（1:1）。
fn request_on(pipe: &mut Pipe, request: Request) -> Response {
    write_message(&mut pipe.stdin, &request, DEFAULT_MAX_FRAME).expect("寫入請求");
    pipe.stdin.flush().expect("flush 請求");
    read_message(&mut pipe.stdout, DEFAULT_MAX_FRAME)
        .expect("讀取回應")
        .expect("要有回應")
}

/// 一條活動中的 session。持有管線鎖直到 drop；drop 時送 `Close`。
pub struct Session<'a> {
    guard: MutexGuard<'a, Option<Pipe>>,
    session_id: u64,
}

impl Session<'_> {
    /// 管線一定還在：session 活著就代表 handle 還沒 drop，`Drop` 只在 handle
    /// drop 時把 `Pipe` take 走。
    fn pipe(&mut self) -> &mut Pipe {
        self.guard
            .as_mut()
            .expect("引擎管線在 session 活著期間一定還在")
    }

    /// 這條 session 的 id（握手時配置）。
    pub fn id(&self) -> u64 {
        self.session_id
    }

    /// 送一個請求、讀一個回應。
    pub fn request(&mut self, request: Request) -> Response {
        request_on(self.pipe(), request)
    }

    /// 送一個按鍵。
    pub fn key(&mut self, key: Key) -> Response {
        self.request(Request::Key { key })
    }

    /// 送一個非字元按鍵（方向鍵、Enter、F 鍵…）。
    pub fn press(&mut self, code: KeyCode) -> Response {
        self.key(Key::new(code, None, false))
    }

    /// 取目前組字狀態（Snapshot）。
    pub fn state(&mut self) -> Response {
        self.request(Request::Snapshot)
    }

    /// 停頓重繪（Idle）。
    pub fn idle(&mut self) -> Response {
        self.request(Request::Idle { session: 0 })
    }

    /// 送出組字（Commit）。
    pub fn commit(&mut self) -> Response {
        self.request(Request::Commit)
    }

    /// 套用第 `index` 個候選（Select）。
    pub fn select(&mut self, index: usize) -> Response {
        self.request(Request::Select { index })
    }

    /// 原樣附加字面（Literal）。
    pub fn literal(&mut self, text: &str) -> Response {
        self.request(Request::Literal {
            text: text.into(),
            session: 0,
        })
    }

    /// 切換簡體輸出（OutputSimplified）。
    pub fn output_simplified(&mut self, on: bool) -> Response {
        self.request(Request::OutputSimplified { on })
    }

    /// 健康狀態（Health）。
    pub fn health(&mut self) -> Response {
        self.request(Request::Health)
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        // Close 收掉這條 session；管線鎖隨 guard 釋放，下一個測試可以接手。
        // 引擎若已結束，best-effort 忽略錯誤，不在 drop 裡 panic。
        let Some(pipe) = self.guard.as_mut() else {
            return;
        };
        let _ = write_message(
            &mut pipe.stdin,
            &Request::Close {
                session: self.session_id,
            },
            DEFAULT_MAX_FRAME,
        );
        let _ = pipe.stdin.flush();
        // Close 會回一份 Acknowledged；必須讀掉，否則殘留回應會變成下一個
        // session 握手時讀到的訊框（握手失敗）。引擎已結束時讀到 EOF 也忽略。
        let _ = read_message::<_, Response>(&mut pipe.stdout, DEFAULT_MAX_FRAME);
    }
}
