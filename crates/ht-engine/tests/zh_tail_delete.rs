//! 注音完成後接上的 raw 字元要能逐字刪掉，不能連帶刪到前面的注音。
//!
//! 全部走真正的 `ht-engine` 子行程（TSF 外殼的等價路徑），不是只呼叫
//! `Session::press`。需要 `HT_TESTDATA`；資料不存在時跳過。
//!
//! Table-driven：原本 3 個測試函式合併成一個，每個 raw 尾巴一個案例；子行程
//! 由共用 harness 常駐，同一個資料設定只啟動一次，每個案例開自己的 session、
//! 結束 `Close`，學習資料不跨案例殘留。失敗訊息一律帶案例名（`case {name}`）。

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

fn type_text(session: &mut Session, text: &str, case: &Case) -> String {
    let mut last = String::new();
    for ch in text.chars() {
        let reply = session.key(Key::char(ch, false));
        let Response::State { preedit, .. } = reply else {
            panic!("case {}: 按鍵 {ch:?} 應回 State，得到 {reply:?}", case.name);
        };
        last = preedit;
    }
    last
}

fn backspace(session: &mut Session, case: &Case) -> String {
    match session.press(KeyCode::Backspace) {
        Response::State { preedit, .. } => preedit,
        other => panic!("case {}: Backspace 應回 State，得到 {other:?}", case.name),
    }
}

/// 一個案例：名稱＋接在注音後的 raw 尾巴（`tail`）與它畫面上顯示的字
/// （`shown`）＋跑的動作。失敗訊息一律帶 `name`。
struct Case {
    name: &'static str,
    /// 接在 `5k4ek7`（這個）之後送出的 raw 字元。
    tail: &'static str,
    /// 尾巴完成後預編輯裡顯示的字。
    shown: &'static str,
    run: fn(&mut Session, &Case),
}

/// 全部案例；每個案例開自己的 session。
const CASES: &[Case] = &[
    Case {
        name: "digit_after_zhuyin_is_deletable",
        tail: "4",
        shown: "4",
        run: tail_case,
    },
    Case {
        name: "punctuation_bang",
        tail: "!",
        shown: "!",
        run: tail_case,
    },
    // `-` 在注音鍵盤是 ㄦ，刪除規則仍是一次一個未完成符號。
    Case {
        name: "punctuation_minus_er",
        tail: "-",
        shown: "ㄦ",
        run: tail_case,
    },
    Case {
        name: "punctuation_dot",
        tail: ".",
        shown: ".",
        run: tail_case,
    },
    Case {
        name: "space_tail",
        tail: " ",
        shown: " ",
        run: tail_case,
    },
    // 空白後再打字：刪除順序是字元→空白→注音。
    Case {
        name: "space_then_char_after_zhuyin",
        tail: " 4",
        shown: " 4",
        run: space_then_char_after_zhuyin,
    },
];

/// 全部案例：同一個常駐引擎、每個案例獨立 session，依序跑完。
#[test]
fn zh_tail_delete_cases() {
    let Some(root) = ht_testdata::root() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    for case in CASES {
        let mut session = engine(&root).session();
        (case.run)(&mut session, case);
    }
}

/// 重現原始症狀的通用尾巴案例：`5k4ek7` → `這個`，raw 尾巴接在後面後
/// 逐字刪得掉，且不會動到前面的注音。
fn tail_case(session: &mut Session, case: &Case) {
    assert_eq!(
        type_text(session, "5k4ek7", case),
        "這個",
        "case {}",
        case.name
    );
    assert_eq!(
        type_text(session, case.tail, case),
        format!("這個{}", case.shown),
        "case {}: raw 尾巴 {:?} 要接在注音後面",
        case.name,
        case.tail
    );

    // 一次 Backspace 只能刪掉尾巴那一個字元。
    assert_eq!(
        backspace(session, case),
        "這個",
        "case {}: Backspace 要刪掉尾巴 {:?}，不能動到前面的注音",
        case.name,
        case.tail
    );

    // 再按一次才開始刪注音；與 0.1.40 一致，一次一個音節。
    assert_eq!(
        backspace(session, case),
        "這",
        "case {}: 刪完 raw 尾巴後，下一次 Backspace 才刪最後一個注音音節",
        case.name
    );
}

/// 空白本身與空白後接上的字元都要能刪；刪除順序是字元→空白→注音。
fn space_then_char_after_zhuyin(session: &mut Session, case: &Case) {
    assert_eq!(
        type_text(session, "5k4ek7", case),
        "這個",
        "case {}",
        case.name
    );
    assert_eq!(
        type_text(session, case.tail, case),
        "這個 4",
        "case {}",
        case.name
    );
    assert_eq!(
        backspace(session, case),
        "這個 ",
        "case {}: 先刪空白後的字元",
        case.name
    );
    assert_eq!(
        backspace(session, case),
        "這個",
        "case {}: 再刪空白本身",
        case.name
    );
    assert_eq!(
        backspace(session, case),
        "這",
        "case {}: 最後才刪注音",
        case.name
    );
}
