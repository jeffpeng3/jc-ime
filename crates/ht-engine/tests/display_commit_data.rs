//! 真實資料的顯示與提交一致性：長串都要做到「畫面看到什麼就送出什麼」。
//!
//! 需要 `HT_TESTDATA`（預設由 git 推出的 repo 兄弟目錄 `hachitype-data`）；資料不存在時跳過。
//!
//! Table-driven：原本 2 個測試函式合併成一個，共 4 個案例（三條長串＋一個
//! 長日文文節預覽）；子行程由共用 harness 常駐，同一個資料設定只啟動一次，
//! 每個案例開自己的 session 依序跑（原本是平行子行程，斷言語意不變）。失敗
//! 訊息一律帶案例名（`case {name}`）。

mod support;

use std::path::Path;
use std::sync::OnceLock;

use support::engine::{EngineConfig, EngineHandle, Session};

use ht_core::{Key, KeyCode};
use ht_proto::Response;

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

fn snapshot(session: &mut Session, case: &Case) -> String {
    let reply = session.state();
    let Response::State { preedit, .. } = reply else {
        panic!("case {}: 應收到 State，得到 {reply:?}", case.name);
    };
    preedit
}

fn send_key(session: &mut Session, key: Key) -> Response {
    session.key(key)
}

fn idle(session: &mut Session) -> Response {
    session.idle()
}

fn commit(session: &mut Session, case: &Case) -> String {
    let reply = session.commit();
    let Response::Committed { text, .. } = reply else {
        panic!("case {}: 應收到 Committed，得到 {reply:?}", case.name);
    };
    text
}

/// 一個案例：名稱＋輸入按鍵序列＋跑的動作。失敗訊息一律帶 `name`。
struct Case {
    name: &'static str,
    /// 送進引擎的按鍵序列。
    keys: &'static str,
    run: fn(&mut Session, &Case),
}

/// 全部案例；每個案例開自己的 session。
const CASES: &[Case] = &[
    Case {
        name: "long_real_input_zh",
        keys: "ji394su3ji394su3su3cl3",
        run: display_matches_commit,
    },
    Case {
        name: "long_real_input_mixed",
        keys: "helloworldthisislongliteral",
        run: display_matches_commit,
    },
    Case {
        name: "long_real_input_ja",
        keys: "watashihanihongowotukatteimasu",
        run: display_matches_commit,
    },
    Case {
        name: "long_japanese_clause_preview_only_replaces_target",
        keys: "watashihanihongowotukatteimasu",
        run: long_japanese_clause_preview_only_replaces_target,
    },
];

/// 全部案例：同一個常駐引擎、每個案例獨立 session，依序跑完。
#[test]
fn display_commit_data_cases() {
    let Some(root) = ht_testdata::root() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    for case in CASES {
        let mut session = engine(&root).session();
        (case.run)(&mut session, case);
    }
}

/// 三條長串：注音、混打英數字面、日文羅馬字。畫面與送出必須逐字相同。
///
/// 三個案例共用同一個常駐引擎、各開自己的 session 依序跑；斷言各自獨立。
fn display_matches_commit(session: &mut Session, case: &Case) {
    type_keys(session, case.keys);
    let shown = snapshot(session, case);
    assert!(
        !shown.is_empty(),
        "case {}: {keys:?} 的畫面不該是空的",
        case.name,
        keys = case.keys
    );
    let committed = commit(session, case);
    assert_eq!(
        committed,
        shown,
        "case {}: {keys:?}：畫面與送出不一致；commit={committed:?}",
        case.name,
        keys = case.keys
    );
}

/// 真實資料的長串預覽：游標停在目標文節，移動候選時只有那一段變，
/// 前後文留在畫面上；Commit 送出的也是預覽看到的字。
fn long_japanese_clause_preview_only_replaces_target(session: &mut Session, case: &Case) {
    type_keys(session, case.keys);
    let Response::State {
        preedit: before, ..
    } = idle(session)
    else {
        panic!("case {}: Idle 應回 State", case.name);
    };
    assert_eq!(
        before, "私は日本語を使っています",
        "case {}: 真實資料的長串",
        case.name
    );

    let target = "使";
    let target_byte = before.find(target).expect("長串要有目標字元");
    let target_rune = before[..target_byte].chars().count();
    // 游標一次移動一個 unit；一直按到目標 rune 為止。
    for _ in 0..before.chars().count() {
        let Response::State { cursor_rune, .. } =
            send_key(session, Key::new(KeyCode::ArrowLeft, None, false))
        else {
            panic!("case {}: ← 應回 State", case.name);
        };
        if cursor_rune == target_rune {
            break;
        }
    }

    let opened = send_key(session, Key::new(KeyCode::Down, None, false));
    let Response::State {
        preedit,
        navigating,
        ..
    } = opened
    else {
        panic!("case {}: 第一次 ↓ 應回 State", case.name);
    };
    assert!(
        navigating,
        "case {}: 目標文節的 ↓ 要進入選取模式",
        case.name
    );
    assert_eq!(preedit, before, "case {}: 開窗時顯示目前的詞面", case.name);

    let stepped = send_key(session, Key::new(KeyCode::Down, None, false));
    let Response::State {
        preedit,
        candidates,
        highlighted,
        ..
    } = stepped
    else {
        panic!("case {}: 第二次 ↓ 應回 State", case.name);
    };
    let surface = candidates.get(highlighted).expect("要有高亮候選").clone();
    assert_ne!(surface, target, "case {}: 高亮要離開目前詞面", case.name);
    let want = format!(
        "{}{}{}",
        &before[..target_byte],
        surface,
        &before[target_byte + target.len()..]
    );
    assert_eq!(preedit, want, "case {}: 預覽只換目標字元", case.name);
    assert!(
        preedit.starts_with("私は日本語を"),
        "case {}: 前文不變",
        case.name
    );
    assert!(
        preedit.ends_with("っています"),
        "case {}: 後文不變",
        case.name
    );

    let committed = commit(session, case);
    assert_eq!(
        committed, preedit,
        "case {}: 送出的是畫面上的預覽",
        case.name
    );
}
