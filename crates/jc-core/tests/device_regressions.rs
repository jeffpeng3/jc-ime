//! 實機回報 R1–R5 的回歸。
//!
//! 每個測試都走 `Session::press` 的真實路徑；詞典用小型 `InMemoryLexicon`，
//! 不依賴外部資料包，CI 與本機得到同一組結果。

use std::sync::Arc;

use jc_core::key::Key;
use jc_core::lattice::{InMemoryLexicon, LexEntry};
use jc_core::session::{Session, SessionConfig};
use jc_core::{KeyCode, Mode};

fn key(code: KeyCode) -> Key {
    Key::new(code, None, false)
}

fn type_keys(session: &mut Session, keys: &str) {
    for ch in keys.chars() {
        session.press(Key::char(ch, false));
    }
}

fn session_with(entries: &[(&str, &str, i32)]) -> Session {
    let mut lexicon = InMemoryLexicon::new();
    for &(surface, reading, cost) in entries {
        lexicon.push(LexEntry::new(surface, reading, cost, 0));
    }
    let mut config = SessionConfig::new(Mode::Mixed);
    config.zh_lexicon = Some(Arc::new(lexicon));
    Session::new(config)
}

fn units(session: &Session) -> Vec<(String, String)> {
    session
        .units()
        .iter()
        .map(|unit| (unit.surface.clone(), unit.keys.clone()))
        .collect()
}

fn candidates(session: &Session) -> Vec<String> {
    session
        .candidates()
        .iter()
        .map(|candidate| candidate.surface.clone())
        .collect()
}

/// R2／R3 用的詞典：`徵召` 是詞，單打 `ㄓㄠˋ` 時 `照` 比 `召` 便宜。
fn zhengzhao_session() -> Session {
    session_with(&[
        ("徵", "ㄓㄥ", 0),
        ("召", "ㄓㄠˋ", 10),
        ("照", "ㄓㄠˋ", 1),
        ("兆", "ㄓㄠˋ", 2),
        ("趙", "ㄓㄠˋ", 3),
        ("徵召", "ㄓㄥ ㄓㄠˋ", 0),
        ("徵兆", "ㄓㄥ ㄓㄠˋ", 1),
    ])
}

/// R4 用的詞典。
fn yige_yue_session() -> Session {
    session_with(&[
        ("一", "ㄧ", 5),
        ("個", "ㄍㄜ˙", 5),
        ("月", "ㄩㄝˋ", 5),
        ("一個月", "ㄧ ㄍㄜ˙ ㄩㄝˋ", 0),
    ])
}

/// R5 用的詞典。
fn er_session() -> Session {
    session_with(&[
        ("而", "ㄦˊ", 0),
        ("爾", "ㄦˇ", 0),
        ("二", "ㄦˋ", 0),
        ("兒", "ㄦ", 0),
        ("你", "ㄋㄧˇ", 0),
    ])
}

/// R1：游標移到未完成注音中間，符號留在原處；新注音插在游標位置，
/// Backspace 刪游標左邊那一個符號，不是整段結尾。
#[test]
fn r1_pending_zhuyin_edits_at_cursor() {
    let mut s = Session::new(SessionConfig::new(Mode::Mixed));
    type_keys(&mut s, "ky");
    assert_eq!(s.preedit(), "ㄗㄜ");
    assert_eq!(
        units(&s),
        [
            ("ㄗ".to_string(), "y".to_string()),
            ("ㄜ".to_string(), "k".to_string())
        ]
    );

    let left = s.press(key(KeyCode::ArrowLeft));
    assert_eq!(left.preedit, "ㄗㄜ", "游標進到注音中間不能退成原始按鍵");
    assert_eq!(left.cursor_rune, 1);
    assert_eq!(
        units(&s),
        [
            ("ㄗ".to_string(), "y".to_string()),
            ("ㄜ".to_string(), "k".to_string())
        ]
    );

    let inserted = s.press(Key::char('j', false));
    assert_eq!(inserted.preedit, "ㄗㄨㄜ", "新符號要插在游標位置");
    assert_eq!(inserted.cursor_rune, 2, "游標留在新符號後面");
    assert_eq!(
        units(&s),
        [
            ("ㄗ".to_string(), "y".to_string()),
            ("ㄨ".to_string(), "j".to_string()),
            ("ㄜ".to_string(), "k".to_string())
        ]
    );

    // 另一個工作階段：游標停在兩個符號中間時，Backspace 刪左邊那一個。
    let mut s = Session::new(SessionConfig::new(Mode::Mixed));
    type_keys(&mut s, "ky");
    s.press(key(KeyCode::ArrowLeft));
    let deleted = s.press(key(KeyCode::Backspace));
    assert_eq!(deleted.preedit, "ㄜ", "Backspace 要刪游標左邊的 ㄗ");
    assert_eq!(deleted.cursor_rune, 0);
    assert_eq!(units(&s), [("ㄜ".to_string(), "k".to_string())]);
}

