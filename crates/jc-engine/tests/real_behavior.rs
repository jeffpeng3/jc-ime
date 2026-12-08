//! 使用者可見行為以出貨資料鎖住：英／かな判定、注音長句、日文單位與刪除、
//! 候選 `[0]`／`[1]` 與上限。
//!
//! 這裡的每一條都吃 `JC_TESTDATA` 的真實詞典、英文詞表與 ja pack；合成
//! 詞典的單元測試仍留在原模組，負責機制與解析。缺資料時走
//! `jc_testdata::report_missing`，`JC_REQUIRE_DATA=1` 會直接失敗，不會 SKIP
//! 後算通過。

use jc_core::lattice::Lexicon;
use jc_core::mixed_latin::{split, LexiconAdapter, Options, SplitLang};
use jc_core::session::{Session, DEFAULT_MAX_CANDIDATES};
use jc_core::{Key, KeyCode, Mode};

mod support;

fn key(code: KeyCode) -> Key {
    Key::new(code, None, false)
}

fn session(data: &jc_engine::loader::EngineData) -> Session {
    Session::new(data.session_config(Mode::Mixed))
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

/// 真實詞典＋英文詞表下的英／かな判定。
///
/// `case` 在出貨詞表是完整英文單字，優先於 `ca`＋`se` 的日文羅馬字切分；
/// `ca`／`se` 這類短片段仍走かな。合成詞典只放 `case`／`hello` 時看不到
/// 真實詞表的完整單字權重，這條用真實資料鎖住 `08a1082` 的規範。
#[test]
fn english_and_kana_decisions_match_real_data() {
    let Some(data) = support::data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let adapter = LexiconAdapter {
        zh: Some(&data.zh.lexicon as &dyn Lexicon),
        english: data.english.as_deref(),
        ..Default::default()
    };
    let pieces = |text: &str| {
        split(text, &Options::default(), &adapter)
            .unwrap_or_else(|| panic!("{text:?} 應能切分"))
            .pieces
            .iter()
            .map(|piece| {
                (
                    piece.lang,
                    piece.text(text).to_string(),
                    piece.reading.clone(),
                )
            })
            .collect::<Vec<_>>()
    };

    assert_eq!(
        pieces("case"),
        [(SplitLang::En, "case".into(), "case".into())]
    );
    assert_eq!(pieces("ca"), [(SplitLang::Ja, "ca".into(), "か".into())]);
    assert_eq!(pieces("se"), [(SplitLang::Ja, "se".into(), "せ".into())]);
    assert_eq!(
        pieces("hello"),
        [(SplitLang::En, "hello".into(), "hello".into())]
    );
    // `hellp` 的尾巴留在英文片段，交給補完；不要被注音的單字母音節吃掉。
    assert_eq!(pieces("hellp")[0].0, SplitLang::En);
    assert_eq!(pieces("hellp")[0].1, "hell");

    // Session 路徑也要得到同樣的判定，畫面就是使用者看到的字。
    for (keys, want) in [
        ("case", "case"),
        ("ca", "か"),
        ("se", "せ"),
        ("hello", "hello"),
        ("hellp", "hellp"),
    ] {
        let mut s = session(data);
        type_keys(&mut s, keys);
        assert_eq!(s.preedit(), want, "{keys:?} 的真實判定");
    }
}

/// 注音長句：整段轉換、unit 的原始按鍵、commit 與候選 `[0]`／`[1]`。
#[test]
fn zhuyin_long_sentence_matches_real_data() {
    let Some(data) = support::data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let keys = "ji394su3ji394su3su3cl3";
    let mut s = session(data);
    type_keys(&mut s, keys);
    let snap = s.snapshot();
    assert_eq!(snap.preedit, "我愛你我愛你你好", "注音長句");

    let units = s
        .units()
        .iter()
        .map(|unit| (unit.surface.clone(), unit.keys.clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        units,
        [
            ("我".to_string(), "ji3".to_string()),
            ("愛".to_string(), "94".to_string()),
            ("你".to_string(), "su3".to_string()),
            ("我".to_string(), "ji3".to_string()),
            ("愛".to_string(), "94".to_string()),
            ("你".to_string(), "su3".to_string()),
            ("你".to_string(), "su3".to_string()),
            ("好".to_string(), "cl3".to_string())
        ],
        "每個顯示字元保留自己的原始按鍵"
    );

    let list = surfaces(&s);
    assert_eq!(
        list[0], "好",
        "游標在最後一個音節，[0] 是該音節目前值：{list:?}"
    );
    assert_eq!(list[1], "cl3", "[1] 是該音節的原始輸入：{list:?}");
    assert!(
        !list.iter().any(|surface| surface == "我愛你我愛你你好"),
        "未開窗清單只涵蓋游標所在音節，不再列整段：{list:?}"
    );

    assert_eq!(s.commit(), "我愛你我愛你你好", "commit 送出畫面上的長句");
}

/// 日文單位與刪除：`私` 帶走整段 `watashi`，`日本語` 是一個 unit。
#[test]
fn japanese_units_and_delete_use_real_data() {
    let Some(data) = support::data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut s = session(data);
    type_keys(&mut s, "watashi");
    s.ja_live_idle();
    assert_eq!(s.preedit(), "私");
    assert_eq!(
        s.units()
            .iter()
            .map(|unit| (unit.surface.clone(), unit.keys.clone()))
            .collect::<Vec<_>>(),
        [("私".to_string(), "watashi".to_string())]
    );
    assert_eq!(s.press(key(KeyCode::Backspace)).preedit, "", "一次刪掉私");

    let mut s = session(data);
    type_keys(&mut s, "watashihanihongo");
    s.ja_live_idle();
    assert_eq!(s.preedit(), "私は日本語");
    assert_eq!(
        s.units()
            .iter()
            .map(|unit| (unit.surface.clone(), unit.keys.clone()))
            .collect::<Vec<_>>(),
        [
            ("私".to_string(), "watashi".to_string()),
            ("は".to_string(), "ha".to_string()),
            ("日本語".to_string(), "nihongo".to_string())
        ]
    );
    let back = s.press(key(KeyCode::Backspace));
    assert_eq!(back.preedit, "私は", "Backspace 只刪 日本語 一個 unit");
    assert_eq!(
        s.units()
            .iter()
            .map(|unit| (unit.surface.clone(), unit.keys.clone()))
            .collect::<Vec<_>>(),
        [
            ("私".to_string(), "watashi".to_string()),
            ("は".to_string(), "ha".to_string())
        ]
    );
}

/// 字面夾在兩段注音中間：preedit、unit 順序與 commit 都是「你好aa你好」。
#[test]
fn literal_between_zh_segments_keeps_order_on_real_data() {
    let Some(data) = support::data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut s = session(data);
    type_keys(&mut s, "su3cl3");
    assert_eq!(s.preedit(), "你好");
    for ch in "aa".chars() {
        s.literal(&ch.to_string());
    }
    type_keys(&mut s, "su3cl3");
    assert_eq!(s.preedit(), "你好aa你好", "字面要留在輸入位置");
    assert_eq!(
        s.units()
            .iter()
            .map(|unit| (unit.surface.clone(), unit.keys.clone()))
            .collect::<Vec<_>>(),
        [
            ("你".to_string(), "su3".to_string()),
            ("好".to_string(), "cl3".to_string()),
            ("a".to_string(), "a".to_string()),
            ("a".to_string(), "a".to_string()),
            ("你".to_string(), "su3".to_string()),
            ("好".to_string(), "cl3".to_string())
        ]
    );
    assert_eq!(s.commit(), "你好aa你好", "commit 順序與畫面一致");
}

/// 候選 `[0]`／`[1]` 與 200 上限：真實資料的清單也不能被設定撐破。
#[test]
fn candidates_first_two_and_cap_on_real_data() {
    let Some(data) = support::data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut s = session(data);
    type_keys(&mut s, "ji3");
    let list = surfaces(&s);
    assert_eq!(list[0], "我", "[0] 目前值：{list:?}");
    assert_eq!(list[1], "ji3", "[1] 原始輸入：{list:?}");

    let mut s = session(data);
    type_keys(&mut s, "ji394su3");
    let list = surfaces(&s);
    assert_eq!(list[0], "我愛你", "[0] 目前值：{list:?}");
    assert_eq!(list[1], "su3", "[1] 原始輸入只取游標所在音節：{list:?}");
    assert!(
        !list.iter().any(|surface| surface == "ji394su3"),
        "原始輸入不再列整段按鍵：{list:?}"
    );

    // 設定調到 500，真實詞典的清單仍受 200 硬上限約束；放寬設定可以拿到
    // 更多同音候選，但不能突破硬上限。
    let default_len = {
        let mut s = session(data);
        type_keys(&mut s, "ji3");
        s.candidates().len()
    };
    let mut config = data.session_config(Mode::Mixed);
    config.max_candidates = 500;
    let mut s = Session::new(config);
    type_keys(&mut s, "ji3");
    assert!(
        s.candidates().len() <= DEFAULT_MAX_CANDIDATES,
        "未開窗清單超過 200：{}",
        s.candidates().len()
    );
    assert!(
        s.candidates().len() >= default_len,
        "放寬設定不應讓清單變少：{} < {default_len}",
        s.candidates().len()
    );
    let down = s.press(key(KeyCode::Down));
    assert!(
        down.candidates.len() <= DEFAULT_MAX_CANDIDATES,
        "↓ 開窗超過 200：{}",
        down.candidates.len()
    );
}
