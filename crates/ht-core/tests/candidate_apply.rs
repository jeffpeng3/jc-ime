//! C-02：候選套用只依 `ApplyKind` 分派。
//!
//! 這些測試鎖住使用者看得到的結果：每一種套用型別都走同一條 `choose_candidate`
//! 路徑，選單仍一次送出、注音與日文只換片段、英文 run 不重播整段、字面
//! 羅馬字只換尾巴，以及連續選字後再打字不再 panic。

use std::sync::Arc;

use ht_core::ja::live;
use ht_core::key::Key;
use ht_core::lattice::{InMemoryLexicon, LexEntry};
use ht_core::session::{Session, SessionConfig};
use ht_core::{KeyCode, Mode};

mod support;

fn key(code: KeyCode) -> Key {
    Key::new(code, None, false)
}

fn type_keys(session: &mut Session, keys: &str) {
    for ch in keys.chars() {
        session.press(Key::char(ch, false));
    }
}

fn choose_surface(session: &mut Session, surface: &str) -> usize {
    let at = session
        .candidates()
        .iter()
        .position(|candidate| candidate.surface == surface)
        .unwrap_or_else(|| {
            let list: Vec<&str> = session
                .candidates()
                .iter()
                .map(|candidate| candidate.surface.as_str())
                .collect();
            panic!("候選 {surface} 找不到：{list:?}")
        });
    session.choose_candidate(at).expect("候選要能套用");
    at
}

fn zh_session() -> Session {
    let mut lexicon = InMemoryLexicon::new();
    for (surface, reading, cost) in [("我", "ㄨㄛˇ", 0), ("窩", "ㄨㄛˇ", 10)] {
        lexicon.push(LexEntry::new(surface, reading, cost, 0));
    }
    let mut config = SessionConfig::new(Mode::Mixed);
    config.zh_lexicon = Some(Arc::new(lexicon));
    Session::new(config)
}

fn ja_session(live_enabled: bool) -> Option<Session> {
    let decoder = support::ja_decoder_copy()?.with_particle_rewrite(true);
    let mut config = SessionConfig::new(Mode::Mixed);
    config.ja = Some(Arc::new(decoder));
    config.ja_only = true;
    config.ja_live = live::Config {
        enabled: live_enabled,
        idle_delay: std::time::Duration::ZERO,
        ..live::Config::default()
    };
    Some(Session::new(config))
}

/// `ApplyKind::Menu`：選單候選插入即送出，只送一次。
#[test]
fn menu_applies_once() {
    let mut s = Session::new(SessionConfig::new(Mode::Mixed));
    let opened = s.open_symbol_menu();
    let expected = opened.candidates[0].surface.clone();
    s.choose_candidate(0).expect("選單候選要能套用");
    assert_eq!(s.preedit(), "", "選單一次送出，不留組字");
    assert_eq!(s.commit(), expected, "只插入一次");
    assert_eq!(s.commit(), "", "同一次選取不能被送出兩次");
}

/// `ApplyKind::TypedReplace`：英文補全改寫 `typed()`，不重播整段組字。
#[test]
fn typed_replace_completes_english_run() {
    let mut s = Session::new(SessionConfig::new(Mode::Mixed));
    type_keys(&mut s, "hell");
    let opened = s.press(key(KeyCode::Tab));
    assert!(opened.navigating, "Tab 進入英文候選選取");
    choose_surface(&mut s, "hello");
    assert_eq!(s.preedit(), "hello", "補完後只留整段英文");
    assert_eq!(s.commit(), "hello");
}

/// `ApplyKind::UnitReplace`：注音顯示字元只換 target 的 keys。
#[test]
fn unit_replace_changes_one_zh_syllable() {
    let mut s = zh_session();
    type_keys(&mut s, "ji3");
    s.press(key(KeyCode::Down));
    choose_surface(&mut s, "窩");
    assert_eq!(s.preedit(), "窩", "只換一個音節，組字留著");
    assert_eq!(s.commit(), "窩");
}

/// `ApplyKind::JaLiteralUnit`：live 關閉時直接換日文 unit，不重播按鍵。
#[test]
fn ja_literal_unit_replaces_display_without_live() {
    let Some(mut s) = ja_session(false) else {
        return;
    };
    type_keys(&mut s, "watashi");
    s.press(key(KeyCode::Down));
    choose_surface(&mut s, "わたし");
    assert_eq!(s.preedit(), "わたし", "直接換成選中的日文 unit");
    assert!(s.snapshot().composing(), "選字後仍在組字");
    assert_eq!(s.commit(), "わたし");
}

/// `ApplyKind::JaUnitFix`：live 開啟時由控制器修 unit，其他片段不動。
#[test]
fn ja_unit_fix_keeps_other_segments() {
    let Some(mut s) = ja_session(true) else {
        return;
    };
    type_keys(&mut s, "watashi");
    s.press(key(KeyCode::Down));
    choose_surface(&mut s, "わたし");
    assert_eq!(s.preedit(), "わたし");
    assert!(s.snapshot().composing(), "選字後仍在組字");
    assert_eq!(s.commit(), "わたし");
}

/// `ApplyKind::Run`：外殼直接選整段英文 run，不留下半個 target。
#[test]
fn run_applies_whole_english_pending() {
    let mut s = Session::new(SessionConfig::new(Mode::Mixed));
    type_keys(&mut s, "hello");
    // UI 直接指定高亮，不先按 ↓；候選沒有 mixed_choices，走 Run。
    s.select(0);
    assert_eq!(s.preedit(), "hello");
    s.choose_candidate(0).expect("整段英文 run 要能套用");
    assert_eq!(s.commit(), "hello", "整段 run 原樣送出");
}

/// `ApplyKind::LiteralToken`：字面羅馬字只換尾巴那幾個字元。
#[test]
fn literal_token_replaces_only_tail() {
    let mut s = Session::new(SessionConfig::new(Mode::Mixed));
    s.literal("kyo");
    for _ in 0..3 {
        s.press(key(KeyCode::ArrowLeft));
    }
    s.press(key(KeyCode::Down));
    choose_surface(&mut s, "きょ");
    assert_eq!(s.preedit(), "きょ", "只換 k、y、o 三個字元");
    assert_eq!(
        s.units()
            .iter()
            .map(|unit| unit.surface.as_str())
            .collect::<String>(),
        "きょ"
    );
    assert_eq!(s.commit(), "きょ");
}

/// `ji3 ↓ 選0 ↓ 選1 ji3`：不再 panic，兩串 `ji3` 都進到結果。
///
/// 選單/字面片段套用後，target 指向的舊片段與當下按鍵流已經不同步；
/// 空候選清單沒有第 2 項可插。正確結果是把原始輸入放回第 1 項，下一次
/// 重建再照常解碼，兩個音節都保留。
#[test]
fn consecutive_selection_then_typing_does_not_panic() {
    let mut s = zh_session();
    type_keys(&mut s, "ji3");
    s.press(key(KeyCode::Down));
    s.choose_candidate(0).expect("選目前值");
    s.press(key(KeyCode::Down));
    s.choose_candidate(1).expect("選原始輸入");
    assert_eq!(s.preedit(), "ji3", "選回原始輸入");

    type_keys(&mut s, "ji3");
    assert_eq!(s.preedit(), "我我", "兩串 ji3 都保留，沒有吞鍵");
    assert_eq!(s.commit(), "我我");
}
