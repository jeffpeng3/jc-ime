//! P8c：學習 boost 接上排序鍵後的順序量測（五情境）。
//!
//! 這支測試用小型自建詞典＋有學習紀錄的 store 走真正的 `Session` 路徑，
//! 量「選過的詞被拉前、沒選過的被壓後、跨前文不誤觸、ja clause、boost
//! 上限不蓋過 rank.group」五個情境的候選順序。
//!
//! 量測輸出：設定環境變數 `P8C_MEASURE_OUT` 時，把每個情境的候選順序寫到
//! `<out>-<tag>.txt`（`P8C_MEASURE_TAG` 預設 `current`）。接線前後的兩份
//! 檔案相減就是「變了什麼」；報告的表格由它產生。寫檔發生在斷言之前，
//! 所以接線前（斷言還紅）也量得到。
//!
//! 詞典刻意只有三個 `ㄋㄧˇ` 字、成本拉開（妮 5、尼 10、泥 20），沒有
//! cost 0 的字，避免 boost 折到 0 時產生同分平手。store 的寫入一律走
//! `learn::writer`（與 session 同一個寫入 API）。
//!
//! ja pack（`HT_TESTDATA`）缺席時 S4 的兩趟（有紀錄／空基準）都標明未跑。

use std::path::PathBuf;
use std::sync::Arc;

use ht_core::key::Key;
use ht_core::lattice::{InMemoryLexicon, LexEntry};
use ht_core::learn::writer::{self, LearnOp};
use ht_core::personal::{LanguageId, PersonalStore};
use ht_core::session::{Session, SessionConfig};
use ht_core::Mode;

mod support;

/// 候選順序：照 session 給的順序，每筆 `surface` 與 `cost`。
type Order = Vec<(String, i32)>;

/// `ㄋㄧˇ` 的候選字；成本拉開，讓 lift／boost 能改變同群內的順序。
fn lexicon() -> InMemoryLexicon {
    let mut lex = InMemoryLexicon::new();
    lex.push(LexEntry::new("妮", "ㄋㄧˇ", 5, 0));
    lex.push(LexEntry::new("尼", "ㄋㄧˇ", 10, 0));
    lex.push(LexEntry::new("泥", "ㄋㄧˇ", 20, 0));
    lex
}

fn new_session(store: PersonalStore) -> Session {
    let mut config = SessionConfig::new(Mode::Mixed);
    config.max_candidates = 10;
    config.zh_lexicon = Some(Arc::new(lexicon()));
    config.personal = store;
    Session::new(config)
}

/// 一次命名空間寫入：讀音＋詞面＋左文三張表（`short: false`）。
fn namespace(
    language: LanguageId,
    surface: &str,
    reading: &str,
    left: &str,
    weight: u32,
) -> LearnOp {
    LearnOp::Namespace {
        language,
        surface: surface.to_string(),
        reading: reading.to_string(),
        left: left.to_string(),
        weight,
        at: 0,
        short: false,
    }
}

/// 情境量測的一列：id、問題、store 描述、按鍵描述、候選順序。
#[derive(Clone)]
struct Row {
    id: &'static str,
    question: &'static str,
    store_desc: String,
    keys_desc: String,
    order: Order,
}

impl Row {
    fn line(&self) -> String {
        let order = self
            .order
            .iter()
            .map(|(surface, cost)| format!("{surface}:{cost}"))
            .collect::<Vec<_>>()
            .join(" ");
        format!(
            "{} | {} | store: {} | keys: {} | order: {}",
            self.id, self.question, self.store_desc, self.keys_desc, order
        )
    }

    fn position(&self, surface: &str) -> usize {
        self.order
            .iter()
            .position(|(item, _)| item == surface)
            .unwrap_or_else(|| panic!("{} 的候選清單沒有 {surface}：{:?}", self.id, self.order))
    }
}

/// 量測輸出：`P8C_MEASURE_OUT` 指路時寫 `<out>-<tag>.txt`。
fn measure(rows: &[Row]) {
    let Ok(out) = std::env::var("P8C_MEASURE_OUT") else {
        return;
    };
    let tag = std::env::var("P8C_MEASURE_TAG").unwrap_or_else(|_| "current".to_string());
    let path = PathBuf::from(format!("{out}-{tag}.txt"));
    let mut text = String::new();
    for row in rows {
        text.push_str(&row.line());
        text.push('\n');
    }
    std::fs::write(&path, text)
        .unwrap_or_else(|err| panic!("寫量測檔 {} 失敗：{err}", path.display()));
    eprintln!("量測寫入 {}", path.display());
}

fn type_keys(session: &mut Session, keys: &str) {
    for ch in keys.chars() {
        session.press(Key::char(ch, false));
    }
}

