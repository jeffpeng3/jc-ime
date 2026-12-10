//! 日文 unit 的 keys 不變量與片假名畫面回查。
//!
//! keys 是使用者按下的原始 ASCII 鍵，候選一律由 keys 還原讀音；畫面是
//! `ワタ` 只是顯示與排序結果，不能讓平假名讀音從候選消失。

use std::sync::Arc;

use ht_core::key::Key;
use ht_core::lattice::{InMemoryLexicon, LexEntry};
use ht_core::learn::writer::{self, LearnOp};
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

fn keys(session: &Session) -> Vec<String> {
    session
        .units()
        .iter()
        .map(|unit| unit.keys.clone())
        .collect()
}

fn surfaces(session: &Session) -> Vec<String> {
    session
        .candidates()
        .iter()
        .map(|candidate| candidate.surface.clone())
        .collect()
}

/// 每個 unit 的 keys 只能是 ASCII，且串接等於原始鍵序。
fn assert_keys_invariant(session: &Session, typed: &str) {
    let mut joined = String::new();
    for unit in session.units() {
        assert!(
            unit.keys.is_ascii(),
            "unit {:?} 的 keys {:?} 含非 ASCII",
            unit.surface,
            unit.keys
        );
        joined.push_str(&unit.keys);
    }
    assert_eq!(joined, typed, "unit keys 串接必須等於原始鍵序");
}

fn zh_session() -> Session {
    let mut lex = InMemoryLexicon::new();
    for (surface, reading) in [("我", "ㄨㄛˇ"), ("你", "ㄋㄧˇ"), ("好", "ㄏㄠˇ")] {
        lex.push(LexEntry::new(surface, reading, 0, 0));
    }
    let mut config = SessionConfig::new(Mode::Mixed);
    config.zh_lexicon = Some(Arc::new(lex));
    Session::new(config)
}

fn ja_config(particle: bool) -> Option<SessionConfig> {
    let decoder = support::ja_decoder_copy()?.with_particle_rewrite(particle);
    let mut config = SessionConfig::new(Mode::Mixed);
    config.ja = Some(Arc::new(decoder));
    config.ja_only = true;
    config.ja_live = ht_core::ja::live::Config {
        enabled: true,
        idle_delay: std::time::Duration::ZERO,
        ..ht_core::ja::live::Config::default()
    };
    Some(config)
}

/// `wata` 是わ、た兩個 unit；↓ 對 `た` 要列 `た` 與原始按鍵 `ta`，
/// 對 `わ` 要列 `わ` 與 `wa`。
#[test]
fn wata_units_keep_raw_keys_and_candidates_include_kana() {
    let mut s = Session::new(SessionConfig::new(Mode::Mixed));
    type_keys(&mut s, "wata");
    assert_eq!(s.preedit(), "わた");
    assert_eq!(keys(&s), ["wa", "ta"]);
    assert_keys_invariant(&s, "wata");

    let snap = s.press(key(KeyCode::Down));
    let list: Vec<&str> = snap.candidates.iter().map(|c| c.surface.as_str()).collect();
    assert!(list.contains(&"た"), "候選缺 た：{list:?}");
    assert!(list.contains(&"ta"), "候選缺 ta：{list:?}");
    s.press(key(KeyCode::Escape));

    s.press(key(KeyCode::ArrowLeft));
    let snap = s.press(key(KeyCode::Down));
    let list: Vec<&str> = snap.candidates.iter().map(|c| c.surface.as_str()).collect();
    assert!(list.contains(&"わ"), "候選缺 わ：{list:?}");
    assert!(list.contains(&"wa"), "候選缺 wa：{list:?}");
}

