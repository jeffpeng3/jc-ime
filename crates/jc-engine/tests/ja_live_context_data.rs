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
//!
//! 子行程由共用 harness 常駐：`primary_language × ja_conversion` 四種設定各
//! 啟動一次，每個案例開自己的 session、結束 `Close`。

mod support;

use std::path::Path;
use std::sync::OnceLock;

use support::engine::{EngineConfig, EngineHandle, Session};

use jc_core::KeyCode;
use jc_proto::Response;

static JA_LIVE: OnceLock<EngineHandle> = OnceLock::new();
static JA_SENTENCE: OnceLock<EngineHandle> = OnceLock::new();
static ZH_LIVE: OnceLock<EngineHandle> = OnceLock::new();
static ZH_SENTENCE: OnceLock<EngineHandle> = OnceLock::new();

/// 依 `primary` 與 `live` 選常駐引擎；四種設定各啟動一次。
fn engine_for(root: &Path, live: bool, primary: &str) -> &'static EngineHandle {
    // 固定日文羅馬字路徑，避免 `hash` 之類的讀音先被英文詞表接走。
    let mixed = if primary == "ja" {
        r#","mixed_input":false"#
    } else {
        ""
    };
    let conversion = if live { "live" } else { "sentence" };
    let json = format!(
        r#"{{"schema":2,"primary_language":"{primary}","ja_conversion":"{conversion}","ja_neural_mode":"off"{mixed}}}"#
    );
    let cell = match (primary, live) {
        ("ja", true) => &JA_LIVE,
        ("ja", false) => &JA_SENTENCE,
        ("zh", true) => &ZH_LIVE,
        ("zh", false) => &ZH_SENTENCE,
        _ => panic!("未預期的 primary_language {primary}"),
    };
    cell.get_or_init(|| {
        EngineHandle::spawn(
            &EngineConfig::data(root)
                .with_settings(&json)
                .with_neural("off")
                .with_tag(&format!("{primary}-{conversion}")),
        )
    })
}

fn type_text(session: &mut Session, text: &str) {
    for ch in text.chars() {
        session.press(KeyCode::Char(ch));
    }
}

fn preedit(response: Response) -> String {
    match response {
        Response::State { preedit, .. } => preedit,
        other => panic!("Snapshot 應回 State，得到 {other:?}"),
    }
}

/// 跑一個案例；`steps` 是依序送出的動作，最後再送一次 Idle 取得停頓後的畫面。
fn run(root: &Path, live: bool, primary: &str, steps: &[&str]) -> String {
    let mut session = engine_for(root, live, primary).session();
    for step in steps {
        match *step {
            "<enter>" => {
                session.press(KeyCode::Enter);
            }
            "<idle>" => {
                session.idle();
            }
            text => type_text(&mut session, text),
        }
    }
    let shown = session.idle();
    preedit(shown)
}

/// 四組都要求 live 與 sentence 在停頓後得到同一個畫面。
fn assert_live_matches_sentence(root: &Path, primary: &str, steps: &[&str]) -> String {
    let live = run(root, true, primary, steps);
    let sentence = run(root, false, primary, steps);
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
