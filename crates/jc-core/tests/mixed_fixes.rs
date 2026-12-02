//! R17–R21 實機回報的回歸。
//!
//! 方向鍵、選字只套用不送出、單字編輯範圍與英文／羅馬字判定。測試盡量用
//! 小型詞典與明確的英文詞表，結果不受出貨資料版本影響。

use std::sync::Arc;

use jc_core::key::Key;
use jc_core::lattice::{InMemoryLexicon, LexEntry};
use jc_core::mixed::{Dictionary, English, Word};
use jc_core::session::{Session, SessionConfig};
use jc_core::{KeyCode, Mode};

mod support;

fn key(code: KeyCode) -> Key {
    Key::new(code, None, false)
}

fn type_keys(session: &mut Session, keys: &str) {
    for ch in keys.chars() {
        session.press(Key::char(ch, false));
    }
}

fn surfaces(session: &Session) -> Vec<String> {
    session
        .candidates()
        .iter()
        .map(|candidate| candidate.surface.clone())
        .collect()
}

fn units(session: &Session) -> Vec<(String, String)> {
    session
        .units()
        .iter()
        .map(|unit| (unit.surface.clone(), unit.keys.clone()))
        .collect()
}

fn zh_session(entries: &[(&str, &str, i32)]) -> Session {
    let mut lexicon = InMemoryLexicon::new();
    for &(surface, reading, cost) in entries {
        lexicon.push(LexEntry::new(surface, reading, cost, 0));
    }
    let mut config = SessionConfig::new(Mode::Mixed);
    config.zh_lexicon = Some(Arc::new(lexicon));
    Session::new(config)
}

fn wo_session() -> Session {
    zh_session(&[("我", "ㄨㄛˇ", 0), ("窩", "ㄨㄛˇ", 10)])
}

fn ja_session() -> Option<Session> {
    let decoder = support::ja_decoder_copy()?;
    let mut config = SessionConfig::new(Mode::Mixed);
    config.ja = Some(Arc::new(decoder));
    Some(Session::new(config))
}

fn english_session() -> Session {
    let dictionary = Dictionary::new([Word::new("case", 100.0), Word::new("hello", 100.0)]);
    let mut config = SessionConfig::new(Mode::Mixed);
    config.english = Some(Arc::new(English::new(Some(dictionary))));
    config.english_autocomplete = true;
    Session::new(config)
}

fn keys_for(reading: &str) -> String {
    let keyboard = jc_core::zh::Keyboard::standard();
    let syllable = jc_core::zh::Syllable::parse(reading).expect("合法注音");
    keyboard.keys(&syllable).expect("注音有按鍵")
}

/// R17：注音還沒打完時 ↓ 開窗，第二次 ↓ 要在同一份清單往下移，不能每次
/// 重新開窗把高亮歸零。↑ 已在同一條路徑，這裡鎖 ↓ 的對稱。
#[test]
fn r17_down_moves_inside_open_pending_candidate_window() {
    let mut s = wo_session();
    type_keys(&mut s, "ji");
    let opened = s.press(key(KeyCode::Down));
    assert!(opened.navigating, "第一次 ↓ 要開候選窗");
    assert!(!opened.candidates.is_empty(), "待定注音要有候選");
    assert!(
        opened.candidates.len() > 1,
        "測試需要多於一項：{:?}",
        surfaces(&s)
    );

    let moved = s.press(key(KeyCode::Down));
    assert_eq!(
        moved.highlighted, 1,
        "候選窗開著時 ↓ 要移到下一列，不能重開清單"
    );
    assert_eq!(moved.preedit, "ㄨㄛ", "移動高亮不能改組字");
}

/// R17 追加：↓ 在已開的候選窗內永遠是「下一項」，不是關窗。
#[test]
fn r17_down_never_closes_the_candidate_window() {
    let mut s = wo_session();
    type_keys(&mut s, "ji3");
    s.press(key(KeyCode::Down));
    assert!(s.snapshot().navigating);
    let before = s.snapshot().highlighted;
    let moved = s.press(key(KeyCode::Down));
    assert!(moved.navigating, "↓ 不得關窗");
    assert_eq!(moved.highlighted, before + 1, "↓ 移到下一項");
    assert!(!moved.candidates.is_empty(), "清單仍在");
}

