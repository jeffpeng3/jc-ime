//! 混打 lane 內的手選：顯示、送出、keys、reading 與學習都以使用者選的字為準。
//!
//! 對應實測：`hello` → `su3`（ㄋㄧˇ）→ ↓ → 數字鍵選「泥」→ 打 `x`。舊行為
//! 顯示雖然是「泥」，但 provenance 退成 Mixed／Literal、`keys` 變成字面
//! 「泥」、commit 也不寫 zh 學習。這裡用小型詞典與英文詞表驗收：
//! preedit、sent、unit 的 language／keys／reading、以及三張學習表。

use std::sync::Arc;

use ht_core::key::Key;
use ht_core::lang::Lang;
use ht_core::lattice::{InMemoryLexicon, LexEntry};
use ht_core::mixed::{Dictionary, English, Word};
use ht_core::session::{DisplayUnitMeta, Session, SessionConfig};
use ht_core::{KeyCode, Mode};

fn type_keys(session: &mut Session, keys: &str) {
    for ch in keys.chars() {
        session.press(Key::char(ch, false));
    }
}

fn type_syllable(session: &mut Session, reading: &str) {
    let keyboard = ht_core::zh::Keyboard::standard();
    for part in reading.split_whitespace() {
        let syllable = ht_core::zh::Syllable::parse(part).expect("合法注音");
        let keys = keyboard.keys(&syllable).expect("音節有按鍵");
        for ch in keys.chars() {
            session.press(Key::char(ch, false));
        }
    }
}

fn session() -> Session {
    let mut lex = InMemoryLexicon::new();
    lex.push(LexEntry::new("妮", "ㄋㄧˇ", 5, 0));
    lex.push(LexEntry::new("尼", "ㄋㄧˇ", 10, 0));
    lex.push(LexEntry::new("泥", "ㄋㄧˇ", 20, 0));
    lex.push(LexEntry::new("去", "ㄑㄩˋ", 0, 0));
    let dictionary = Dictionary::new([Word::new("hello", 100.0)]);
    let mut config = SessionConfig::new(Mode::Mixed);
    config.zh_lexicon = Some(Arc::new(lex));
    config.english = Some(Arc::new(English::new(Some(dictionary))));
    config.max_candidates = 10;
    Session::new(config)
}

fn pick(session: &mut Session, surface: &str) {
    let index = session
        .candidates()
        .iter()
        .position(|candidate| candidate.surface == surface)
        .unwrap_or_else(|| {
            panic!(
                "候選清單沒有 {surface}：{:?}",
                session
                    .candidates()
                    .iter()
                    .map(|candidate| candidate.surface.as_str())
                    .collect::<Vec<_>>()
            )
        });
    let digit = match index {
        0..=8 => char::from_digit(index as u32 + 1, 10).expect("1–9"),
        9 => '0',
        _ => panic!("這個測試只選同一頁前十項，收到 {index}"),
    };
    session.press(Key::char(digit, false));
}

fn commit_prefix(session: &mut Session, reading: &str, surface: &str) {
    type_syllable(session, reading);
    session.press(Key::new(KeyCode::Enter, None, false));
    assert_eq!(session.commit(), surface);
}

fn surface_unit(session: &Session, surface: &str) -> ht_core::session::DisplayUnit {
    session
        .units()
        .iter()
        .find(|unit| unit.surface == surface)
        .cloned()
        .unwrap_or_else(|| {
            panic!(
                "units 沒有 {surface}：{:?}",
                session
                    .units()
                    .iter()
                    .map(|unit| unit.surface.as_str())
                    .collect::<Vec<_>>()
            )
        })
}

