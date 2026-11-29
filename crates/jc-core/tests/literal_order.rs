//! Shift 字面與注音混打時的顯示順序。
//!
//! 實機：`su3cl3` → Shift → `aa` → Shift → `su3cl3` 應是「你好aa你好」。
//! 字面必須留在它被輸入的位置，preedit、units 與 commit 三者順序一致。

use std::sync::Arc;

use jc_core::key::Key;
use jc_core::lattice::{InMemoryLexicon, LexEntry};
use jc_core::session::{DisplayUnitMeta, Session, SessionConfig};
use jc_core::Mode;

fn type_keys(session: &mut Session, keys: &str) {
    for ch in keys.chars() {
        session.press(Key::char(ch, false));
    }
}

/// 英文模式的 Shift 切換後，外殼每個 printable 都送一次 `Literal`。
fn literal(session: &mut Session, text: &str) {
    for ch in text.chars() {
        session.literal(&ch.to_string());
    }
}

/// 從完整詞庫載入；沒有資料時跳過。
///
/// 一定要有雙音節詞條：單字詞庫不會把 `你好` 收成同一個片段，
/// 字面插入點落在片段邊界時才看得到排序錯誤。
fn real_zh_session() -> Option<Session> {
    let path = jc_testdata::path("lexicon/words.tsv")?;
    let text = std::fs::read_to_string(path).expect("讀取注音詞庫");
    let mut lex = InMemoryLexicon::new();
    for line in text.lines() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split('\t');
        let Some(surface) = fields.next() else {
            continue;
        };
        let Some(reading) = fields.next() else {
            continue;
        };
        lex.push(LexEntry::new(surface, reading, 0, 0));
    }
    let mut config = SessionConfig::new(Mode::Mixed);
    config.zh_lexicon = Some(Arc::new(lex));
    Some(Session::new(config))
}

fn real_ja_session() -> Option<Session> {
    let path = jc_testdata::path("packs/ja-lexicon-mozc-v2.pack")?;
    let decoder = jc_core::ja::decode::JaDecoder::open_with_context(&path)
        .expect("載入日文 pack")
        .with_particle_rewrite(true);
    let mut config = SessionConfig::new(Mode::Mixed);
    config.ja = Some(Arc::new(decoder));
    Some(Session::new(config))
}

fn surfaces(session: &Session) -> String {
    session
        .units()
        .iter()
        .map(|unit| unit.surface.as_str())
        .collect()
}

fn keys(session: &Session) -> Vec<String> {
    session
        .units()
        .iter()
        .map(|unit| unit.keys.clone())
        .collect()
}

fn assert_order(session: &mut Session, want: &str, want_keys: &[&str], label: &str) {
    assert_eq!(session.preedit(), want, "{label}: preedit");
    assert_eq!(surfaces(session), want, "{label}: units 順序");
    assert_eq!(keys(session), want_keys, "{label}: units keys");
    for (index, unit) in session.units().iter().enumerate() {
        if want.chars().nth(index) == Some('a') {
            assert_eq!(
                unit.meta,
                DisplayUnitMeta::Literal,
                "{label}: 字面 meta 第 {index} 個"
            );
        }
    }
    let commit = session.commit();
    assert_eq!(commit, want, "{label}: commit 順序");
}

#[test]
fn literal_between_two_zh_segments_keeps_order() {
    let Some(mut s) = real_zh_session() else {
        jc_testdata::report_missing("缺少 lexicon/words.tsv，跳過字面順序測試");
        return;
    };
    type_keys(&mut s, "su3cl3");
    assert_eq!(s.preedit(), "你好", "前置注音");
    literal(&mut s, "aa");
    assert_eq!(s.preedit(), "你好aa", "字面接在已完成注音後");
    type_keys(&mut s, "su3cl3");
    assert_order(
        &mut s,
        "你好aa你好",
        &["su3", "cl3", "a", "a", "su3", "cl3"],
        "兩段注音夾字面",
    );
}

#[test]
fn single_literal_between_two_zh_segments_keeps_order() {
    let Some(mut s) = real_zh_session() else {
        jc_testdata::report_missing("缺少 lexicon/words.tsv，跳過字面順序測試");
        return;
    };
    type_keys(&mut s, "su3cl3");
    literal(&mut s, "a");
    type_keys(&mut s, "su3cl3");
    assert_order(
        &mut s,
        "你好a你好",
        &["su3", "cl3", "a", "su3", "cl3"],
        "單字面",
    );
}

