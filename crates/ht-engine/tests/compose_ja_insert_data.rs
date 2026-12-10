//! 日文組字的中間插入與刪除，走真正的 `ht-engine` 子行程。
//!
//! 全部經過 TSF 外殼等價的協定路徑，不是只呼叫 `Session::press`。需要
//! `HT_TESTDATA`；資料不存在時跳過。
//!
//! Table-driven：原本 13 個測試函式合併成一個，同一個資料設定只啟動一次
//! 子行程。案例需要特定的組字起點（`today()`）或自己開好幾個 session，
//! 因此案例函式自己持有 `root` 並開 session；失敗訊息一律帶案例名
//! （`case {name}`）。一個案例內多次 `today()` 時，每段用明確的 scope 讓
//! 上一個 session 先 `Close`（釋放管線鎖），下一個才再開。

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

fn press(session: &mut Session, code: KeyCode) -> Response {
    session.press(code)
}

fn state(session: &mut Session) -> Response {
    session.state()
}

fn preedit(session: &mut Session, case: &Case) -> String {
    match state(session) {
        Response::State { preedit, .. } => preedit,
        other => panic!("case {}: Snapshot 應回 State，得到 {other:?}", case.name),
    }
}

fn cursor(session: &mut Session, case: &Case) -> usize {
    match state(session) {
        Response::State { cursor_rune, .. } => cursor_rune,
        other => panic!("case {}: Snapshot 應回 State，得到 {other:?}", case.name),
    }
}

fn candidates(session: &mut Session, case: &Case) -> Vec<String> {
    match state(session) {
        Response::State { candidates, .. } => candidates,
        other => panic!("case {}: Snapshot 應回 State，得到 {other:?}", case.name),
    }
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

fn select(session: &mut Session, index: usize) -> Response {
    session.select(index)
}

fn select_surface(session: &mut Session, surface: &str, case: &Case) -> usize {
    let list = candidates(session, case);
    let index = list
        .iter()
        .position(|text| text == surface)
        .unwrap_or_else(|| panic!("case {}: 候選缺 {surface}：{list:?}", case.name));
    select(session, index);
    index
}

fn idle(session: &mut Session) -> Response {
    session.idle()
}

fn left(session: &mut Session, times: usize) {
    for _ in 0..times {
        press(session, KeyCode::ArrowLeft);
    }
}

fn backspace(session: &mut Session) -> Response {
    press(session, KeyCode::Backspace)
}

/// `きょうはいい天気` 停頓後是 5 個 unit：今日／は／良／い／天気。
///
/// 回傳的 session 由呼叫端持有；用完 drop 會送 `Close`。一個案例要多次呼叫
/// 時，各次用獨立 scope，確保前一個 session 已收掉。
fn today(root: &Path, case: &Case) -> Session<'static> {
    let mut session = engine(root).session();
    type_text(&mut session, "kyouhaiitenki", case);
    idle(&mut session);
    assert_eq!(
        preedit(&mut session, case),
        "今日は良い天気",
        "case {}",
        case.name
    );
    assert_eq!(cursor(&mut session, case), 7, "case {}", case.name);
    session
}

fn assert_state(session: &mut Session, want_preedit: &str, want_cursor: usize, case: &Case) {
    assert_eq!(preedit(session, case), want_preedit, "case {}", case.name);
    assert_eq!(cursor(session, case), want_cursor, "case {}", case.name);
}

/// 一個案例：名稱＋在獨立 session 上跑的動作。失敗訊息一律帶 `name`。
struct Case {
    name: &'static str,
    run: fn(&Path, &Case),
}

/// 全部案例；每個案例自己開 session（必要時不只一個）。
const CASES: &[Case] = &[
    Case {
        name: "middle_insert_ka_at_third_half_and_tail",
        run: middle_insert_ka_at_third_half_and_tail,
    },
    Case {
        name: "middle_insert_then_backspace_restores",
        run: middle_insert_then_backspace_restores,
    },
    Case {
        name: "middle_insert_unfinished_keys",
        run: middle_insert_unfinished_keys,
    },
    Case {
        name: "middle_delete_then_continue_typing",
        run: middle_delete_then_continue_typing,
    },
    Case {
        name: "delete_to_empty_then_retype",
        run: delete_to_empty_then_retype,
    },
    Case {
        name: "split_literal_back_to_kana_then_middle_insert",
        run: split_literal_back_to_kana_then_middle_insert,
    },
    Case {
        name: "middle_insert_select_then_type_keeps_right_units",
        run: middle_insert_select_then_type_keeps_right_units,
    },
    Case {
        name: "middle_insert_then_f7_f8_transforms_whole_model",
        run: middle_insert_then_f7_f8_transforms_whole_model,
    },
    Case {
        name: "middle_insert_move_tail_then_middle_again",
        run: middle_insert_move_tail_then_middle_again,
    },
    Case {
        name: "middle_insert_unfinished_prefix_survives_down",
        run: middle_insert_unfinished_prefix_survives_down,
    },
    Case {
        name: "select_raw_multi_puts_cursor_at_insert_end",
        run: select_raw_multi_puts_cursor_at_insert_end,
    },
    Case {
        name: "selected_kanji_then_tail_typing",
        run: selected_kanji_then_tail_typing,
    },
    Case {
        name: "selected_kana_then_tail_typing",
        run: selected_kana_then_tail_typing,
    },
];

