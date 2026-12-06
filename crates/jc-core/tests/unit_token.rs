//! 最小單位是「一次輸入 token」的回歸。
//!
//! unit = 一個音節（一般假名、拗音、促音組）或一個詞典詞；注音的每個
//! 未完成符號本身就是 unit。游標、刪除與候選 target 都以 unit 為索引。

use std::sync::Arc;

use jc_core::key::Key;
use jc_core::lattice::{InMemoryLexicon, LexEntry};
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

fn zh_session() -> Session {
    let mut lex = InMemoryLexicon::new();
    for (surface, reading) in [
        ("我", "ㄨㄛˇ"),
        ("窩", "ㄨㄛˇ"),
        ("你", "ㄋㄧˇ"),
        ("好", "ㄏㄠˇ"),
        ("台", "ㄊㄞˊ"),
        ("灣", "ㄨㄢ"),
    ] {
        lex.push(LexEntry::new(surface, reading, 0, 0));
    }
    let mut config = SessionConfig::new(Mode::Mixed);
    config.zh_lexicon = Some(Arc::new(lex));
    Session::new(config)
}

fn ja_session() -> Option<Session> {
    let decoder = support::ja_decoder_copy()?.with_particle_rewrite(true);
    let mut config = SessionConfig::new(Mode::Mixed);
    config.ja = Some(Arc::new(decoder));
    config.ja_only = true;
    Some(Session::new(config))
}

/// 促音＋後面的假名是一個 unit；刪除一次帶走整個音節。
#[test]
fn sokuon_is_one_unit_and_deleted_whole() {
    let mut s = Session::new(SessionConfig::new(Mode::Mixed));
    type_keys(&mut s, "kka");
    assert_eq!(s.preedit(), "っか");
    assert_eq!(units(&s), [("っか".to_string(), "kka".to_string())]);
    let snap = s.press(key(KeyCode::Backspace));
    assert_eq!(snap.preedit, "", "Backspace 刪整個促音音節");
    assert!(s.units().is_empty());
}

/// 拗音是一個 unit；候選由 unit 的 keys 決定，選了仍保留組字。
#[test]
fn yoon_is_one_unit_and_candidates_use_its_keys() {
    let mut s = Session::new(SessionConfig::new(Mode::Mixed));
    type_keys(&mut s, "kyo");
    assert_eq!(units(&s), [("きょ".to_string(), "kyo".to_string())]);
    s.press(key(KeyCode::Down));
    let list = candidates(&s);
    assert_eq!(list.first().map(String::as_str), Some("きょ"));
    assert!(list.contains(&"kyo".to_string()), "{list:?}");
    assert!(list.contains(&"キョ".to_string()), "{list:?}");
    assert_eq!(s.preedit(), "きょ", "開候選不送出組字");
}

/// 詞典詞是一個 unit：今日 兩個顯示字元一次刪除，keys 是 kyou。
#[test]
fn dictionary_word_is_one_unit() {
    let Some(mut s) = ja_session() else {
        jc_testdata::report_missing("缺少 ja pack，跳過");
        return;
    };
    type_keys(&mut s, "kyou");
    s.ja_live_idle();
    assert_eq!(s.preedit(), "今日");
    assert_eq!(units(&s), [("今日".to_string(), "kyou".to_string())]);
    let snap = s.press(key(KeyCode::Backspace));
    assert_eq!(snap.preedit, "", "刪掉整個詞典詞");
}

/// 一般假名不合併：wata 是わ、た兩個 unit。
#[test]
fn plain_kana_are_not_merged() {
    let mut s = Session::new(SessionConfig::new(Mode::Mixed));
    type_keys(&mut s, "wata");
    assert_eq!(
        units(&s),
        [
            ("わ".to_string(), "wa".to_string()),
            ("た".to_string(), "ta".to_string())
        ]
    );
}

