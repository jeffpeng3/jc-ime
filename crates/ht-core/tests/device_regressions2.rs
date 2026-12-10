//! 實機回報 R6–R15 的回歸。
//!
//! R6–R10、R13 走 `Session::press` 的真實路徑，詞典用小型 `InMemoryLexicon`；
//! R11、R14、R15 需要出貨詞典才能重現長句退化，資料包缺席時整組跳過。

use std::sync::Arc;

use ht_core::key::Key;
use ht_core::lattice::{InMemoryLexicon, LexEntry};
use ht_core::session::{Session, SessionConfig};
use ht_core::{KeyCode, Mode};

fn key(code: KeyCode) -> Key {
    Key::new(code, None, false)
}

fn type_keys(session: &mut Session, keys: &str) {
    for ch in keys.chars() {
        session.press(Key::char(ch, false));
    }
}

fn units(session: &Session) -> Vec<(String, String)> {
    session
        .units()
        .iter()
        .map(|unit| (unit.surface.clone(), unit.keys.clone()))
        .collect()
}

fn surfaces(session: &Session) -> Vec<String> {
    session
        .units()
        .iter()
        .map(|unit| unit.surface.clone())
        .collect()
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

fn zhengzhao_session() -> Session {
    session_with(&[
        ("徵", "ㄓㄥ", 0),
        ("召", "ㄓㄠˋ", 10),
        ("照", "ㄓㄠˋ", 1),
        ("兆", "ㄓㄠˋ", 2),
        ("趙", "ㄓㄠˋ", 3),
        // 實機上「遭」是模糊音候選；測試用任務指定的讀音。
        ("遭", "ㄗㄠˋ", 0),
        ("徵召", "ㄓㄥ ㄓㄠˋ", 0),
        ("徵兆", "ㄓㄥ ㄓㄠˋ", 1),
    ])
}

fn nihao_session() -> Session {
    session_with(&[
        ("你", "ㄋㄧˇ", 0),
        ("好", "ㄏㄠˇ", 0),
        ("你好", "ㄋㄧˇ ㄏㄠˇ", 0),
    ])
}

/// 出貨資料包；沒有 `build-zh-bigram` 時回 `None`。
fn real_session() -> Option<Session> {
    use ht_core::score::BigramLm as _;
    let root = ht_testdata::root()?;
    if !root.join("build-zh-bigram/manifest.json").is_file() {
        return None;
    }
    let bundle =
        ht_data::zh::Bundle::open_split(root.join("build-zh"), root.join("build-zh-bigram"))
            .expect("shipped 注音資料包要能載入");
    let lm = ht_core::score::ZhLm::from_lm(bundle.lm);
    let mut lexicon = InMemoryLexicon::new();
    for view in bundle.lexicon.entries() {
        let unigram = lm.uni(view.surface);
        let cost = ht_core::score::probability_cost(view.prw as f64)
            .saturating_add(ht_core::score::probability_cost(unigram));
        lexicon.push(LexEntry::new(
            view.surface,
            bundle.lexicon.reading(view.index),
            cost,
            0,
        ));
    }
    let mut config = SessionConfig::new(Mode::Mixed);
    config.zh_lexicon = Some(Arc::new(lexicon));
    config.zh_ctx = Some(ht_core::score::ScoreContext {
        unknown_cost: 30_000,
        ..Default::default()
    });
    config.zh_lm = Some(Arc::new(lm));
    Some(Session::new(config))
}

fn assert_ascii_keys(session: &Session) {
    for unit in session.units() {
        assert!(
            unit.keys.is_ascii(),
            "unit {:?} 的 keys {:?} 含非 ASCII",
            unit.surface,
            unit.keys
        );
    }
}

/// R6：未完成注音與已完成組字都能用左右鍵把游標移到中間。
#[test]
fn r6_zh_cursor_moves_left_and_right() {
    // 未完成注音：ky（ㄗㄜ）→ ← → 之後打字接在結尾，證明 → 真的把游標移回來。
    let mut s = Session::new(SessionConfig::new(Mode::Mixed));
    type_keys(&mut s, "ky");
    assert_eq!(s.preedit(), "ㄗㄜ");
    let left = s.press(key(KeyCode::ArrowLeft));
    assert_eq!(left.preedit, "ㄗㄜ", "← 不能把注音退成原始按鍵");
    let right = s.press(key(KeyCode::ArrowRight));
    assert_eq!(right.preedit, "ㄗㄜ");
    let deleted = s.press(key(KeyCode::Backspace));
    assert_eq!(
        deleted.preedit, "ㄗ",
        "→ 要回到結尾，Backspace 刪最後一個符號"
    );

    // ← 之後打字要插在游標位置，不是接在結尾。
    let mut s = Session::new(SessionConfig::new(Mode::Mixed));
    type_keys(&mut s, "ky");
    s.press(key(KeyCode::ArrowLeft));
    let snap = s.press(Key::char('j', false));
    assert_eq!(snap.preedit, "ㄗㄨㄜ");

    // 已完成組字：你好 → ←，游標停在 好 前，再打注音要插在正確位置。
    let mut s = nihao_session();
    type_keys(&mut s, "su3cl3");
    assert_eq!(s.preedit(), "你好");
    s.press(key(KeyCode::ArrowLeft));
    let snap = s.press(Key::char('j', false));
    assert_eq!(snap.preedit, "你ㄨ好", "新注音要插在游標位置");
    assert_eq!(
        units(&s),
        [
            ("你".to_string(), "su3".to_string()),
            ("ㄨ".to_string(), "j".to_string()),
            ("好".to_string(), "cl3".to_string())
        ]
    );
}

/// R7：選模糊音候選後，unit.keys 必須是該候選字自己的 ASCII 讀音按鍵。
#[test]
fn r7_fuzzy_choice_keeps_ascii_keys() {
    let mut s = zhengzhao_session();
    type_keys(&mut s, "5/ 5l4");
    s.press(key(KeyCode::ArrowLeft));
    s.press(key(KeyCode::Down));
    let list: Vec<String> = s
        .candidates()
        .iter()
        .map(|candidate| candidate.surface.clone())
        .collect();
    let index = list
        .iter()
        .position(|surface| surface == "遭")
        .unwrap_or_else(|| panic!("模糊音候選缺 遭：{list:?}"));
    let snap = s.choose_candidate(index).expect("選 遭");
    assert_eq!(snap.preedit, "徵遭");
    assert_eq!(
        units(&s),
        [
            ("徵".to_string(), "5/ ".to_string()),
            // ㄗㄠˋ 的標準按鍵；不是字面「遭」。
            ("遭".to_string(), "yl4".to_string())
        ],
        "模糊音候選要換成自己的 ASCII 讀音按鍵"
    );
    assert_ascii_keys(&s);

    // 再按 ↓ 要用 遭 的 keys 重新產生同音候選，不能只剩 遭。
    s.press(key(KeyCode::Down));
    let again: Vec<String> = s
        .candidates()
        .iter()
        .map(|candidate| candidate.surface.clone())
        .collect();
    assert!(again.contains(&"遭".to_string()), "{again:?}");
    assert!(again.len() > 1, "同音候選不應只剩 遭：{again:?}");
    assert_ascii_keys(&s);
}

/// R8：相鄰假名之間的英文字面 run（`ta`）按 ↓ 仍能選回 た。
#[test]
fn r8_literal_ta_opens_kana_candidates() {
    let mut s = Session::new(SessionConfig::new(Mode::Mixed));
    type_keys(&mut s, "wa ta shi");
    for _ in 0..6 {
        s.press(key(KeyCode::ArrowLeft));
    }
    let snap = s.press(key(KeyCode::Down));
    let list: Vec<String> = snap
        .candidates
        .iter()
        .map(|candidate| candidate.surface.clone())
        .collect();
    assert!(list.contains(&"た".to_string()), "↓ 缺 た：{list:?}");
    assert!(
        list.contains(&"ta".to_string()),
        "↓ 缺原始按鍵 ta：{list:?}"
    );

    let index = list.iter().position(|surface| surface == "た").expect("た");
    let chosen = s.choose_candidate(index).expect("選 た");
    assert!(chosen.preedit.contains('た'), "{:?}", chosen.preedit);
    let keys: String = s.units().iter().map(|unit| unit.keys.as_str()).collect();
    assert!(keys.contains("wa") && keys.contains("ta") && keys.contains("shi"));
    assert_ascii_keys(&s);
}

/// R9：こーびー 按兩下 Backspace 只刪除，不自動 commit，也不切在 UTF-8 中間。
#[test]
fn r9_kobii_two_backspaces_do_not_commit() {
    let mut s = Session::new(SessionConfig::new(Mode::Mixed));
    type_keys(&mut s, "ko-bi-");
    assert_eq!(s.preedit(), "こーびー");
    assert_eq!(
        units(&s),
        [
            ("こ".to_string(), "ko".to_string()),
            ("ー".to_string(), "-".to_string()),
            ("び".to_string(), "bi".to_string()),
            ("ー".to_string(), "-".to_string())
        ]
    );
    s.press(key(KeyCode::Backspace));
    let snap = s.press(key(KeyCode::Backspace));
    assert_eq!(snap.preedit, "こー", "兩下只刪掉尾巴的 びー");
    assert_eq!(
        units(&s),
        [
            ("こ".to_string(), "ko".to_string()),
            ("ー".to_string(), "-".to_string())
        ]
    );
    // 組字仍留著；沒有 Enter／commit 不應該被送出。
    assert_eq!(s.snapshot().preedit, "こー");
    assert_ascii_keys(&s);
}

/// R10：打錯一個非注音鍵後修正，刪除中間一個字只動那一個 unit。
#[test]
fn r10_wrong_key_then_delete_middle_keeps_other_units() {
    let mut s = nihao_session();
    type_keys(&mut s, "su3cl3#");
    assert_eq!(
        s.preedit(),
        "你好#",
        "非注音鍵要接在字面，不能讓前面的中文變 raw"
    );
    s.press(key(KeyCode::Backspace));
    assert_eq!(s.preedit(), "你好");
    s.press(key(KeyCode::ArrowLeft));
    let deleted = s.press(key(KeyCode::Delete));
    assert_eq!(deleted.preedit, "你");
    assert_eq!(units(&s), [("你".to_string(), "su3".to_string())]);
    assert!(!deleted.preedit.contains("su3cl3"));
}

/// R13：候選窗的附註用候選字自己的詞典讀音。
#[test]
fn r13_candidate_note_uses_own_reading() {
    let mut s = zhengzhao_session();
    type_keys(&mut s, "5/ 5l4");
    s.press(key(KeyCode::ArrowLeft));
    s.press(key(KeyCode::Down));
    let notes: Vec<(String, String)> = s
        .candidates()
        .iter()
        .filter(|candidate| candidate.surface == "遭" || candidate.surface == "兆")
        .map(|candidate| {
            (
                candidate.surface.clone(),
                candidate.display_note().to_string(),
            )
        })
        .collect();
    assert!(
        notes.contains(&("遭".to_string(), "ㄗㄠˋ".to_string())),
        "{notes:?}"
    );
    assert!(
        notes.contains(&("兆".to_string(), "ㄓㄠˋ".to_string())),
        "{notes:?}"
    );
}

/// R11：長句尾端插入他方字面（`非`）不得讓前面整段退回原始按鍵。
#[test]
fn r11_long_sentence_tail_literal_keeps_units() {
    let Some(mut s) = real_session() else {
        ht_testdata::report_missing("缺少 build-zh-bigram，跳過 R11 長句測試");
        return;
    };
    let keys = "rup wu0 wu0 fu4cp3cl3ji3vu;3fm4w961o3tk 504zj4rup4t j3h0 gjp4j1u04a93u 1o d8 非";
    type_keys(&mut s, keys);
    let preedit = s.preedit();
    assert!(
        !preedit.contains("1o d8"),
        "尾端字面讓前面退回原始按鍵：{preedit:?}"
    );
    assert!(
        preedit.starts_with("今天天氣很好我想去臺北車站附近吃午餐順便買一杯"),
        "{preedit:?}"
    );
    for unit in s.units() {
        // 尾端的「非」是他方輸入法直接送來的字面，沒有 ASCII 按鍵；
        // 其他由注音轉出的 unit 必須保留原始 ASCII keys。
        if unit.surface == "非" && unit.keys == "非" {
            continue;
        }
        assert!(
            unit.keys.is_ascii(),
            "unit {:?} 的 keys {:?} 含非 ASCII",
            unit.surface,
            unit.keys
        );
    }
}

/// R14：長句按空白再接注音，前面已完成的漢字不得變成英文／原始按鍵。
#[test]
fn r14_space_then_more_zh_keeps_prefix() {
    let Some(mut s) = real_session() else {
        ht_testdata::report_missing("缺少 build-zh-bigram，跳過 R14 長句測試");
        return;
    };
    let keys = "56ru, gj bj4u.3g6cjo4b;45/32j042. g4u/ bj4 2.";
    type_keys(&mut s, keys);
    let preedit = s.preedit();
    assert!(
        preedit.starts_with("直接輸入有時會讓整段"),
        "前面已完成的中文被改成 raw：{preedit:?}"
    );
    assert!(
        !preedit.contains("56ru") && !preedit.contains("gjp4") && !preedit.contains("bj4u."),
        "長句出現原始按鍵：{preedit:?}"
    );
    assert!(
        !preedit.contains("無ㄣ的"),
        "結尾不得留下未轉換殘留：{preedit:?}"
    );
    assert_ascii_keys(&s);
}

/// R15：長句尾端的 Shift+/? 是字面標點，不得讓前面變成 raw。
#[test]
fn r15_trailing_question_mark_is_literal() {
    let Some(mut s) = real_session() else {
        ht_testdata::report_missing("缺少 build-zh-bigram，跳過 R15 長句測試");
        return;
    };
    let keys = "5k4u;4vm03y4vul4eji3u/ e9 1u3rul4cl3";
    type_keys(&mut s, keys);
    let before = surfaces(&s);
    let snap = s.press(Key::new(KeyCode::Char('?'), Some('?'), true));
    assert_eq!(snap.preedit, "這樣選字效果應該比較好?");
    assert_eq!(
        surfaces(&s)[..before.len()],
        before[..],
        "前面的 unit 不能變"
    );
    assert_eq!(
        units(&s).last().cloned(),
        Some(("?".to_string(), "?".to_string()))
    );
    assert_ascii_keys(&s);
}
