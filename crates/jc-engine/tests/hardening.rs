//! 引擎硬化：握手閘、逾時後訊框接續、連線與訊框上限。
//!
//! 全部用真正的 `jc-engine --socket` 子行程，從協定層觀察行為，避免只測到
//! 內部的單一函式。非 unix 平台沒有 unix domain socket，整份測試不編譯。

#![cfg(unix)]

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use interprocess::local_socket::{traits::Stream as _, ConnectOptions, Stream};
use jc_proto::message::ProtoError;
use jc_proto::{
    read_message, write_message, ErrorCode, Key, Request, Response, DEFAULT_MAX_FRAME,
    PROTOCOL_VERSION,
};
use jc_testdata::token::EngineToken;

mod support;

/// 與引擎的 `MAX_FRAME_LIMIT` 相同；測試刻意寫死，讓這條測試在舊版也能編譯。
const HARD_MAX_FRAME: usize = 8 * 1024 * 1024;

/// 啟動一個只服務 socket、不載入資料的引擎。
struct EngineProcess {
    child: Child,
    path: PathBuf,
    name: String,
    /// 引擎令牌：持有到這個 handle drop，限制同時活著的引擎數。
    _token: EngineToken,
}

impl EngineProcess {
    fn spawn(tag: &str, extra: &[&str]) -> Self {
        let path = temp_socket(tag);
        let mut command = Command::new(env!("CARGO_BIN_EXE_jc-engine"));
        command
            .arg("--allow-empty-data")
            .arg("--socket")
            .arg(&path)
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let (child, token) = support::engine::spawn_engine(&mut command);
        let name = jc_transport::socket_name(&path).expect("socket 名稱");
        let engine = Self {
            child,
            path,
            name,
            _token: token,
        };
        engine.wait_until_listening();
        engine
    }

    fn wait_until_listening(&self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if self.try_connect().is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("5 秒內沒等到 {} 開始監聽", self.name);
    }

    fn try_connect(&self) -> std::io::Result<Stream> {
        let ns = jc_transport::ns_name(&self.name)?;
        ConnectOptions::new().name(ns).connect_sync()
    }

    fn connect(&self) -> Client {
        let stream = self.try_connect().expect("連上 local socket");
        Client { stream }
    }

    fn wait_status(&mut self, timeout: Duration) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            match self.child.try_wait().expect("等待 jc-engine") {
                Some(status) => return Some(status),
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        None
    }
}

impl Drop for EngineProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::remove_dir_all(parent);
        }
    }
}

struct Client {
    stream: Stream,
}

impl Client {
    fn call(&mut self, request: &Request) -> Response {
        let outcome = self.exchange(request);
        assert!(outcome.is_ok(), "{request:?} 讀回應失敗：{outcome:?}");
        let outcome = outcome.unwrap();
        assert!(outcome.is_some(), "{request:?} 應該有回應");
        outcome.unwrap()
    }

    /// 回傳 `Ok(None)` 代表對端在回應前就 EOF；錯誤也照實回傳。
    fn exchange(&mut self, request: &Request) -> Result<Option<Response>, ProtoError> {
        write_message(&mut self.stream, request, DEFAULT_MAX_FRAME)?;
        read_message(&mut self.stream, DEFAULT_MAX_FRAME)
    }

    fn hello(&mut self) {
        assert!(matches!(
            self.call(&Request::Hello {
                protocol: PROTOCOL_VERSION,
                client: "hardening".into(),
            }),
            Response::Ready { .. }
        ));
    }

    /// 送訊框時刻意把 4-byte 前綴與 payload 拆開，中間停超過引擎的 250ms
    /// 接收逾時，重現排程打斷造成的串流 desync。
    fn call_split(&mut self, request: &Request, pause: Duration) -> Response {
        let payload = serde_json::to_vec(request).expect("序列化請求");
        let mut frame = Vec::with_capacity(4 + payload.len());
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        frame.extend_from_slice(&payload);
        self.stream.write_all(&frame[..4]).expect("寫前綴");
        self.stream.flush().expect("flush 前綴");
        std::thread::sleep(pause);
        self.stream.write_all(&frame[4..]).expect("寫 payload");
        self.stream.flush().expect("flush payload");
        read_message(&mut self.stream, DEFAULT_MAX_FRAME)
            .expect("讀回應")
            .expect("應該有回應")
    }
}

fn state(preedit: &str) -> Response {
    Response::state_with_handled(
        jc_core::Snapshot {
            rows: jc_core::candidate_layout::DEFAULT_ROWS,
            columns: jc_core::candidate_layout::VERTICAL_COLUMNS,
            segments: expected_segments(preedit),
            ..jc_core::Snapshot::from_preedit(preedit)
        },
        Some(true),
    )
    .with_output_simplified(false)
}

/// `Snapshot.segments` 必須覆蓋整段 preedit（I-5）；預期值照同一份字串切段。
fn expected_segments(preedit: &str) -> Vec<jc_core::Segment> {
    jc_core::segment::split(preedit)
        .into_iter()
        .map(|mut segment| {
            if segment.mode == jc_core::Lang::Mixed {
                segment.mode = jc_core::Lang::En;
            }
            segment
        })
        .collect()
}

fn temp_socket(name: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("系統時間")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "jc-engine-hardening-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("建立暫存資料夾");
    dir.join(name)
}