/// 模糊音候選要明確帶 keys；選完後 unit 用候選的 keys，不是從讀音反推。
#[test]
fn fuzzy_candidate_carries_its_own_keys() {
    let mut lex = InMemoryLexicon::new();
    lex.push(LexEntry::new("宗", "ㄗㄨㄥ", 0, 0));
    lex.push(LexEntry::new("中", "ㄓㄨㄥ", 1, 0));
    let mut config = SessionConfig::new(Mode::Mixed);
    config.zh_lexicon = Some(Arc::new(lex));
    config.fuzzy_pairs = vec![('ㄗ', 'ㄓ')];
    let mut s = Session::new(config);

    // 實際按鍵順序不是正規的 `yj/ `；選模糊音候選後要換成候選自己的
    // 按鍵（ㄓㄨㄥ 的正規鍵序），而不是留著原本的讀音或從 surface 反推。
    type_keys(&mut s, "jy/ ");
    assert_eq!(units(&s), [("宗".to_string(), "jy/ ".to_string())]);

    s.press(key(KeyCode::Down));
    let index = s
        .candidates()
        .iter()
        .position(|candidate| candidate.surface == "中")
        .expect("模糊音候選 中");
    let candidate_keys = s.candidates()[index]
        .keys
        .clone()
        .expect("模糊音候選要明確帶 keys");
    assert_eq!(candidate_keys, "5j/ ", "候選 keys 是候選讀音的正規鍵序");

    s.choose_candidate(index).expect("套用模糊音候選");
    assert_eq!(
        units(&s),
        [("中".to_string(), candidate_keys)],
        "選完後 unit.keys 必須是候選指定的 keys"
    );

    let snap = s.press(key(KeyCode::Backspace));
    assert_eq!(snap.preedit, "", "Backspace 刪掉候選字，不是反推的鍵");
    assert!(s.units().is_empty());
}

/// restore 只有 preedit、沒有原始按鍵流：unit 要標 Rebuilt，不留假 keys。
#[test]
fn restore_marks_units_rebuilt_without_raw_keys() {
    let mut s = zh_session();
    s.restore("ㄨㄛˇ", "zh");
    assert_eq!(s.preedit(), "ㄨㄛˇ");
    assert!(
        s.units()
            .iter()
            .all(|unit| unit.meta == jc_core::session::DisplayUnitMeta::Rebuilt),
        "restore 的 unit 必須標 Rebuilt：{:?}",
        s.units()
            .iter()
            .map(|unit| (unit.surface.clone(), unit.keys.clone(), unit.meta))
            .collect::<Vec<_>>()
    );
    assert!(
        s.units().iter().all(|unit| unit.keys.is_empty()),
        "restore 沒有原始按鍵，不得留下假 keys"
    );

    // 候選不得由 surface／reading 反推 keys 產生（ㄨㄛˇ 不應冒出 我／窩）。
    let snap = s.press(key(KeyCode::Down));
    assert!(
        snap.candidates
            .iter()
            .all(|candidate| candidate.surface != "我" && candidate.surface != "窩"),
        "restore 的候選不得從反推 keys 產生：{:?}",
        snap.candidates
            .iter()
            .map(|candidate| candidate.surface.as_str())
            .collect::<Vec<_>>()
    );
}
/// restore 的前綴沒有 keys；之後才打的字元仍保有自己的 keys。
#[test]
fn restore_prefix_stays_rebuilt_after_new_input() {
    let mut s = Session::new(SessionConfig::new(Mode::Mixed));
    s.restore("hello", "en");
    s.press(Key::char('k', false));
    assert_eq!(
        units(&s),
        [
            ("h".to_string(), String::new()),
            ("e".to_string(), String::new()),
            ("l".to_string(), String::new()),
            ("l".to_string(), String::new()),
            ("o".to_string(), String::new()),
            ("k".to_string(), "k".to_string()),
        ],
        "restore 前綴不得有假 keys，新按鍵要保留自己的 key"
    );
    assert!(
        s.units()[..5]
            .iter()
            .all(|unit| unit.meta == jc_core::session::DisplayUnitMeta::Rebuilt),
        "restore 前綴要維持 Rebuilt"
    );

    let mut z = zh_session();
    z.restore("ㄨㄛˇ", "zh");
    z.press(Key::char('j', false));
    let list = z.units();
    assert_eq!(list[0].keys, "", "restore 的符號沒有 keys");
    assert_eq!(
        list[0].meta,
        jc_core::session::DisplayUnitMeta::Rebuilt,
        "restore 的符號要維持 Rebuilt"
    );
    let last = list.last().expect("新打的注音符號");
    assert_eq!(last.keys, "j", "新打的符號用自己的按鍵");
    assert_ne!(last.meta, jc_core::session::DisplayUnitMeta::Rebuilt);
}