/// 全部案例：同一個常駐引擎、案例之間以獨立 session 隔離。
#[test]
fn compose_ja_insert_data_cases() {
    let Some(root) = ht_testdata::root() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    for case in CASES {
        (case.run)(&root, case);
    }
}

/// 中間插入 `ka`：游標在 1/3、1/2、尾端前 1 都要就地插入。
fn middle_insert_ka_at_third_half_and_tail(root: &Path, case: &Case) {
    {
        let mut session = today(root, case);
        left(&mut session, 4);
        assert_eq!(
            cursor(&mut session, case),
            2,
            "case {}: 停在 今日 之後",
            case.name
        );
        type_text(&mut session, "ka", case);
        assert_state(&mut session, "今日かは良い天気", 3, case);
    }

    {
        let mut session = today(root, case);
        left(&mut session, 3);
        assert_eq!(
            cursor(&mut session, case),
            3,
            "case {}: 停在 良 之前",
            case.name
        );
        type_text(&mut session, "ka", case);
        assert_state(&mut session, "今日はか良い天気", 4, case);
    }

    {
        let mut session = today(root, case);
        left(&mut session, 1);
        assert_eq!(
            cursor(&mut session, case),
            5,
            "case {}: 停在 天気 之前",
            case.name
        );
        type_text(&mut session, "ka", case);
        assert_state(&mut session, "今日は良いか天気", 6, case);
    }
}

/// 中間插入後 Backspace：只刪掉剛插入的かな，前後 unit 回到原樣。
fn middle_insert_then_backspace_restores(root: &Path, case: &Case) {
    let mut session = today(root, case);
    left(&mut session, 1);
    type_text(&mut session, "ka", case);
    assert_state(&mut session, "今日は良いか天気", 6, case);

    let reply = backspace(&mut session);
    let Response::State {
        preedit,
        cursor_rune,
        ..
    } = reply
    else {
        panic!("case {}: Backspace 應回 State，得到 {reply:?}", case.name);
    };
    assert_eq!(preedit, "今日は良い天気", "case {}", case.name);
    assert_eq!(cursor_rune, 5, "case {}: 游標回到插入點", case.name);
}

/// 中間插入未完成的 `k`／`ky`：字面就地顯示，完成後變成一個拗音 unit。
fn middle_insert_unfinished_keys(root: &Path, case: &Case) {
    {
        let mut session = today(root, case);
        left(&mut session, 1);
        type_text(&mut session, "k", case);
        assert_state(&mut session, "今日は良いk天気", 6, case);
        type_text(&mut session, "y", case);
        assert_state(&mut session, "今日は良いky天気", 7, case);
        type_text(&mut session, "a", case);
        assert_state(&mut session, "今日は良いきゃ天気", 7, case);
    }

    // 未完成前綴一次只刪一個按鍵。
    {
        let mut session = today(root, case);
        left(&mut session, 1);
        type_text(&mut session, "ky", case);
        assert_state(&mut session, "今日は良いky天気", 7, case);
        backspace(&mut session);
        assert_state(&mut session, "今日は良いk天気", 6, case);
        backspace(&mut session);
        assert_state(&mut session, "今日は良い天気", 5, case);
    }
}

/// 中間刪除 は 之後繼續打字：新かな留在刪除的位置，後面的 unit 不動。
fn middle_delete_then_continue_typing(root: &Path, case: &Case) {
    let mut session = today(root, case);
    left(&mut session, 3);
    assert_eq!(
        cursor(&mut session, case),
        3,
        "case {}: 停在 良 之前",
        case.name
    );

    backspace(&mut session);
    assert_state(&mut session, "今日良い天気", 2, case);

    type_text(&mut session, "ka", case);
    assert_state(&mut session, "今日か良い天気", 3, case);
}

