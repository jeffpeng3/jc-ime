//! 0c-server 的 named pipe 用戶端：4 位元組小端序長度 + JSON 的訊框（移植自 0c `tsf/src/ipc.rs`，main `8f443af`）。
//!
//! 與 0c 的差異（T1b／T2 範圍）：
//!
//! - **不經過 `interprocess`**：_client_ 自己用 Win32 `CreateFileW` 開啟管道，
//!   讀寫走 `ReadFile`／`WriteFile` + `OVERLAPPED` + 1 秒逾時。監聽端的
//!   SDDL 由引擎的 `pipe_listener` 自己組，不流經
//!   `interprocess::SecurityDescriptor::deserialize`。
//! - **spawn 保留 jc 做法**：用 [`std::process::Command::args()`] 而不是 0c 的字串
//!   組法，用 `CREATE_NO_WINDOW` 而不是 `DETACHED_PROCESS`（see [`spawn_engine`]）。
//! - **pipe 名稱用現行前綴** `jc-ime-<RID>`，由 [`crate::pipe::server_pipe`] 交給
//!   `jc-windows::resolve_pipe_name()` 決定（環境變數 → 註冊機碼 → SID）；呼叫端
//!   也能用 [`Client::with_pipe`] 指定。資料格式維持 4-byte LE + JSON。
//! - 0c 的 `engine.json`／installer 版本目錄解析（`dll_dir`、`engine_dir`、
//!   `programs_dir`）依重做計畫捨棄，改由 adapter 用 [`Client::set_engine_command`]
//!   注入已解析好的引擎執行檔與 argv。
//!
//! 每次 I/O 都用 overlapped 加逾時：單次逾時只代表這一小段時間沒有進展，
//! 先確認另一端是否還活著；對方還活著就繼續等，整體預算用完才放棄並讓外殼
//! 放行按鍵，不得卡住宿主。

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::Value;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_PIPE_BUSY, HANDLE,
    WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    FILE_SHARE_MODE, OPEN_EXISTING,
};
use windows::Win32::System::Pipes::{PeekNamedPipe, WaitNamedPipeW};
use windows::Win32::System::Threading::{
    CreateEventW, WaitForSingleObject, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use crate::ipc_budget::{self, request_budget_ms, KEY_TIMEOUT_MS};
use crate::ipc_retry::{self, Step};
use crate::log::{zlog, zlog_always};
use crate::pending::{drain_pending, exchange, poll_frame, Exchange, FrameIo, PendingIdle, Polled};
/// 由 workspace 的別名匯入，避免 ipc 依賴 service。
use crate::session::IdlePoll;

/// 單次 I/O 的逾時：只代表「這一小段時間沒有進展」，不代表對方死了。
pub const IO_TIMEOUT_MS: u32 = 1000;
/// 收尾／探測請求的整體預算；分類見 [`crate::ipc_budget::request_budget_ms`]。
pub use crate::ipc_budget::{STARTUP_TIMEOUT_MS, TEARDOWN_TIMEOUT_MS};
/// 啟動 server 後等待管道出現的時間。
pub const SPAWN_WAIT_MS: u32 = 5000;
/// 兩次啟動之間至少隔這麼久：server 反覆死掉時不會每鍵都啟動一次、也不會每鍵都等 5 秒。
pub const RESPAWN_INTERVAL: Duration = Duration::from_secs(10);
/// 引擎重啟時等新引擎可以服務的期限（#216），從發現舊引擎關掉連線、或舊引擎回「引擎正在切換」起算，
/// 只設定一次。期限內 `OnKeyDown` 等新引擎，不在 server 根本沒在跑時每鍵都等。
pub const RESTART_WAIT: Duration = Duration::from_secs(5);

/// 單一訊框上限：與 `jc_proto::frame::DEFAULT_MAX_FRAME` 相同（1 MiB）。
pub const MAX_FRAME: u32 = jc_proto::frame::DEFAULT_MAX_FRAME as u32;

/// 引擎 pipe 前綴；與引擎共用 `jc-windows` 的預設名稱。
pub const PIPE_PREFIX: &str = jc_windows::BASE_PIPE_NAME;
/// 已移除舊版的前綴；只給對照用，現行 TIP 不連它。
pub const LEGACY_PIPE_PREFIX: &str = "jc-ime";
/// 引擎與 TIP 共用的 pipe 覆寫變數。
pub const PIPE_ENV: &str = jc_windows::PIPE_ENV;

/// 以 NUL 結尾的 UTF-16。
pub fn wide(s: &str) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_utf16().collect();
    v.push(0);
    v
}

