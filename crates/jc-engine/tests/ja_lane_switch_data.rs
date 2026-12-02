//! 送出日文組字後的下一個羅馬字按鍵，走真正的 `jc-engine` 子行程。
//!
//! `kyouhaiite` 送出後 `AsciiInput` 已清空；下一個 `n` 不能因為空白組字
//! 就被注音引擎當成 `ㄙ`。這裡用協定層重現，不直接呼叫 `Session::press`。
//! 需要 `JC_TESTDATA`；資料不存在時跳過。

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
            client: "ja-lane-switch".into(),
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

fn press(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
    code: KeyCode,
) -> Response {
    request(
        child,
        output,
        Request::Key {
            key: Key::new(code, None, false),
        },
    )
}

fn press_alt(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
    ch: char,
) -> Response {
    request(
        child,
        output,
        Request::Key {
            key: Key::char(ch, false).with_alt(),
        },
    )
}

fn type_text(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
    text: &str,
) -> String {
    let mut preedit = String::new();
    for ch in text.chars() {
        let reply = request(
            child,
            output,
            Request::Key {
                key: Key::char(ch, false),
            },
        );
        let Response::State { preedit: now, .. } = reply else {
            panic!("按鍵 {ch:?} 應回 State，得到 {reply:?}");
        };
        preedit = now;
    }
    preedit
}

fn commit_japanese(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
    keys: &str,
    want: &str,
) {
    assert_eq!(type_text(child, output, keys), want);
    let reply = press(child, output, KeyCode::Enter);
    let Response::Committed { text } = reply else {
        panic!("Enter 應送出 {want:?}，得到 {reply:?}");
    };
    assert_eq!(text, want);
}

fn idle(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>) -> Response {
    request(child, output, Request::Idle { session: 0 })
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

fn data() -> Option<std::path::PathBuf> {
    jc_testdata::root()
}

/// `kyouhaiite` 送出後按 `n`：留在日文 lane，完成 `ん`，不是注音 `ㄙ`。
#[test]
fn committed_japanese_keeps_romaji_lane() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    commit_japanese(&mut child, &mut out, "kyouhaiite", "今日はいいて");
    assert_eq!(type_text(&mut child, &mut out, "n"), "ん");
    assert_eq!(type_text(&mut child, &mut out, "a"), "な");
    shutdown(child, out);
}

/// 送出短かな `ん` 後再打 `n`：第二段仍留在日文，不回到注音。
#[test]
fn committed_short_kana_then_n_stays_japanese() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    commit_japanese(&mut child, &mut out, "kyouhaiite", "今日はいいて");
    assert_eq!(type_text(&mut child, &mut out, "n"), "ん");
    let reply = press(&mut child, &mut out, KeyCode::Enter);
    assert!(
        matches!(reply, Response::Committed { ref text } if text == "ん"),
        "Enter 應送出 ん，得到 {reply:?}"
    );
    assert_eq!(type_text(&mut child, &mut out, "n"), "ん");
    shutdown(child, out);
}

/// 送出日文後打孤立聲調鍵 `4`：grace 要在 `segments_press()` 前就清掉。
#[test]
fn committed_japanese_then_tone_digit_clears_grace() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    commit_japanese(&mut child, &mut out, "kyouhaiite", "今日はいいて");
    assert_eq!(type_text(&mut child, &mut out, "4"), "4");
    assert_eq!(type_text(&mut child, &mut out, "n"), "4ㄙ");
    shutdown(child, out);
}

/// 送出日文後 Idle：grace 不跨停頓，下一個 `n` 與 base 一樣走注音。
#[test]
fn committed_japanese_then_idle_clears_grace() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    commit_japanese(&mut child, &mut out, "kyouhaiite", "今日はいいて");
    let reply = idle(&mut child, &mut out);
    assert!(matches!(reply, Response::State { .. }), "Idle 應回 State");
    assert_eq!(type_text(&mut child, &mut out, "n"), "ㄙ");
    shutdown(child, out);
}

/// 送出日文後 Alt+n：引擎不進 `press()`，但 grace 仍要清掉。
#[test]
fn committed_japanese_then_alt_n_clears_grace() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    commit_japanese(&mut child, &mut out, "kyouhaiite", "今日はいいて");
    let reply = press_alt(&mut child, &mut out, 'n');
    let Response::State { handled, .. } = reply else {
        panic!("Alt+n 應回 State，得到 {reply:?}");
    };
    assert_eq!(handled, Some(false), "Alt+n 應交還外殼");
    assert_eq!(type_text(&mut child, &mut out, "n"), "ㄙ");
    shutdown(child, out);
}

/// 送出日文後再呼叫空 Commit：grace 不跨過沒有組字的 commit。
#[test]
fn committed_japanese_then_empty_commit_clears_grace() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    commit_japanese(&mut child, &mut out, "kyouhaiite", "今日はいいて");
    let reply = request(&mut child, &mut out, Request::Commit);
    let Response::Committed { text } = reply else {
        panic!("空 Commit 應回 Committed，得到 {reply:?}");
    };
    assert!(text.is_empty(), "空 Commit 不應送出文字：{text:?}");
    assert_eq!(type_text(&mut child, &mut out, "n"), "ㄙ");
    shutdown(child, out);
}

/// 漢字-only 的日文（`立花`）靠 segments 判定，送出後 `n` 仍是日文。
#[test]
fn committed_kanji_only_japanese_keeps_romaji_lane() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    commit_japanese(&mut child, &mut out, "tachibana", "立花");
    assert_eq!(type_text(&mut child, &mut out, "n"), "ん");
    shutdown(child, out);
}

/// 完整句 `kyouhaiitenki` 送出後也一樣，`n` 不會退回注音。
#[test]
fn committed_full_sentence_then_n_stays_japanese() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    commit_japanese(&mut child, &mut out, "kyouhaiitenki", "今日は良い天気");
    assert_eq!(type_text(&mut child, &mut out, "n"), "ん");
    shutdown(child, out);
}

/// 送出日文後仍可打注音：`ji3` 是 `我`，不是日文 `じ`。
#[test]
fn committed_japanese_does_not_break_zhuyin() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    commit_japanese(&mut child, &mut out, "kyouhaiite", "今日はいいて");
    assert_eq!(type_text(&mut child, &mut out, "ji3"), "我");
    shutdown(child, out);
}

/// 送出日文後仍可打英文：混打管線會用英文詞前綴判斷，不強制轉日文。
#[test]
fn committed_japanese_does_not_break_english() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    for word in ["hello", "this", "case", "hellp"] {
        commit_japanese(&mut child, &mut out, "kyouhaiite", "今日はいいて");
        assert_eq!(type_text(&mut child, &mut out, word), word);
        let reply = press(&mut child, &mut out, KeyCode::Enter);
        assert!(
            matches!(reply, Response::Committed { .. }),
            "送出英文 {word:?} 失敗：{reply:?}"
        );
    }
    shutdown(child, out);
}