fn order(session: &Session) -> Order {
    session
        .candidates()
        .iter()
        .map(|c| (c.surface.clone(), c.cost))
        .collect()
}

// ---------------------------------------------------------------------------
// 情境
// ---------------------------------------------------------------------------

/// S1：前文相同、選過的詞被拉前。
///
/// store 記「泥」選過兩次（讀音表＋詞面表）；打 `su3` 時緩衝讀音命中，
/// surface＋reading boost 把成本 20 的泥折到無學習的妮（5）、尼（10）前面。
fn scenario_s1() -> Row {
    let mut store = PersonalStore::new();
    writer::commit(
        &mut store,
        &[namespace(LanguageId::Zh, "泥", "ㄋㄧˇ", "", 2)],
    );
    let mut session = new_session(store);
    type_keys(&mut session, "su3");
    Row {
        id: "S1-pull-forward",
        question: "前文相同、選過的詞被拉前",
        store_desc: "zh 泥 x2（ㄋㄧˇ、左文空）".to_string(),
        keys_desc: "su3".to_string(),
        order: order(&session),
    }
}

/// S2：沒選過的詞被壓後。
///
/// 選中間成本的字「尼」（10）：尼被拉前之後，本來排前面的妮（5）相對被
/// 壓後。量的是同一份順序裡未選詞的相對位移。
fn scenario_s2() -> Row {
    let mut store = PersonalStore::new();
    writer::commit(
        &mut store,
        &[namespace(LanguageId::Zh, "尼", "ㄋㄧˇ", "", 2)],
    );
    let mut session = new_session(store);
    type_keys(&mut session, "su3");
    Row {
        id: "S2-push-back",
        question: "沒選過的詞被壓後",
        store_desc: "zh 尼 x2（ㄋㄧˇ、左文空）".to_string(),
        keys_desc: "su3".to_string(),
        order: order(&session),
    }
}

/// S3：跨前文不誤觸。
///
/// store 的左文記「去」（context 表「去\t泥」）。同一串按鍵在兩種左文下
/// 打：直接打，與先送出一段文字（建立 committed）再打。hint 的 boost 只
/// 由緩衝讀音與組字尾巴決定，committed 不進 hint，兩次順序必須相同；
/// context 鍵「去」也不等於組字尾巴，不會誤觸。回傳兩列（直接打／先送左文）。
fn scenario_s3() -> [Row; 2] {
    let mut store = PersonalStore::new();
    writer::commit(
        &mut store,
        &[namespace(LanguageId::Zh, "泥", "ㄋㄧˇ", "去", 3)],
    );
    let mut direct = new_session(store.clone());
    type_keys(&mut direct, "su3");

    let mut after_commit = new_session(store);
    type_keys(&mut after_commit, "su3");
    // 送出一段文字建立左文（`commit()` 不寫學習資料）；再打同一串。
    after_commit.commit();
    let committed_left = after_commit.committed().to_string();
    type_keys(&mut after_commit, "su3");

    [
        Row {
            id: "S3-no-cross-context",
            question: "跨前文（不同 left）不誤觸",
            store_desc: "zh 泥 x3（ㄋㄧˇ、左文去）".to_string(),
            keys_desc: "su3（直接打）".to_string(),
            order: order(&direct),
        },
        Row {
            id: "S3-no-cross-context",
            question: "跨前文（不同 left）不誤觸",
            store_desc: "zh 泥 x3（ㄋㄧˇ、左文去）".to_string(),
            keys_desc: format!("su3（先送出左文 {committed_left:?} 再打）"),
            order: order(&after_commit),
        },
    ]
}

