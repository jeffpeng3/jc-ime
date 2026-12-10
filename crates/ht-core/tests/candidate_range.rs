//! Model A：候選範圍由 core 定為 `游標 .. 組字結尾`（I-7、§8），不切在片段邊界。
//!
//! 游標在組字結尾時範圍取最後一個已完成片段（剛打完的詞）；游標在中間時範圍
//! 從游標延伸到組字結尾。選字只送出候選自己的 span。全部走 `Session::press`
//! 與 `choose_candidate` 的真實路徑。

use std::sync::Arc;

use ht_core::key::Key;
use ht_core::lattice::{InMemoryLexicon, LexEntry};
use ht_core::session::{Session, SessionConfig};
use ht_core::{KeyCode, Mode};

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

fn press(session: &mut Session, code: KeyCode) {
    session.press(Key::new(code, None, false));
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
        .candidates()
        .iter()
        .map(|candidate| candidate.surface.clone())
        .collect()
}

fn choose(session: &mut Session, surface: &str) -> usize {
    let index = session
        .candidates()
        .iter()
        .position(|candidate| candidate.surface == surface)
        .unwrap_or_else(|| panic!("候選 {surface} 找不到：{:?}", surfaces(session)));
    session.choose_candidate(index).expect("套用候選");
    index
}

fn zh_session() -> Session {
    session_with(&[
        ("我", "ㄨㄛˇ", 0),
        ("窩", "ㄨㄛˇ", 5),
        ("你", "ㄋㄧˇ", 0),
        ("妳", "ㄋㄧˇ", 1),
        ("女", "ㄋㄩˇ", 2),
    ])
}

/// `ji3su3`（游標在結尾）：範圍＝最後一個片段 `su3`，無窗清單不列涵蓋前面
/// `我` 的整段候選（`我你`／`我妳`）；剝不準的整詞候選（讀音容錯、別種分段）
/// 保留原樣、範圍記整段。這是 2.4 留下的限制：無窗直接選字會送出整個候選。
#[test]
fn no_window_candidates_cover_only_the_cursor_syllable() {
    let mut session = zh_session();
    type_keys(&mut session, "ji3su3");
    assert_eq!(session.snapshot().preedit, "我你");
    assert_eq!(
        units(&session),
        vec![
            ("我".to_string(), "ji3".to_string()),
            ("你".to_string(), "su3".to_string())
        ]
    );

    let list = surfaces(&session);
    assert!(
        list.iter().all(|surface| !surface.contains('我')),
        "游標在 su3，候選不能涵蓋前面的我：{list:?}"
    );
    assert!(
        list.iter().any(|surface| surface == "妳"),
        "su3 的候選要在清單裡：{list:?}"
    );
    assert_eq!(list[0], "你", "第一項是游標所在音節的目前值：{list:?}");
}

/// `ji3 <left> su3`：游標停在邊界，依 I-7 屬於右側的 `我`（unit 1），
/// 選 `窩` 只換這一個音節，剛打的 `你` 留在 preedit。
#[test]
fn select_after_moving_cursor_replaces_only_the_cursor_syllable() {
    let mut session = zh_session();
    type_keys(&mut session, "ji3");
    press(&mut session, KeyCode::ArrowLeft);
    type_keys(&mut session, "su3");
    assert_eq!(session.snapshot().preedit, "你我");
    assert_eq!(
        units(&session),
        vec![
            ("你".to_string(), "su3".to_string()),
            ("我".to_string(), "ji3".to_string())
        ]
    );

    let list = surfaces(&session);
    assert_eq!(list[0], "我", "候選只涵蓋游標右側的 ji3：{list:?}");
    assert!(
        list.iter().all(|surface| !surface.contains('你')),
        "候選不能把剛打的你包進來：{list:?}"
    );

    choose(&mut session, "窩");
    assert_eq!(
        session.snapshot().preedit,
        "你",
        "只有游標所在音節被送出，另一段留在 preedit"
    );
    assert!(session.has_pending_commit(), "直接選字要排進待提交區");
    assert!(
        session.pending_commit_keeps_composition(),
        "局部送出要保留其餘組字"
    );
    assert_eq!(
        units(&session),
        vec![("你".to_string(), "su3".to_string())],
        "剩下的 unit 字面與 keys 都不變"
    );
    assert_eq!(session.commit(), "窩");
    assert_eq!(session.snapshot().preedit, "你");
}

/// 游標在結尾時選字，也只送出最後一個音節。
#[test]
fn select_at_end_commits_only_the_last_syllable() {
    let mut session = zh_session();
    type_keys(&mut session, "ji3su3");
    assert_eq!(session.snapshot().preedit, "我你");

    choose(&mut session, "妳");
    assert_eq!(session.snapshot().preedit, "我", "前面的音節要留在 preedit");
    assert_eq!(session.commit(), "妳");
    assert_eq!(session.snapshot().preedit, "我");
    assert_eq!(units(&session), vec![("我".to_string(), "ji3".to_string())]);
}

/// 移動游標後開窗：候選涵蓋游標 .. 組字結尾。`ji3su3` 游標在 cell 1、
/// 結尾是 cell 2，範圍 `{1,2}` 即 `su3`，不是整段組字。
#[test]
fn window_after_cursor_move_covers_only_the_cursor_run() {
    let mut session = zh_session();
    type_keys(&mut session, "ji3su3");
    press(&mut session, KeyCode::ArrowLeft);
    press(&mut session, KeyCode::Down);

    let list = surfaces(&session);
    assert!(
        list.iter().all(|surface| !surface.contains('我')),
        "開窗後清單只涵蓋游標所在的 su3：{list:?}"
    );
    assert_eq!(list[0], "你", "{list:?}");
}

/// `s|u3`：單音節組字的游標 .. 組字結尾範圍就是那一個音節。Model A 不為
/// s|u3 設例外，這是 cursor..end 套在單音節組字上的自然結果。
#[test]
fn cursor_inside_pending_syllable_keeps_that_syllable() {
    let mut session = zh_session();
    type_keys(&mut session, "s");
    press(&mut session, KeyCode::ArrowLeft);
    type_keys(&mut session, "u3");
    assert_eq!(session.snapshot().preedit, "你");

    let list = surfaces(&session);
    assert!(
        list.iter().all(|surface| !surface.contains('我')),
        "只有 su3 的候選：{list:?}"
    );
    assert_eq!(list[0], "你", "{list:?}");
}