fn assert_handshake_error(response: Response, op: &str) {
    match response {
        Response::Error { code, message } => {
            assert_eq!(code, ErrorCode::NotHandshaked, "{op} 的錯誤碼");
            assert_eq!(message, "尚未完成握手", "{op} 的錯誤訊息");
        }
        other => panic!("{op} 未握手應被拒絕，收到 {other:?}"),
    }
}

#[test]
fn destructive_ops_before_hello_are_rejected_then_allowed() {
    let mut engine = EngineProcess::spawn("prehello-destructive", &[]);
    let mut client = engine.connect();

    for (request, op) in [
        (Request::ResetPersonal, "reset_personal"),
        (Request::Drain, "drain"),
        (
            Request::ApplySettings {
                settings: BTreeMap::from([("zh_simplified".into(), "true".into())]),
            },
            "apply_settings",
        ),
        (Request::Shutdown, "shutdown"),
    ] {
        assert_handshake_error(client.call(&request), op);
    }

    // 破壞性請求被拒絕後，引擎仍在、連線仍可用。
    assert_eq!(
        client.call(&Request::Ping),
        Response::Acknowledged { session: 0 }
    );
    assert!(matches!(
        client.call(&Request::Health),
        Response::Health { .. }
    ));

    client.hello();
    assert_eq!(
        client.call(&Request::ResetPersonal),
        Response::Acknowledged { session: 0 }
    );
    assert!(matches!(
        client.call(&Request::ApplySettings {
            settings: BTreeMap::new()
        }),
        Response::Health { .. }
    ));
    // 這裡才允許真的關引擎。Shutdown 的回應是 best effort：accept 迴圈看到
    // 旗標就結束行程，worker 不一定比行程退出先 flush 完，所以不檢查內容。
    let _ = client.exchange(&Request::Shutdown);
    assert_eq!(
        engine
            .wait_status(Duration::from_secs(5))
            .and_then(|status| status.code()),
        Some(0),
        "Shutdown 應以 0 結束"
    );
}

#[test]
fn shutdown_before_hello_does_not_stop_the_engine() {
    let mut engine = EngineProcess::spawn("prehello-shutdown", &[]);
    let mut client = engine.connect();

    assert_handshake_error(client.call(&Request::Shutdown), "shutdown");
    // 引擎行程還活著，新的連線仍可握手。
    let mut second = engine.connect();
    second.hello();
    assert_eq!(
        second.call(&Request::Ping),
        Response::Acknowledged { session: 0 }
    );
    let _ = second.exchange(&Request::Shutdown);
    assert!(
        engine.wait_status(Duration::from_secs(5)).is_some(),
        "握手後 Shutdown 才應結束引擎"
    );
}

#[test]
fn frame_prefix_then_long_pause_keeps_the_stream_in_sync() {
    let engine = EngineProcess::spawn("timeout-framing", &[]);
    let mut client = engine.connect();
    client.hello();

    // 先送 4 bytes 前綴，停 400ms（超過接收逾時 250ms），再送 payload。
    assert_eq!(
        client.call_split(&Request::Snapshot, Duration::from_millis(400)),
        state("")
    );
    // 連續第二個請求也不能錯位。
    assert_eq!(
        client.call_split(&Request::Snapshot, Duration::from_millis(400)),
        state("")
    );
    assert_eq!(
        client.call(&Request::Key {
            key: Key::char('ㄅ', false)
        }),
        state("ㄅ")
    );
    let _ = client.exchange(&Request::Shutdown);
}

#[test]
fn connections_over_the_limit_are_closed_without_touching_existing() {
    let engine = EngineProcess::spawn("connection-limit", &["--max-connections", "2"]);
    // 啟動探測連線會先連再斷；等 worker 收尾，避免佔到上限。
    std::thread::sleep(Duration::from_millis(300));

    let mut first = engine.connect();
    let mut second = engine.connect();
    first.hello();
    second.hello();

    let third = engine
        .try_connect()
        .expect("OS 仍會接受連線，之後由引擎關閉");
    third
        .set_recv_timeout(Some(Duration::from_secs(2)))
        .expect("設定讀取逾時");
    let mut third = Client { stream: third };
    let outcome = third.exchange(&Request::Ping);
    assert!(
        !matches!(outcome, Ok(Some(Response::Acknowledged { .. }))),
        "第三條連線超過上限，不應被服務：{outcome:?}"
    );

    // 既有連線不受影響。
    assert_eq!(
        first.call(&Request::Ping),
        Response::Acknowledged { session: 0 }
    );
    assert_eq!(
        second.call(&Request::Ping),
        Response::Acknowledged { session: 0 }
    );
    let _ = first.exchange(&Request::Shutdown);
}

#[test]
fn max_frame_over_hard_limit_refuses_to_start() {
    let path = temp_socket("max-frame.sock");
    let mut command = Command::new(env!("CARGO_BIN_EXE_jc-engine"));
    command
        .arg("--allow-empty-data")
        .arg("--max-frame")
        .arg((HARD_MAX_FRAME + 1).to_string())
        .arg("--socket")
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let (mut child, _token) = support::engine::spawn_engine(&mut command);
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().expect("等待 jc-engine") {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
        panic!("--max-frame 超過 {HARD_MAX_FRAME} 應拒絕啟動");
    }
    assert!(
        !status.expect("已取得結束狀態").success(),
        "--max-frame 超過上限應以非 0 結束"
    );
    if let Some(parent) = path.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
}
