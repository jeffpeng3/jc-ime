//! 混打 handoff 保留注音手選，學習記實際送出的字面。
//!
//! 對應實測：`ㄋㄧˇ` → ↓ → 選「泥」→ 打 `hello`。舊行為交回混打時把注音
//! 按鍵原樣重播，解碼器重新挑首選「妮」，preedit／sent 變成「妮hello」，
//! 學習還把沒送出的「妮」寫進命名空間。這裡用小型詞典與英文詞表驗收：
//! preedit、sent、詞面表、讀音表與左文鍵都以使用者實際送出的字為準。

use std::sync::Arc;

use jc_core::key::Key;
use jc_core::lattice::{InMemoryLexicon, LexEntry};
use jc_core::mixed::{Dictionary, English, Word};
use jc_core::session::{Session, SessionConfig};
use jc_core::{KeyCode, Mode};

fn type_keys(session: &mut Session, keys: &str) {
    for ch in keys.chars() {
        session.press(Key::char(ch, false));
    }
}

fn type_syllable(session: &mut Session, reading: &str) {
    let keyboard = jc_core::zh::Keyboard::standard();
    for part in reading.split_whitespace() {
        let syllable = jc_core::zh::Syllable::parse(part).expect("合法注音");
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

/// 甲：手選泥 → 打 hello。preedit／sent 都是泥hello，學習記泥不記妮。
#[test]
fn mixed_handoff_keeps_manual_selection_in_display_and_sent_text() {
    let mut s = session();
    commit_prefix(&mut s, "ㄑㄩˋ", "去");
    type_syllable(&mut s, "ㄋㄧˇ");
    s.press(Key::new(KeyCode::Down, None, false));
    pick(&mut s, "泥");
    assert_eq!(s.preedit(), "泥", "手選後組字要是泥");
    type_keys(&mut s, "hello");
    assert_eq!(s.preedit(), "泥hello", "交回混打不得重新解碼成妮");
    s.press(Key::new(KeyCode::Enter, None, false));
    let sent = s.commit();
    assert_eq!(sent, "泥hello", "送出的文字要是使用者選的泥");
    assert_eq!(s.committed(), "去泥hello", "左文累積去＋泥hello");

    let ns = s.personal().languages.get("zh").expect("應有 zh 命名空間");
    assert!(
        ns.surfaces.contains_key("泥"),
        "詞面表要記實際送出的泥：{:?}",
        ns.surfaces.keys().collect::<Vec<_>>()
    );
    assert!(
        !ns.surfaces.contains_key("妮"),
        "不得記沒送出的妮：{:?}",
        ns.surfaces.keys().collect::<Vec<_>>()
    );
    assert!(
        ns.readings.contains_key("ㄋㄧˇ\t泥"),
        "讀音表要是實際讀音＋實際字面：{:?}",
        ns.readings.keys().collect::<Vec<_>>()
    );
    assert!(
        ns.readings.keys().all(|key| !key.contains('妮')),
        "讀音表不得留沒送出的妮：{:?}",
        ns.readings.keys().collect::<Vec<_>>()
    );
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

/// 只打字不選字：混打被動學習記的是實際送出的首選字。
#[test]
fn mixed_learning_records_the_actual_sent_surface_without_selection() {
    let mut s = session();
    type_syllable(&mut s, "ㄋㄧˇ");
    type_keys(&mut s, "hello");
    assert_eq!(s.preedit(), "妮hello");
    s.press(Key::new(KeyCode::Enter, None, false));
    assert_eq!(s.commit(), "妮hello");

    let ns = s.personal().languages.get("zh").expect("應有 zh 命名空間");
    assert!(
        ns.surfaces.contains_key("妮"),
        "被動學習要記實際送出的妮：{:?}",
        ns.surfaces.keys().collect::<Vec<_>>()
    );
    assert!(
        !ns.surfaces.contains_key("泥"),
        "沒選泥不得記泥：{:?}",
        ns.surfaces.keys().collect::<Vec<_>>()
    );
}

/// 混打後忘記仍然有效：tombstone 讓詞面／讀音 boost 歸零，候選不再被拉前。
#[test]
fn forget_after_mixed_handoff_still_blocks_the_manual_pick() {
    let mut s = session();
    type_syllable(&mut s, "ㄋㄧˇ");
    s.press(Key::new(KeyCode::Down, None, false));
    pick(&mut s, "泥");
    type_keys(&mut s, "hello");
    s.press(Key::new(KeyCode::Enter, None, false));
    assert_eq!(s.commit(), "泥hello");
    type_syllable(&mut s, "ㄋㄧˇ");
    let order: Vec<&str> = s
        .candidates()
        .iter()
        .map(|candidate| candidate.surface.as_str())
        .collect();
    assert_eq!(order.first(), Some(&"泥"), "送出後泥應被學習 boost 拉前");

    assert!(s.forget_word("泥"), "忘記泥要改寫學習資料");
    s.reset();
    type_syllable(&mut s, "ㄋㄧˇ");
    let order: Vec<&str> = s
        .candidates()
        .iter()
        .map(|candidate| candidate.surface.as_str())
        .collect();
    assert_eq!(
        order.first(),
        Some(&"妮"),
        "忘記的泥不得再被 boost 拉前：{order:?}"
    );
}
