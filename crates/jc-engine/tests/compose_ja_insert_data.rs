//! 日文組字的中間插入與刪除，走真正的 `jc-engine` 子行程。
//!
//! 全部經過 TSF 外殼等價的協定路徑，不是只呼叫 `Session::press`。需要
//! `JC_TESTDATA`；資料不存在時跳過。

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
            client: "compose-ja-insert".into(),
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

fn state(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>) -> Response {
    request(child, output, Request::Snapshot)
}

fn preedit(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>) -> String {
    match state(child, output) {
        Response::State { preedit, .. } => preedit,
        other => panic!("Snapshot 應回 State，得到 {other:?}"),
    }
}

fn cursor(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>) -> usize {
    match state(child, output) {
        Response::State { cursor_rune, .. } => cursor_rune,
        other => panic!("Snapshot 應回 State，得到 {other:?}"),
    }
}

fn candidates(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>) -> Vec<String> {
    match state(child, output) {
        Response::State { candidates, .. } => candidates,
        other => panic!("Snapshot 應回 State，得到 {other:?}"),
    }
}

fn type_text(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
    text: &str,
) -> String {
    let mut preedit = String::new();
    for ch in text.chars() {
        let reply = key(child, output, Key::char(ch, false));
        let Response::State { preedit: now, .. } = reply else {
            panic!("按鍵 {ch:?} 應回 State，得到 {reply:?}");
        };
        preedit = now;
    }
    preedit
}

fn select(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
    index: usize,
) -> Response {
    request(child, output, Request::Select { index })
}

fn select_surface(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
    surface: &str,
) -> usize {
    let list = candidates(child, output);
    let index = list
        .iter()
        .position(|text| text == surface)
        .unwrap_or_else(|| panic!("候選缺 {surface}：{list:?}"));
    select(child, output, index);
    index
}

fn idle(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>) -> Response {
    request(child, output, Request::Idle { session: 0 })
}

fn left(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>, times: usize) {
    for _ in 0..times {
        press(child, output, KeyCode::ArrowLeft);
    }
}

fn backspace(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>) -> Response {
    press(child, output, KeyCode::Backspace)
}

fn shutdown(mut child: Child, mut output: BufReader<std::process::ChildStdout>) {
    if let Some(input) = child.stdin.as_mut() {
        let _ = write_message(input, &Request::Shutdown, DEFAULT_MAX_FRAME);
        let _ = input.flush();
        // Shutdown 也會回一份快照；沒讀掉會把管線塞滿。
        let _ = read_message::<_, Response>(&mut output, DEFAULT_MAX_FRAME);
    }
    drop(child.stdin.take());
    let _ = child.wait();
}

fn data() -> Option<std::path::PathBuf> {
    jc_testdata::root()
}

/// `きょうはいい天気` 停頓後是 5 個 unit：今日／は／良／い／天気。
fn today(root: &std::path::Path) -> (Child, BufReader<std::process::ChildStdout>) {
    let mut child = spawn(root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "kyouhaiitenki");
    idle(&mut child, &mut out);
    assert_eq!(preedit(&mut child, &mut out), "今日は良い天気");
    assert_eq!(cursor(&mut child, &mut out), 7);
    (child, out)
}

fn assert_state(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
    want_preedit: &str,
    want_cursor: usize,
) {
    assert_eq!(preedit(child, output), want_preedit);
    assert_eq!(cursor(child, output), want_cursor);
}

/// 中間插入 `ka`：游標在 1/3、1/2、尾端前 1 都要就地插入。
#[test]
fn middle_insert_ka_at_third_half_and_tail() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let (mut child, mut out) = today(&root);
    left(&mut child, &mut out, 4);
    assert_eq!(cursor(&mut child, &mut out), 2, "停在 今日 之後");
    type_text(&mut child, &mut out, "ka");
    assert_state(&mut child, &mut out, "今日かは良い天気", 3);
    shutdown(child, out);

    let (mut child, mut out) = today(&root);
    left(&mut child, &mut out, 3);
    assert_eq!(cursor(&mut child, &mut out), 3, "停在 良 之前");
    type_text(&mut child, &mut out, "ka");
    assert_state(&mut child, &mut out, "今日はか良い天気", 4);
    shutdown(child, out);

    let (mut child, mut out) = today(&root);
    left(&mut child, &mut out, 1);
    assert_eq!(cursor(&mut child, &mut out), 5, "停在 天気 之前");
    type_text(&mut child, &mut out, "ka");
    assert_state(&mut child, &mut out, "今日は良いか天気", 6);
    shutdown(child, out);
}

