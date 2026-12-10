//! `Snapshot.segments` 必須依序覆蓋整段 preedit（I-5）。
//!
//! 字面（英數、標點）與空白過去只存在於 preedit，沒有對應片段；外殼因此
//! 找不到底線要畫到哪裡。這裡走引擎實際按鍵路徑，逐鍵送出後檢查
//! segments 的相鄰性與完整覆蓋。

use std::sync::Arc;

use ht_core::session::{Session, SessionConfig};
use ht_core::{Key, KeyCode, Mode, Segment};

mod support;

fn press_chars(session: &mut Session, keys: &str) {
    for ch in keys.chars() {
        session.press(Key::char(ch, false));
    }
}

fn press_space(session: &mut Session) {
    session.press(Key::new(KeyCode::Space, None, false));
}

/// 片段必須從 0 連到 preedit 結尾，中間沒有洞或重疊。
fn assert_covers(session: &Session, label: &str) {
    let snapshot = session.snapshot();
    let preedit = snapshot.preedit.as_str();
    let mut at = 0usize;
    for segment in &snapshot.segments {
        assert_eq!(segment.start, at, "{label}：片段要相鄰、不能有洞");
        assert!(segment.end > segment.start, "{label}：片段不能是空的");
        assert!(
            preedit.is_char_boundary(segment.start) && preedit.is_char_boundary(segment.end),
            "{label}：片段要落在字元邊界"
        );
        at = segment.end;
    }
    assert_eq!(at, preedit.len(), "{label}：片段要覆蓋整段 preedit");

    let joined: String = snapshot
        .segments
        .iter()
        .map(|segment| &preedit[segment.start..segment.end])
        .collect();
    assert_eq!(joined, preedit, "{label}：片段串接要等於 preedit");
    assert_eq!(
        session.segments(),
        snapshot.segments,
        "{label}：segments() 與 Snapshot.segments 要是同一份"
    );
}

fn rune_count(session: &Session) -> usize {
    let snapshot = session.snapshot();
    snapshot
        .segments
        .iter()
        .map(|segment| snapshot.preedit[segment.start..segment.end].chars().count())
        .sum()
}

fn has_lang(session: &Session, lang: ht_core::Lang) -> bool {
    session
        .snapshot()
        .segments
        .iter()
        .any(|segment| segment.mode == lang)
}

#[test]
fn segments_cover_trailing_space_after_zhuyin() {
    let Some(mut session) = support::zh_session(Mode::Mixed, false) else {
        ht_testdata::report_missing("缺少注音詞典，跳過尾端空白覆蓋測試");
        return;
    };
    press_chars(&mut session, "su3");
    assert_eq!(session.preedit(), "你");
    press_space(&mut session);
    assert_eq!(session.preedit(), "你 ", "尾端空白要留在 preedit");
    assert_covers(&session, "su3 空白");
    assert!(
        has_lang(&session, ht_core::Lang::En),
        "空白要有字面片段：{:?}",
        session.segments()
    );
}

#[test]
fn segments_cover_pending_zhuyin_without_completed_syllable() {
    let Some(mut session) = support::zh_session(Mode::Mixed, false) else {
        ht_testdata::report_missing("缺少注音詞典，跳過未完成注音覆蓋測試");
        return;
    };
    press_chars(&mut session, "n");
    assert_eq!(session.preedit(), "ㄙ");
    assert_covers(&session, "未完成注音");
    assert_eq!(
        session.segments(),
        vec![Segment::new(
            0,
            "ㄙ".len(),
            ht_core::Lang::Zh,
            ht_core::segment::Script::Bopomofo
        )],
        "未完成注音要有注音片段"
    );
}

#[test]
fn segments_cover_ja_conversion_followed_by_literal() {
    let Some(decoder) = support::ja_decoder_copy() else {
        ht_testdata::report_missing("缺少日文詞典，跳過日文字面覆蓋測試");
        return;
    };
    let mut config = SessionConfig::new(Mode::Mixed);
    config.ja = Some(Arc::new(decoder));
    let mut session = Session::new(config);
    press_chars(&mut session, "watashi");
    session.ja_live_idle();
    assert_eq!(session.preedit(), "私");
    press_chars(&mut session, "xy");
    assert_eq!(session.preedit(), "私xy", "日文轉換後接英文字面");
    assert_covers(&session, "私xy");
    assert_eq!(rune_count(&session), 3, "三個 rune 都要有片段");
    assert!(has_lang(&session, ht_core::Lang::Ja), "私 要是日文片段");
    assert!(has_lang(&session, ht_core::Lang::En), "xy 要有字面片段");
}

#[test]
fn segments_cover_english_and_zh_in_mixed_run() {
    let Some(mut session) = support::zh_session(Mode::Mixed, false) else {
        ht_testdata::report_missing("缺少注音詞典，跳過英中混打覆蓋測試");
        return;
    };
    press_chars(&mut session, "hello");
    press_chars(&mut session, "su3");
    assert_eq!(session.preedit(), "hello你");
    assert_covers(&session, "hello你");
    assert!(has_lang(&session, ht_core::Lang::En), "hello 要是英文片段");
    assert!(has_lang(&session, ht_core::Lang::Zh), "你 要是中文片段");
}