/// 學習把 `ワタ` 釘在第一時，keys 仍是 wa／ta，候選仍能選回 `わた`。
#[test]
fn learned_katakana_still_returns_to_hiragana() {
    let Some(mut config) = ja_config(false) else {
        ht_testdata::report_missing("缺少 ja pack，跳過");
        return;
    };
    let mut ops = Vec::new();
    for _ in 0..40 {
        ops.push(LearnOp::Namespace {
            language: ht_core::personal::LanguageId::Ja,
            surface: "ワタ".to_string(),
            reading: "わ た".to_string(),
            left: String::new(),
            weight: 2,
            at: 10,
            short: false,
        });
    }
    writer::commit(&mut config.personal, &ops);
    let mut s = Session::new(config);
    type_keys(&mut s, "wata");
    s.ja_live_idle();

    assert_eq!(keys(&s), ["wa", "ta"], "keys 不能變成ワタ");
    assert_keys_invariant(&s, "wata");
    let list = surfaces(&s);
    assert!(list.contains(&"わた".to_string()), "候選缺 わた：{list:?}");
    assert!(list.contains(&"ワタ".to_string()), "候選缺 ワタ：{list:?}");

    // 逐 unit 選回平假名：先 タ→た，再 ワ→わ，畫面回到 わた。
    let snap = s.press(key(KeyCode::Down));
    let index = snap
        .candidates
        .iter()
        .position(|candidate| candidate.surface == "た")
        .expect("た 在候選裡");
    let snap = s.choose_candidate(index).expect("選 た");
    assert_eq!(snap.preedit, "ワた");
    assert_keys_invariant(&s, "wata");

    s.press(key(KeyCode::ArrowLeft));
    s.press(key(KeyCode::ArrowLeft));
    let snap = s.press(key(KeyCode::Down));
    let index = snap
        .candidates
        .iter()
        .position(|candidate| candidate.surface == "わ")
        .expect("わ 在候選裡");
    let snap = s.choose_candidate(index).expect("選 わ");
    assert_eq!(snap.preedit, "わた", "可以從候選選回平假名");
    assert_keys_invariant(&s, "wata");
    assert_eq!(keys(&s), ["wa", "ta"]);
}

/// 資料路徑的 keys 不變量：日文、注音與英文待定字。
#[test]
fn data_units_keys_are_ascii_and_match_typed() {
    for input in [
        "wata", "watashi", "gakkou", "kyou", "toukyou", "ko-hi-", "densha", "kka", "kyo",
    ] {
        let Some(config) = ja_config(false) else {
            ht_testdata::report_missing("缺少 ja pack，跳過日文");
            break;
        };
        let mut s = Session::new(config);
        type_keys(&mut s, input);
        assert_keys_invariant(&s, input);
        s.ja_live_idle();
        assert_keys_invariant(&s, input);
    }

    for input in ["ji3", "su3cl3", "ni3hao3"] {
        let mut s = zh_session();
        type_keys(&mut s, input);
        assert_keys_invariant(&s, input);
    }

    let mut s = Session::new(SessionConfig::new(Mode::Mixed));
    type_keys(&mut s, "hello");
    assert_keys_invariant(&s, "hello");
}

/// 移除解碼器層的片假名過濾後，一般漢字與外來語維持原本排名。
#[test]
fn data_conversion_order_is_unchanged() {
    let Some(mut s) = ja_config(true).map(Session::new) else {
        ht_testdata::report_missing("缺少 ja pack，跳過");
        return;
    };
    type_keys(&mut s, "gakkou");
    s.ja_live_idle();
    assert_eq!(s.preedit(), "学校", "gakkou 不能退成 がっこう");
    assert_keys_invariant(&s, "gakkou");

    let Some(mut coffee) = ja_config(true).map(Session::new) else {
        ht_testdata::report_missing("缺少 ja pack，跳過");
        return;
    };
    type_keys(&mut coffee, "ko-hi-");
    coffee.ja_live_idle();
    assert_eq!(
        coffee.candidates().first().map(|c| c.surface.as_str()),
        Some("コーヒー"),
        "コーヒー 要是第一名"
    );
    assert!(surfaces(&coffee).contains(&"コーヒー".to_string()));
}
