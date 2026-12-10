//! R-11：日文 live 與 sentence 的跨句文脈對照。
//!
//! 每個案例都用真正的 `ht-engine` 子行程跑兩次：一次 `ja_conversion=live`，
//! 一次 `ja_conversion=sentence`，其餘設定完全相同。比較的是停頓轉換後的
//! 畫面，而不是逐鍵預覽；live 仍會鎖住已完成的前綴，逐鍵畫面本來就可能與
//! sentence 不同。
//!
//! 需要 `HT_TESTDATA`；資料不存在時跳過。神經轉換關閉，避免 60 ms 互動
//! 預算讓同一份資料在不同機器上時好時壞；左文是否真的送進解碼器的決定性
//! 驗證在 `ht-core` 的 `test_ja_live_sees_committed_left_context`。
//!
//! Table-driven：原本 4 個測試函式合併成一個；子行程由共用 harness 常駐，
//! `primary_language × ja_conversion` 四種設定各啟動一次，每個案例開自己的
//! session、結束 `Close`。失敗訊息一律帶案例名（`case {name}`）。

mod support;

use std::path::Path;
use std::sync::OnceLock;

use support::engine::{EngineConfig, EngineHandle, Session};

use ht_core::KeyCode;
use ht_proto::Response;

static JA_LIVE: OnceLock<EngineHandle> = OnceLock::new();
static JA_SENTENCE: OnceLock<EngineHandle> = OnceLock::new();
static ZH_LIVE: OnceLock<EngineHandle> = OnceLock::new();
static ZH_SENTENCE: OnceLock<EngineHandle> = OnceLock::new();

/// 依 `primary` 與 `live` 選常駐引擎；四種設定各啟動一次。
fn engine_for(root: &Path, live: bool, primary: &str) -> &'static EngineHandle {
    // 固定日文羅馬字路徑，避免 `hashi` 之類的讀音先被英文詞表接走。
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

fn preedit(response: Response, case: &Case) -> String {
    match response {
        Response::State { preedit, .. } => preedit,
        other => panic!("case {}: Snapshot 應回 State，得到 {other:?}", case.name),
    }
}

/// 跑一個案例；`steps` 是依序送出的動作，最後再送一次 Idle 取得停頓後的畫面。
fn run(root: &Path, live: bool, primary: &str, steps: &[&str], case: &Case) -> String {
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
    preedit(shown, case)
}

/// 四組都要求 live 與 sentence 在停頓後得到同一個畫面。
fn assert_live_matches_sentence(root: &Path, primary: &str, steps: &[&str], case: &Case) -> String {
    let live = run(root, true, primary, steps, case);
    let sentence = run(root, false, primary, steps, case);
    assert_eq!(
        live, sentence,
        "case {}: live 與 sentence 停頓後不一致：{steps:?}",
        case.name
    );
    live
}

/// 一個案例：名稱＋`primary_language`＋步驟＋跑的動作。失敗訊息一律帶 `name`。
///
/// `steps` 給共用序列的案例；兩段序列的案例（hashi 對照）在自己的函式裡跑，
/// `steps` 留空。
struct Case {
    name: &'static str,
    primary: &'static str,
    steps: &'static [&'static str],
    run: fn(&Path, &Case),
}

/// 全部案例；每個案例自己開 live＋sentence 兩條 session。
const CASES: &[Case] = &[
    Case {
        name: "live_matches_sentence_for_hashi_after_committed_japanese_and_at_sentence_start",
        primary: "ja",
        steps: &[],
        run: live_matches_sentence_for_hashi_pair,
    },
    Case {
        name: "live_matches_sentence_after_committed_japanese",
        primary: "ja",
        steps: &["watashi", "<enter>", "matsu", "<idle>"],
        run: live_matches_sentence_after_committed_japanese,
    },
    Case {
        name: "live_matches_sentence_across_committed_sentences",
        primary: "ja",
        steps: &[
            "kyouhahare",
            "<enter>",
            "ashita",
            "<enter>",
            "matsu",
            "<idle>",
        ],
        run: live_matches_sentence_across_committed_sentences,
    },
    Case {
        name: "live_matches_sentence_after_zhuyin_and_japanese_mix",
        primary: "zh",
        steps: &[
            "su3cl3",
            "<enter>",
            "kyouhaiitenki",
            "<enter>",
            "matsu",
            "<idle>",
        ],
        run: live_matches_sentence_after_zhuyin_and_japanese_mix,
    },
];

/// 全部案例：四種設定各一個常駐引擎，案例之間以獨立 session 隔離。
#[test]
fn ja_live_context_data_cases() {
    let Some(root) = ht_testdata::root() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    for case in CASES {
        (case.run)(&root, case);
    }
}

/// 句首與已送出日文後各跑一次はし；兩次的統計首選必須相同。
///
/// 這個案例跑兩段序列，序列寫在函式裡（`steps` 欄位不適用）：
/// - 句首：沒有左文。
/// - `hashiwo` 的出貨統計首選是「橋を」，不是「箸を」；這組只驗 live 與
///   sentence 在已送出日文後停頓畫面一致。真正的「箸を」左文證明在 ht-core
///   的 `test_ja_live_sees_committed_left_context`（自訂 reranker）。
fn live_matches_sentence_for_hashi_pair(root: &Path, case: &Case) {
    // 句首：沒有左文。
    let start = assert_live_matches_sentence(root, case.primary, &["hashi", "<idle>"], case);
    assert!(
        !start.is_empty(),
        "case {}: 句首はし 不該是空字串",
        case.name
    );

    let after = assert_live_matches_sentence(
        root,
        case.primary,
        &["hashiwo", "<enter>", "hashi", "<idle>"],
        case,
    );
    assert_eq!(
        after, start,
        "case {}: はし 的統計首選在兩種文脈下應相同",
        case.name
    );
}

/// 已送出日文後接新讀音，live 與 sentence 都要正常轉換成「待つ」。
fn live_matches_sentence_after_committed_japanese(root: &Path, case: &Case) {
    let shown = assert_live_matches_sentence(root, case.primary, case.steps, case);
    assert_eq!(
        shown, "待つ",
        "case {}: 已送出日文後接新讀音要正常轉換",
        case.name
    );
}

/// 跨句 commit 後接續，live 與 sentence 都要正常轉換成「待つ」。
fn live_matches_sentence_across_committed_sentences(root: &Path, case: &Case) {
    let shown = assert_live_matches_sentence(root, case.primary, case.steps, case);
    assert_eq!(
        shown, "待つ",
        "case {}: 跨句 commit 後接續要正常轉換",
        case.name
    );
}

/// 注音「你好」→ commit → 日文「今日はいい天気」→ commit → 新讀音；
/// 注音與日文混打後要正常轉換成「待つ」。
fn live_matches_sentence_after_zhuyin_and_japanese_mix(root: &Path, case: &Case) {
    let shown = assert_live_matches_sentence(root, case.primary, case.steps, case);
    assert_eq!(
        shown, "待つ",
        "case {}: 注音與日文混打後要正常轉換",
        case.name
    );
}
