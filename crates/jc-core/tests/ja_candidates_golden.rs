//! 日文統計候選的 golden 快照（`ja_live` 轉換之後的 N-best）。
//!
//! `candidate_golden` 的日文案例只在按完鍵時取候選，那一刻 `ja_live` 還是
//! 「逐鍵部分預覽」的 `convert=false`（deferred_sentence 的停頓期限還沒到），
//! 所以統計 N-best 根本沒進 fixture，改 `engine/ja_candidates.rs` 的統計組裝
//! 不會紅。這支測試補上那個缺口：
//!
//! * 逐鍵按完後再呼叫一次 [`Session::ja_live_idle`]（等同外殼停頓計時器到
//!   期），讓 `ja_live` 走整句轉換並 `publish(convert=true)`；
//! * 每個案例記錄按鍵序列、每一鍵之後的 preedit、候選（surface + cost，照
//!   順序）與 convert 狀態，最後再加一個 `<idle>` 步；
//! * `convert` 欄位是「統計 N-best 真的進了候選清單」的判定：候選清單裡至少
//!   有兩個詞典候選（`CandidateSource::Lexicon`）。`convert=false` 時清單只有
//!   「顯示字 + 原始羅馬字」兩個項目，其中只有一個是詞典候選；轉換之後統計
//!   N-best 一次補齊。`conversions` 另外記錄 [`Session::ja_live_stats`] 的
//!   累計轉換次數，讓 fixture 自己說明轉換器被呼叫了幾次。
//!
//! fixture 由 base（`main`）產生，head 必須逐位元相同；production 沒有改動，
//! 所以同一份資料根、同一份程式重跑會逐位元相同。`JC_BLESS=1` 重新產生：
//!
//! ```text
//! JC_BLESS=1 cargo nextest run -p jc-core --test ja_candidates_golden
//! cargo nextest run -p jc-core --test ja_candidates_golden
//! ```
//!
//! 資料（日文 pack）不存在時整支測試跳過，照既有 jc-core 測試的 pattern 走
//! `jc_testdata::report_missing`，不 panic。

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use jc_core::ja::decode::JaDecoder;
use jc_core::key::Key;
use jc_core::session::{Session, SessionConfig};
use jc_core::{CandidateSource, Mode};
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod support;

/// fixture 格式版號；欄位形狀改變時遞增。
const GOLDEN_VERSION: u32 = 1;

/// 候選數上限；與 `candidate_golden` 相同，等於一個直欄的選字量。
const MAX_CANDIDATES: usize = 10;

/// 停頓步的標籤；不是按鍵，而是 [`Session::ja_live_idle`]。
const IDLE_STEP: &str = "<idle>";

