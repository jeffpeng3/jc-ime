//! 注音完成後接上的 raw 字元要能逐字刪掉，不能連帶刪到前面的注音。
//!
//! 全部走真正的 `jc-engine` 子行程（TSF 外殼的等價路徑），不是只呼叫
//! `Session::press`。需要 `JC_TESTDATA`；資料不存在時跳過。

use std::io::{BufReader, Write};
use std::process::{Child, Command, Stdio};

use jc_core::{Key, KeyCode};
use jc_proto::message::{read_message, write_message};
use jc_proto::{Request, Response, DEFAULT_MAX_FRAME, PROTOCOL_VERSION};

fn spawn(root: &std::path::Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_jc-engine"))
        .args(["--data", &root.to_string_lossy(), "--mode", "mixed"])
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
            client: "zh-tail-delete".into(),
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

fn press(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
    code: KeyCode,
) -> Response {
    key(child, output, Key::new(code, None, false))
}

fn type_text(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
    text: &str,
) -> String {
    let mut last = String::new();
    for ch in text.chars() {
        let reply = key(child, output, Key::char(ch, false));
        let Response::State { preedit, .. } = reply else {
            panic!("按鍵 {ch:?} 應回 State，得到 {reply:?}");
        };
        last = preedit;
    }
    last
}

fn backspace(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>) -> String {
    match press(child, output, KeyCode::Backspace) {
        Response::State { preedit, .. } => preedit,
        other => panic!("Backspace 應回 State，得到 {other:?}"),
    }
}

fn shutdown(mut child: Child, mut output: BufReader<std::process::ChildStdout>) {
    let input = child.stdin.as_mut().expect("stdin");
    let _ = write_message(input, &Request::Shutdown, DEFAULT_MAX_FRAME);
    let _ = input.flush();
    let _ = read_message::<_, Response>(&mut output, DEFAULT_MAX_FRAME);
    drop(child.stdin.take());
    let _ = child.wait();
}

fn run_tail_case(tail: &str, shown: &str) {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut output = hello(&mut child);

    assert_eq!(type_text(&mut child, &mut output, "5k4ek7"), "這個");
    assert_eq!(
        type_text(&mut child, &mut output, tail),
        format!("這個{shown}"),
        "raw 尾巴 {tail:?} 要接在注音後面"
    );

    // 一次 Backspace 只能刪掉尾巴那一個字元。
    assert_eq!(
        backspace(&mut child, &mut output),
        "這個",
        "Backspace 要刪掉尾巴 {tail:?}，不能動到前面的注音"
    );

    // 再按一次才開始刪注音；與 0.1.40 一致，一次一個音節。
    assert_eq!(
        backspace(&mut child, &mut output),
        "這",
        "刪完 raw 尾巴後，下一次 Backspace 才刪最後一個注音音節"
    );

    shutdown(child, output);
}

/// 重現原始症狀：`5k4ek7` → `這個`，`4` 卡在組字尾巴刪不掉。
#[test]
fn digit_after_zhuyin_is_deletable() {
    run_tail_case("4", "4");
}

/// 其他 raw 字元也要走同一條路徑。
#[test]
fn punctuation_after_zhuyin_is_deletable() {
    run_tail_case("!", "!");
    // `-` 在注音鍵盤是 ㄦ，刪除規則仍是一次一個未完成符號。
    run_tail_case("-", "ㄦ");
    run_tail_case(".", ".");
}

/// 空白本身與空白後接上的字元都要能刪。
#[test]
fn space_and_char_after_space_are_deletable() {
    run_tail_case(" ", " ");

    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut output = hello(&mut child);

    assert_eq!(type_text(&mut child, &mut output, "5k4ek7"), "這個");
    assert_eq!(type_text(&mut child, &mut output, " 4"), "這個 4");
    assert_eq!(
        backspace(&mut child, &mut output),
        "這個 ",
        "先刪空白後的字元"
    );
    assert_eq!(backspace(&mut child, &mut output), "這個", "再刪空白本身");
    assert_eq!(backspace(&mut child, &mut output), "這", "最後才刪注音");

    shutdown(child, output);
}