/// R1：已完成組字中間插入注音也要落在游標位置。
#[test]
fn r1_completed_composition_inserts_at_cursor() {
    let mut s = zhengzhao_session();
    type_keys(&mut s, "5/ 5l4");
    assert_eq!(s.preedit(), "徵召");

    s.press(key(KeyCode::ArrowLeft));
    let snap = s.press(Key::char('j', false));
    assert_eq!(snap.preedit, "徵ㄨ召", "ㄨ 要插在 徵／召 之間");
    assert_eq!(
        units(&s),
        [
            ("徵".to_string(), "5/ ".to_string()),
            ("ㄨ".to_string(), "j".to_string()),
            ("召".to_string(), "5l4".to_string())
        ]
    );
}

/// R2：Delete 刪中間的 unit，其他 unit 的字面與 keys 不變，不退成原始輸入。
#[test]
fn r2_delete_middle_keeps_other_units() {
    let mut s = zhengzhao_session();
    type_keys(&mut s, "5/ 5l4");
    assert_eq!(s.preedit(), "徵召");

    // 游標移到 徵／召 之間，Delete 刪右邊的 召。
    s.press(key(KeyCode::ArrowLeft));
    let deleted = s.press(key(KeyCode::Delete));
    assert_eq!(deleted.preedit, "徵");
    assert_eq!(units(&s), [("徵".to_string(), "5/ ".to_string())]);

    // 游標移到最前面，Delete 刪 徵；剩下的 召 不能重新選成 照。
    let mut s = zhengzhao_session();
    type_keys(&mut s, "5/ 5l4");
    s.press(key(KeyCode::ArrowLeft));
    s.press(key(KeyCode::ArrowLeft));
    let deleted = s.press(key(KeyCode::Delete));
    assert_eq!(deleted.preedit, "召", "剩下的 unit 不能被重新解碼成 照");
    assert_eq!(units(&s), [("召".to_string(), "5l4".to_string())]);
    assert!(
        !deleted.preedit.contains("5/ 5l4"),
        "不得退回原始按鍵：{:?}",
        deleted.preedit
    );
}

/// R3：游標在第二個 unit 時，↓ 的候選以它的 keys 產生，選 兆 真的換掉 召。
#[test]
fn r3_second_unit_candidate_replaces_its_surface() {
    let mut s = zhengzhao_session();
    type_keys(&mut s, "5/ 5l4");
    s.press(key(KeyCode::ArrowLeft));
    assert_eq!(s.snapshot().cursor_rune, 1, "游標在 召");

    s.press(key(KeyCode::Down));
    assert_eq!(
        s.candidate_target()
            .map(|target| (target.0, target.1, target.2)),
        Some((1, 1, "5l4".to_string())),
        "候選要作用在第二個 unit"
    );
    let list = candidates(&s);
    assert_eq!(list.first().map(String::as_str), Some("召"));
    assert!(list.iter().any(|surface| surface == "兆"), "{list:?}");

    let index = list.iter().position(|surface| surface == "兆").unwrap();
    let chosen = s.choose_candidate(index).expect("選 兆");
    assert_eq!(chosen.preedit, "徵兆", "第一段不能跟著換字");
    assert_eq!(
        units(&s),
        [
            ("徵".to_string(), "5/ ".to_string()),
            ("兆".to_string(), "5l4".to_string())
        ]
    );

    // 選字後第一次 Enter 只送出，不會再退回 召。
    let committed = s.press(key(KeyCode::Enter));
    assert_eq!(committed.preedit, "");
    assert_eq!(s.commit(), "徵兆");
}

