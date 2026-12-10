//! 原始輸入候選改成「游標所在的可發音單位」（cand-raw-unit）。
//!
//! 使用者拍板的規則：
//!
//! 1. 位置：原始輸入候選不再固定第 2 項，照分數排序自由出現（分數相同保持穩定）。
//! 2. 粒度：必須是游標所在的一個可發音單位——注音一個音節（我=`ji3`）、
//!    日文一個讀音單位（今日=`kyou`）；不能是 `ji3su3` 這種多單位串。
//! 3. 單位的按鍵拿不到時不出這個候選，不退回整段。
//!
//! 詞／轉換候選（多音節、文節、詞）不在這條規則內，維持現狀。
//! 全部走 `Session::press` 的真實路徑。

use std::sync::Arc;

use ht_core::ja::decode::{JaDecoder, JaWordMatch, JaWordSource};
use ht_core::ja::lexicon::{JaEntry, Split};
use ht_core::key::Key;
use ht_core::lattice::{InMemoryLexicon, LexEntry};
use ht_core::session::{Session, SessionConfig};
use ht_core::{KeyCode, Mode};

fn zh_session() -> Session {
    let mut lexicon = InMemoryLexicon::new();
    for &(surface, reading, cost) in &[
        ("我", "ㄨㄛˇ", 0),
        ("窩", "ㄨㄛˇ", 5),
        ("你", "ㄋㄧˇ", 0),
        ("妳", "ㄋㄧˇ", 1),
        ("女", "ㄋㄩˇ", 2),
    ] {
        lexicon.push(LexEntry::new(surface, reading, cost, 0));
    }
    let mut config = SessionConfig::new(Mode::Mixed);
    config.zh_lexicon = Some(Arc::new(lexicon));
    Session::new(config)
}

fn da_session() -> Session {
    let mut lexicon = InMemoryLexicon::new();
    for &(surface, reading, cost) in &[("搭", "ㄉㄚ", 0), ("躂", "ㄉㄚ", 1), ("答", "ㄉㄚ", 2)]
    {
        lexicon.push(LexEntry::new(surface, reading, cost, 0));
    }
    let mut config = SessionConfig::new(Mode::Mixed);
    config.zh_lexicon = Some(Arc::new(lexicon));
    Session::new(config)
}

#[derive(Clone)]
struct JaTestSource(Vec<JaEntry<'static>>);

impl JaWordSource for JaTestSource {
    fn longest_reading_units(&self) -> usize {
        self.0.iter().map(|entry| entry.units()).max().unwrap_or(0)
    }

    fn matches<'a>(&'a self, reading: &[char], start: usize, out: &mut dyn FnMut(JaWordMatch<'a>)) {
        for entry in &self.0 {
            let units: Vec<char> = entry.reading.chars().collect();
            let end = start + units.len();
            if end > reading.len() || reading[start..end] != units[..] {
                continue;
            }
            out(JaWordMatch {
                end,
                entry: entry.clone(),
                left_id: None,
                right_id: None,
            });
        }
    }

    fn exact<'a>(&'a self, reading: &[char]) -> Vec<JaEntry<'a>> {
        self.0
            .iter()
            .filter(|entry| entry.reading.chars().eq(reading.iter().copied()))
            .cloned()
            .collect()
    }

    fn prefixed<'a>(&'a self, reading: &[char]) -> Vec<JaEntry<'a>> {
        self.0
            .iter()
            .filter(|entry| {
                let units: Vec<char> = entry.reading.chars().collect();
                units.len() >= reading.len() && units[..reading.len()] == *reading
            })
            .cloned()
            .collect()
    }
}

fn ja_entry(surface: &str, reading: &str, cost: i32) -> JaEntry<'static> {
    JaEntry {
        surface: surface.to_string().into(),
        reading: reading.to_string().into(),
        pos: "名詞,普通名詞,一般,*".into(),
        conj_type: "*".into(),
        conj_form: "*".into(),
        cost,
        split: Split::C,
    }
}

fn ja_session(live: bool) -> Session {
    let source = JaTestSource(vec![
        ja_entry("今日", "きょう", 100),
        ja_entry("京", "きょう", 200),
        ja_entry("私", "わたし", 100),
        ja_entry("詩", "し", 200),
        ja_entry("し", "し", 300),
    ]);
    let mut config = SessionConfig::new(Mode::Mixed);
    config.ja = Some(Arc::new(JaDecoder::new(Arc::new(source))));
    config.ja_only = true;
    config.ja_live.enabled = live;
    Session::new(config)
}

fn type_keys(session: &mut Session, keys: &str) {
    for ch in keys.chars() {
        session.press(Key::char(ch, false));
    }
}

fn press(session: &mut Session, code: KeyCode) {
    session.press(Key::new(code, None, false));
}

fn surfaces(session: &Session) -> Vec<String> {
    session
        .candidates()
        .iter()
        .map(|candidate| candidate.surface.clone())
        .collect()
}

