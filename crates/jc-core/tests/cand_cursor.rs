//! 游標移動按需重建 + 游標音節的單音節候選（cand-cursor）。
//!
//! 1. 游標移動（ArrowLeft／Right）後，未開窗清單標記失效；下一次需要清單時
//!    （同一次按鍵的快照、選字、開窗）才重建，不重新解碼整個視窗。
//! 2. 游標在中間時，清單除「游標..組字結尾」的整段假設外，也含範圍內各音節
//!    的單音節候選；依分數排序。
//! 3. 選字只 commit 候選自己的 span；方向鍵連按不得增加每鍵解碼成本。
//!
//! 全部走 `Session::press` 與 `choose_candidate` 的真實路徑。

use std::sync::Arc;
use std::time::Duration;

use jc_core::key::Key;
use jc_core::lattice::{InMemoryLexicon, LexEntry};
use jc_core::session::{Session, SessionConfig};
use jc_core::{KeyCode, Mode};
use jc_testdata::cpu;

fn session_with(entries: &[(&str, &str, i32)]) -> Session {
    let mut lexicon = InMemoryLexicon::new();
    for &(surface, reading, cost) in entries {
        lexicon.push(LexEntry::new(surface, reading, cost, 0));
    }
    let mut config = SessionConfig::new(Mode::Mixed);
    config.zh_lexicon = Some(Arc::new(lexicon));
    Session::new(config)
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

fn type_keys(session: &mut Session, keys: &str) {
    for ch in keys.chars() {
        session.press(Key::char(ch, false));
    }
}

fn press(session: &mut Session, code: KeyCode) {
    session.press(Key::new(code, None, false));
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

/// 游標移到最前的按鍵序列：`ji3su3` 兩個音節，游標在結尾；左移四次定在最前。
fn type_at_front() -> Session {
    let mut session = zh_session();
    type_keys(&mut session, "ji3su3");
    for _ in 0..4 {
        press(&mut session, KeyCode::ArrowLeft);
    }
    session
}

/// 驗收 1：游標在結尾時清單不變，還是 `su3` 那組。
#[test]
fn cand_cursor_end_list() {
    let mut session = zh_session();
    type_keys(&mut session, "ji3su3");
    let list = surfaces(&session);
    assert!(
        list.iter().all(|surface| !surface.contains('我')),
        "游標在 su3，候選不能涵蓋前面的我：{list:?}"
    );
    assert_eq!(list[0], "你", "第一項是游標所在音節的目前值：{list:?}");
    assert!(list.iter().any(|surface| surface == "su3"), "{list:?}");
    assert!(list.iter().any(|surface| surface == "妳"), "{list:?}");
}

/// 驗收 2：游標移到最前，清單含整段假設（我妳／我你）與單音節候選（你／妳），
/// 依分數排序：分數高的排前面，單音節不會被長候選擠掉。
#[test]
fn cand_cursor_front_list() {
    let session = type_at_front();
    let list = surfaces(&session);
    for want in ["我你", "我妳", "你", "妳"] {
        assert!(
            list.iter().any(|surface| surface == want),
            "游標在最前的清單要含 {want}：{list:?}"
        );
    }
    let position = |surface: &str| {
        list.iter()
            .position(|item| item == surface)
            .unwrap_or_else(|| panic!("候選 {surface} 不在清單：{list:?}"))
    };
    // 多字組合分數高就排前面：我你（0）在我妳（1）之前；單音節 你（0）也在
    // 我妳（1）之前，不會被長候選擠掉。
    assert!(
        position("我你") < position("我妳"),
        "分數高的多字組合要排前面：{list:?}"
    );
    assert!(
        position("你") < position("我妳"),
        "單音節候選依分數排序，不被長候選擠掉：{list:?}"
    );
}

/// 驗收 3a：游標在最前選單音節「你」，只 commit 那一段，前面的「我」保留。
#[test]
fn cand_cursor_select_single() {
    let mut session = type_at_front();
    choose(&mut session, "你");
    assert!(session.has_pending_commit(), "直接選字要排進待提交區");
    assert!(
        session.pending_commit_keeps_composition(),
        "局部送出要保留其餘組字"
    );
    assert_eq!(session.commit(), "你", "只送出被選的音節");
    assert_eq!(
        session.snapshot().preedit,
        "我",
        "游標左側的音節留在 preedit，不被一起送出"
    );
    assert_eq!(
        session
            .units()
            .iter()
            .map(|unit| (unit.surface.clone(), unit.keys.clone()))
            .collect::<Vec<_>>(),
        vec![("我".to_string(), "ji3".to_string())],
        "剩下的 unit 字面與 keys 都不變"
    );
}

/// 驗收 3b：游標在最前選整段候選「我妳」，只 commit 那一段（整個範圍），
/// 範圍外沒有其他組字。
#[test]
fn cand_cursor_select_whole() {
    let mut session = type_at_front();
    choose(&mut session, "我妳");
    assert!(session.has_pending_commit());
    assert_eq!(session.commit(), "我妳");
    assert_eq!(
        session.snapshot().preedit,
        "",
        "候選涵蓋游標..組字結尾，範圍內全部送出"
    );
}

/// 驗收 4：游標在結尾按 ↓ 開窗，開窗內容與未開窗清單一致（前兩項相同，
/// 且都不把整段 commit 掉）。
#[test]
fn cand_cursor_window_match() {
    let mut closed = zh_session();
    type_keys(&mut closed, "ji3su3");
    let no_window = surfaces(&closed);

    let mut opened = zh_session();
    type_keys(&mut opened, "ji3su3");
    press(&mut opened, KeyCode::Down);
    let window = surfaces(&opened);

    assert_eq!(
        window.first().map(String::as_str),
        no_window.first().map(String::as_str),
        "開窗第一項與未開窗一致：{window:?} vs {no_window:?}"
    );
    assert_eq!(
        window.get(1).map(String::as_str),
        no_window.get(1).map(String::as_str),
        "開窗第二項與未開窗一致：{window:?} vs {no_window:?}"
    );
    assert!(window.iter().any(|surface| surface == "妳"), "{window:?}");
    assert_eq!(opened.snapshot().preedit, "我你", "開窗不能把組字送掉");
}

/// 驗收 5：方向鍵連按 20 次，每鍵不得超過 5ms CPU（只在 release 斷言；
/// debug 建置只驗證行為）。游標往返後清單回到結尾那組，沒有漂移。
#[test]
fn cand_cursor_arrow_burst() {
    let mut session = zh_session();
    type_keys(&mut session, "ji3su3");
    let settled = surfaces(&session);

    let mut codes = Vec::new();
    codes.extend(std::iter::repeat_n(KeyCode::ArrowLeft, 4));
    codes.extend(std::iter::repeat_n(KeyCode::ArrowRight, 2));
    for _ in 0..7 {
        codes.push(KeyCode::ArrowLeft);
        codes.push(KeyCode::ArrowRight);
    }
    let mut worst = Duration::default();
    let mut worst_index = 0;
    for (index, code) in codes.iter().enumerate() {
        let cpu_start = cpu::now();
        session.press(Key::new(*code, None, false));
        let elapsed = cpu::elapsed(&cpu_start);
        if elapsed > worst {
            worst = elapsed;
            worst_index = index;
        }
    }
    eprintln!("方向鍵 20 鍵：最慢第 {worst_index} 鍵 CPU {worst:?}（預算 5ms）");
    #[cfg(not(debug_assertions))]
    assert!(
        worst < Duration::from_millis(5),
        "方向鍵第 {worst_index} 鍵 CPU {worst:?} 超過 5ms：游標移動不得重新解碼"
    );
    assert_eq!(session.snapshot().preedit, "我你", "方向鍵不改組字");
    assert_eq!(
        surfaces(&session),
        settled,
        "游標回到結尾後清單要回到同一組，不隨游標漂移"
    );
}

/// 驗收 6：`;528 <space> <select:2>` 仍是 躂 + `;ㄓ`，不因游標重建退化。
#[test]
fn cand_cursor_sel528() {
    let mut session = session_with(&[("搭", "ㄉㄚ", 0), ("躂", "ㄉㄚ", 1), ("答", "ㄉㄚ", 2)]);
    type_keys(&mut session, ";528");
    session.press(Key::char(' ', false));
    assert_eq!(
        session.candidates()[2].surface,
        "躂",
        "第三個候選要是躂：{:?}",
        session.candidates()
    );
    session.choose_candidate(2).expect("第三個候選");
    assert_eq!(
        session.snapshot().preedit,
        ";ㄓ",
        "只有被選的音節被轉換，其他組字留在 preedit"
    );
    assert_eq!(session.commit(), "躂", "只送出被選的那個音節");
}
