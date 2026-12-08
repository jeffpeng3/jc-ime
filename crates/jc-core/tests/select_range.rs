//! 2.4 Select：選字只送出候選涵蓋的 unit range。
//!
//! 組字裡有兩個以上獨立單位時，選字只影響被選的那一段；其他已完成的
//! 音節原文留在 preedit，不被一起送出（`docs/core-invariants.md` §7.3）。
//! 全部走 `Session::press` 與 `choose_candidate` 的真實路徑。

use std::sync::Arc;

use jc_core::key::Key;
use jc_core::lattice::{InMemoryLexicon, LexEntry};
use jc_core::session::{Session, SessionConfig};
use jc_core::{KeyCode, Mode};

fn session_with(entries: &[(&str, &str, i32)]) -> Session {
    let mut lexicon = InMemoryLexicon::new();
    for &(surface, reading, cost) in entries {
        lexicon.push(LexEntry::new(surface, reading, cost, 0));
    }
    let mut config = SessionConfig::new(Mode::Mixed);
    config.zh_lexicon = Some(Arc::new(lexicon));
    Session::new(config)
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

/// 直接選字（沒有開窗）只送出候選涵蓋的音節，前面的字面與音節留在 preedit。
#[test]
fn select_commits_only_the_candidate_range() {
    let mut session = session_with(&[("搭", "ㄉㄚ", 0), ("躂", "ㄉㄚ", 1), ("答", "ㄉㄚ", 2)]);
    type_keys(&mut session, ";528");
    session.press(Key::char(' ', false));
    assert_eq!(session.snapshot().preedit, ";ㄓ搭");
    assert_eq!(
        session.candidates()[2].surface,
        "躂",
        "第三個候選要是躂：{:?}",
        session.candidates()
    );

    let snapshot = session.choose_candidate(2).expect("第三個候選");
    assert_eq!(
        snapshot.preedit, ";ㄓ",
        "只有被選的音節被轉換，其他組字留在 preedit"
    );
    assert!(session.has_pending_commit(), "直接選字要排進待提交區");
    assert!(
        session.pending_commit_keeps_composition(),
        "局部送出要保留其餘組字"
    );
    assert_eq!(
        units(&session),
        vec![
            (";".to_string(), ";".to_string()),
            ("ㄓ".to_string(), "5".to_string())
        ],
        "剩下的 unit 字面與 keys 都不變"
    );

    assert_eq!(session.commit(), "躂", "只送出被選的那個音節");
    assert_eq!(
        session.snapshot().preedit,
        ";ㄓ",
        "送出後其他組字仍在，不能被一起清掉"
    );
    assert_eq!(
        units(&session),
        vec![
            (";".to_string(), ";".to_string()),
            ("ㄓ".to_string(), "5".to_string())
        ]
    );
}

/// 單一音節組字選字：行為與原本相同，送出整個音節。
#[test]
fn select_single_syllable_still_commits_it() {
    let mut session = session_with(&[("你", "ㄋㄧˇ", 0), ("妳", "ㄋㄧˇ", 1)]);
    type_keys(&mut session, "su3");
    assert_eq!(session.snapshot().preedit, "你");

    let snapshot = session.choose_candidate(0).expect("第一個候選");
    assert_eq!(snapshot.preedit, "");
    assert!(!session.pending_commit_keeps_composition());
    assert_eq!(session.commit(), "你");
    assert_eq!(session.snapshot().preedit, "");
}

/// 開窗選字只換被選的音節，其他音節留在 preedit，且不送出。
#[test]
fn window_select_keeps_the_other_syllable() {
    let mut session = session_with(&[("我", "ㄨㄛˇ", 0), ("你", "ㄋㄧˇ", 0), ("妳", "ㄋㄧˇ", 1)]);
    type_keys(&mut session, "ji3su3");
    assert_eq!(session.snapshot().preedit, "我你");

    session.press(Key::new(KeyCode::Down, None, false));
    let index = session
        .candidates()
        .iter()
        .position(|candidate| candidate.surface == "妳")
        .unwrap_or_else(|| {
            let list: Vec<&str> = session
                .candidates()
                .iter()
                .map(|candidate| candidate.surface.as_str())
                .collect();
            panic!("候選缺 妳：{list:?}")
        });

    let snapshot = session.choose_candidate(index).expect("選 妳");
    assert_eq!(snapshot.preedit, "我妳", "只有被選的音節改變");
    assert!(!session.has_pending_commit(), "開窗選字不送出");
    assert_eq!(
        units(&session),
        vec![
            ("我".to_string(), "ji3".to_string()),
            ("妳".to_string(), "su3".to_string())
        ],
        "前一個音節不被就地改寫"
    );
}

/// `我ㄋㄧˇ`（4 unit／2 音節）選「你」只 commit 該音節的 group。
///
/// 第二個音節還是注音符號（ㄋㄧˇ 三個符號各一個 unit），units 與音節
/// 不一一對應；局部送出不能用 `units.len() == syllables` 守衛擋掉，要依
/// 音節群組（group）移除對應的 unit，「我」留在組字區。
#[test]
fn partial_commit_of_unconverted_syllable_keeps_the_rest() {
    // 詞庫只有 你@ㄌㄧˇ（模糊音 ㄋ／ㄌ）：打 ㄋㄧˇ 不轉漢字、候選有 你。
    let mut lexicon = InMemoryLexicon::new();
    lexicon.push(LexEntry::new("我", "ㄨㄛˇ", 0, 0));
    lexicon.push(LexEntry::new("你", "ㄌㄧˇ", 0, 0));
    let mut config = SessionConfig::new(Mode::Mixed);
    config.zh_lexicon = Some(Arc::new(lexicon));
    config.fuzzy_pairs = vec![('ㄋ', 'ㄌ')];
    let mut session = Session::new(config);
    type_keys(&mut session, "ji3su3");
    assert_eq!(session.snapshot().preedit, "我ㄋㄧˇ");
    assert_eq!(
        units(&session),
        vec![
            ("我".to_string(), "ji3".to_string()),
            ("ㄋ".to_string(), "s".to_string()),
            ("ㄧ".to_string(), "u".to_string()),
            ("ˇ".to_string(), "3".to_string()),
        ],
        "未轉音節逐符號一個 unit"
    );

    let index = session
        .candidates()
        .iter()
        .position(|candidate| candidate.surface == "你")
        .unwrap_or_else(|| {
            let list: Vec<&str> = session
                .candidates()
                .iter()
                .map(|candidate| candidate.surface.as_str())
                .collect();
            panic!("候選缺 你：{list:?}")
        });
    session.choose_candidate(index).expect("選 你");
    assert!(session.has_pending_commit(), "直接選字要排進待提交區");
    assert!(
        session.pending_commit_keeps_composition(),
        "局部送出要保留其餘組字"
    );
    assert_eq!(session.commit(), "你", "只送出被選的那個音節");
    assert_eq!(
        session.snapshot().preedit,
        "我",
        "「我」留在組字區，不能被一起送出"
    );
    assert_eq!(
        units(&session),
        vec![("我".to_string(), "ji3".to_string())],
        "剩下的 unit 字面與 keys 都不變"
    );
}
