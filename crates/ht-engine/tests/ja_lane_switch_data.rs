//! 送出日文組字後的下一個羅馬字按鍵，走真正的 `ht-engine` 子行程。
//!
//! `kyouhaiite` 送出後 `AsciiInput` 已清空；下一個 `n` 不能因為空白組字
//! 就被注音引擎當成 `ㄙ`。這裡用協定層重現，不直接呼叫 `Session::press`。
//! 需要 `HT_TESTDATA`；資料不存在時跳過。
//!
//! Table-driven：原本 10 個測試函式合併成一個；子行程由共用 harness 常駐，
//! 同一個資料設定只啟動一次，每個案例開自己的 session、結束 `Close`。失敗
//! 訊息一律帶案例名（`case {name}`）。

mod support;

use std::path::Path;
use std::sync::OnceLock;

use support::engine::{EngineConfig, EngineHandle, Session};

use ht_core::{Key, KeyCode};
use ht_proto::{Request, Response};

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

fn type_text(session: &mut Session, text: &str, case: &Case) -> String {
    let mut preedit = String::new();
    for ch in text.chars() {
        let reply = session.key(Key::char(ch, false));
        let Response::State { preedit: now, .. } = reply else {
            panic!("case {}: 按鍵 {ch:?} 應回 State，得到 {reply:?}", case.name);
        };
        preedit = now;
    }
    preedit
}

fn commit_japanese(session: &mut Session, keys: &str, want: &str, case: &Case) {
    assert_eq!(type_text(session, keys, case), want, "case {}", case.name);
    let reply = session.press(KeyCode::Enter);
    let Response::Committed { text, .. } = reply else {
        panic!("case {}: Enter 應送出 {want:?}，得到 {reply:?}", case.name);
    };
    assert_eq!(text, want, "case {}", case.name);
}

fn idle(session: &mut Session) -> Response {
    session.idle()
}

fn data() -> Option<std::path::PathBuf> {
    ht_testdata::root()
}

/// 一個案例：名稱＋在獨立 session 上跑的動作。失敗訊息一律帶 `name`。
struct Case {
    name: &'static str,
    run: fn(&mut Session, &Case),
}

/// 全部案例；每個案例開自己的 session，學習與 lane 狀態不跨案例。
const CASES: &[Case] = &[
    Case {
        name: "committed_japanese_keeps_romaji_lane",
        run: committed_japanese_keeps_romaji_lane,
    },
    Case {
        name: "committed_short_kana_then_n_stays_japanese",
        run: committed_short_kana_then_n_stays_japanese,
    },
    Case {
        name: "committed_japanese_then_tone_digit_clears_grace",
        run: committed_japanese_then_tone_digit_clears_grace,
    },
    Case {
        name: "committed_japanese_then_idle_clears_grace",
        run: committed_japanese_then_idle_clears_grace,
    },
    Case {
        name: "committed_japanese_then_alt_n_clears_grace",
        run: committed_japanese_then_alt_n_clears_grace,
    },
    Case {
        name: "committed_japanese_then_empty_commit_clears_grace",
        run: committed_japanese_then_empty_commit_clears_grace,
    },
    Case {
        name: "committed_kanji_only_japanese_keeps_romaji_lane",
        run: committed_kanji_only_japanese_keeps_romaji_lane,
    },
    Case {
        name: "committed_full_sentence_then_n_stays_japanese",
        run: committed_full_sentence_then_n_stays_japanese,
    },
    Case {
        name: "committed_japanese_does_not_break_zhuyin",
        run: committed_japanese_does_not_break_zhuyin,
    },
    Case {
        name: "committed_japanese_does_not_break_english",
        run: committed_japanese_does_not_break_english,
    },
];

/// 全部案例：同一個常駐引擎、每個案例獨立 session，依序跑完。
#[test]
fn ja_lane_switch_data_cases() {
    let Some(root) = data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    for case in CASES {
        let mut session = engine(&root).session();
        (case.run)(&mut session, case);
    }
}

/// `kyouhaiite` 送出後按 `n`：留在日文 lane，完成 `ん`，不是注音 `ㄙ`。
fn committed_japanese_keeps_romaji_lane(session: &mut Session, case: &Case) {
    commit_japanese(session, "kyouhaiite", "今日はいいて", case);
    assert_eq!(type_text(session, "n", case), "ん", "case {}", case.name);
    assert_eq!(type_text(session, "a", case), "な", "case {}", case.name);
}

