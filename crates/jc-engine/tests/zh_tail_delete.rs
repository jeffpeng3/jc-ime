//! 注音完成後接上的 raw 字元要能逐字刪掉，不能連帶刪到前面的注音。
//!
//! 全部走真正的 `jc-engine` 子行程（TSF 外殼的等價路徑），不是只呼叫
//! `Session::press`。需要 `JC_TESTDATA`；資料不存在時跳過。
//!
//! 子行程由共用 harness 常駐：同一個資料設定只啟動一次，每個案例開自己的
//! session、結束 `Close`，學習資料不跨案例殘留。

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

fn type_text(session: &mut Session, text: &str) -> String {
    let mut last = String::new();
    for ch in text.chars() {
        let reply = session.key(Key::char(ch, false));
        let Response::State { preedit, .. } = reply else {
            panic!("按鍵 {ch:?} 應回 State，得到 {reply:?}");
        };
        last = preedit;
    }
    last
}

fn backspace(session: &mut Session) -> String {
    match session.press(KeyCode::Backspace) {
        Response::State { preedit, .. } => preedit,
        other => panic!("Backspace 應回 State，得到 {other:?}"),
    }
}

fn run_tail_case(root: &Path, tail: &str, shown: &str) {
    let mut session = engine(root).session();

    assert_eq!(type_text(&mut session, "5k4ek7"), "這個");
    assert_eq!(
        type_text(&mut session, tail),
        format!("這個{shown}"),
        "raw 尾巴 {tail:?} 要接在注音後面"
    );

    // 一次 Backspace 只能刪掉尾巴那一個字元。
    assert_eq!(
        backspace(&mut session),
        "這個",
        "Backspace 要刪掉尾巴 {tail:?}，不能動到前面的注音"
    );

    // 再按一次才開始刪注音；與 0.1.40 一致，一次一個音節。
    assert_eq!(
        backspace(&mut session),
        "這",
        "刪完 raw 尾巴後，下一次 Backspace 才刪最後一個注音音節"
    );
}

/// 重現原始症狀：`5k4ek7` → `這個`，`4` 卡在組字尾巴刪不掉。
#[test]
fn digit_after_zhuyin_is_deletable() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    run_tail_case(&root, "4", "4");
}

/// 其他 raw 字元也要走同一條路徑。
#[test]
fn punctuation_after_zhuyin_is_deletable() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    run_tail_case(&root, "!", "!");
    // `-` 在注音鍵盤是 ㄦ，刪除規則仍是一次一個未完成符號。
    run_tail_case(&root, "-", "ㄦ");
    run_tail_case(&root, ".", ".");
}

/// 空白本身與空白後接上的字元都要能刪。
#[test]
fn space_and_char_after_space_are_deletable() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    run_tail_case(&root, " ", " ");

    let mut session = engine(&root).session();
    assert_eq!(type_text(&mut session, "5k4ek7"), "這個");
    assert_eq!(type_text(&mut session, " 4"), "這個 4");
    assert_eq!(backspace(&mut session), "這個 ", "先刪空白後的字元");
    assert_eq!(backspace(&mut session), "這個", "再刪空白本身");
    assert_eq!(backspace(&mut session), "這", "最後才刪注音");
}