/// 中間插入後 Backspace：只刪掉剛插入的かな，前後 unit 回到原樣。
#[test]
fn middle_insert_then_backspace_restores() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let (mut child, mut out) = today(&root);
    left(&mut child, &mut out, 1);
    type_text(&mut child, &mut out, "ka");
    assert_state(&mut child, &mut out, "今日は良いか天気", 6);

    let reply = backspace(&mut child, &mut out);
    let Response::State {
        preedit,
        cursor_rune,
        ..
    } = reply
    else {
        panic!("Backspace 應回 State，得到 {reply:?}");
    };
    assert_eq!(preedit, "今日は良い天気");
    assert_eq!(cursor_rune, 5, "游標回到插入點");
    shutdown(child, out);
}

/// 中間插入未完成的 `k`／`ky`：字面就地顯示，完成後變成一個拗音 unit。
#[test]
fn middle_insert_unfinished_keys() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let (mut child, mut out) = today(&root);
    left(&mut child, &mut out, 1);
    type_text(&mut child, &mut out, "k");
    assert_state(&mut child, &mut out, "今日は良いk天気", 6);
    type_text(&mut child, &mut out, "y");
    assert_state(&mut child, &mut out, "今日は良いky天気", 7);
    type_text(&mut child, &mut out, "a");
    assert_state(&mut child, &mut out, "今日は良いきゃ天気", 7);
    shutdown(child, out);

    // 未完成前綴一次只刪一個按鍵。
    let (mut child, mut out) = today(&root);
    left(&mut child, &mut out, 1);
    type_text(&mut child, &mut out, "ky");
    assert_state(&mut child, &mut out, "今日は良いky天気", 7);
    backspace(&mut child, &mut out);
    assert_state(&mut child, &mut out, "今日は良いk天気", 6);
    backspace(&mut child, &mut out);
    assert_state(&mut child, &mut out, "今日は良い天気", 5);
    shutdown(child, out);
}

/// 中間刪除 は 之後繼續打字：新かな留在刪除的位置，後面的 unit 不動。
#[test]
fn middle_delete_then_continue_typing() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let (mut child, mut out) = today(&root);
    left(&mut child, &mut out, 3);
    assert_eq!(cursor(&mut child, &mut out), 3, "停在 良 之前");

    backspace(&mut child, &mut out);
    assert_state(&mut child, &mut out, "今日良い天気", 2);

    type_text(&mut child, &mut out, "ka");
    assert_state(&mut child, &mut out, "今日か良い天気", 3);
    shutdown(child, out);
}

/// 刪到空再重打：清掉整段組字，重新輸入得到同一段結果。
#[test]
fn delete_to_empty_then_retype() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    let first = type_text(&mut child, &mut out, "wata");
    assert!(!first.is_empty());

    backspace(&mut child, &mut out);
    backspace(&mut child, &mut out);
    assert_eq!(preedit(&mut child, &mut out), "");
    assert_eq!(cursor(&mut child, &mut out), 0);

    let second = type_text(&mut child, &mut out, "wata");
    assert_eq!(second, first, "重打要重新組字");
    shutdown(child, out);
}

/// `わtaし` 選回 `た` 後再移到中間插入：左側 わ 與右側 し 都保留。
#[test]
fn split_literal_back_to_kana_then_middle_insert() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "watashi");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "わたし");
    assert_eq!(preedit(&mut child, &mut out), "わたし");

    // 把 た 選回原始按鍵，畫面成為 わtaし。
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "ta");
    assert_eq!(preedit(&mut child, &mut out), "わtaし");

    // 再把 t 這一格選回 た，左右鄰居不變。
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "た");
    assert_eq!(preedit(&mut child, &mut out), "わたし");

    // 游標移到 わ 與 た 之間，插入 ka。
    for _ in 0..12 {
        press(&mut child, &mut out, KeyCode::ArrowLeft);
    }
    assert_eq!(cursor(&mut child, &mut out), 0);
    press(&mut child, &mut out, KeyCode::ArrowRight);
    assert_eq!(cursor(&mut child, &mut out), 1);

    type_text(&mut child, &mut out, "ka");
    assert_state(&mut child, &mut out, "わかたし", 2);
    shutdown(child, out);
}
