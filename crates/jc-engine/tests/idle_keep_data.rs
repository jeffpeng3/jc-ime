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

/// 送原始 JSON，用來模擬舊外殼的欄位（`japanese` 不再由 `Request` 序列化）。
fn send_raw(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
    request: &serde_json::Value,
) -> Response {
    let input = child.stdin.as_mut().expect("stdin");
    write_message(input, request, DEFAULT_MAX_FRAME).unwrap();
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

fn type_text(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
    text: &str,
) -> String {
    let mut preedit = String::new();
    for ch in text.chars() {
        let (now, _) = state(send(
            child,
            output,
            Request::Key {
                key: Key::char(ch, false),
            },
        ));
        preedit = now;
    }
    preedit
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

/// `t`、`e` 之後各插入一次停頓重繪：整句仍接得起來，不被切段。
fn paused_idle_keeps_sentence(neural: &str) {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(neural, &root.into_os_string());
    let mut output = hello(&mut child);
    let mut preedit = String::new();
    for ch in "kyouhaiitenki".chars() {
        let (now, _) = state(send(
            &mut child,
            &mut output,
            Request::Key {
                key: Key::char(ch, false),
            },
        ));
        preedit = now;
        if matches!(ch, 't' | 'e') {
            let (after_idle, _) = state(idle(&mut child, &mut output));
            assert!(
                after_idle.contains("今日はいい"),
                "neural {neural}：停頓後不得切掉前面的 {preedit:?}，得到 {after_idle:?}"
            );
            assert!(
                !after_idle.contains('ㄜ'),
                "neural {neural}：停頓後不得退回注音：{after_idle:?}"
            );
            preedit = after_idle;
        }
    }
    assert!(
        preedit.contains("今日は") && preedit.contains("天気") && !preedit.contains('ㄜ'),
        "neural {neural}：整句要接得起來：{preedit:?}"
    );
    match key(&mut child, &mut output, KeyCode::Enter) {
        Response::Committed { text } => assert!(
            text.contains("今日は") && text.contains("天気"),
            "neural {neural}：Enter 要送出完整句子：{text:?}"
        ),
        Response::State { handled, .. } => {
            assert_eq!(handled, Some(true), "組字中的 Enter 要標成已處理")
        }
        other => panic!("Enter 應提交或標成已處理，得到 {other:?}"),
    }
    shutdown(child);
}

#[test]
fn paused_idle_keeps_sentence_neural_on() {
    paused_idle_keeps_sentence("on");
}

#[test]
fn paused_idle_keeps_sentence_neural_off() {
    paused_idle_keeps_sentence("off");
}

/// 重連後用 restore 重建：preedit 保留，ja lane 仍回日文而不是注音。
#[test]
fn restore_keeps_japanese_lane() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn("on", &root.into_os_string());
    let mut output = hello(&mut child);

    let reply = send(
        &mut child,
        &mut output,
        Request::Restore {
            preedit: "今日はいい".into(),
            lane: "ja".into(),
            japanese: None,
        },
    );
    let (preedit, _) = state(reply);
    assert_eq!(preedit, "今日はいい", "restore 要保留畫面");

    let preedit = type_text(&mut child, &mut output, "ka");
    assert_eq!(preedit, "今日はいいか", "ja lane 要接上，不是 ㄜ");

    // 空白 session 重來一次：不帶 ja lane 時 k 仍是注音，證明上面不是巧合。
    let reply = send(
        &mut child,
        &mut output,
        Request::Restore {
            preedit: String::new(),
            lane: "zh".into(),
            japanese: None,
        },
    );
    let (preedit, _) = state(reply);
    assert!(preedit.is_empty());
    let preedit = type_text(&mut child, &mut output, "k");
    assert_eq!(preedit, "ㄜ", "沒有 ja lane 時回到預設注音");
    shutdown(child);
}

/// mixed lane 的 CJK＋ASCII preedit 要原樣保留，後續 ASCII 也接字面。
#[test]
fn restore_keeps_mixed_literal_ascii() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn("on", &root.into_os_string());
    let mut output = hello(&mut child);

    for (preedit, key, expected) in [("你k", "a", "你ka"), ("a你b", "k", "a你bk")] {
        let reply = send(
            &mut child,
            &mut output,
            Request::Restore {
                preedit: preedit.into(),
                lane: "mixed".into(),
                japanese: None,
            },
        );
        let (restored, _) = state(reply);
        assert_eq!(restored, preedit, "restore 不得改字");
        let typed = type_text(&mut child, &mut output, key);
        assert_eq!(typed, expected, "restore 後的 ASCII 要接字面");
    }

    let reply = send(
        &mut child,
        &mut output,
        Request::Restore {
            preedit: "今日はいいk".into(),
            lane: "mixed".into(),
            japanese: None,
        },
    );
    let (restored, _) = state(reply);
    assert_eq!(restored, "今日はいいk", "日文加 ASCII 尾巴不得被重解");
    shutdown(child);
}

/// mixed restore 之後的聲調鍵與空白要照字面處理，不能跑到最前面。
#[test]
fn restore_mixed_tone_and_space_are_literal() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn("on", &root.into_os_string());
    let mut output = hello(&mut child);

    let restore = |child: &mut Child, output: &mut BufReader<std::process::ChildStdout>| {
        let reply = send(
            child,
            output,
            Request::Restore {
                preedit: "你k".into(),
                lane: "mixed".into(),
                japanese: None,
            },
        );
        let (preedit, _) = state(reply);
        assert_eq!(preedit, "你k");
    };

    restore(&mut child, &mut output);
    let typed = type_text(&mut child, &mut output, "3");
    assert_eq!(typed, "你k3", "聲調鍵要接字面，不能變前綴");
    restore(&mut child, &mut output);
    let typed = type_text(&mut child, &mut output, "ji3");
    assert_eq!(typed, "你kji3", "字母與聲調鍵都要接字面");

    restore(&mut child, &mut output);
    let reply = key(&mut child, &mut output, KeyCode::Space);
    let Response::Committed { text } = reply else {
        panic!("空白要結束組字並提交，得到 {reply:?}");
    };
    assert_eq!(text, "你k", "提交不得含前導空白");
    shutdown(child);
}

/// 舊外殼只送 `japanese: true` 時要當成 ja lane，日文才不會掉回注音。
#[test]
fn restore_legacy_japanese_field_keeps_ja_lane() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn("on", &root.into_os_string());
    let mut output = hello(&mut child);

    let reply = send_raw(
        &mut child,
        &mut output,
        &serde_json::json!({
            "op": "restore",
            "preedit": "今日はいい",
            "japanese": true,
        }),
    );
    let (preedit, _) = state(reply);
    assert_eq!(preedit, "今日はいい");
    let preedit = type_text(&mut child, &mut output, "ka");
    assert_eq!(preedit, "今日はいいか", "舊 japanese=true 要映射成 ja lane");
    shutdown(child);
}

/// 英文 preedit restore 後要繼續英文字面，不能掉進注音 lane。
#[test]
fn restore_keeps_english_lane() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn("on", &root.into_os_string());
    let mut output = hello(&mut child);

    let reply = send(
        &mut child,
        &mut output,
        Request::Restore {
            preedit: "hello".into(),
            lane: "en".into(),
            japanese: None,
        },
    );
    let (preedit, _) = state(reply);
    assert_eq!(preedit, "hello", "restore 要保留英文畫面");
    let preedit = type_text(&mut child, &mut output, "k");
    assert_eq!(preedit, "hellok", "英文 lane 要接英文字面，不是 helloㄜ");
    shutdown(child);
}