/// S4：ja 的 clause boost。
///
/// ja 引擎不讀 hint（ja 的學習排序走 `UnifiedLearning` 另一層），所以 boost
/// 接線不應該改變 ja 順序。量測跑兩趟：有 ja 學習紀錄的 store 與空 store
/// 基準，同一串按鍵；兩份順序必須相同（這筆紀錄的 `UnifiedLearning` 加成也
/// 翻不掉清單——若哪天不同，代表 ja 路徑開始吃學習資料，要重新檢查）。
/// ja pack 缺席時回兩列「未跑」註記。回傳 [有紀錄, 空基準]。
fn scenario_s4() -> [Row; 2] {
    let mut store = PersonalStore::new();
    // 與 ja 提交路徑相同：文節轉命名空間操作（左文正規化在 ja 模組）。
    let clauses = [ht_core::ja::decode::JaClause {
        reading: "きょう".to_string(),
        surface: "京".to_string(),
        segments: Vec::new(),
        cost: 1400,
    }];
    writer::commit(
        &mut store,
        &ht_core::ja::personal::unified_ops(
            &clauses,
            "",
            ht_core::ja::personal::UNIFIED_MANUAL_WEIGHT,
            0,
        ),
    );

    let run = |personal: PersonalStore| -> Order {
        let Some(decoder) = support::ja_decoder_copy().map(Arc::new) else {
            return vec![("<ja pack 缺席>".to_string(), 0)];
        };
        let mut config = SessionConfig::new(Mode::Mixed);
        config.max_candidates = 10;
        config.ja_only = true;
        config.ja = Some(decoder);
        config.ja_live.enabled = false;
        config.personal = personal;
        let mut session = Session::new(config);
        type_keys(&mut session, "kyou");
        order(&session)
    };

    [
        Row {
            id: "S4-ja-clause",
            question: "ja 的 clause boost 是否生效",
            store_desc: "ja 京 x2（き ょ う、左文空、手選權重）".to_string(),
            keys_desc: "kyou".to_string(),
            order: run(store),
        },
        Row {
            id: "S4-ja-clause-baseline",
            question: "ja 的 clause boost 是否生效（空 store 基準）",
            store_desc: "空 store".to_string(),
            keys_desc: "kyou".to_string(),
            order: run(PersonalStore::new()),
        },
    ]
}

/// S5：boost 上限不能蓋過 rank.group。
///
/// 「泥」被跳過三次（group 2、rank 壓後）但同時有最大化 boost（詞面＋讀音
/// 都頂到上限）。group 是主排序鍵：泥不能因為 boost 回到妮／尼之前；它
/// 只能在 group 2 內部排。
fn scenario_s5() -> Row {
    let mut store = PersonalStore::new();
    let skips: Vec<LearnOp> = (0..3)
        .map(|_| LearnOp::Skip {
            word: "泥".to_string(),
        })
        .collect();
    writer::commit(&mut store, &skips);
    writer::commit(
        &mut store,
        &[namespace(LanguageId::Zh, "泥", "ㄋㄧˇ", "", 3)],
    );
    let mut session = new_session(store);
    type_keys(&mut session, "su3");
    Row {
        id: "S5-cap-vs-group",
        question: "boost 上限不能蓋過 rank.group（跳過三次的詞不回到第一）",
        store_desc: "跳過泥 x3 ＋ zh 泥 x3（ㄋㄧˇ、左文空）".to_string(),
        keys_desc: "su3".to_string(),
        order: order(&session),
    }
}

// ---------------------------------------------------------------------------
// 測試
// ---------------------------------------------------------------------------

#[test]
fn boost_scenarios_measure_and_hold() {
    let s1 = scenario_s1();
    let s2 = scenario_s2();
    let s3 = scenario_s3();
    let s4 = scenario_s4();
    let s5 = scenario_s5();

    measure(&[
        s1.clone(),
        s2.clone(),
        s3[0].clone(),
        s3[1].clone(),
        s4[0].clone(),
        s4[1].clone(),
        s5.clone(),
    ]);

    // S1：選過的泥（成本 20）被拉前，贏過沒選的妮（5）與尼（10）。
    assert!(
        s1.position("泥") < s1.position("妮") && s1.position("泥") < s1.position("尼"),
        "S1：選過的「泥」應被拉前到「妮」「尼」之前，實際 {:?}",
        s1.order
    );

    // S2：選中間的尼後，尼排到妮之前（妮相對被壓後）。
    assert!(
        s2.position("尼") < s2.position("妮"),
        "S2：選過的「尼」應排到「妮」之前，實際 {:?}",
        s2.order
    );

    // S3：committed 左文不進 hint，兩種打法的順序必須完全相同。
    assert_eq!(
        s3[0].order, s3[1].order,
        "S3：不同 committed 左文不得改變順序（hint 只看緩衝與組字尾巴）"
    );

    // S5：跳過三次的泥有最大化 boost 也回不到妮／尼之前；group 2 壓後照舊。
    assert!(
        s5.position("泥") > s5.position("妮") && s5.position("泥") > s5.position("尼"),
        "S5：跳過三次的「泥」不得因 boost 回到妮／尼之前，實際 {:?}",
        s5.order
    );

    // S4：ja 順序與空 store 基準相同——ja 路徑不吃 hint／boost；
    // 這筆紀錄的 UnifiedLearning 加成也翻不掉清單。ja pack 缺席時兩列都是
    // 「未跑」註記，比對照樣成立。
    assert_eq!(
        s4[0].order, s4[1].order,
        "S4：ja 順序不得因學習紀錄偏離空 store 基準，實際 {:?} vs {:?}",
        s4[0].order, s4[1].order
    );
    if s4[0].keys_desc == "kyou" {
        assert!(!s4[0].order.is_empty(), "S4：ja 候選清單不得為空");
    }
}