/// 刪到空再重打：清掉整段組字，重新輸入得到同一段結果。
fn delete_to_empty_then_retype(root: &Path, case: &Case) {
    let mut session = engine(root).session();
    let first = type_text(&mut session, "wata", case);
    assert!(!first.is_empty(), "case {}", case.name);

    backspace(&mut session);
    backspace(&mut session);
    assert_eq!(preedit(&mut session, case), "", "case {}", case.name);
    assert_eq!(cursor(&mut session, case), 0, "case {}", case.name);

    let second = type_text(&mut session, "wata", case);
    assert_eq!(second, first, "case {}: 重打要重新組字", case.name);
}

/// `わtaし` 選回 `た` 後再移到中間插入：左側 わ 與右側 し 都保留。
fn split_literal_back_to_kana_then_middle_insert(root: &Path, case: &Case) {
    let mut session = engine(root).session();
    type_text(&mut session, "watashi", case);
    press(&mut session, KeyCode::Down);
    select_surface(&mut session, "わたし", case);
    assert_eq!(preedit(&mut session, case), "わたし", "case {}", case.name);
    assert_eq!(
        cursor(&mut session, case),
        3,
        "case {}: 選字後游標在轉換段結尾",
        case.name
    );

    // 把 た 選回原始按鍵，畫面成為 わtaし；先往左回到 た。
    left(&mut session, 2);
    press(&mut session, KeyCode::Down);
    select_surface(&mut session, "ta", case);
    assert_eq!(preedit(&mut session, case), "わtaし", "case {}", case.name);
    assert_eq!(
        cursor(&mut session, case),
        3,
        "case {}: 游標在 raw ta 之後",
        case.name
    );

    // 再把 t 這一格選回 た，左右鄰居不變。
    left(&mut session, 2);
    press(&mut session, KeyCode::Down);
    select_surface(&mut session, "た", case);
    assert_eq!(preedit(&mut session, case), "わたし", "case {}", case.name);

    // 游標移到 わ 與 た 之間，插入 ka。
    for _ in 0..12 {
        press(&mut session, KeyCode::ArrowLeft);
    }
    assert_eq!(cursor(&mut session, case), 0, "case {}", case.name);
    press(&mut session, KeyCode::ArrowRight);
    assert_eq!(cursor(&mut session, case), 1, "case {}", case.name);

    type_text(&mut session, "ka", case);
    assert_state(&mut session, "わかたし", 2, case);
}

/// `わたし` 的三個 unit 狀態：選 `わたし` → 選回 raw `ta` → 選 `た`，
/// 游標停在 `わ` 與 `た` 之間。這是所有「插入後再接其他操作」的起點。
fn pin3(session: &mut Session, case: &Case) {
    type_text(session, "watashi", case);
    press(session, KeyCode::Down);
    select_surface(session, "わたし", case);
    // 選字後游標在轉換段結尾；往左回到 た 再拆字。
    for _ in 0..2 {
        press(session, KeyCode::ArrowLeft);
    }
    press(session, KeyCode::Down);
    select_surface(session, "ta", case);
    for _ in 0..2 {
        press(session, KeyCode::ArrowLeft);
    }
    press(session, KeyCode::Down);
    select_surface(session, "た", case);
    for _ in 0..12 {
        press(session, KeyCode::ArrowLeft);
    }
    press(session, KeyCode::ArrowRight);
    assert_eq!(cursor(session, case), 1, "case {}", case.name);
}

/// 中間插入後選字，再從尾端接新輸入：右側的 `し` 不能被重推成 raw `shi`。
fn middle_insert_select_then_type_keeps_right_units(root: &Path, case: &Case) {
    let mut session = engine(root).session();
    pin3(&mut session, case);
    type_text(&mut session, "ka", case);
    assert_eq!(
        preedit(&mut session, case),
        "わかたし",
        "case {}",
        case.name
    );

    press(&mut session, KeyCode::Down);
    select_surface(&mut session, "他", case);
    // 選字後游標停在被替換 span 的結尾（他 之後），不是整段結尾。
    assert_state(&mut session, "わか他し", 3, case);

    type_text(&mut session, "n", case);
    assert_state(&mut session, "わか他nし", 4, case);
}

/// 中間插入後 F7／F8：以模型整段轉換，不能只換目前游標的一格。
fn middle_insert_then_f7_f8_transforms_whole_model(root: &Path, case: &Case) {
    let mut session = engine(root).session();
    pin3(&mut session, case);
    type_text(&mut session, "ka", case);
    assert_eq!(
        preedit(&mut session, case),
        "わかたし",
        "case {}",
        case.name
    );

    press(&mut session, KeyCode::F(7));
    assert_eq!(
        preedit(&mut session, case),
        "ワカタシ",
        "case {}",
        case.name
    );
    press(&mut session, KeyCode::F(8));
    assert_eq!(preedit(&mut session, case), "ﾜｶﾀｼ", "case {}", case.name);
}