/// 候選窗開著時 printable 不得插入字元，也不得偷偷變成 literal。
#[test]
fn r17_candidate_window_blocks_printable_input() {
    let mut s = wo_session();
    type_keys(&mut s, "ji3");
    s.press(key(KeyCode::Down));
    let before = s.preedit();
    let units_before = units(&s);
    let snap = s.press(Key::char('a', false));
    assert_eq!(snap.preedit, before, "候選窗開著時不能插入 a");
    assert_eq!(units(&s), units_before, "unit surface／keys 不能默默改變");
    assert!(snap.navigating, "窗仍開著；要 Esc 或選定才恢復輸入");
}

/// 候選窗開著時 PgUp／PgDn 不攔，直接交還應用程式。
#[test]
fn r17_candidate_window_does_not_intercept_page_keys() {
    let mut s = wo_session();
    type_keys(&mut s, "ji3");
    s.press(key(KeyCode::Down));
    let before = s.preedit();
    let highlight = s.snapshot().highlighted;
    for code in [KeyCode::PageUp, KeyCode::PageDown] {
        let snap = s.press(key(code));
        assert!(!s.last_key_consumed(), "{code:?} 要交還應用程式");
        assert_eq!(snap.preedit, before, "{code:?} 不能改組字");
        assert_eq!(snap.highlighted, highlight, "{code:?} 不能換頁或換候選");
    }
}

#[test]
fn r18_japanese_candidate_selection_keeps_composition() {
    let Some(mut s) = ja_session() else {
        jc_testdata::report_missing("缺少 ja pack，跳過 R18");
        return;
    };
    type_keys(&mut s, "ca");
    assert_eq!(s.preedit(), "か");

    let opened = s.press(key(KeyCode::Down));
    assert!(opened.navigating, "↓ 要開候選窗");
    assert_eq!(opened.candidates[0].surface, "か", "第一項是目前值");

    let applied = s.choose_candidate(0).expect("選目前值要成功");
    assert_eq!(applied.preedit, "か", "選字只套用，不改變目前字面");
    assert!(applied.composing(), "選字後仍在組字");
    assert_eq!(s.commit_text(), "か", "Enter 才會送出目前組字");

    // 非目前值也要只套用：選片假名カ後仍留在組字。
    let mut s = ja_session().expect("ja pack");
    type_keys(&mut s, "ca");
    let opened = s.press(key(KeyCode::Down));
    let kana = opened
        .candidates
        .iter()
        .position(|candidate| candidate.surface == "カ")
        .expect("要有カ候選");
    let applied = s.choose_candidate(kana).expect("選カ要成功");
    assert_eq!(applied.preedit, "カ");
    assert!(applied.composing(), "選カ後仍在組字");
    s.press(key(KeyCode::Enter));
    assert_eq!(s.commit(), "カ", "第二次 Enter 才送出");
}

/// R18：注音候選也走同一條路徑，選字後保留組字；只有 Enter 會送出。
#[test]
fn r18_zh_candidate_selection_keeps_composition() {
    let mut s = wo_session();
    type_keys(&mut s, "ji3");
    s.press(key(KeyCode::Down));
    let index = s
        .candidates()
        .iter()
        .position(|candidate| candidate.surface == "窩")
        .expect("要有窩候選");
    let applied = s.choose_candidate(index).expect("選窩");
    assert_eq!(applied.preedit, "窩");
    assert!(applied.composing(), "選字後仍要能繼續組字");
}

/// R19：兩個詞的長句改第一個詞的一個字，第二個詞的 surface 與 keys 不變。
#[test]
fn r19_editing_first_word_keeps_second_word_units() {
    let Some(mut s) = support::zh_session(Mode::Mixed, true) else {
        jc_testdata::report_missing("缺少 build-zh-bigram，跳過 R19");
        return;
    };
    let first = keys_for("ㄐㄧㄣ");
    let rest = format!(
        "{}{}{}{}",
        keys_for("ㄊㄧㄢ"),
        keys_for("ㄊㄧㄢ"),
        keys_for("ㄑㄧˋ"),
        ""
    );
    type_keys(&mut s, &format!("{first}{rest}"));
    let before = s.preedit();
    assert!(before.chars().count() >= 4, "長句太短：{before:?}");
    let before_units = units(&s);
    let second_word = before_units[before_units.len() - 2..].to_vec();

    // 游標回到第一個字，↓ 只對它開窗，選回原始按鍵。
    for _ in 0..before_units.len() {
        s.press(key(KeyCode::ArrowLeft));
    }
    s.press(key(KeyCode::Down));
    let raw = s
        .candidates()
        .iter()
        .position(|candidate| candidate.surface.is_ascii())
        .expect("候選要有原始輸入");
    s.choose_candidate(raw).expect("選原始輸入");

    let after = units(&s);
    let changed = before_units
        .iter()
        .zip(after.iter())
        .filter(|(left, right)| left != right)
        .count()
        .max(before_units.len().abs_diff(after.len()));
    assert!(changed <= 4, "一次編輯不得改超過 4 個顯示單位：{changed}");
    assert_eq!(
        after[after.len() - 2..].to_vec(),
        second_word,
        "詞外的 unit surface／keys 必須完全不動：{after:?}"
    );
}

