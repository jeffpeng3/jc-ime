//! 送出日文組字後的下一個羅馬字按鍵，走真正的 `jc-engine` 子行程。
//!
//! `kyouhaiite` 送出後 `AsciiInput` 已清空；下一個 `n` 不能因為空白組字
//! 就被注音引擎當成 `ㄙ`。這裡用協定層重現，不直接呼叫 `Session::press`。
//! 需要 `JC_TESTDATA`；資料不存在時跳過。
//!
//! 子行程由共用 harness 常駐：同一個資料設定只啟動一次，每個測試開自己的
//! session、結束 `Close`。

mod support;

use std::path::Path;
use std::sync::OnceLock;

use support::engine::{EngineConfig, EngineHandle, Session};

use jc_core::{Key, KeyCode};
use jc_proto::{Request, Response};

static ENGINE: OnceLock<EngineHandle> = OnceLock::new();

/// 預設資料設定的常駐引擎；整個 test binary 只啟動一次。
fn engine(root: &Path) -> &'static EngineHandle {
    ENGINE.get_or_init(|| EngineHandle::spawn(&EngineConfig::data(root)))
}

fn press(session: &mut Session, code: KeyCode) -> Response {
    session.press(code)
}

fn press_alt(session: &mut Session, ch: char) -> Response {
    session.key(Key::char(ch, false).with_alt())
}

fn type_text(session: &mut Session, text: &str) -> String {
    let mut preedit = String::new();
    for ch in text.chars() {
        let reply = session.key(Key::char(ch, false));
        let Response::State { preedit: now, .. } = reply else {
            panic!("按鍵 {ch:?} 應回 State，得到 {reply:?}");
        };
        preedit = now;
    }
    preedit
}

fn commit_japanese(session: &mut Session, keys: &str, want: &str) {
    assert_eq!(type_text(session, keys), want);
    let reply = session.press(KeyCode::Enter);
    let Response::Committed { text, .. } = reply else {
        panic!("Enter 應送出 {want:?}，得到 {reply:?}");
    };
    assert_eq!(text, want);
}

fn idle(session: &mut Session) -> Response {
    session.idle()
}

fn data() -> Option<std::path::PathBuf> {
    jc_testdata::root()
}

/// `kyouhaiite` 送出後按 `n`：留在日文 lane，完成 `ん`，不是注音 `ㄙ`。
#[test]
fn committed_japanese_keeps_romaji_lane() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut session = engine(&root).session();
    commit_japanese(&mut session, "kyouhaiite", "今日はいいて");
    assert_eq!(type_text(&mut session, "n"), "ん");
    assert_eq!(type_text(&mut session, "a"), "な");
}

/// 送出短かな `ん` 後再打 `n`：第二段仍留在日文，不回到注音。
#[test]
fn committed_short_kana_then_n_stays_japanese() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut session = engine(&root).session();
    commit_japanese(&mut session, "kyouhaiite", "今日はいいて");
    assert_eq!(type_text(&mut session, "n"), "ん");
    let reply = press(&mut session, KeyCode::Enter);
    assert!(
        matches!(reply, Response::Committed { ref text, .. } if text == "ん"),
        "Enter 應送出 ん，得到 {reply:?}"
    );
    assert_eq!(type_text(&mut session, "n"), "ん");
}

/// 送出日文後打孤立聲調鍵 `4`：grace 要在 `segments_press()` 前就清掉。
#[test]
fn committed_japanese_then_tone_digit_clears_grace() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut session = engine(&root).session();
    commit_japanese(&mut session, "kyouhaiite", "今日はいいて");
    assert_eq!(type_text(&mut session, "4"), "4");
    assert_eq!(type_text(&mut session, "n"), "4ㄙ");
}

/// 送出日文後 Idle：grace 不跨停頓，下一個 `n` 與 base 一樣走注音。
#[test]
fn committed_japanese_then_idle_clears_grace() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut session = engine(&root).session();
    commit_japanese(&mut session, "kyouhaiite", "今日はいいて");
    let reply = idle(&mut session);
    assert!(matches!(reply, Response::State { .. }), "Idle 應回 State");
    assert_eq!(type_text(&mut session, "n"), "ㄙ");
}

/// 送出日文後 Alt+n：引擎不進 `press()`，但 grace 仍要清掉。
#[test]
fn committed_japanese_then_alt_n_clears_grace() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut session = engine(&root).session();
    commit_japanese(&mut session, "kyouhaiite", "今日はいいて");
    let reply = press_alt(&mut session, 'n');
    let Response::State { handled, .. } = reply else {
        panic!("Alt+n 應回 State，得到 {reply:?}");
    };
    assert_eq!(handled, Some(false), "Alt+n 應交還外殼");
    assert_eq!(type_text(&mut session, "n"), "ㄙ");
}

/// 送出日文後再呼叫空 Commit：grace 不跨過沒有組字的 commit。
#[test]
fn committed_japanese_then_empty_commit_clears_grace() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut session = engine(&root).session();
    commit_japanese(&mut session, "kyouhaiite", "今日はいいて");
    let reply = session.request(Request::Commit);
    let Response::Committed { text, .. } = reply else {
        panic!("空 Commit 應回 Committed，得到 {reply:?}");
    };
    assert!(text.is_empty(), "空 Commit 不應送出文字：{text:?}");
    assert_eq!(type_text(&mut session, "n"), "ㄙ");
}

/// 漢字-only 的日文（`立花`）靠 segments 判定，送出後 `n` 仍是日文。
#[test]
fn committed_kanji_only_japanese_keeps_romaji_lane() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut session = engine(&root).session();
    commit_japanese(&mut session, "tachibana", "立花");
    assert_eq!(type_text(&mut session, "n"), "ん");
}

/// 完整句 `kyouhaiitenki` 送出後也一樣，`n` 不會退回注音。
#[test]
fn committed_full_sentence_then_n_stays_japanese() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut session = engine(&root).session();
    commit_japanese(&mut session, "kyouhaiitenki", "今日は良い天気");
    assert_eq!(type_text(&mut session, "n"), "ん");
}

/// 送出日文後仍可打注音：`ji3` 是 `我`，不是日文 `じ`。
#[test]
fn committed_japanese_does_not_break_zhuyin() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut session = engine(&root).session();
    commit_japanese(&mut session, "kyouhaiite", "今日はいいて");
    assert_eq!(type_text(&mut session, "ji3"), "我");
}

/// 送出日文後仍可打英文：混打管線會用英文詞前綴判斷，不強制轉日文。
#[test]
fn committed_japanese_does_not_break_english() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    let mut session = engine(&root).session();
    for word in ["hello", "this", "case", "hellp"] {
        commit_japanese(&mut session, "kyouhaiite", "今日はいいて");
        assert_eq!(type_text(&mut session, word), word);
        let reply = press(&mut session, KeyCode::Enter);
        assert!(
            matches!(reply, Response::Committed { .. }),
            "送出英文 {word:?} 失敗：{reply:?}"
        );
    }
}