/// 把以 NUL 結尾的 UTF-16 pipe 名稱轉回可讀字串，供除錯 log 使用。
fn pipe_name(pipe: &[u16]) -> String {
    let end = pipe.iter().position(|&u| u == 0).unwrap_or(pipe.len());
    String::from_utf16_lossy(&pipe[..end])
}

/// 訊框：4-byte 小端長度 + JSON，與 `jc_proto::frame`／0c `bridge/ipc` 同格式。
pub fn frame(v: &Value) -> Option<Vec<u8>> {
    let body = serde_json::to_vec(v).ok()?;
    jc_proto::frame::encode(&body).ok()
}

/// 已移除舊版的管道名稱，只供對照與歷史文件使用。
///
/// 現行 TIP 不連它；若要連自訂管道，用 [`Client::with_legacy_pipe`] 明確指定。
pub fn legacy_server_pipe() -> String {
    format!(r"\\.\pipe\{LEGACY_PIPE_PREFIX}-legacy")
}

/// 引擎執行檔與 argv，由 adapter（T1a／session）解析後注入。
#[derive(Clone, Debug, Default)]
pub struct EngineCommand {
    /// `jc-engine.exe` 的完整路徑。
    pub exe: PathBuf,
    /// 傳給引擎的 argv，例如 `--socket ... --data ...`。
    pub args: Vec<String>,
}

/// 這條管道還活著嗎：不送請求，只看對方關了沒有。
fn peer_closed(h: HANDLE) -> bool {
    unsafe { PeekNamedPipe(h, None, 0, None, None, None) }.is_err()
}

/// 正式 Windows pipe 的訊框讀寫。
struct PipeIo(HANDLE);

impl FrameIo for PipeIo {
    fn write(&mut self, data: &[u8], deadline: Instant, peer_alive: &dyn Fn() -> bool) -> bool {
        write_all_until(self.0, data, deadline, peer_alive)
    }

    fn read(
        &mut self,
        buf: &mut [u8],
        deadline: Instant,
        peer_alive: &dyn Fn() -> bool,
    ) -> (bool, usize) {
        read_all_until_count(self.0, buf, deadline, peer_alive)
    }

    fn read_some(&mut self, buf: &mut [u8]) -> Option<usize> {
        let mut available = 0u32;
        let ok = unsafe { PeekNamedPipe(self.0, None, 0, None, Some(&mut available), None) };
        if ok.is_err() {
            return None; // 對方關線
        }
        if available == 0 {
            return Some(0); // 還沒到
        }
        let n = (available as usize).min(buf.len());
        let alive = || true;
        let deadline = Instant::now() + Duration::from_millis(5);
        let (_, read) = read_all_until_count(self.0, &mut buf[..n], deadline, &alive);
        Some(read)
    }
}