/// 日文 lane 的 restore 也不能把 preedit 當成已打的かな重插一次。
#[test]
fn restore_ja_prefix_stays_rebuilt_and_is_not_reinserted() {
    let mut s = Session::new(SessionConfig::new(Mode::Mixed));
    s.restore("にほん", "ja");
    assert!(
        s.units().iter().all(
            |unit| unit.meta == jc_core::session::DisplayUnitMeta::Rebuilt && unit.keys.is_empty()
        ),
        "日文 restore 的 unit 也要標 Rebuilt：{:?}",
        s.units()
            .iter()
            .map(|unit| (unit.surface.clone(), unit.keys.clone(), unit.meta))
            .collect::<Vec<_>>()
    );
    s.press(Key::char('a', false));
    assert_eq!(s.preedit(), "にほんあ", "restore 的 preedit 只能出現一次");
    let list = s.units();
    assert_eq!(
        list[..3]
            .iter()
            .map(|unit| unit.keys.as_str())
            .collect::<Vec<_>>(),
        ["", "", ""],
        "restore 前綴沒有 keys"
    );
    assert_eq!(list.last().expect("新かな").keys, "a");
}

/// 注音 pending 的每個符號有自己的 unit 與 keys；Backspace 只刪最右邊。
#[test]
fn pending_zhuyin_symbols_are_units() {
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
    let snap = s.press(key(KeyCode::Backspace));
    assert_eq!(snap.preedit, "ㄗ", "Backspace 刪最右邊的 ㄜ");
    assert_eq!(units(&s), [("ㄗ".to_string(), "y".to_string())]);
}

/// 注音詞的每個顯示字元各有自己的 unit，兩字詞不是一個 unit。
#[test]
fn zh_two_char_word_is_addressable_per_char() {
    let mut s = zh_session();
    type_keys(&mut s, "su3cl3");
    assert_eq!(s.preedit(), "你好");
    assert_eq!(
        units(&s),
        [
            ("你".to_string(), "su3".to_string()),
            ("好".to_string(), "cl3".to_string())
        ]
    );
}

/// Home／End 沒有輸入法功能：按鍵交還應用程式，游標不動。
#[test]
fn home_end_are_passed_through() {
    let mut s = zh_session();
    type_keys(&mut s, "ji3");
    let before = s.snapshot();
    let home = s.press(key(KeyCode::Home));
    assert!(!s.last_key_consumed(), "Home 要交還應用程式");
    assert_eq!(home.cursor_rune, before.cursor_rune);
    let end = s.press(key(KeyCode::End));
    assert!(!s.last_key_consumed(), "End 要交還應用程式");
    assert_eq!(end.cursor_rune, before.cursor_rune);
}

/// 字面羅馬字 k、y、o 是三個 unit；target 往右聚成 kyo，候選含 きょ，
/// 選了之後回到一個 unit。
#[test]
fn literal_romaji_target_combines_into_one_unit() {
    let mut s = Session::new(SessionConfig::new(Mode::Mixed));
    s.literal("kyo");
    assert_eq!(
        units(&s),
        [
            ("k".to_string(), "k".to_string()),
            ("y".to_string(), "y".to_string()),
            ("o".to_string(), "o".to_string())
        ]
    );
    // 游標從結尾移到 k，再開候選。
    s.press(key(KeyCode::ArrowLeft));
    s.press(key(KeyCode::ArrowLeft));
    s.press(key(KeyCode::ArrowLeft));
    let snap = s.press(key(KeyCode::Down));
    assert_eq!(s.candidate_target().map(|t| (t.0, t.1)), Some((0, 3)));
    assert_eq!(snap.candidates[0].surface, "kyo");
    let index = snap
        .candidates
        .iter()
        .position(|candidate| candidate.surface == "きょ")
        .expect("候選要含 きょ");
    let chosen = s.choose_candidate(index).expect("選 きょ");
    assert_eq!(chosen.preedit, "きょ");
    assert_eq!(units(&s), [("きょ".to_string(), "kyo".to_string())]);
}