/// 驗收 1：`ji3su3` 游標在最前，原始輸入候選是游標所在音節的 `ji3`，
/// 不是整段 `ji3su3`。
#[test]
fn raw_unit_zh_front() {
    let mut session = zh_session();
    type_keys(&mut session, "ji3su3");
    press(&mut session, KeyCode::ArrowLeft);
    press(&mut session, KeyCode::ArrowLeft);
    let list = surfaces(&session);
    assert!(
        list.iter().any(|surface| surface == "ji3"),
        "游標在最前，原始輸入候選要是游標所在音節的 ji3：{list:?}"
    );
    assert!(
        !list.iter().any(|surface| surface == "ji3su3"),
        "原始輸入候選不能是整段按鍵：{list:?}"
    );
}

/// 驗收 2：`ji3su3` 游標在中間，原始輸入候選是游標所在音節（`su3`）的按鍵。
#[test]
fn raw_unit_zh_middle() {
    let mut session = zh_session();
    type_keys(&mut session, "ji3su3");
    press(&mut session, KeyCode::ArrowLeft);
    let list = surfaces(&session);
    assert!(
        list.iter().any(|surface| surface == "su3"),
        "游標在中間，原始輸入候選要是游標所在音節的 su3：{list:?}"
    );
    assert!(
        !list.iter().any(|surface| surface == "ji3su3"),
        "原始輸入候選不能是整段按鍵：{list:?}"
    );
}

/// 驗收 2b：游標在結尾照舊是最后一個音節的按鍵，不是整段。
#[test]
fn raw_unit_zh_tail() {
    let mut session = zh_session();
    type_keys(&mut session, "ji3su3");
    let list = surfaces(&session);
    assert!(
        list.iter().any(|surface| surface == "su3"),
        "游標在結尾，原始輸入候選要是最後一個音節的 su3：{list:?}"
    );
    assert!(
        !list.iter().any(|surface| surface == "ji3su3"),
        "原始輸入候選不能是整段按鍵：{list:?}"
    );
}

/// 驗收 3：`kyou` → 今日，原始輸入候選是這個讀音單位的 romaji keys `kyou`。
/// 逐字変換開關都要成立。
#[test]
fn raw_unit_ja_kyou() {
    for live in [true, false] {
        let mut session = ja_session(live);
        type_keys(&mut session, "kyou");
        let list = surfaces(&session);
        assert!(
            list.iter().any(|surface| surface == "kyou"),
            "live={live}：原始輸入候選要是讀音單位的 kyou：{list:?}"
        );
    }
}

/// 驗收 3b：日文多詞組字，原始輸入候選是游標所在讀音單位的按鍵，不是整串。
#[test]
fn raw_unit_ja_last_clause() {
    let mut session = ja_session(true);
    type_keys(&mut session, "watashishi");
    let list = surfaces(&session);
    assert!(
        list.iter().any(|surface| surface == "shi"),
        "游標在結尾，原始輸入候選要是最後一個讀音單位的 shi：{list:?}"
    );
    assert!(
        !list.iter().any(|surface| surface == "watashishi"),
        "原始輸入候選不能是整串按鍵：{list:?}"
    );
}

/// 驗收 4：`;528 <space>` 的原始輸入候選不變成整段按鍵，只取游標所在音節。
#[test]
fn raw_unit_sel528_not_whole_run() {
    let mut session = da_session();
    type_keys(&mut session, ";528");
    session.press(Key::char(' ', false));
    let list = surfaces(&session);
    assert!(
        !list
            .iter()
            .any(|surface| surface == "528 " || surface == ";528"),
        "原始輸入候選不能變成整段：{list:?}"
    );
    assert!(
        list.iter().any(|surface| surface == "28 "),
        "原始輸入候選要是游標所在音節的按鍵 28 ：{list:?}"
    );
}

/// 驗收 5：原始輸入候選不再被硬性放在第 2 項，位置由分數決定。
///
/// 候選清單在原始輸入候選前後必須維持分數排序：比它低分的候選排在它前面，
/// 等分或更高分的候選排在它後面（等分時維持原本「原始輸入靠前」的穩定
/// 順序）。這條不變式成立就代表位置是由排序算出來的，不是寫死索引。
#[test]
fn raw_unit_position_follows_score() {
    let mut session = zh_session();
    type_keys(&mut session, "ji3su3");
    press(&mut session, KeyCode::ArrowLeft);
    press(&mut session, KeyCode::ArrowLeft);
    let list = session.candidates();
    let surfaces: Vec<&str> = list.iter().map(|c| c.surface.as_str()).collect();
    assert_eq!(surfaces[0], "我你", "[0] 仍是目前值：{surfaces:?}");
    let position = list
        .iter()
        .position(|candidate| candidate.surface == "ji3")
        .unwrap_or_else(|| panic!("原始輸入 ji3 不在清單：{surfaces:?}"));
    assert!(position >= 1, "原始輸入不擠掉 [0] 目前值：{surfaces:?}");
    let raw_cost = list[position].cost;
    // [0] 是目前值，不參與排序；其餘在原始輸入之前的一定分數更低。
    for candidate in &list[1..position] {
        assert!(
            candidate.cost < raw_cost,
            "原始輸入前面的 {} 分數 {} 應低於 {}：{surfaces:?}",
            candidate.surface,
            candidate.cost,
            raw_cost
        );
    }
    // 原始輸入之後的分數不低於它。
    for candidate in &list[position + 1..] {
        assert!(
            candidate.cost >= raw_cost,
            "原始輸入後面的 {} 分數 {} 應不低於 {}：{surfaces:?}",
            candidate.surface,
            candidate.cost,
            raw_cost
        );
    }
}