#[test]
fn literal_before_zh_segment_keeps_order() {
    let Some(mut s) = real_zh_session() else {
        jc_testdata::report_missing("缺少 lexicon/words.tsv，跳過字面順序測試");
        return;
    };
    literal(&mut s, "aa");
    type_keys(&mut s, "su3cl3");
    assert_order(&mut s, "aa你好", &["a", "a", "su3", "cl3"], "前導字面");
}

#[test]
fn trailing_literal_stays_after_zh_segment() {
    let Some(mut s) = real_zh_session() else {
        jc_testdata::report_missing("缺少 lexicon/words.tsv，跳過字面順序測試");
        return;
    };
    type_keys(&mut s, "su3cl3");
    literal(&mut s, "aa");
    assert_order(&mut s, "你好aa", &["su3", "cl3", "a", "a"], "尾端字面");
}

/// 注音 lane 之後打撇號或反引號都不得把整段退成原始按鍵。
///
/// 實機：`u ek7m,4` → 一個月；直接打 `'` 曾整段退成 `u ek7m,4'`。反引號
/// 前導路徑也要保留已轉換的文字。
#[test]
fn symbol_prefix_after_zh_lane_keeps_converted_text() {
    let Some(mut s) = real_zh_session() else {
        jc_testdata::report_missing("缺少 lexicon/words.tsv，跳過字面順序測試");
        return;
    };
    type_keys(&mut s, "u ek7m,4");
    assert_eq!(s.preedit(), "一個月", "注音組字");
    type_keys(&mut s, "'");
    let after = s.preedit();
    assert_ne!(after, "u ek7m,4'", "不得退化成原始按鍵");
    assert!(
        after.starts_with("一個月"),
        "標點之後仍要保留轉換結果：{after:?}"
    );
    assert_eq!(surfaces(&s), after, "units 順序要等於 preedit");
    assert_eq!(s.commit(), after, "commit 順序要等於 preedit");

    // 反引號路徑：注音 lane 裡的空白要先由 flush 記進 literal_spans，
    // 下一個前導鍵重整畫面才不會把整段退成原始按鍵。
    let mut backtick = real_zh_session().expect("詞庫");
    type_keys(&mut backtick, "u ek7m,4");
    type_keys(&mut backtick, " ");
    assert_eq!(backtick.preedit(), "一個月 ", "注音 lane 的字面空白");
    type_keys(&mut backtick, "`");
    let after_backtick = backtick.preedit();
    assert!(
        after_backtick.starts_with("一個月 "),
        "反引號不得弄掉已轉換的文字：{after_backtick:?}"
    );
    type_keys(&mut backtick, "'");
    let after = backtick.preedit();
    assert_ne!(after, "u ek7m,4 `'", "不得退化成原始按鍵");
    assert!(
        after.starts_with("一個月 "),
        "前導鍵之後仍要保留轉換結果：{after:?}"
    );
    assert_eq!(surfaces(&backtick), after, "units 順序要等於 preedit");
    assert_eq!(backtick.commit(), after, "commit 順序要等於 preedit");
}

#[test]
fn ja_path_keeps_literal_order() {
    let Some(mut s) = real_ja_session() else {
        jc_testdata::report_missing("缺少 packs/ja-lexicon-mozc-v2.pack，跳過字面順序測試");
        return;
    };
    type_keys(&mut s, "watashi");
    s.ja_live_idle();
    let before = s.preedit();
    assert!(!before.is_empty(), "日文路徑要有輸出");
    literal(&mut s, "aa");
    type_keys(&mut s, "ka");
    let after = s.preedit();
    let pos = after.find("aa").expect("字面要留在畫面上");
    assert!(
        after[..pos].chars().count() == before.chars().count(),
        "字面要接在原本日文之後：before={before:?} after={after:?}"
    );
    assert_eq!(surfaces(&s), after, "units 順序要等於 preedit");
    assert_eq!(s.commit(), after, "commit 順序要等於 preedit");
}