/// 插入後移到尾端打字，再移回中間打字：兩邊都只改游標所在的位置。
fn middle_insert_move_tail_then_middle_again(root: &Path, case: &Case) {
    let mut session = engine(root).session();
    pin3(&mut session, case);
    type_text(&mut session, "ka", case);
    assert_eq!(
        preedit(&mut session, case),
        "わかたし",
        "case {}",
        case.name
    );

    // 移到尾端再打 `na`：前面的 `わ` 不能被 live 重轉成 `は`。
    for _ in 0..12 {
        press(&mut session, KeyCode::ArrowRight);
    }
    assert_eq!(cursor(&mut session, case), 4, "case {}", case.name);
    type_text(&mut session, "na", case);
    assert_eq!(
        preedit(&mut session, case),
        "わかたしな",
        "case {}",
        case.name
    );

    // 回到 た 與 し 之間，再插入 ka。
    left(&mut session, 2);
    assert_eq!(cursor(&mut session, case), 3, "case {}", case.name);
    type_text(&mut session, "ka", case);
    assert_state(&mut session, "わかたかしな", 4, case);
}

/// 未完成前綴後按 ↓ 不開候選；下一個按鍵要接在前綴後面。
fn middle_insert_unfinished_prefix_survives_down(root: &Path, case: &Case) {
    let mut session = engine(root).session();
    pin3(&mut session, case);
    type_text(&mut session, "k", case);
    assert_state(&mut session, "わkたし", 2, case);

    press(&mut session, KeyCode::Down);
    assert_state(&mut session, "わkたし", 2, case);
    type_text(&mut session, "y", case);
    assert_state(&mut session, "わkyたし", 3, case);
    press(&mut session, KeyCode::Down);
    assert_state(&mut session, "わkyたし", 3, case);
}

/// 選回 raw 多 unit 字面後，游標在插入字面結尾；打字接在後面。
fn select_raw_multi_puts_cursor_at_insert_end(root: &Path, case: &Case) {
    let mut session = engine(root).session();
    type_text(&mut session, "watashi", case);
    press(&mut session, KeyCode::Down);
    select_surface(&mut session, "watashi", case);
    assert_eq!(preedit(&mut session, case), "watashi", "case {}", case.name);
    assert_eq!(
        cursor(&mut session, case),
        7,
        "case {}: 游標在 raw watashi 結尾",
        case.name
    );

    type_text(&mut session, "ka", case);
    assert_state(&mut session, "watashiか", 8, case);
}

/// 選漢字後 cursor 在轉換段結尾（單一字元），打字接尾端。
fn selected_kanji_then_tail_typing(root: &Path, case: &Case) {
    let mut session = engine(root).session();
    type_text(&mut session, "watashi", case);
    press(&mut session, KeyCode::Down);
    select_surface(&mut session, "私", case);
    assert_eq!(preedit(&mut session, case), "私", "case {}", case.name);
    assert_eq!(
        cursor(&mut session, case),
        1,
        "case {}: 選字後游標在轉換段結尾",
        case.name
    );

    type_text(&mut session, "n", case);
    assert_state(&mut session, "私n", 2, case);
}

/// 選かな後 cursor 在多字轉換段結尾，打字接尾端；再往左能拆回 raw。
fn selected_kana_then_tail_typing(root: &Path, case: &Case) {
    let mut session = engine(root).session();
    type_text(&mut session, "watashi", case);
    press(&mut session, KeyCode::Down);
    select_surface(&mut session, "わたし", case);
    assert_eq!(preedit(&mut session, case), "わたし", "case {}", case.name);
    assert_eq!(
        cursor(&mut session, case),
        3,
        "case {}: 選字後游標在轉換段結尾",
        case.name
    );

    type_text(&mut session, "n", case);
    assert_state(&mut session, "わたしn", 4, case);

    // 刪掉 n 回到 わたし；← ← 回到 た 再 ↓，仍能拆出 raw `ta`。
    press(&mut session, KeyCode::Backspace);
    assert_state(&mut session, "わたし", 3, case);
    left(&mut session, 2);
    press(&mut session, KeyCode::Down);
    let list = candidates(&mut session, case);
    assert!(
        list.iter().any(|surface| surface == "ta"),
        "case {}: わ 與 た 之間 ↓ 要能拆出 ta：{list:?}",
        case.name
    );
    select_surface(&mut session, "ta", case);
    assert_state(&mut session, "わtaし", 3, case);
}