/// 送出短かな `ん` 後再打 `n`：第二段仍留在日文，不回到注音。
fn committed_short_kana_then_n_stays_japanese(session: &mut Session, case: &Case) {
    commit_japanese(session, "kyouhaiite", "今日はいいて", case);
    assert_eq!(type_text(session, "n", case), "ん", "case {}", case.name);
    let reply = press(session, KeyCode::Enter);
    assert!(
        matches!(reply, Response::Committed { ref text, .. } if text == "ん"),
        "case {}: Enter 應送出 ん，得到 {reply:?}",
        case.name
    );
    assert_eq!(type_text(session, "n", case), "ん", "case {}", case.name);
}

/// 送出日文後打孤立聲調鍵 `4`：grace 要在 `segments_press()` 前就清掉。
fn committed_japanese_then_tone_digit_clears_grace(session: &mut Session, case: &Case) {
    commit_japanese(session, "kyouhaiite", "今日はいいて", case);
    assert_eq!(type_text(session, "4", case), "4", "case {}", case.name);
    assert_eq!(type_text(session, "n", case), "4ㄙ", "case {}", case.name);
}

/// 送出日文後 Idle：grace 不跨停頓，下一個 `n` 與 base 一樣走注音。
fn committed_japanese_then_idle_clears_grace(session: &mut Session, case: &Case) {
    commit_japanese(session, "kyouhaiite", "今日はいいて", case);
    let reply = idle(session);
    assert!(
        matches!(reply, Response::State { .. }),
        "case {}: Idle 應回 State",
        case.name
    );
    assert_eq!(type_text(session, "n", case), "ㄙ", "case {}", case.name);
}

/// 送出日文後 Alt+n：引擎不進 `press()`，但 grace 仍要清掉。
fn committed_japanese_then_alt_n_clears_grace(session: &mut Session, case: &Case) {
    commit_japanese(session, "kyouhaiite", "今日はいいて", case);
    let reply = press_alt(session, 'n');
    let Response::State { handled, .. } = reply else {
        panic!("case {}: Alt+n 應回 State，得到 {reply:?}", case.name);
    };
    assert_eq!(handled, Some(false), "case {}: Alt+n 應交還外殼", case.name);
    assert_eq!(type_text(session, "n", case), "ㄙ", "case {}", case.name);
}

/// 送出日文後再呼叫空 Commit：grace 不跨過沒有組字的 commit。
fn committed_japanese_then_empty_commit_clears_grace(session: &mut Session, case: &Case) {
    commit_japanese(session, "kyouhaiite", "今日はいいて", case);
    let reply = session.request(Request::Commit);
    let Response::Committed { text, .. } = reply else {
        panic!(
            "case {}: 空 Commit 應回 Committed，得到 {reply:?}",
            case.name
        );
    };
    assert!(
        text.is_empty(),
        "case {}: 空 Commit 不應送出文字：{text:?}",
        case.name
    );
    assert_eq!(type_text(session, "n", case), "ㄙ", "case {}", case.name);
}

/// 漢字-only 的日文（`立花`）靠 segments 判定，送出後 `n` 仍是日文。
fn committed_kanji_only_japanese_keeps_romaji_lane(session: &mut Session, case: &Case) {
    commit_japanese(session, "tachibana", "立花", case);
    assert_eq!(type_text(session, "n", case), "ん", "case {}", case.name);
}

/// 完整句 `kyouhaiitenki` 送出後也一樣，`n` 不會退回注音。
fn committed_full_sentence_then_n_stays_japanese(session: &mut Session, case: &Case) {
    commit_japanese(session, "kyouhaiitenki", "今日は良い天気", case);
    assert_eq!(type_text(session, "n", case), "ん", "case {}", case.name);
}

/// 送出日文後仍可打注音：`ji3` 是 `我`，不是日文 `じ`。
fn committed_japanese_does_not_break_zhuyin(session: &mut Session, case: &Case) {
    commit_japanese(session, "kyouhaiite", "今日はいいて", case);
    assert_eq!(type_text(session, "ji3", case), "我", "case {}", case.name);
}

/// 送出日文後仍可打英文：混打管線會用英文詞前綴判斷，不強制轉日文。
fn committed_japanese_does_not_break_english(session: &mut Session, case: &Case) {
    for word in ["hello", "this", "case", "hellp"] {
        commit_japanese(session, "kyouhaiite", "今日はいいて", case);
        assert_eq!(type_text(session, word, case), word, "case {}", case.name);
        let reply = press(session, KeyCode::Enter);
        assert!(
            matches!(reply, Response::Committed { .. }),
            "case {}: 送出英文 {word:?} 失敗：{reply:?}",
            case.name
        );
    }
}