// ---------------------------------------------------------------------------
// fixture 結構
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Golden {
    version: u32,
    /// 產生這份 fixture 的 session 設定；設定一變，比對就會指出來。
    config: FixtureConfig,
    cases: Vec<Case>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct FixtureConfig {
    mode: String,
    max_candidates: usize,
    ja_pack: String,
    ja_particle_rewrite: bool,
    ja_only: bool,
    ja_live: bool,
    ja_neural: bool,
    learning: bool,
    /// `ja_live` 的時間預算；設 0 表示不檢查逾時，讓 fixture 不受負載影響。
    ja_live_budget_ms: u64,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Case {
    id: String,
    /// 逐鍵輸入的按鍵；最後一個固定是 `<idle>`。
    keys: Vec<String>,
    /// 每一鍵之後的狀態；`<idle>` 是最後一步。
    steps: Vec<Step>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Step {
    /// 這一鍵的標籤（字元本身或 `<idle>`）。
    key: String,
    preedit: String,
    /// [`Session::ja_live_stats`] 的累計轉換次數。
    conversions: usize,
    /// 統計 N-best 是否已進入候選清單（至少兩個詞典候選）。
    ///
    /// 這就是 `candidate_golden` 缺的 `convert=true` 證據：`false` 時候選只有
    /// 「顯示字 + 原始羅馬字」，`true` 時統計 N-best（含 cost）真的進了清單。
    convert: bool,
    candidates: Vec<CandidateRec>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct CandidateRec {
    surface: String,
    cost: i32,
}

// ---------------------------------------------------------------------------
// 案例
// ---------------------------------------------------------------------------

/// 收錄的案例；`keys` 是逐鍵輸入，測試最後自動補一個 `<idle>`。
///
/// * `watashi`：純假名轉成漢字（`私`）。
/// * `ki`：單一假名的短詞，停頓後補完。
/// * `texi-shatsu`：`Tシャツ`，跨語言詞典詞條。
/// * `o-eru`：`OL`，需要 `ja_only` 模式（混打會被英文 lane 搶走）。
/// * `kyouhaiitenkidesu`：多文節長句（`今日は良い天気です`），驗文節邊界。
fn cases() -> Vec<(String, String)> {
    [
        ("watashi", "watashi"),
        ("ki", "ki"),
        ("texi-shatsu", "texi-shatsu"),
        ("o-eru", "o-eru"),
        ("kyouhaiitenkidesu", "kyouhaiitenkidesu"),
    ]
    .iter()
    .map(|(id, keys)| ((*id).to_string(), (*keys).to_string()))
    .collect()
}

// ---------------------------------------------------------------------------
// session
// ---------------------------------------------------------------------------

/// 共用日文 decoder；整個 test binary 只解碼一次。
fn decoder() -> Option<Arc<JaDecoder>> {
    static CACHE: OnceLock<Option<Arc<JaDecoder>>> = OnceLock::new();
    CACHE
        .get_or_init(|| support::ja_decoder_copy().map(Arc::new))
        .clone()
}

fn fixture_config() -> FixtureConfig {
    FixtureConfig {
        mode: "ja_only".to_string(),
        max_candidates: MAX_CANDIDATES,
        ja_pack: support::JA_PACK.to_string(),
        ja_particle_rewrite: true,
        ja_only: true,
        ja_live: true,
        ja_neural: false,
        learning: true,
        ja_live_budget_ms: 0,
    }
}

fn new_session(decoder: &Arc<JaDecoder>) -> Session {
    let mut config = SessionConfig::new(Mode::Mixed);
    config.max_candidates = MAX_CANDIDATES;
    // `ja_only`：整段輸入都走日文 lane，`o-eru` 才不會被英文候選搶走。
    config.ja_only = true;
    config.ja = Some(Arc::clone(decoder));
    // 逐字変換開著；`deferred_sentence` 預設開啟，所以按鍵階段是
    // `convert=false` 的部分預覽，停頓（`ja_live_idle`）才整句轉換。
    config.ja_live.enabled = true;
    // 時間預算設 0：轉換不因負載超時退回 preview，fixture 才會逐位元穩定。
    config.ja_live.budget = Duration::ZERO;
    Session::new(config)
}

// ---------------------------------------------------------------------------
// 產生
// ---------------------------------------------------------------------------

/// 統計 N-best 是否已進入候選清單：至少兩個詞典候選。
fn convert_state(session: &Session) -> bool {
    session
        .candidates()
        .iter()
        .filter(|candidate| candidate.source == CandidateSource::Lexicon)
        .count()
        >= 2
}

fn record_step(session: &Session, key: &str) -> Step {
    Step {
        key: key.to_string(),
        preedit: session.preedit(),
        conversions: session
            .ja_live_stats()
            .map(|stats| stats.conversions)
            .unwrap_or(0),
        convert: convert_state(session),
        candidates: session
            .candidates()
            .iter()
            .map(|candidate| CandidateRec {
                surface: candidate.surface.clone(),
                cost: candidate.cost,
            })
            .collect(),
    }
}

fn generate_case(decoder: &Arc<JaDecoder>, id: &str, keys: &str) -> Case {
    let mut session = new_session(decoder);
    let mut key_labels = Vec::new();
    let mut steps = Vec::new();
    for ch in keys.chars() {
        session.press(Key::char(ch, false));
        key_labels.push(ch.to_string());
        steps.push(record_step(&session, &ch.to_string()));
    }
    // 停頓到期：整句轉換並 `publish(convert=true)`，統計 N-best 進候選。
    session.ja_live_idle();
    key_labels.push(IDLE_STEP.to_string());
    steps.push(record_step(&session, IDLE_STEP));
    Case {
        id: id.to_string(),
        keys: key_labels,
        steps,
    }
}

fn generate(decoder: &Arc<JaDecoder>) -> Golden {
    Golden {
        version: GOLDEN_VERSION,
        config: fixture_config(),
        cases: cases()
            .iter()
            .map(|(id, keys)| generate_case(decoder, id, keys))
            .collect(),
    }
}

// ---------------------------------------------------------------------------
// fixture 存取與比對
// ---------------------------------------------------------------------------

fn fixture_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("ja_candidates_golden.json")
}

fn blessed() -> bool {
    std::env::var_os("JC_BLESS").is_some()
}

fn write_fixture(golden: &Golden) {
    let path = fixture_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("建立 fixtures 目錄");
    }
    let mut json = serde_json::to_string_pretty(golden).expect("序列化 ja candidates golden");
    json.push('\n');
    std::fs::write(&path, json).expect("寫入 ja candidates golden");
    let steps: usize = golden.cases.iter().map(|case| case.steps.len()).sum();
    eprintln!(
        "已更新 ja candidates golden：{}（{} 個案例、{steps} 個步驟）",
        path.display(),
        golden.cases.len()
    );
}

fn load_fixture() -> &'static Golden {
    static CACHE: OnceLock<Golden> = OnceLock::new();
    CACHE.get_or_init(|| {
        let path = fixture_path();
        let raw = std::fs::read_to_string(&path).unwrap_or_else(|err| {
            panic!(
                "讀 ja candidates golden {} 失敗：{err}；用 JC_BLESS=1 重新產生",
                path.display()
            )
        });
        serde_json::from_str(&raw).expect("解析 ja candidates golden")
    })
}

/// 找第一個不同的位置；回傳人類可讀的路徑與兩邊的值。
fn first_difference(path: &str, want: &Value, got: &Value) -> Option<String> {
    match (want, got) {
        (Value::Object(want_map), Value::Object(got_map)) => {
            for (key, want_value) in want_map {
                let Some(got_value) = got_map.get(key) else {
                    return Some(format!("{path}.{key}：fixture 有，實際沒有"));
                };
                if let Some(diff) =
                    first_difference(&format!("{path}.{key}"), want_value, got_value)
                {
                    return Some(diff);
                }
            }
            for key in got_map.keys() {
                if !want_map.contains_key(key) {
                    return Some(format!("{path}.{key}：實際有，fixture 沒有"));
                }
            }
            None
        }
        (Value::Array(want_items), Value::Array(got_items)) => {
            if want_items.len() != got_items.len() {
                return Some(format!(
                    "{path}：長度 fixture {} ≠ 實際 {}（順序或數量改變）",
                    want_items.len(),
                    got_items.len()
                ));
            }
            for (index, (want_item, got_item)) in want_items.iter().zip(got_items).enumerate() {
                if let Some(diff) =
                    first_difference(&format!("{path}[{index}]"), want_item, got_item)
                {
                    return Some(diff);
                }
            }
            None
        }
        _ => (want != got).then(|| format!("{path}：fixture {want} ≠ 實際 {got}")),
    }
}

fn compare_case(want: &Case, got: &Case) {
    let want_value = serde_json::to_value(want).expect("序列化 fixture 案例");
    let got_value = serde_json::to_value(got).expect("序列化實際案例");
    if let Some(diff) = first_difference(&format!("cases[{}]", got.id), &want_value, &got_value) {
        panic!(
            "ja candidates golden 不一致：\n{diff}\n\n若這是刻意的行為變更，用 JC_BLESS=1 重新產生 fixture。"
        );
    }
}

fn run_compare() {
    if blessed() {
        return;
    }
    let Some(decoder) = decoder() else {
        jc_testdata::report_missing(&format!("缺少測試資料：{}", support::JA_PACK));
        return;
    };
    let golden = load_fixture();
    assert_eq!(
        golden.version, GOLDEN_VERSION,
        "ja candidates golden 版號不符，請用 JC_BLESS=1 重新產生"
    );
    assert_eq!(
        golden.config,
        fixture_config(),
        "session 設定與 fixture 不同；確認刻意的話用 JC_BLESS=1 重新產生"
    );
    let expected = cases();
    assert_eq!(
        golden.cases.len(),
        expected.len(),
        "fixture 案例數不符（預期 {}，實際 {}）；用 JC_BLESS=1 重新產生",
        expected.len(),
        golden.cases.len()
    );
    for ((id, keys), want) in expected.iter().zip(&golden.cases) {
        assert_eq!(&want.id, id, "fixture 案例順序不符；用 JC_BLESS=1 重新產生");
        compare_case(want, &generate_case(&decoder, id, keys));
    }
}

// ---------------------------------------------------------------------------
// 測試
// ---------------------------------------------------------------------------

/// `JC_BLESS=1` 時重新產生整份 fixture；平常跳過。
#[test]
fn test_bless_writes_fixture() {
    if !blessed() {
        return;
    }
    let Some(decoder) = decoder() else {
        jc_testdata::report_missing(&format!("缺少測試資料：{}", support::JA_PACK));
        return;
    };
    let golden = generate(&decoder);
    write_fixture(&golden);
}

/// 所有案例的完整比對。
///
/// 放在同一個 test，讓日文 pack 在自己的行程只解碼一次；逐案例拆成多個 test
/// 會讓 nextest 每個測試各開一個行程、各自重載約 1 GB 的資料。
#[test]
fn test_ja_candidates_golden_matches_fixture() {
    run_compare();
}
