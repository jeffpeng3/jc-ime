//! 學習排序的端到端等價驗證（learn-fold 丙層）。
//!
//! 這支測試把「有學習紀錄」的候選順序凍成 fixture：fixture 由 **base**
//! （改動前、引擎直接讀 `personal::rank_key`）產生；head 把引擎改成讀
//! [`LearningHint`](jc_core::candidate::LearningHint) 的 `rank` 之後，必須
//! **逐位元相同**。這是唯一能證明「學習搬走但順序不變」的證據。
//!
//! 四個情境（同一組讀音 `ㄋㄧˇ`，一次打出來看完整順序）：
//!
//! * **常用字被拉前**：`泥` 有 `uni` 權重，`rank_key` 用 `lift` 把高成本的它
//!   折到前面（比沒有學習的 `妮` 前面）。
//! * **被 skip 三次被壓後**：`尼` 被記三次跳過，`group` 進位到 2，排到最後。
//! * **釘住的字**：`你` 被 `note_manual` 釘選，`group` 進位到 0，排到最前。
//! * **boost 拉前（P8c）**：只有命名空間紀錄（讀音＋詞面表）的 `泥`，靠
//!   `boost_lift` 折到無學習的字前面；詞典刻意沒有 cost 0 的字，避免折到 0
//!   的同分平手。舊案例的 fixture 行不得變動，新案例只新增。
//!
//! 紅燈：把 `LearningHint::rank` 的 `lift` 改成 0（模擬沒有學習），`泥` 不再被
//! 拉前、與 `妮` 交換，這支測試必須變紅——證明它真的在驗學習的影響。
//!
//! 產生與比對：
//!
//! ```text
//! JC_BLESS=1 cargo nextest run -p jc-core --test learning_golden   # 重新產生
//! cargo nextest run -p jc-core --test learning_golden              # 比對
//! ```
//!
//! 這支測試只用小型自建詞典，不依賴 `JC_TESTDATA` 的資料包。

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use jc_core::key::Key;
use jc_core::lattice::{InMemoryLexicon, LexEntry};
use jc_core::learn::writer::{self, HierarchyKind, LearnOp};
use jc_core::personal::{LanguageId, PersonalStore};
use jc_core::session::{Session, SessionConfig};
use jc_core::Mode;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// fixture 格式版號；欄位形狀改變時遞增。
const GOLDEN_VERSION: u32 = 1;

/// 候選數上限；設大一點讓每個有學習紀錄的詞都進清單。
const MAX_CANDIDATES: usize = 10;

