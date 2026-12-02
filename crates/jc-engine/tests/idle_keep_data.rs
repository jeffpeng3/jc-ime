//! Idle 不得清空組字，組字中的 Enter 不得被放行。
//!
//! 使用者的實際設定是 `ja_conversion: live`、`ja_neural_mode: auto`；過去
//! 只用 `--neural off` 對照，重現不了停頓重繪很慢／失敗的情況。這裡兩組
//! 都跑，neural off 的行為也要維持。
//!
//! 需要 `JC_TESTDATA`（預設 `/mnt/work/jc/jc-ime-data`）；資料不存在時跳過。

use std::io::{BufReader, Write};
use std::process::{Child, Command, Stdio};

use jc_core::{Key, KeyCode};
use jc_proto::message::{read_message, write_message};
use jc_proto::{Request, Response, DEFAULT_MAX_FRAME, PROTOCOL_VERSION};

fn spawn(neural: &str, root: &std::ffi::OsStr) -> Child {
    Command::new(env!("CARGO_BIN_EXE_jc-engine"))
        .arg("--data")
        .arg(root)
        .arg("--mode")
        .arg("mixed")
        .arg("--neural")
        .arg(neural)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("啟動 jc-engine")
}

fn hello(child: &mut Child) -> BufReader<std::process::ChildStdout> {
    let mut input = child.stdin.take().expect("stdin");
    let mut output = BufReader::new(child.stdout.take().expect("stdout"));
    write_message(
        &mut input,
        &Request::Hello {
            protocol: PROTOCOL_VERSION,
            client: "idle-keep".into(),
        },
        DEFAULT_MAX_FRAME,
    )
    .unwrap();
    input.flush().unwrap();
    let reply: Response = read_message(&mut output, DEFAULT_MAX_FRAME)
        .unwrap()
        .expect("要有握手回應");
    assert!(
        matches!(reply, Response::Ready { .. }),
        "握手失敗：{reply:?}"
    );
    child.stdin = Some(input);
    output
}

fn send(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
    request: Request,
) -> Response {
    let input = child.stdin.as_mut().expect("stdin");
    write_message(input, &request, DEFAULT_MAX_FRAME).unwrap();
    input.flush().unwrap();
    read_message(output, DEFAULT_MAX_FRAME)
        .unwrap()
        .expect("要有回應")
}

fn type_keys(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>, text: &str) {
    for ch in text.chars() {
        let reply = send(
            child,
            output,
            Request::Key {
                key: Key::char(ch, false),
            },
        );
        assert!(
            matches!(reply, Response::State { .. }),
            "按鍵 {ch:?} 要回 State：{reply:?}"
        );
    }
}

fn key(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
    code: KeyCode,
) -> Response {
    send(
        child,
        output,
        Request::Key {
            key: Key::new(code, None, false),
        },
    )
}

fn idle(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>) -> Response {
    send(child, output, Request::Idle { session: 0 })
}

fn state(reply: Response) -> (String, Option<bool>) {
    let Response::State {
        preedit, handled, ..
    } = reply
    else {
        panic!("應收到 State，得到 {reply:?}");
    };
    (preedit, handled)
}

fn shutdown(mut child: Child) {
    if let Some(input) = child.stdin.as_mut() {
        write_message(input, &Request::Shutdown, DEFAULT_MAX_FRAME).unwrap();
        input.flush().unwrap();
    }
    drop(child.stdin.take());
    let status = child.wait().expect("等待引擎結束");
    assert!(status.success(), "引擎應正常結束：{status}");
}

fn kyouhaii_idle_keeps_composition(neural: &str) {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(neural, &root.into_os_string());
    let mut output = hello(&mut child);
    type_keys(&mut child, &mut output, "kyouhaii");
    let (preedit, _) = state(idle(&mut child, &mut output));
    assert_eq!(
        preedit, "今日はいい",
        "neural {neural} 的 idle 不得清空組字"
    );
    shutdown(child);
}

/// 停頓重繪後，非空組字仍是原本的內容（neural on）。
#[test]
fn idle_keeps_composition_neural_on() {
    kyouhaii_idle_keeps_composition("on");
}

/// 停頓重繪後，非空組字仍是原本的內容（neural off，不得退化）。
#[test]
fn idle_keeps_composition_neural_off() {
    kyouhaii_idle_keeps_composition("off");
}

/// 選字後再輸入かな，停頓不得清空整段組字。
#[test]
fn idle_keeps_composition_after_select() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn("on", &root.into_os_string());
    let mut output = hello(&mut child);
    type_keys(&mut child, &mut output, "watashi");
    // ↓↓↓ 走到「わたし」候選，Enter 套用並關窗。
    for _ in 0..3 {
        assert!(matches!(
            key(&mut child, &mut output, KeyCode::Down),
            Response::State { .. }
        ));
    }
    let (selected, _) = state(key(&mut child, &mut output, KeyCode::Enter));
    assert_eq!(selected, "わたし", "選字後畫面");
    type_keys(&mut child, &mut output, "kana");
    let (preedit, _) = state(idle(&mut child, &mut output));
    assert_eq!(preedit, "わたしかな", "選字後的 idle 不得清空組字");
    shutdown(child);
}

/// 組字中的 Enter 必須有處理：第一次是提交，開著候選窗時是 handled=true。
#[test]
fn enter_with_composition_is_handled() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn("on", &root.into_os_string());
    let mut output = hello(&mut child);

    // 沒有候選窗：Enter 提交整段，回 Committed 而不是 State handled=false。
    type_keys(&mut child, &mut output, "kyouhaii");
    let reply = key(&mut child, &mut output, KeyCode::Enter);
    match reply {
        Response::Committed { text } => assert_eq!(text, "今日はいい"),
        Response::State { handled, .. } => {
            assert_eq!(handled, Some(true), "Enter 要明確標成已處理")
        }
        other => panic!("Enter 應提交或標成已處理，得到 {other:?}"),
    }

    // 候選窗開著：Enter 只套用候選，組字還在，必須 handled=true。
    type_keys(&mut child, &mut output, "kyouhaii");
    assert!(matches!(
        key(&mut child, &mut output, KeyCode::Down),
        Response::State { .. }
    ));
    let (preedit, handled) = state(key(&mut child, &mut output, KeyCode::Enter));
    assert_eq!(handled, Some(true), "候選窗開著時 Enter 不得放行");
    assert!(!preedit.is_empty(), "Enter 後組字要留著：{preedit:?}");
    shutdown(child);
}
