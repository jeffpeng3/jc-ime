//! 用真的行程做一次 stdio 往返：起 `ht-engine`、握手、按鍵、提交、關機。

use std::io::BufReader;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use ht_proto::{
    read_message, write_message, ErrorCode, Key, KeyCode, Request, Response, DEFAULT_MAX_FRAME,
    PROTOCOL_VERSION,
};
use ht_testdata::token::EngineToken;

mod support;

struct EngineProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    /// 引擎令牌：持有到這個 handle drop，限制同時活著的引擎數。
    _token: EngineToken,
}

impl EngineProcess {
    fn spawn() -> Self {
        // 這些協定測試拿單一注音鍵當組字輸入；引擎只有混打模式。
        let mut command = Command::new(env!("CARGO_BIN_EXE_ht-engine"));
        command
            .arg("--allow-empty-data")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let (mut child, token) = support::engine::spawn_engine(&mut command);
        let stdin = child.stdin.take().expect("應該有 stdin");
        let stdout = child.stdout.take().expect("應該有 stdout");
        Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            _token: token,
        }
    }

    fn call(&mut self, request: &Request) -> Response {
        write_message(&mut self.stdin, request, DEFAULT_MAX_FRAME).expect("寫請求");
        read_message(&mut self.stdout, DEFAULT_MAX_FRAME)
            .expect("讀回應")
            .expect("應該有回應")
    }

    fn expect_eof(&mut self) {
        let next: Option<Response> =
            read_message(&mut self.stdout, DEFAULT_MAX_FRAME).expect("讀 EOF");
        assert!(next.is_none(), "Shutdown 之後不該再有回應");
    }

    fn wait(mut self) -> i32 {
        drop(self.stdin);
        let status = self.child.wait().expect("等待 ht-engine 結束");
        status.code().unwrap_or(-1)
    }
}

fn committed_reply(text: &str) -> Response {
    Response::committed(
        text,
        ht_core::Snapshot {
            rows: ht_core::candidate_layout::DEFAULT_ROWS,
            columns: ht_core::candidate_layout::VERTICAL_COLUMNS,
            ..ht_core::Snapshot::from_preedit("")
        },
    )
    .with_output_simplified(false)
}

fn state(preedit: &str) -> Response {
    Response::state_with_handled(
        ht_core::Snapshot {
            rows: ht_core::candidate_layout::DEFAULT_ROWS,
            columns: ht_core::candidate_layout::VERTICAL_COLUMNS,
            segments: expected_segments(preedit),
            ..ht_core::Snapshot::from_preedit(preedit)
        },
        Some(true),
    )
    .with_output_simplified(false)
}

fn state_handled(preedit: &str, handled: bool) -> Response {
    Response::state_with_handled(
        ht_core::Snapshot {
            rows: ht_core::candidate_layout::DEFAULT_ROWS,
            columns: ht_core::candidate_layout::VERTICAL_COLUMNS,
            segments: expected_segments(preedit),
            ..ht_core::Snapshot::from_preedit(preedit)
        },
        Some(handled),
    )
    .with_output_simplified(false)
}

/// `Snapshot.segments` 必須覆蓋整段 preedit（I-5）；預期值照同一份字串切段。
fn expected_segments(preedit: &str) -> Vec<ht_core::Segment> {
    ht_core::segment::split(preedit)
        .into_iter()
        .map(|mut segment| {
            if segment.mode == ht_core::Lang::Mixed {
                segment.mode = ht_core::Lang::En;
            }
            segment
        })
        .collect()
}

#[test]
fn stdio_round_trip_and_clean_shutdown() {
    let mut engine = EngineProcess::spawn();

    assert_eq!(
        engine.call(&Request::Hello {
            protocol: PROTOCOL_VERSION,
            client: "integration".into(),
        }),
        Response::Ready {
            protocol: PROTOCOL_VERSION,
            engine: format!("ht-engine {}", env!("CARGO_PKG_VERSION")),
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
        engine.call(&Request::Key {
            key: Key::char('ㄇ', false)
        }),
        state("ㄇ")
    );
    assert_eq!(
        engine.call(&Request::Key {
            key: Key::char('ㄚ', false)
        }),
        state("ㄇㄚ")
    );
    assert_eq!(engine.call(&Request::Snapshot), state("ㄇㄚ"));

    assert_eq!(
        engine.call(&Request::Key {
            key: Key::new(KeyCode::Backspace, None, false)
        }),
        state_handled("ㄇ", true)
    );
    assert_eq!(engine.call(&Request::Commit), committed_reply("ㄇ"));
    assert_eq!(engine.call(&Request::Snapshot), state(""));

    assert_eq!(engine.call(&Request::Shutdown), state(""));
    engine.expect_eof();
    assert_eq!(engine.wait(), 0, "Shutdown 應以 0 結束");
}

#[test]
fn backspace_emptying_composition_is_still_handled() {
    let mut engine = EngineProcess::spawn();
    assert_eq!(
        engine.call(&Request::Hello {
            protocol: PROTOCOL_VERSION,
            client: "integration".into(),
        }),
        Response::Ready {
            protocol: PROTOCOL_VERSION,
            engine: format!("ht-engine {}", env!("CARGO_PKG_VERSION")),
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
        engine.call(&Request::Key {
            key: Key::char('ㄇ', false)
        }),
        state("ㄇ")
    );
    assert_eq!(
        engine.call(&Request::Key {
            key: Key::new(KeyCode::Backspace, None, false)
        }),
        state_handled("", true),
        "刪掉組字最後一個字元的那一鍵仍是 handled"
    );
    assert_eq!(
        engine.call(&Request::Key {
            key: Key::new(KeyCode::Backspace, None, false)
        }),
        state_handled("", false),
        "沒有組字時不搶應用程式的刪除鍵"
    );

    assert_eq!(engine.call(&Request::Shutdown), state(""));
    engine.expect_eof();
    assert_eq!(engine.wait(), 0, "Shutdown 應以 0 結束");
}

#[test]
fn version_mismatch_is_rejected_and_closed() {
    let mut engine = EngineProcess::spawn();
    let response = engine.call(&Request::Hello {
        protocol: PROTOCOL_VERSION + 1,
        client: "future".into(),
    });
    match response {
        Response::Error { code, .. } => assert_eq!(code, ErrorCode::VersionMismatch),
        other => panic!("應該回 VersionMismatch，收到 {other:?}"),
    }
    engine.expect_eof();
    assert_eq!(engine.wait(), 0, "版本不符只關連線，不是失敗");
}

#[test]
fn eof_without_requests_exits_cleanly() {
    let engine = EngineProcess::spawn();
    assert_eq!(engine.wait(), 0, "stdin 關閉應以 0 結束");
}