pub struct Client {
    pipe: Vec<u16>,           // 以 NUL 結尾
    legacy: Option<Vec<u16>>, // 舊版管道；只在找不到新管道時嘗試
    handle: Option<HANDLE>,
    generation: u32,
    last_spawn: Option<Instant>,
    /// 預期引擎正在重啟、等它到這個時間（RESTART_WAIT）；成功回覆或呼叫端放棄時清掉。
    restart_until: Option<Instant>,
    /// 舊 writer 明確拒絕過（「引擎正在切換」）：等期間不自己啟動引擎。
    closing_writer: bool,
    /// 連不上時可以啟動安裝的引擎；只有日常的管道（`Client::new`）可以，測試用管道不啟動。
    may_start: bool,
    /// spawn 用的執行檔與 argv；`None` 代表只連已在執行的引擎。
    engine: Option<EngineCommand>,
    /// 上一次請求失敗是不是對方已關閉（引擎重啟），而不是單次逾時。
    /// session 依這個值決定保留或丟棄重播紀錄。
    failure_peer_closed: bool,
    /// idle 逾時但對方還活著：連線留著，下一請求先讀掉這則遲到的回應。
    pending_idle: PendingIdle,
    /// 上一次失敗發生在送出請求之前（drain 遲到回應失敗），可以安全重送。
    request_not_sent: bool,
}

impl Drop for Client {
    fn drop(&mut self) {
        self.close();
    }
}

/// 速率限制：距上次啟動不到 RESPAWN_INTERVAL 就不再啟動。
pub fn may_spawn(last: &mut Option<Instant>) -> bool {
    let now = Instant::now();
    if let Some(t) = *last {
        if now.duration_since(t) < RESPAWN_INTERVAL {
            return false;
        }
    }
    *last = Some(now);
    true
}

/// engine.json 的目錄欄位：只接受 `versions/<名稱>`，不含 `..`、反斜線或更深的層級。
///
/// 0c 相容核心更新仍沿用這條檢查；jc-tsf 不讀 engine.json，保留此純函式
/// 供 adapter 驗證外部提供的引擎目錄。
pub fn valid_engine_directory(dir: &str) -> bool {
    let mut parts = dir.split('/');
    matches!((parts.next(), parts.next(), parts.next()), (Some("versions"), Some(name), None)
        if !name.is_empty() && name != "." && name != ".." && !dir.contains('\\'))
}

impl Client {
    /// 用 jc 引擎的管道建立連線；必要時可啟動引擎。
    // 引擎管道名取自行程環境，Default 沒有額外語意，且 COM／服務端一律走 `new()`。
    #[allow(clippy::new_without_default)]
    pub fn new() -> Client {
        Client::with_pipe(&crate::pipe::server_pipe()).with_may_start(true)
    }

    /// 只用指定管道（測試用），不啟動引擎。
    pub fn with_pipe(name: &str) -> Client {
        Client {
            pipe: wide(name),
            legacy: None,
            handle: None,
            generation: 0,
            last_spawn: None,
            restart_until: None,
            closing_writer: false,
            may_start: false,
            engine: None,
            failure_peer_closed: false,
            pending_idle: PendingIdle::default(),
            request_not_sent: false,
        }
    }

    /// 指定升級過渡期要試的舊管道。
    pub fn with_legacy_pipe(mut self, name: &str) -> Self {
        self.legacy = Some(wide(name));
        self
    }

    /// 是否允許在連不上時啟動引擎；`Client::new()` 預設允許。
    pub fn with_may_start(mut self, may_start: bool) -> Self {
        self.may_start = may_start;
        self
    }

    /// 注入引擎執行檔與 argv；沒注入時 [`Client::connect`] 只連已在執行的引擎。
    pub fn set_engine_command(&mut self, command: EngineCommand) {
        self.engine = Some(command);
    }

    /// 每次重新連線後遞增；session 屬於某一代連線，代數變了就要重開並重播。
    pub fn generation(&self) -> u32 {
        self.generation
    }

    /// 引擎正在重啟，還在等新引擎的期限內（#216）。
    pub fn restart_pending(&self) -> bool {
        self.restart_until
            .is_some_and(|until| Instant::now() < until)
    }

    /// 等新引擎的期限（過了也照樣回報，直到成功或放棄）；呼叫端以第一次看到的期限為準。
    pub fn restart_deadline(&self) -> Option<Instant> {
        self.restart_until
    }

    /// 呼叫端不再等：下一次按鍵照一般情況連線。
    pub fn abandon_restart(&mut self) {
        self.restart_until = None;
        self.closing_writer = false;
    }

