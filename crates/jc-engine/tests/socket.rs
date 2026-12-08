//! 用 local socket 起 `jc-engine`：序列服務多條連線，`Shutdown` 後結束行程。
//!
//! 非 unix 平台原本就沒有 unix domain socket，整份測試不編譯。

#![cfg(unix)]

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use interprocess::local_socket::{ConnectOptions, Stream};
use jc_proto::{
    read_message, write_message, Key, Request, Response, DEFAULT_MAX_FRAME, PROTOCOL_VERSION,
};
use jc_testdata::token::EngineToken;

mod support;

struct SocketEngine {
    child: Child,
    path: PathBuf,
    name: String,
    /// 引擎令牌：持有到這個 handle drop，限制同時活著的引擎數。
    _token: EngineToken,
}

impl SocketEngine {
    fn spawn(path: PathBuf) -> Self {
        // 這筆用單一注音鍵驗證 session 隔離；引擎只有混打模式。
        let mut command = Command::new(env!("CARGO_BIN_EXE_jc-engine"));
        command
            .arg("--allow-empty-data")
            .arg("--socket")
            .arg(&path)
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

    /// 等 socket 可以被連上（最多 5 秒）。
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
        Client {
            stream: self.try_connect().expect("連上 local socket"),
        }
    }

    fn wait(&mut self) -> i32 {
        let status = self.child.wait().expect("等待 jc-engine 結束");
        status.code().unwrap_or(-1)
    }
}

struct Client {
    stream: Stream,
}

impl Client {
    fn call(&mut self, request: &Request) -> Response {
        write_message(&mut self.stream, request, DEFAULT_MAX_FRAME).expect("寫請求");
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
    let dir = std::env::temp_dir().join(format!("jc-engine-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("建立暫存資料夾");
    dir.join(name)
}

impl Drop for SocketEngine {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::remove_dir_all(parent);
        }
    }
}

#[test]
fn socket_serves_connections_sequentially_and_shutdown_cleans_up() {
    let path = temp_socket("engine.sock");
    let mut engine = SocketEngine::spawn(path);

    {
        let mut first = engine.connect();
        assert_eq!(
            first.call(&Request::Hello {
                protocol: PROTOCOL_VERSION,
                client: "first".into(),
            }),
            Response::Ready {
                protocol: PROTOCOL_VERSION,
                engine: format!("jc-engine {}", env!("CARGO_PKG_VERSION")),
                session: 1,
                bindings: [
                    ("emoji_palette".to_string(), "ctrl+alt+'".to_string()),
                    ("symbol_menu".to_string(), "ctrl+alt+;".to_string()),
                ]
                .into_iter()
                .collect(),
            }
        );
        assert_eq!(
            first.call(&Request::Key {
                key: Key::char('ㄅ', false)
            }),
            state("ㄅ")
        );
        // 不送 Shutdown 直接關閉，下一條連線應該拿到乾淨的 session。
    }

    let mut second = engine.connect();
    second.call(&Request::Hello {
        protocol: PROTOCOL_VERSION,
        client: "second".into(),
    });
    assert_eq!(
        second.call(&Request::Snapshot),
        state(""),
        "新連線不該看到上一條連線的組字"
    );
    second.call(&Request::Shutdown);

    assert_eq!(engine.wait(), 0, "Shutdown 應以 0 結束");
    assert!(
        engine.try_connect().is_err(),
        "行程結束後 local socket 應不再接受連線"
    );
}
