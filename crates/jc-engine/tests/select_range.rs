//! 2.4 Select：直接選字只送出候選涵蓋的 unit range。
//!
//! 走真正的 `jc-engine` 子行程（TSF 外殼的等價路徑）：`Committed` 的
//! `text` 只有被選的音節，`post_state.preedit` 是剩下的組字。需要
//! `JC_TESTDATA`；資料不存在時跳過。

use std::io::{BufReader, Write};
use std::process::{Child, Command, Stdio};

use jc_core::{Key, KeyCode};
use jc_proto::message::{read_message, write_message};
use jc_proto::{Request, Response, DEFAULT_MAX_FRAME, PROTOCOL_VERSION};
use jc_testdata::token::EngineToken;

mod support;

fn data() -> Option<std::path::PathBuf> {
    jc_testdata::root()
}

fn spawn(root: &std::path::Path) -> (Child, EngineToken) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_jc-engine"));
    command
        .args(["--data", &root.to_string_lossy()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    support::engine::spawn_engine(&mut command)
}

fn hello(child: &mut Child) -> BufReader<std::process::ChildStdout> {
    let mut input = child.stdin.take().expect("stdin");
    let mut output = BufReader::new(child.stdout.take().expect("stdout"));
    write_message(
        &mut input,
        &Request::Hello {
            protocol: PROTOCOL_VERSION,
            client: "select-range".into(),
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

fn request(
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

fn key(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>, key: Key) -> Response {
    request(child, output, Request::Key { key })
}

fn select(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
    index: usize,
) -> Response {
    request(child, output, Request::Select { index })
}

fn state(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>) -> Response {
    request(child, output, Request::Snapshot)
}

fn type_text(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>, text: &str) {
    for ch in text.chars() {
        key(child, output, Key::char(ch, false));
    }
}

fn shutdown(mut child: Child, mut output: BufReader<std::process::ChildStdout>) {
    if let Some(input) = child.stdin.as_mut() {
        let _ = write_message(input, &Request::Shutdown, DEFAULT_MAX_FRAME);
        let _ = input.flush();
        let _ = read_message::<_, Response>(&mut output, DEFAULT_MAX_FRAME);
    }
    drop(child.stdin.take());
    let _ = child.wait();
}

fn state_fields(response: &Response) -> (&str, &str) {
    let Response::State {
        committed, preedit, ..
    } = response
    else {
        panic!("預期 State，得到 {response:?}");
    };
    (committed.as_str(), preedit.as_str())
}

/// `;528 <space> <select:2>` 只送出「躂」，前面已完成組字的 `;ㄓ` 留在
/// preedit；下一個 `9` 仍建立新的注音組字，不被待提交結果吃掉。
#[test]
fn select_commits_only_the_candidate_range() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let (mut child, _token) = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, ";528");
    key(&mut child, &mut out, Key::new(KeyCode::Space, None, false));
    let list = match state(&mut child, &mut out) {
        Response::State { candidates, .. } => candidates,
        other => panic!("Snapshot 應回 State，得到 {other:?}"),
    };
    assert_eq!(list[2], "躂", "第三項要是躂：{list:?}");

    let response = select(&mut child, &mut out, 2);
    let Response::Committed { text, post_state } = &response else {
        panic!("Select 要回 Committed，得到 {response:?}");
    };
    assert_eq!(text, "躂", "只送出被選的音節");
    let Some(post_state) = post_state else {
        panic!("v5 的 Committed 一定要帶 post_state");
    };
    let (committed, preedit) = state_fields(post_state.as_ref());
    assert_eq!(committed, "躂", "post_state 要帶送出的文字");
    assert_eq!(
        preedit, ";ㄓ",
        "其他已完成的組字留在 preedit，不能被一起送出"
    );

    // 下一個按鍵不能被殘留的待提交結果吃掉。
    let reply = key(&mut child, &mut out, Key::char('9', false));
    let (committed, preedit) = state_fields(&reply);
    assert_eq!(committed, "", "一般按鍵沒有送出文字");
    assert_eq!(preedit, ";ㄓㄞ", "9 要接在新的注音組字，不被吃掉");
    let Response::State { handled, .. } = &reply else {
        panic!("select 後按 9 應回 State，得到 {reply:?}");
    };
    assert_eq!(*handled, Some(true), "9 要明確標成 handled");
    shutdown(child, out);
}

/// 單一音節組字選字：整段送出，與原本行為相同。
#[test]
fn select_single_syllable_commits_it() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let (mut child, _token) = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "su3");
    let response = select(&mut child, &mut out, 0);
    let Response::Committed { text, post_state } = &response else {
        panic!("Select 要回 Committed，得到 {response:?}");
    };
    let Some(post_state) = post_state else {
        panic!("v5 的 Committed 一定要帶 post_state");
    };
    let (committed, preedit) = state_fields(post_state.as_ref());
    assert!(!text.is_empty(), "單一音節要送出該音節");
    assert_eq!(committed, text.as_str());
    assert_eq!(preedit, "", "單一音節送出後組字清空");
    shutdown(child, out);
}