    /// 舊引擎關掉了這條連線：從現在起 RESTART_WAIT 內等它。已經在等就不延長。
    fn expect_restart(&mut self) {
        if self.restart_until.is_none() {
            self.restart_until = Some(Instant::now() + RESTART_WAIT);
        }
    }

    /// 剛失敗的把手是不是被另一端關掉（不是逾時）：引擎還在、只是慢，不當成重啟。
    fn peer_closed(&self) -> bool {
        self.handle.is_some_and(peer_closed)
    }

    /// 上一次請求失敗是不是對方已關閉（引擎重啟）。只有這種失敗要保留重播。
    pub fn failed_peer_closed(&self) -> bool {
        self.failure_peer_closed
    }

    /// 上一次失敗是否發生在送出請求之前，呼叫端可在重連後安全重送。
    pub fn request_not_sent(&self) -> bool {
        self.request_not_sent
    }

    /// 逾時或 I/O 失敗後放手：對方關掉才記成重啟，還活著就只是這次請求失敗。
    fn give_up(&mut self, op: &str, started: Instant, what: &str) {
        let closed = self.peer_closed();
        self.failure_peer_closed = closed;
        zlog_always!(
            "call: {what}失敗 op={op} 已等待={}ms peer_closed={closed}，當引擎忙放行",
            started.elapsed().as_millis()
        );
        if closed {
            self.expect_restart();
        }
        self.close();
    }

    /// 目前是否持有連線（不代表引擎仍在；下一次呼叫才會發現斷線）。
    pub fn connected(&self) -> bool {
        self.handle.is_some()
    }

    /// 連線是否還在：不送請求、不等待，只看管道另一端關了沒有。斷了，或有不該有的
    /// 殘留資料（訊框會錯位），就關掉連線，下一次呼叫照常重連。
    pub fn alive(&mut self) -> bool {
        let Some(h) = self.handle else {
            return false;
        };
        let mut available = 0u32;
        let ok = unsafe { PeekNamedPipe(h, None, 0, None, Some(&mut available), None) }.is_ok();
        if !ok {
            self.expect_restart(); // 引擎關掉了連線：多半正在重啟（#216）
        }
        if !ok || available != 0 {
            self.close();
            return false;
        }
        true
    }

    /// 只連已經在執行的引擎，不啟動、不等待（Activate 時查開始時的模式，#160）。
    pub fn connect_existing(&mut self) -> bool {
        zlog!(
            "connect_existing: pipe={} handle={} closing_writer={} restart_pending={}",
            pipe_name(&self.pipe),
            self.handle.is_some(),
            self.closing_writer,
            self.restart_pending()
        );
        if self.handle.is_some() {
            return true;
        }
        if self.closing_writer && self.restart_pending() {
            zlog!("connect_existing: 前置檢查回 false：closing_writer && restart_pending");
            return false;
        }
        self.connect_once().is_ok() || self.connect_legacy()
    }

    /// 放掉連線；下一次呼叫照常重連（代數會變，session 會重開）。
    pub fn release(&mut self) {
        self.close();
    }