/// R19：中文段改一個字只留在同一個詞內，不得出現日文或整段英文。
#[test]
fn r19_editing_one_zh_word_does_not_switch_language() {
    let Some(mut s) = support::zh_session(Mode::Mixed, true) else {
        jc_testdata::report_missing("缺少 build-zh-bigram，跳過 R19");
        return;
    };
    type_keys(
        &mut s,
        &format!(
            "{}{}{}{}",
            keys_for("ㄐㄧㄣ"),
            keys_for("ㄊㄧㄢ"),
            keys_for("ㄊㄧㄢ"),
            keys_for("ㄑㄧˋ")
        ),
    );
    let before = s.preedit();
    let count = s.units().len();
    for _ in 0..count {
        s.press(key(KeyCode::ArrowLeft));
    }
    s.press(key(KeyCode::Down));
    let raw = s
        .candidates()
        .iter()
        .position(|candidate| candidate.surface.is_ascii())
        .expect("候選要有原始輸入");
    s.choose_candidate(raw).expect("選原始輸入");

    let after = s.preedit();
    let tail: String = before.chars().skip(2).collect();
    assert!(after.ends_with(&tail), "第二個詞不能變：{after:?}");
    let suffix = &after[after.len() - tail.len()..];
    assert!(
        suffix
            .chars()
            .any(|ch| ('\u{4e00}'..='\u{9fff}').contains(&ch)),
        "中文段落不能變成日文／英文：{after:?}"
    );
    assert!(
        !suffix
            .chars()
            .any(|ch| ('\u{3040}'..='\u{30ff}').contains(&ch)),
        "中文段落不能出現かな：{after:?}"
    );
}

// R21 英文／羅馬字判定由
// `jc-engine/tests/mixed_fixes_data.rs::r21_real_dictionary_word_resolution`
// 用出貨詞典在引擎子行程驗同一組輸入與候選；core 這三條是 R21 實機回歸，
// 依鐵則保留，不因重複而刪。

/// R21：英文詞典的完整單字保持英文；完整短羅馬字轉かな；不完整又不像
/// 英文詞的 `hellp` 保持英文。
#[test]
fn r21_english_and_romaji_resolution() {
    for (input, want) in [
        ("case", "case"),
        ("hello", "hello"),
        ("ca", "か"),
        ("se", "せ"),
        ("hellp", "hellp"),
    ] {
        let mut s = english_session();
        type_keys(&mut s, input);
        assert_eq!(s.preedit(), want, "{input} 的顯示");
    }
}

/// R21：顯示英文時 ↓ 要能選到日文轉換；顯示かな時要能選回原始英文。
#[test]
fn r21_both_readings_are_in_candidate_list() {
    let mut s = english_session();
    type_keys(&mut s, "case");
    assert_eq!(s.preedit(), "case");
    s.press(key(KeyCode::Down));
    let list = surfaces(&s);
    assert!(
        list.contains(&"かせ".to_string()),
        "英文詞 case 的候選要能選日文：{list:?}"
    );

    let mut s = english_session();
    type_keys(&mut s, "ca");
    assert_eq!(s.preedit(), "か");
    s.press(key(KeyCode::Down));
    let list = surfaces(&s);
    assert!(
        list.contains(&"ca".to_string()),
        "かな候選要能選回原始羅馬字：{list:?}"
    );
}

/// R21：`hellp` 不完整又不像英文詞時仍保留英文，但候選要提供日文解析。
#[test]
fn r21_hellp_stays_english_but_offers_kana() {
    let mut s = english_session();
    type_keys(&mut s, "hellp");
    assert_eq!(s.preedit(), "hellp");
    s.press(key(KeyCode::Down));
    let list = surfaces(&s);
    assert!(
        list.iter().any(|surface| surface
            .chars()
            .any(|ch| { ('\u{3040}'..='\u{30ff}').contains(&ch) })),
        "hellp 的候選要能選日文解析：{list:?}"
    );
}
