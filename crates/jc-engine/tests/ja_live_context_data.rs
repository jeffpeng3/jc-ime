//! R-11：日文 live 與 sentence 的跨句文脈對照。
//!
//! 每個案例都用真正的 `jc-engine` 子行程跑兩次：一次 `ja_conversion=live`，
//! 一次 `ja_conversion=sentence`，其餘設定完全相同。比較的是停頓轉換後的
//! 畫面，而不是逐鍵預覽；live 仍會鎖住已完成的前綴，逐鍵畫面本來就可能與
//! sentence 不同。
//!
//! 需要 `JC_TESTDATA`；資料不存在時跳過。神經轉換關閉，避免 60 ms 互動
//! 預算讓同一份資料在不同機器上時好時壞；左文是否真的送進解碼器的決定性
//! 驗證在 `jc-core` 的 `test_ja_live_sees_committed_left_context`。

use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use jc_core::{Key, KeyCode};
use jc_proto::message::{read_message, write_message};
use jc_proto::{Request, Response, DEFAULT_MAX_FRAME, PROTOCOL_VERSION};

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn settings(name: &str, live: bool, primary: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "jc-ja-live-context-{}-{}-{name}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("建立暫存設定目錄");
    let path = dir.join("settings.json");
    let conversion = if live { "live" } else { "sentence" };
    let mixed = if primary == "ja" {
        // 固定日文羅馬字路徑，避免 `hash` 之類的讀音先被英文詞表接走。
        r#","mixed_input":false"#
    } else {
        ""
    };
    std::fs::write(
        &path,
        format!(
            r#"{{"schema":2,"primary_language":"{primary}","ja_conversion":"{conversion}","ja_neural_mode":"off"{mixed}}}"#
        ),
    )
    .expect("寫入暫存設定");
    path
}

fn spawn(data: &Path, settings: &Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_jc-engine"))
        .arg("--data")
        .arg(data)
        .arg("--settings")
        .arg(settings)
        .arg("--neural")
        .arg("off")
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
            client: "ja-live-context".into(),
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

fn type_text(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>, text: &str) {
    for ch in text.chars() {
        press(child, output, KeyCode::Char(ch));
    }
}

fn idle(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>) -> Response {
    request(child, output, Request::Idle { session: 0 })
}

fn preedit(response: Response) -> String {
    match response {
        Response::State { preedit, .. } => preedit,
        other => panic!("Snapshot 應回 State，得到 {other:?}"),
    }
}

fn shutdown(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// 跑一個案例；`steps` 是依序送出的動作，最後再送一次 Idle 取得停頓後的畫面。
fn run(data: &Path, live: bool, primary: &str, steps: &[&str]) -> String {
    let settings = settings(if live { "live" } else { "sentence" }, live, primary);
    let mut child = spawn(data, &settings);
    let mut output = hello(&mut child);
    for step in steps {
        match *step {
            "<enter>" => {
                press(&mut child, &mut output, KeyCode::Enter);
            }
            "<idle>" => {
                idle(&mut child, &mut output);
            }
            text => type_text(&mut child, &mut output, text),
        }
    }
    let shown = idle(&mut child, &mut output);
    let preedit = preedit(shown);
    shutdown(child);
    preedit
}

/// 四組都要求 live 與 sentence 在停頓後得到同一個畫面。
fn assert_live_matches_sentence(data: &Path, primary: &str, steps: &[&str]) -> String {
    let live = run(data, true, primary, steps);
    let sentence = run(data, false, primary, steps);
    assert_eq!(live, sentence, "live 與 sentence 停頓後不一致：{steps:?}");
    live
}

#[test]
fn live_matches_sentence_for_hashi_after_committed_japanese_and_at_sentence_start() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    // 句首：沒有左文。
    let start = assert_live_matches_sentence(&root, "ja", &["hashi", "<idle>"]);
    assert!(!start.is_empty(), "句首はし 不該是空字串");

    // `hashiwo` 的出貨統計首選是「橋を」，不是「箸を」；這組只驗 live 與
    // sentence 在已送出日文後停頓畫面一致。真正的「箸を」左文證明在 jc-core
    // 的 `test_ja_live_sees_committed_left_context`（自訂 reranker）。
    let after =
        assert_live_matches_sentence(&root, "ja", &["hashiwo", "<enter>", "hashi", "<idle>"]);
    assert_eq!(after, start, "はし 的統計首選在兩種文脈下應相同");
}

#[test]
fn live_matches_sentence_after_committed_japanese() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let shown =
        assert_live_matches_sentence(&root, "ja", &["watashi", "<enter>", "matsu", "<idle>"]);
    assert_eq!(shown, "待つ", "已送出日文後接新讀音要正常轉換");
}

#[test]
fn live_matches_sentence_across_committed_sentences() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let shown = assert_live_matches_sentence(
        &root,
        "ja",
        &[
            "kyouhahare",
            "<enter>",
            "ashita",
            "<enter>",
            "matsu",
            "<idle>",
        ],
    );
    assert_eq!(shown, "待つ", "跨句 commit 後接續要正常轉換");
}

#[test]
fn live_matches_sentence_after_zhuyin_and_japanese_mix() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    // 注音「你好」→ commit → 日文「今日はいい天気」→ commit → 新讀音。
    let shown = assert_live_matches_sentence(
        &root,
        "zh",
        &[
            "su3cl3",
            "<enter>",
            "kyouhaiitenki",
            "<enter>",
            "matsu",
            "<idle>",
        ],
    );
    assert_eq!(shown, "待つ", "注音與日文混打後要正常轉換");
}