    fn close(&mut self) {
        if let Some(h) = self.handle.take() {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
        // 遲到的 idle 回應跟著舊連線一起丟掉；新連線不會有它。
        self.pending_idle.clear();
    }

    fn connect_once(&mut self) -> Result<(), u32> {
        let pipe = self.pipe.clone();
        zlog!("connect_once: pipe={}", pipe_name(&pipe));
        self.connect_to(&pipe)
    }

    /// 升級過渡期：舊版 server 還在執行時接上它，不另起第二個寫入者。
    fn connect_legacy(&mut self) -> bool {
        match self.legacy.clone() {
            Some(pipe) => self.connect_to(&pipe).is_ok(),
            None => false,
        }
    }

    /// 直接用 Win32 `CreateFileW` 開啟 overlapped 管道，完全不經過 `interprocess`。
    fn connect_to(&mut self, pipe: &[u16]) -> Result<(), u32> {
        let name = pipe_name(pipe);
        zlog!("connect_to: CreateFileW pipe={name}");
        unsafe {
            match CreateFileW(
                PCWSTR::from_raw(pipe.as_ptr()),
                FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            ) {
                Ok(h) => {
                    zlog!("connect_to: 成功 pipe={name}");
                    self.handle = Some(h);
                    self.generation = self.generation.wrapping_add(1);
                    Ok(())
                }
                Err(_) => {
                    let code = GetLastError().0;
                    zlog_always!("connect_to: CreateFileW 失敗 pipe={name} GetLastError={code}");
                    Err(code)
                }
            }
        }
    }

    /// 用 [`std::process::Command::args()`] + [`CREATE_NO_WINDOW`] 啟動引擎後立刻放手。
    ///
    /// `Command` 在 Windows 上會把每個 argv 正確跳脫後再呼叫 `CreateProcessW`，
    /// 不用自己處理 `lpCommandLine` 的引號規則（0c 用 `wide(&format!(...))` 字串組法，
    /// 空白路徑會出錯）。用 `CREATE_NO_WINDOW` 而非 `DETACHED_PROCESS`：後者只切斷父行程
    /// 的 console，Windows 仍會配置新 console 因而彈出終端機；前者保留 console handle
    /// 但不建立視窗。兩者互斥，只能選一個。
    fn spawn_engine(command: &EngineCommand) -> Option<u32> {
        let child = Command::new(&command.exe)
            .args(&command.args)
            .creation_flags((CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP).0)
            .spawn()
            .ok()?;
        // 不 wait、不用 job object 的 KILL_ON_JOB_CLOSE；drop child 只關我們這端的 handle。
        Some(child.id())
    }

    /// 啟動引擎；回傳是否真的啟動了（有速率限制）。
    /// 沙箱應用程式裡的 DLL 不能啟動程式，只能連上已在執行的引擎。
    fn spawn_server(&mut self) -> bool {
        if !self.may_start || !may_spawn(&mut self.last_spawn) {
            return false;
        }
        let Some(command) = self.engine.clone() else {
            zlog_always!("spawn: 未設定 EngineCommand，只連已在執行的引擎");
            return false;
        };
        match Self::spawn_engine(&command) {
            Some(pid) => {
                zlog_always!("spawn: pid={pid}");
                true
            }
            None => {
                zlog_always!("spawn: 失敗");
                false
            }
        }
    }

    /// 確保已連上；必要時啟動引擎。失敗回傳 false。
    pub fn connect(&mut self) -> bool {
        if self.handle.is_some() {
            return true;
        }
        if self.restart_pending() {
            // 引擎正在重啟（#216）：只試一次、不在這裡等，由 Session::handle 在期限內反覆試。
            // 舊 writer 拒絕過時接管者由更新器啟動：不要連回仍在關閉的 writer，也不自己啟動。
            return match self.connect_once() {
                Ok(()) => true,
                Err(code) if code == ERROR_FILE_NOT_FOUND.0 => {
                    if self.connect_legacy() {
                        return true;
                    }
                    if !self.closing_writer && self.spawn_server() {
                        zlog_always!("connect: 引擎重啟中，管道還不在，已啟動引擎");
                    }
                    false
                }
                Err(_) => self.connect_legacy(),
            };
        }
        if self.restart_until.is_some() {
            self.abandon_restart(); // 期限已過：這一次 server 不在就不等
        }
        for attempt in 0..2 {
            match self.connect_once() {
                Ok(()) => return true,
                Err(code) if code == ERROR_PIPE_BUSY.0 => {
                    unsafe {
                        // 等管道空出來也用按鍵預算：這個 connect 可能在 OnKeyDown 的堆疊上。
                        let _ =
                            WaitNamedPipeW(PCWSTR::from_raw(self.pipe.as_ptr()), KEY_TIMEOUT_MS);
                    }
                    if self.connect_once().is_ok() {
                        return true;
                    }
                }
                Err(code) if code == ERROR_FILE_NOT_FOUND.0 && attempt == 0 => {
                    if self.connect_legacy() {
                        return true;
                    }
                    if !self.spawn_server() {
                        return false; // 沒有啟動就不等：server 不在時每鍵立刻放行
                    }
                    // 不在這裡等 server 建好管道：這個呼叫來自按鍵回呼，卡住就是
                    // 卡住宿主程式的 UI。改成記下重啟期限，之後的按鍵在同一個
                    // 窗口內各試一次，引擎載入完成就先連上，連上前的按鍵照常放行。
                    let deadline = Instant::now() + Duration::from_millis(SPAWN_WAIT_MS as u64);
                    self.restart_until = Some(deadline);
                    zlog_always!(
                        "connect: 已啟動引擎，等它在 {} ms 內建好管道",
                        SPAWN_WAIT_MS
                    );
                    return false;
                }
                Err(code) => {
                    zlog_always!("connect: 失敗 code={code}");
                    return false;
                }
            }
        }
        false
    }

    /// 送出一個 Envelope 並讀回 Reply。連線失敗回傳 None，並關閉連線（下次呼叫會重連）。
    pub fn call(&mut self, envelope: &Value) -> Option<Value> {
        self.call_with(envelope, false)
    }

    /// 停頓重繪專用：逾時只保留畫面與連線，不關線。
    ///
    /// 引擎的 `idle` 是同步重繪，neural 最壞接近 1.6 秒；外殼不能因為計時器
    /// 等不到就斷線，否則下一個 Enter 要重連、重開 session，反而跟著逾時。
    /// 遲到的回應在下一請求前由 [`Client::drain_pending_idle`] 讀掉。
    pub fn call_idle(&mut self, envelope: &Value) -> Option<Value> {
        self.call_with(envelope, true)
    }

    /// 非同步 idle：只把請求寫出去就返回，回應由 [`Client::poll_idle`] 收。
    ///
    /// UI 執行緒不必等引擎算完，按鍵手感不受停頓重繪影響。還沒讀完的上一個
    /// idle 回應先用按鍵預算補讀；補讀不到就關線，這次 idle 直接放棄。
    pub fn send_idle(&mut self, envelope: &Value) -> bool {
        self.request_not_sent = false;
        if !self.connect() {
            return false;
        }
        let Some(h) = self.handle else {
            return false;
        };
        if self.pending_idle.active() {
            let deadline = Instant::now() + Duration::from_millis(KEY_TIMEOUT_MS as u64);
            let peer_alive = || !peer_closed(h);
            let mut io = PipeIo(h);
            if !drain_pending(&mut io, &mut self.pending_idle, deadline, &peer_alive) {
                self.failure_peer_closed = false;
                self.close();
                return false;
            }
        }
        let payload = ipc_budget::strip_hints(envelope);
        let Some(bytes) = frame(&payload) else {
            self.failure_peer_closed = false;
            return false;
        };
        let op = envelope["op"].as_str().unwrap_or("?");
        let started = Instant::now();
        let deadline = started + Duration::from_millis(request_budget_ms(envelope) as u64);
        let peer_alive = || !peer_closed(h);
        if !write_all_until(h, &bytes, deadline, &peer_alive) {
            self.give_up(op, started, "寫入");
            return false;
        }
        // 請求已送出：之後只等這一則回應，不再補送。
        self.pending_idle.expect_frame();
        true
    }

    /// 非阻塞收 idle 回應；每次呼叫最多讀目前管道裡已到的位元組。
    pub fn poll_idle(&mut self) -> IdlePoll {
        if !self.pending_idle.active() {
            return IdlePoll::Gone;
        }
        let Some(h) = self.handle else {
            self.pending_idle.clear();
            return IdlePoll::Gone;
        };
        let mut io = PipeIo(h);
        match poll_frame(&mut io, &mut self.pending_idle) {
            Polled::Pending => IdlePoll::Pending,
            Polled::Closed => {
                self.failure_peer_closed = self.peer_closed();
                self.close();
                IdlePoll::Gone
            }
            Polled::Frame(buf) => match serde_json::from_slice::<Value>(&buf) {
                Ok(v) => {
                    self.failure_peer_closed = false;
                    if v["ok"].as_bool() == Some(false)
                        && v["error"].as_str() == Some("引擎正在切換")
                    {
                        self.expect_restart();
                        self.closing_writer = true;
                        self.close();
                    } else if v["ok"].as_bool() == Some(true) {
                        self.abandon_restart();
                    }
                    IdlePoll::Ready(v)
                }
                Err(_) => {
                    self.failure_peer_closed = false;
                    self.close();
                    IdlePoll::Gone
                }
            },
        }
    }

    fn call_with(&mut self, envelope: &Value, keep_on_timeout: bool) -> Option<Value> {
        self.request_not_sent = false;
        if !self.connect() {
            return None;
        }
        // 按鍵／互動請求最多等 150 ms，收尾用 1 秒，idle 用 2 秒，未帶按鍵
        // 標記的啟動／診斷才有 10 秒；內部標記只在本行程使用，送訊框前拿掉。
        let budget = request_budget_ms(envelope);
        let payload = ipc_budget::strip_hints(envelope);
        let Some(bytes) = frame(&payload) else {
            // 本機編碼失敗，不是對方關線；讓 session 走「傳輸失敗」而不是重啟。
            self.failure_peer_closed = false;
            return None;
        };
        let h = self.handle?;
        let op = envelope["op"].as_str().unwrap_or("?").to_string();
        let started = Instant::now();
        let deadline = started + Duration::from_millis(budget as u64);
        // idle 只用一個按鍵預算補讀遲到回應，不把停頓重繪的 2 秒帶進按鍵。
        let drain_deadline = started + Duration::from_millis(KEY_TIMEOUT_MS as u64);
        let peer_alive = || !peer_closed(h);
        let mut io = PipeIo(h);
        // 上一個 idle 的回應若遲到，先讀掉；讀不到才放棄這條連線。
        if self.pending_idle.active()
            && !drain_pending(&mut io, &mut self.pending_idle, drain_deadline, &peer_alive)
        {
            self.failure_peer_closed = false;
            // 連新請求都還沒寫出去：呼叫端可以安全地在重連後重送同一個按鍵。
            self.request_not_sent = true;
            self.close();
            return None;
        }
        match exchange(
            &mut io,
            &mut self.pending_idle,
            &bytes,
            deadline,
            keep_on_timeout,
            &peer_alive,
        ) {
            Exchange::Frame(buf) => match serde_json::from_slice::<Value>(&buf) {
                Ok(v) => {
                    self.failure_peer_closed = false;
                    if v["ok"].as_bool() == Some(false)
                        && v["error"].as_str() == Some("引擎正在切換")
                    {
                        // 此回覆表示請求完全未執行，重試不會重複提交。只設定一次期限。
                        self.expect_restart();
                        self.closing_writer = true;
                        self.close();
                    } else if v["ok"].as_bool() == Some(true) {
                        self.abandon_restart(); // 新引擎接上了
                    }
                    Some(v)
                }
                Err(_) => {
                    self.failure_peer_closed = false;
                    self.close();
                    None
                }
            },
            Exchange::Kept => {
                // 引擎還在算 idle：連線與 session 都留著，下一請求前再收遲到的回應。
                self.failure_peer_closed = false;
                zlog_always!(
                    "call: idle 讀取逾時 op={op} 已等待={}ms，保留連線",
                    started.elapsed().as_millis()
                );
                None
            }
            Exchange::NotSent => {
                self.failure_peer_closed = false;
                self.request_not_sent = true;
                self.close();
                None
            }
            Exchange::Failed => {
                self.give_up(&op, started, "讀取");
                None
            }
        }
    }
}

/// 一次 overlapped I/O 的結果。逾時與錯誤要分開：逾時還有機會在同一請求上繼續等。
enum Io {
    Done(u32),
    Timeout,
    Error,
}

/// 一次 overlapped I/O：回傳完成的位元組數、逾時或錯誤。
fn overlapped(
    h: HANDLE,
    timeout: Duration,
    op: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>,
) -> Io {
    unsafe {
        let event = match CreateEventW(None, true, false, PCWSTR::null()) {
            Ok(event) => event,
            Err(_) => return Io::Error,
        };
        let mut ov = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        let started = op(&mut ov);
        let mut done = 0u32;
        let result = match started {
            Ok(()) => match GetOverlappedResult(h, &ov, &mut done, false) {
                Ok(()) => Io::Done(done),
                Err(_) => Io::Error,
            },
            Err(_) if GetLastError() == ERROR_IO_PENDING => {
                if WaitForSingleObject(event, timeout.as_millis() as u32) == WAIT_OBJECT_0 {
                    match GetOverlappedResult(h, &ov, &mut done, false) {
                        Ok(()) => Io::Done(done),
                        Err(_) => Io::Error,
                    }
                } else {
                    // 取消後再收一次結果：若在逾時與取消之間剛好完成，已完成的部分不能丟。
                    let _ = CancelIoEx(h, Some(&ov));
                    match GetOverlappedResult(h, &ov, &mut done, true) {
                        Ok(()) => Io::Done(done),
                        Err(_) => Io::Timeout,
                    }
                }
            }
            Err(_) => Io::Error,
        };
        let _ = CloseHandle(event);
        result
    }
}

/// 在整體期限內寫完；單次逾時後只要對方還活著就重試同一個請求。
pub fn write_all_until(
    h: HANDLE,
    mut data: &[u8],
    deadline: Instant,
    peer_alive: &dyn Fn() -> bool,
) -> bool {
    while !data.is_empty() {
        let chunk = data;
        let Some(n) = ipc_retry::run(
            deadline,
            Duration::from_millis(IO_TIMEOUT_MS as u64),
            peer_alive,
            |wait| match overlapped(h, wait, |ov| unsafe {
                WriteFile(h, Some(chunk), None, Some(ov))
            }) {
                Io::Done(n) => Step::Done(n),
                Io::Timeout => Step::Timeout,
                Io::Error => Step::Failed,
            },
        ) else {
            return false;
        };
        if n == 0 {
            return false;
        }
        data = &data[n as usize..];
    }
    true
}

/// 在整體期限內讀滿，並回報逾時前已讀到的位元組數。
fn read_all_until_count(
    h: HANDLE,
    mut buf: &mut [u8],
    deadline: Instant,
    peer_alive: &dyn Fn() -> bool,
) -> (bool, usize) {
    let mut total = 0usize;
    while !buf.is_empty() {
        let chunk: &mut [u8] = buf;
        let Some(n) = ipc_retry::run(
            deadline,
            Duration::from_millis(IO_TIMEOUT_MS as u64),
            peer_alive,
            |wait| match overlapped(h, wait, |ov| unsafe {
                ReadFile(h, Some(chunk), None, Some(ov))
            }) {
                Io::Done(n) => Step::Done(n),
                Io::Timeout => Step::Timeout,
                Io::Error => Step::Failed,
            },
        ) else {
            return (false, total);
        };
        if n == 0 {
            return (false, total);
        }
        total += n as usize;
        buf = &mut buf[n as usize..];
    }
    (true, total)
}

#[cfg(test)]
mod engine_pointer_tests {
    use super::valid_engine_directory;

    #[test]
    fn only_direct_version_directories_are_accepted() {
        assert!(valid_engine_directory("versions/0.1.0-dev.18-abc"));
        for bad in [
            "../x",
            "versions/../x",
            "versions/a/b",
            "other/x",
            "versions\\x",
            "versions/",
            "versions/.",
            "versions/..",
            "versions",
        ] {
            assert!(!valid_engine_directory(bad), "{bad}");
        }
    }
}
