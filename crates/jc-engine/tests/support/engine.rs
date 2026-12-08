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
//! 這個模組會被所有 `mod support;` 的測試 binary 編譯；沒用到它的測試檔會
//! 留下未使用了項，所以整體 allow(dead_code)。

#![allow(dead_code)]

use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};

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
    pipe: Mutex<Pipe>,
    #[allow(dead_code)]
    // 保留暫存目錄路徑，除錯時可以查；不主動清掉（session 結束才 Close）。
    personal_dir: PathBuf,
    /// 引擎令牌：持有到這個 handle drop，限制同時活著的引擎數。
    _token: EngineToken,
}

impl EngineHandle {
    /// 啟動子行程。
    ///
    /// personal 目錄建在暫存目錄且保持空白；`settings_json` 有值時寫成暫存檔。
    /// spawn 前先取得引擎令牌；令牌放進 [`EngineHandle`](Self) 持有到 drop，
    /// drop 時確認引擎真的結束才釋放。
    pub fn spawn(config: &EngineConfig) -> Self {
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
        // 令牌取代 wait 的角色：drop 時等這顆引擎結束才釋放 byte。
        drop(child);

        Self {
            pipe: Mutex::new(Pipe { stdin, stdout }),
            personal_dir,
            _token: token,
        }
    }

    /// 開一個新的 session：握手、清空學習資料、重建 session。
    ///
    /// 回傳的 [`Session`] 全程持有管線鎖；drop 時送 `Close` 收掉 session。
    /// 同一時間只有一個 session 在用這條管線，測試之間不會交錯。
    pub fn session(&self) -> Session<'_> {
        let mut guard = self.pipe.lock().unwrap_or_else(|err| err.into_inner());
        let session_id = handshake(&mut guard);
        // 清空共用學習資料並用 factory 重建這個 session，讓每個測試都從空白
        // 開始；ResetPersonal 需要已完成握手，所以放在 handshake 之後。
        let reply = request_on(&mut guard, Request::ResetPersonal);
        assert!(
            matches!(reply, Response::Acknowledged { .. }),
            "ResetPersonal 應回 Acknowledged，得到 {reply:?}"
        );
        Session { guard, session_id }
    }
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

/// 在管線上送原始 JSON 並讀回一個回應（1:1）；模擬舊外殼欄位用。
fn send_raw_on(pipe: &mut Pipe, value: &serde_json::Value) -> Response {
    write_message(&mut pipe.stdin, value, DEFAULT_MAX_FRAME).expect("寫入請求");
    pipe.stdin.flush().expect("flush 請求");
    read_message(&mut pipe.stdout, DEFAULT_MAX_FRAME)
        .expect("讀取回應")
        .expect("要有回應")
}

/// 一條活動中的 session。持有管線鎖直到 drop；drop 時送 `Close`。
pub struct Session<'a> {
    guard: MutexGuard<'a, Pipe>,
    session_id: u64,
}

impl Session<'_> {
    /// 這條 session 的 id（握手時配置）。
    pub fn id(&self) -> u64 {
        self.session_id
    }

    /// 送一個請求、讀一個回應。
    pub fn request(&mut self, request: Request) -> Response {
        request_on(&mut self.guard, request)
    }

    /// 送原始 JSON（模擬舊外殼欄位，如 `japanese`）。
    pub fn send_raw(&mut self, value: &serde_json::Value) -> Response {
        send_raw_on(&mut self.guard, value)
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

    /// 用畫面上的組字重建（Restore）。
    pub fn restore(&mut self, preedit: &str, lane: &str, japanese: Option<bool>) -> Response {
        self.request(Request::Restore {
            preedit: preedit.into(),
            lane: lane.into(),
            japanese,
        })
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
        let _ = write_message(
            &mut self.guard.stdin,
            &Request::Close {
                session: self.session_id,
            },
            DEFAULT_MAX_FRAME,
        );
        let _ = self.guard.stdin.flush();
        // Close 會回一份 Acknowledged；必須讀掉，否則殘留回應會變成下一個
        // session 握手時讀到的訊框（握手失敗）。引擎已結束時讀到 EOF 也忽略。
        let _ = read_message::<_, Response>(&mut self.guard.stdout, DEFAULT_MAX_FRAME);
    }
}