/// R3：數字鍵走同一條 `choose_candidate`，選 兆 也要生效。
#[test]
fn r3_digit_select_uses_same_candidate_action() {
    let mut s = zhengzhao_session();
    type_keys(&mut s, "5/ 5l4");
    s.press(key(KeyCode::ArrowLeft));
    s.press(key(KeyCode::Down));

    let index = candidates(&s)
        .iter()
        .position(|surface| surface == "兆")
        .expect("候選要含 兆");
    let row = index % 10;
    let digit = if row == 9 {
        '0'
    } else {
        char::from_digit(row as u32 + 1, 10).expect("digit")
    };
    let chosen = s.press(Key::char(digit, false));
    assert_eq!(chosen.preedit, "徵兆", "數字 {digit} 要選到 兆");
    assert_eq!(
        units(&s),
        [
            ("徵".to_string(), "5/ ".to_string()),
            ("兆".to_string(), "5l4".to_string())
        ]
    );
}

/// R4：注音完成後打單引號／反引號只接一個標點，不退回原始按鍵。
/// （misc-fixes 的 F-08 已修；這條是回歸鎖。）
#[test]
fn r4_apostrophe_after_zh_keeps_converted_text() {
    let mut s = yige_yue_session();
    type_keys(&mut s, "u ek7m,4");
    assert_eq!(s.preedit(), "一個月");

    let snap = s.press(Key::char('\'', false));
    assert_eq!(snap.preedit, "一個月、", "單引號是標準排列的頓號");
    assert_eq!(
        units(&s),
        [
            ("一".to_string(), "u ".to_string()),
            ("個".to_string(), "ek7".to_string()),
            ("月".to_string(), "m,4".to_string()),
            ("、".to_string(), "、".to_string())
        ]
    );
    assert!(!snap.preedit.contains("u ek7m,4"));
    let committed = s.press(key(KeyCode::Enter));
    assert_eq!(committed.preedit, "");
    assert_eq!(s.commit(), "一個月、");

    let mut s = yige_yue_session();
    type_keys(&mut s, "u ek7m,4");
    let snap = s.press(Key::char('`', false));
    assert_eq!(snap.preedit, "一個月`", "反引號前導不得讓整段退化");
    assert!(!snap.preedit.contains("u ek7m,4"));
}

/// R5：`-` 是 ㄦ 的注音鍵；音節完成後顯示與送出都是字，不是原始按鍵。
#[test]
fn r5_er_key_completes_to_a_character() {
    for (keys, surface) in [("-6", "而"), ("-3", "爾"), ("-4", "二"), ("- ", "兒")] {
        let mut s = er_session();
        let typed = s.press(Key::char('-', false));
        assert_eq!(typed.preedit, "ㄦ", "{keys:?}：`-` 要開始 ㄦ 音節");
        for ch in keys.chars().skip(1) {
            s.press(Key::char(ch, false));
        }
        assert_eq!(s.preedit(), surface, "{keys:?} 的 preedit");
        let snap = s.press(key(KeyCode::Enter));
        assert_eq!(snap.preedit, "");
        assert_eq!(s.commit(), surface, "{keys:?} 的 Enter 送出");
    }

    // 對照組：一般注音仍正常轉字。
    let mut s = er_session();
    type_keys(&mut s, "su3");
    assert_eq!(s.preedit(), "你");
    s.press(key(KeyCode::Enter));
    assert_eq!(s.commit(), "你");

    // 其他標點鍵維持字面，不能被 ㄦ 的修正波及。
    for ch in [',', '.', '/', ';'] {
        let mut s = er_session();
        let snap = s.press(Key::char(ch, false));
        assert_eq!(snap.preedit, ch.to_string(), "{ch:?} 仍是字面");
        s.press(key(KeyCode::Enter));
        assert_eq!(s.commit(), ch.to_string(), "{ch:?} 送出字面");
    }
}
