//! 游標就是插入點：組字中間的 ASCII、字面與日文かな都插在游標，不接尾端。
//!
//! 走真正的引擎路徑：`load_engine_data` → `session_config(Mode::Mixed)` →
//! `Session::press`。缺資料時跳過；`JC_REQUIRE_DATA=1` 會直接失敗。

use jc_core::session::Session;
use jc_core::{Key, KeyCode, Mode};

mod support;

fn new_session() -> Option<Session> {
    let data = support::data()?;
    Some(Session::new(data.session_config(Mode::Mixed)))
}

fn type_keys(session: &mut Session, keys: &str) {
    for ch in keys.chars() {
        session.press(Key::char(ch, false));
    }
}

fn left(session: &mut Session, times: usize) {
    for _ in 0..times {
        session.press(Key::new(KeyCode::ArrowLeft, None, false));
    }
}

fn right(session: &mut Session, times: usize) {
    for _ in 0..times {
        session.press(Key::new(KeyCode::ArrowRight, None, false));
    }
}

fn surfaces(session: &Session) -> Vec<String> {
    session
        .units()
        .iter()
        .map(|unit| unit.surface.clone())
        .collect()
}

fn keys(session: &Session) -> Vec<String> {
    session
        .units()
        .iter()
        .map(|unit| unit.keys.clone())
        .collect()
}

/// 我 <left> a：字面插在游標，游標停在 a 之後。
#[test]
fn literal_insert_lands_at_cursor_not_tail() {
    let Some(mut session) = new_session() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    session.literal("我");
    left(&mut session, 1);
    assert_eq!(session.snapshot().cursor_rune, 0, "游標在「我」前面");

    session.literal("a");
    let snap = session.snapshot();
    assert_eq!(snap.preedit, "a我", "字面要插在游標，不是尾巴");
    assert_eq!(snap.cursor_rune, 1, "游標停在 a 之後");
    assert_eq!(surfaces(&session), ["a", "我"], "units 順序等於畫面");
    assert_eq!(keys(&session), ["a", "我"], "keys 保持原始輸入順序");
}

/// 我 <left> 12345：多位數 ASCII 全插在游標，不是接在「我」後面。
#[test]
fn ascii_keys_insert_land_at_cursor() {
    let Some(mut session) = new_session() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    session.literal("我");
    left(&mut session, 1);
    type_keys(&mut session, "12345");
    let snap = session.snapshot();
    assert_eq!(snap.preedit, "12345我", "ASCII 要插在游標，不是尾巴");
    assert_eq!(snap.cursor_rune, 5, "游標停在 12345 之後");
    assert_eq!(surfaces(&session), ["1", "2", "3", "4", "5", "我"]);
}

/// 我 <left> <right> a：回到結尾後照舊插在結尾。
#[test]
fn literal_after_return_to_end_lands_at_end() {
    let Some(mut session) = new_session() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    session.literal("我");
    left(&mut session, 1);
    right(&mut session, 1);
    session.literal("a");
    let snap = session.snapshot();
    assert_eq!(snap.preedit, "我a", "游標在結尾時字面接尾端");
    assert_eq!(snap.cursor_rune, 2, "游標停在 a 之後");
}

/// ㄋ <left> a（字面）：插在未完成注音之前，不是尾巴。
#[test]
fn literal_insert_lands_at_cursor_in_zh_lane() {
    let Some(mut session) = new_session() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    type_keys(&mut session, "n");
    left(&mut session, 1);
    let before = session.snapshot();
    assert_eq!(before.cursor_rune, 0, "游標在注音符號前面");

    session.literal("a");
    let snap = session.snapshot();
    assert_eq!(snap.preedit, "aㄙ", "字面要插在游標，不是尾巴");
    assert_eq!(snap.cursor_rune, 1, "游標停在 a 之後");
    assert_eq!(surfaces(&session), ["a", "ㄙ"], "units 順序等於畫面");
}

/// かな <left> a（字面）：插在かな之前，不是尾巴。
#[test]
fn literal_insert_lands_at_cursor_in_ja_lane() {
    let Some(mut session) = new_session() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    type_keys(&mut session, "wa");
    if session.snapshot().preedit != "わ" {
        jc_testdata::report_missing("日文資料未載入，略過かな插入測試");
        return;
    }
    left(&mut session, 1);
    assert_eq!(session.snapshot().cursor_rune, 0, "游標在かな前面");

    session.literal("a");
    let snap = session.snapshot();
    assert_eq!(snap.preedit, "aわ", "字面要插在游標，不是尾巴");
    assert_eq!(snap.cursor_rune, 1, "游標停在 a 之後");
    assert_eq!(surfaces(&session), ["a", "わ"], "units 順序等於畫面");
}

/// 英文 run 中間的 ASCII 按鍵插在游標，右側字母不消失。
#[test]
fn ascii_key_insert_lands_at_cursor_in_english_run() {
    let Some(mut session) = new_session() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    type_keys(&mut session, "hello");
    if session.snapshot().preedit != "hello" {
        jc_testdata::report_missing("英文詞表未載入，略過英文中間插入測試");
        return;
    }
    left(&mut session, 2);
    assert_eq!(session.snapshot().cursor_rune, 3, "游標在 l 與 o 之間");

    session.press(Key::char('1', false));
    let snap = session.snapshot();
    assert_eq!(snap.preedit, "hel1lo", "ASCII 要插在游標，不是尾巴");
    assert_eq!(snap.cursor_rune, 4, "游標停在 1 之後");
}
