//! 真實資料的顯示與提交一致性：三條長串都要做到「畫面看到什麼就送出什麼」。
//!
//! 需要 `JC_TESTDATA`（預設 `/mnt/work/jc/jc-ime-data`）；資料不存在時跳過。
//!
//! 子行程由共用 harness 常駐：同一個資料設定只啟動一次，三個案例各開自己的
//! session 依序跑（原本是三個平行子行程，斷言語意不變）。

mod support;

use std::path::Path;
use std::sync::OnceLock;

use support::engine::{EngineConfig, EngineHandle, Session};

use jc_core::{Key, KeyCode};
use jc_proto::Response;

static ENGINE: OnceLock<EngineHandle> = OnceLock::new();

/// 預設資料設定的常駐引擎；整個 test binary 只啟動一次。
fn engine(root: &Path) -> &'static EngineHandle {
    ENGINE.get_or_init(|| EngineHandle::spawn(&EngineConfig::data(root)))
}

fn type_keys(session: &mut Session, text: &str) {
    for ch in text.chars() {
        let _reply = session.key(Key::char(ch, false));
    }
}

fn snapshot(session: &mut Session) -> String {
    let reply = session.state();
    let Response::State { preedit, .. } = reply else {
        panic!("應收到 State，得到 {reply:?}");
    };
    preedit
}

fn send_key(session: &mut Session, key: Key) -> Response {
    session.key(key)
}

fn idle(session: &mut Session) -> Response {
    session.idle()
}

fn commit(session: &mut Session) -> String {
    let reply = session.commit();
    let Response::Committed { text, .. } = reply else {
        panic!("應收到 Committed，得到 {reply:?}");
    };
    text
}

/// 三條長串：注音、混打英數字面、日文羅馬字。畫面與送出必須逐字相同。
///
/// 三個案例共用同一個常駐引擎、各開自己的 session 依序跑；斷言各自獨立。
#[test]
fn long_real_input_display_matches_commit() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    for (label, keys) in [
        ("zh", "ji394su3ji394su3su3cl3"),
        ("mixed", "helloworldthisislongliteral"),
        ("ja", "watashihanihongowotukatteimasu"),
    ] {
        let mut session = engine(&root).session();
        type_keys(&mut session, keys);
        let shown = snapshot(&mut session);
        assert!(!shown.is_empty(), "{label} {keys:?} 的畫面不該是空的");
        let committed = commit(&mut session);
        assert_eq!(
            committed, shown,
            "{label} {keys:?}：畫面與送出不一致；commit={committed:?}"
        );
    }
}

/// 真實資料的長串預覽：游標停在目標文節，移動候選時只有那一段變，
/// 前後文留在畫面上；Commit 送出的也是預覽看到的字。
#[test]
fn long_japanese_clause_preview_only_replaces_target() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut session = engine(&root).session();
    type_keys(&mut session, "watashihanihongowotukatteimasu");
    let Response::State {
        preedit: before, ..
    } = idle(&mut session)
    else {
        panic!("Idle 應回 State");
    };
    assert_eq!(before, "私は日本語を使っています", "真實資料的長串");

    let target = "使";
    let target_byte = before.find(target).expect("長串要有目標字元");
    let target_rune = before[..target_byte].chars().count();
    // 游標一次移動一個 unit；一直按到目標 rune 為止。
    for _ in 0..before.chars().count() {
        let Response::State { cursor_rune, .. } =
            send_key(&mut session, Key::new(KeyCode::ArrowLeft, None, false))
        else {
            panic!("← 應回 State");
        };
        if cursor_rune == target_rune {
            break;
        }
    }

    let opened = send_key(&mut session, Key::new(KeyCode::Down, None, false));
    let Response::State {
        preedit,
        navigating,
        ..
    } = opened
    else {
        panic!("第一次 ↓ 應回 State");
    };
    assert!(navigating, "目標文節的 ↓ 要進入選取模式");
    assert_eq!(preedit, before, "開窗時顯示目前的詞面");

    let stepped = send_key(&mut session, Key::new(KeyCode::Down, None, false));
    let Response::State {
        preedit,
        candidates,
        highlighted,
        ..
    } = stepped
    else {
        panic!("第二次 ↓ 應回 State");
    };
    let surface = candidates.get(highlighted).expect("要有高亮候選").clone();
    assert_ne!(surface, target, "高亮要離開目前詞面");
    let want = format!(
        "{}{}{}",
        &before[..target_byte],
        surface,
        &before[target_byte + target.len()..]
    );
    assert_eq!(preedit, want, "預覽只換目標字元");
    assert!(preedit.starts_with("私は日本語を"), "前文不變");
    assert!(preedit.ends_with("っています"), "後文不變");

    let committed = commit(&mut session);
    assert_eq!(committed, preedit, "送出的是畫面上的預覽");
}