/// 甲：hello → su3 → ↓ → 選泥 → x。顯示與送出都是泥x；
/// unit 保留注音按鍵與讀音；commit 寫 zh 學習（不是字面、不是首選妮）。
#[test]
fn mixed_lane_pick_keeps_surface_keys_reading_and_learning() {
    let mut s = session();
    type_keys(&mut s, "hello");
    type_syllable(&mut s, "ㄋㄧˇ");
    s.press(Key::new(KeyCode::Down, None, false));
    pick(&mut s, "泥");
    assert_eq!(s.preedit(), "hello泥", "手選後畫面是使用者選的泥");

    let unit = surface_unit(&s, "泥");
    assert_eq!(unit.lang, Lang::Zh, "手選的漢字是 zh：{unit:?}");
    assert_eq!(unit.meta, DisplayUnitMeta::Han, "手選的漢字 meta 是 Han");
    assert_eq!(unit.keys, "su3", "keys 要保留實際按鍵，不是字面泥");
    assert_eq!(unit.reading.as_deref(), Some("ㄋㄧˇ"), "unit 要保留讀音");

    type_keys(&mut s, "x");
    assert_eq!(s.preedit(), "hello泥x", "後面打英文不得把手選重解掉");
    s.press(Key::new(KeyCode::Enter, None, false));
    assert_eq!(s.commit(), "hello泥x", "送出的是使用者選的泥x");

    let ns = s.personal().languages.get("zh").expect("應有 zh 命名空間");
    assert!(
        ns.surfaces.contains_key("泥"),
        "詞面表要記實際送出的泥：{:?}",
        ns.surfaces.keys().collect::<Vec<_>>()
    );
    assert!(
        ns.readings.contains_key("ㄋㄧˇ\t泥"),
        "讀音表要是實際讀音＋實際字面：{:?}",
        ns.readings.keys().collect::<Vec<_>>()
    );
    assert!(
        !ns.surfaces.contains_key("妮"),
        "不得記沒送出的首選妮：{:?}",
        ns.surfaces.keys().collect::<Vec<_>>()
    );
    assert!(
        ns.readings.keys().all(|key| !key.contains('妮')),
        "讀音表不得留沒送出的妮：{:?}",
        ns.readings.keys().collect::<Vec<_>>()
    );
    // 英文命名空間：手選字面夾在 typed 中間時，字面 run 是 `hello泥x`，
    // 不是可學習的英文 token；與 base 相同，不額外寫 en。
}

/// 手選後刪掉那一格：provenance 跟著按鍵流失效，不會把舊的字與 keys
/// 留在下一次同位置的輸入上。
#[test]
fn mixed_lane_pick_provenance_expires_with_the_surface() {
    let mut s = session();
    type_keys(&mut s, "hello");
    type_syllable(&mut s, "ㄋㄧˇ");
    s.press(Key::new(KeyCode::Down, None, false));
    pick(&mut s, "泥");
    assert_eq!(s.preedit(), "hello泥");
    s.press(Key::new(KeyCode::Backspace, None, false));
    assert_eq!(s.preedit(), "hello", "刪掉手選字面");
    assert!(
        s.units().iter().all(|unit| unit.surface != "泥"),
        "舊的手選 provenance 不得留下：{:?}",
        s.units()
            .iter()
            .map(|unit| unit.surface.as_str())
            .collect::<Vec<_>>()
    );
}

/// 手選後再按 ↓ 重選同一格：keys 仍是原本的注音鍵，不會退成字面。
#[test]
fn mixed_lane_pick_can_be_chosen_again_without_losing_keys() {
    let mut s = session();
    type_keys(&mut s, "hello");
    type_syllable(&mut s, "ㄋㄧˇ");
    s.press(Key::new(KeyCode::Down, None, false));
    pick(&mut s, "泥");
    s.press(Key::new(KeyCode::Down, None, false));
    let surfaces: Vec<String> = s
        .candidates()
        .iter()
        .map(|candidate| candidate.surface.clone())
        .collect();
    assert!(
        surfaces.iter().any(|surface| surface == "尼"),
        "重選要有同音候選：{surfaces:?}"
    );
    pick(&mut s, "尼");
    assert_eq!(s.preedit(), "hello尼");
    let unit = surface_unit(&s, "尼");
    assert_eq!(unit.keys, "su3", "重選後 keys 仍是原本的注音鍵");
    assert_eq!(unit.reading.as_deref(), Some("ㄋㄧˇ"));
    type_keys(&mut s, "x");
    assert_eq!(s.preedit(), "hello尼x");
}

/// 手選當下的左文要進 context 表：前一段送出「去」再混打，context 是去␉泥。
#[test]
fn mixed_lane_pick_records_the_zh_context() {
    let mut s = session();
    commit_prefix(&mut s, "ㄑㄩˋ", "去");
    type_keys(&mut s, "hello");
    type_syllable(&mut s, "ㄋㄧˇ");
    s.press(Key::new(KeyCode::Down, None, false));
    pick(&mut s, "泥");
    type_keys(&mut s, "x");
    s.press(Key::new(KeyCode::Enter, None, false));
    assert_eq!(s.commit(), "hello泥x");

    let ns = s.personal().languages.get("zh").expect("應有 zh 命名空間");
    assert!(
        ns.contexts.contains_key("去\t泥"),
        "左文鍵要是 text_tail(committed)＋實際字面：{:?}",
        ns.contexts.keys().collect::<Vec<_>>()
    );
    assert!(
        ns.contexts.keys().all(|key| !key.contains('妮')),
        "左文鍵不得留沒送出的妮：{:?}",
        ns.contexts.keys().collect::<Vec<_>>()
    );
}