// ---------------------------------------------------------------------------
// fixture 結構
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Golden {
    version: u32,
    cases: Vec<Case>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Case {
    id: String,
    /// 打出的按鍵（注音符號鍵）。
    keys: String,
    /// 打完之後的 preedit。
    preedit: String,
    /// 最終候選清單，照 session 給的順序；`surface` 與 `cost`。
    candidates: Vec<CandidateRec>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct CandidateRec {
    surface: String,
    cost: i32,
}

// ---------------------------------------------------------------------------
// 學習資料與詞典
// ---------------------------------------------------------------------------

/// `ㄋㄧˇ` 的候選字；成本刻意拉開，讓 `lift` 能改變同群內的順序。
fn lexicon() -> InMemoryLexicon {
    let mut lex = InMemoryLexicon::new();
    // 釘住的字（note_manual）：成本低但重點在 group 0。
    lex.push(LexEntry::new("你", "ㄋㄧˇ", 0, 0));
    // 常用字被拉前：成本高（20），靠 uni lift 折到無學習的 `妮`（5）前面。
    lex.push(LexEntry::new("泥", "ㄋㄧˇ", 20, 0));
    // 沒有學習紀錄的一般字。
    lex.push(LexEntry::new("妮", "ㄋㄧˇ", 5, 0));
    // 被 skip 三次被壓後：group 2。
    lex.push(LexEntry::new("尼", "ㄋㄧˇ", 10, 0));
    lex
}

/// 有學習紀錄的個人資料：釘選、常用、跳過各一種。
///
/// 寫入走 `learn::writer`（單一寫入 API）；順序與逐筆呼叫相同。
fn store() -> PersonalStore {
    let mut store = PersonalStore::new();
    // 釘住：單音節手選 → picked["ㄋㄧˇ"] 加入「你」，group 0。
    // 常用字被拉前：uni["泥"]=2.0 → lift 頂到上限 1500。
    writer::commit(
        &mut store,
        &[
            LearnOp::Hierarchy {
                surface: "你".to_string(),
                reading: "ㄋㄧˇ".to_string(),
                syllables: 1,
                kind: HierarchyKind::Manual,
            },
            LearnOp::Seed {
                word: "泥".to_string(),
                units: 2.0,
            },
        ],
    );
    // 被 skip 三次被壓後：skips["尼"]=3 → group 2。
    let skips: Vec<LearnOp> = (0..3)
        .map(|_| LearnOp::Skip {
            word: "尼".to_string(),
        })
        .collect();
    writer::commit(&mut store, &skips);
    store
}

fn new_session() -> Session {
    let mut config = SessionConfig::new(Mode::Mixed);
    config.max_candidates = MAX_CANDIDATES;
    config.zh_lexicon = Some(Arc::new(lexicon()));
    config.personal = store();
    Session::new(config)
}

/// boost 案例的詞典：沒有 cost 0 的字，避免 boost 折到 0 的同分平手。
fn boost_lexicon() -> InMemoryLexicon {
    let mut lex = InMemoryLexicon::new();
    lex.push(LexEntry::new("妮", "ㄋㄧˇ", 5, 0));
    lex.push(LexEntry::new("尼", "ㄋㄧˇ", 10, 0));
    lex.push(LexEntry::new("泥", "ㄋㄧˇ", 20, 0));
    lex
}

/// 只有 boost 紀錄的個人資料：`泥` 選過兩次（讀音＋詞面＋左文三張表），
/// 沒有 `uni`／`skips`／`picked`——rank 層完全沒有這個字的紀錄。
fn boost_store() -> PersonalStore {
    let mut store = PersonalStore::new();
    writer::commit(
        &mut store,
        &[LearnOp::Namespace {
            language: LanguageId::Zh,
            surface: "泥".to_string(),
            reading: "ㄋㄧˇ".to_string(),
            left: String::new(),
            weight: 2,
            at: 0,
            short: false,
        }],
    );
    store
}

fn new_boost_session() -> Session {
    let mut config = SessionConfig::new(Mode::Mixed);
    config.max_candidates = MAX_CANDIDATES;
    config.zh_lexicon = Some(Arc::new(boost_lexicon()));
    config.personal = boost_store();
    Session::new(config)
}

// ---------------------------------------------------------------------------
// 產生
// ---------------------------------------------------------------------------

fn generate_case(id: &str, keys: &str) -> Case {
    let mut session = new_session();
    for ch in keys.chars() {
        session.press(Key::char(ch, false));
    }
    let candidates = session
        .candidates()
        .iter()
        .map(|candidate| CandidateRec {
            surface: candidate.surface.clone(),
            cost: candidate.cost,
        })
        .collect::<Vec<_>>();
    Case {
        id: id.to_string(),
        keys: keys.to_string(),
        preedit: session.preedit(),
        candidates,
    }
}

/// boost 案例：只有命名空間紀錄，順序差異全部來自 `boost_lift`。
fn generate_boost_case(id: &str, keys: &str) -> Case {
    let mut session = new_boost_session();
    for ch in keys.chars() {
        session.press(Key::char(ch, false));
    }
    let candidates = session
        .candidates()
        .iter()
        .map(|candidate| CandidateRec {
            surface: candidate.surface.clone(),
            cost: candidate.cost,
        })
        .collect::<Vec<_>>();
    Case {
        id: id.to_string(),
        keys: keys.to_string(),
        preedit: session.preedit(),
        candidates,
    }
}

fn generate() -> Golden {
    Golden {
        version: GOLDEN_VERSION,
        cases: vec![
            generate_case("ni3-pinned-lift-skipped", "su3"),
            generate_boost_case("ni3-boost-pull-forward", "su3"),
        ],
    }
}

// ---------------------------------------------------------------------------
// fixture 存取與比對
// ---------------------------------------------------------------------------

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("learning_golden.json")
}

fn blessed() -> bool {
    std::env::var_os("JC_BLESS").is_some()
}

fn write_fixture(golden: &Golden) {
    let path = fixture_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("建立 fixtures 目錄");
    }
    let mut json = serde_json::to_string_pretty(golden).expect("序列化 learning golden");
    json.push('\n');
    std::fs::write(&path, json).expect("寫入 learning golden");
    let candidates: usize = golden.cases.iter().map(|case| case.candidates.len()).sum();
    eprintln!(
        "已更新 learning golden：{}（{} 個案例、{candidates} 個候選）",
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
                "讀 learning golden {} 失敗：{err}；用 JC_BLESS=1 重新產生",
                path.display()
            )
        });
        serde_json::from_str(&raw).expect("解析 learning golden")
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

/// 固定語料的完整比對。
#[test]
fn test_learning_golden_matches_fixture() {
    if blessed() {
        let golden = generate();
        write_fixture(&golden);
        return;
    }
    let golden = load_fixture();
    assert_eq!(
        golden.version, GOLDEN_VERSION,
        "learning golden 版號不符，請用 JC_BLESS=1 重新產生"
    );
    let actual = generate();
    assert_eq!(actual.cases.len(), golden.cases.len(), "案例數量不同");
    for (want, got) in golden.cases.iter().zip(&actual.cases) {
        assert_eq!(want.id, got.id, "案例順序不同");
        let want_value = serde_json::to_value(want).expect("序列化 fixture 案例");
        let got_value = serde_json::to_value(got).expect("序列化實際案例");
        if let Some(diff) = first_difference(&format!("cases[{}]", got.id), &want_value, &got_value)
        {
            panic!(
                "學習候選 golden 不一致：\n{diff}\n\n\
                 這支 fixture 由 base（personal::rank_key）產生；head 改用 LearningHint::rank \
                 之後必須逐位元相同。若這是刻意的行為變更，用 JC_BLESS=1 重新產生。"
            );
        }
    }
}
