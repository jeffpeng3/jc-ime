//! 日文組字的中間插入與刪除，走真正的 `jc-engine` 子行程。
//!
//! 全部經過 TSF 外殼等價的協定路徑，不是只呼叫 `Session::press`。需要
//! `JC_TESTDATA`；資料不存在時跳過。
//!
//! 子行程由共用 harness 常駐：同一個資料設定只啟動一次。一個測試內多次
//! `today()` 時，每段用明確的 scope 讓上一個 session 先 `Close`（釋放管線
//! 鎖），下一個才再開，避免同一條管線重疊使用。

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

fn press(session: &mut Session, code: KeyCode) -> Response {
    session.press(code)
}

fn state(session: &mut Session) -> Response {
    session.state()
}

fn preedit(session: &mut Session) -> String {
    match state(session) {
        Response::State { preedit, .. } => preedit,
        other => panic!("Snapshot 應回 State，得到 {other:?}"),
    }
}

fn cursor(session: &mut Session) -> usize {
    match state(session) {
        Response::State { cursor_rune, .. } => cursor_rune,
        other => panic!("Snapshot 應回 State，得到 {other:?}"),
    }
}

fn candidates(session: &mut Session) -> Vec<String> {
    match state(session) {
        Response::State { candidates, .. } => candidates,
        other => panic!("Snapshot 應回 State，得到 {other:?}"),
    }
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

fn select(session: &mut Session, index: usize) -> Response {
    session.select(index)
}

fn select_surface(session: &mut Session, surface: &str) -> usize {
    let list = candidates(session);
    let index = list
        .iter()
        .position(|text| text == surface)
        .unwrap_or_else(|| panic!("候選缺 {surface}：{list:?}"));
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
/// 回傳的 session 由呼叫端持有；用完 drop 會送 `Close`。一個測試要多次呼叫
/// 時，各次用獨立 scope，確保前一個 session 已收掉。
fn today(root: &Path) -> Session<'static> {
    let mut session = engine(root).session();
    type_text(&mut session, "kyouhaiitenki");
    idle(&mut session);
    assert_eq!(preedit(&mut session), "今日は良い天気");
    assert_eq!(cursor(&mut session), 7);
    session
}

fn assert_state(session: &mut Session, want_preedit: &str, want_cursor: usize) {
    assert_eq!(preedit(session), want_preedit);
    assert_eq!(cursor(session), want_cursor);
}

/// 中間插入 `ka`：游標在 1/3、1/2、尾端前 1 都要就地插入。
#[test]
fn middle_insert_ka_at_third_half_and_tail() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    {
        let mut session = today(&root);
        left(&mut session, 4);
        assert_eq!(cursor(&mut session), 2, "停在 今日 之後");
        type_text(&mut session, "ka");
        assert_state(&mut session, "今日かは良い天気", 3);
    }

    {
        let mut session = today(&root);
        left(&mut session, 3);
        assert_eq!(cursor(&mut session), 3, "停在 良 之前");
        type_text(&mut session, "ka");
        assert_state(&mut session, "今日はか良い天気", 4);
    }

    {
        let mut session = today(&root);
        left(&mut session, 1);
        assert_eq!(cursor(&mut session), 5, "停在 天気 之前");
        type_text(&mut session, "ka");
        assert_state(&mut session, "今日は良いか天気", 6);
    }
}

/// 中間插入後 Backspace：只刪掉剛插入的かな，前後 unit 回到原樣。
#[test]
fn middle_insert_then_backspace_restores() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut session = today(&root);
    left(&mut session, 1);
    type_text(&mut session, "ka");
    assert_state(&mut session, "今日は良いか天気", 6);

    let reply = backspace(&mut session);
    let Response::State {
        preedit,
        cursor_rune,
        ..
    } = reply
    else {
        panic!("Backspace 應回 State，得到 {reply:?}");
    };
    assert_eq!(preedit, "今日は良い天気");
    assert_eq!(cursor_rune, 5, "游標回到插入點");
}

/// 中間插入未完成的 `k`／`ky`：字面就地顯示，完成後變成一個拗音 unit。
#[test]
fn middle_insert_unfinished_keys() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };

    {
        let mut session = today(&root);
        left(&mut session, 1);
        type_text(&mut session, "k");
        assert_state(&mut session, "今日は良いk天気", 6);
        type_text(&mut session, "y");
        assert_state(&mut session, "今日は良いky天気", 7);
        type_text(&mut session, "a");
        assert_state(&mut session, "今日は良いきゃ天気", 7);
    }

    // 未完成前綴一次只刪一個按鍵。
    {
        let mut session = today(&root);
        left(&mut session, 1);
        type_text(&mut session, "ky");
        assert_state(&mut session, "今日は良いky天気", 7);
        backspace(&mut session);
        assert_state(&mut session, "今日は良いk天気", 6);
        backspace(&mut session);
        assert_state(&mut session, "今日は良い天気", 5);
    }
}

/// 中間刪除 は 之後繼續打字：新かな留在刪除的位置，後面的 unit 不動。
#[test]
fn middle_delete_then_continue_typing() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut session = today(&root);
    left(&mut session, 3);
    assert_eq!(cursor(&mut session), 3, "停在 良 之前");

    backspace(&mut session);
    assert_state(&mut session, "今日良い天気", 2);

    type_text(&mut session, "ka");
    assert_state(&mut session, "今日か良い天気", 3);
}

/// 刪到空再重打：清掉整段組字，重新輸入得到同一段結果。
#[test]
fn delete_to_empty_then_retype() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut session = engine(&root).session();
    let first = type_text(&mut session, "wata");
    assert!(!first.is_empty());

    backspace(&mut session);
    backspace(&mut session);
    assert_eq!(preedit(&mut session), "");
    assert_eq!(cursor(&mut session), 0);

    let second = type_text(&mut session, "wata");
    assert_eq!(second, first, "重打要重新組字");
}

/// `わtaし` 選回 `た` 後再移到中間插入：左側 わ 與右側 し 都保留。
#[test]
fn split_literal_back_to_kana_then_middle_insert() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut session = engine(&root).session();
    type_text(&mut session, "watashi");
    press(&mut session, KeyCode::Down);
    select_surface(&mut session, "わたし");
    assert_eq!(preedit(&mut session), "わたし");
    assert_eq!(cursor(&mut session), 3, "選字後游標在轉換段結尾");

    // 把 た 選回原始按鍵，畫面成為 わtaし；先往左回到 た。
    left(&mut session, 2);
    press(&mut session, KeyCode::Down);
    select_surface(&mut session, "ta");
    assert_eq!(preedit(&mut session), "わtaし");
    assert_eq!(cursor(&mut session), 3, "游標在 raw ta 之後");

    // 再把 t 這一格選回 た，左右鄰居不變。
    left(&mut session, 2);
    press(&mut session, KeyCode::Down);
    select_surface(&mut session, "た");
    assert_eq!(preedit(&mut session), "わたし");

    // 游標移到 わ 與 た 之間，插入 ka。
    for _ in 0..12 {
        press(&mut session, KeyCode::ArrowLeft);
    }
    assert_eq!(cursor(&mut session), 0);
    press(&mut session, KeyCode::ArrowRight);
    assert_eq!(cursor(&mut session), 1);

    type_text(&mut session, "ka");
    assert_state(&mut session, "わかたし", 2);
}

/// `わたし` 的三個 unit 狀態：選 `わたし` → 選回 raw `ta` → 選 `た`，
/// 游標停在 `わ` 與 `た` 之間。這是所有「插入後再接其他操作」的起點。
fn pin3(session: &mut Session) {
    type_text(session, "watashi");
    press(session, KeyCode::Down);
    select_surface(session, "わたし");
    // 選字後游標在轉換段結尾；往左回到 た 再拆字。
    for _ in 0..2 {
        press(session, KeyCode::ArrowLeft);
    }
    press(session, KeyCode::Down);
    select_surface(session, "ta");
    for _ in 0..2 {
        press(session, KeyCode::ArrowLeft);
    }
    press(session, KeyCode::Down);
    select_surface(session, "た");
    for _ in 0..12 {
        press(session, KeyCode::ArrowLeft);
    }
    press(session, KeyCode::ArrowRight);
    assert_eq!(cursor(session), 1);
}

/// 中間插入後選字，再從尾端接新輸入：右側的 `し` 不能被重推成 raw `shi`。
#[test]
fn middle_insert_select_then_type_keeps_right_units() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut session = engine(&root).session();
    pin3(&mut session);
    type_text(&mut session, "ka");
    assert_eq!(preedit(&mut session), "わかたし");

    press(&mut session, KeyCode::Down);
    select_surface(&mut session, "他");
    // 選字後游標停在被替換 span 的結尾（他 之後），不是整段結尾。
    assert_state(&mut session, "わか他し", 3);

    type_text(&mut session, "n");
    assert_state(&mut session, "わか他nし", 4);
}

/// 中間插入後 F7／F8：以模型整段轉換，不能只換目前游標的一格。
#[test]
fn middle_insert_then_f7_f8_transforms_whole_model() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut session = engine(&root).session();
    pin3(&mut session);
    type_text(&mut session, "ka");
    assert_eq!(preedit(&mut session), "わかたし");

    press(&mut session, KeyCode::F(7));
    assert_eq!(preedit(&mut session), "ワカタシ");
    press(&mut session, KeyCode::F(8));
    assert_eq!(preedit(&mut session), "ﾜｶﾀｼ");
}

/// 插入後移到尾端打字，再移回中間打字：兩邊都只改游標所在的位置。
#[test]
fn middle_insert_move_tail_then_middle_again() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut session = engine(&root).session();
    pin3(&mut session);
    type_text(&mut session, "ka");
    assert_eq!(preedit(&mut session), "わかたし");

    // 移到尾端再打 `na`：前面的 `わ` 不能被 live 重轉成 `は`。
    for _ in 0..12 {
        press(&mut session, KeyCode::ArrowRight);
    }
    assert_eq!(cursor(&mut session), 4);
    type_text(&mut session, "na");
    assert_eq!(preedit(&mut session), "わかたしな");

    // 回到 た 與 し 之間，再插入 ka。
    left(&mut session, 2);
    assert_eq!(cursor(&mut session), 3);
    type_text(&mut session, "ka");
    assert_state(&mut session, "わかたかしな", 4);
}

/// 未完成前綴後按 ↓ 不開候選；下一個按鍵要接在前綴後面。
#[test]
fn middle_insert_unfinished_prefix_survives_down() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut session = engine(&root).session();
    pin3(&mut session);
    type_text(&mut session, "k");
    assert_state(&mut session, "わkたし", 2);

    press(&mut session, KeyCode::Down);
    assert_state(&mut session, "わkたし", 2);
    type_text(&mut session, "y");
    assert_state(&mut session, "わkyたし", 3);
    press(&mut session, KeyCode::Down);
    assert_state(&mut session, "わkyたし", 3);
}

/// 選回 raw 多 unit 字面後，游標在插入字面結尾；打字接在後面。
#[test]
fn select_raw_multi_puts_cursor_at_insert_end() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut session = engine(&root).session();
    type_text(&mut session, "watashi");
    press(&mut session, KeyCode::Down);
    select_surface(&mut session, "watashi");
    assert_eq!(preedit(&mut session), "watashi");
    assert_eq!(cursor(&mut session), 7, "游標在 raw watashi 結尾");

    type_text(&mut session, "ka");
    assert_state(&mut session, "watashiか", 8);
}

/// 選漢字後 cursor 在轉換段結尾（單一字元），打字接尾端。
#[test]
fn selected_kanji_then_tail_typing() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut session = engine(&root).session();
    type_text(&mut session, "watashi");
    press(&mut session, KeyCode::Down);
    select_surface(&mut session, "私");
    assert_eq!(preedit(&mut session), "私");
    assert_eq!(cursor(&mut session), 1, "選字後游標在轉換段結尾");

    type_text(&mut session, "n");
    assert_state(&mut session, "私n", 2);
}

/// 選かな後 cursor 在多字轉換段結尾，打字接尾端；再往左能拆回 raw。
#[test]
fn selected_kana_then_tail_typing() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut session = engine(&root).session();
    type_text(&mut session, "watashi");
    press(&mut session, KeyCode::Down);
    select_surface(&mut session, "わたし");
    assert_eq!(preedit(&mut session), "わたし");
    assert_eq!(cursor(&mut session), 3, "選字後游標在轉換段結尾");

    type_text(&mut session, "n");
    assert_state(&mut session, "わたしn", 4);

    // 刪掉 n 回到 わたし；← ← 回到 た 再 ↓，仍能拆出 raw `ta`。
    press(&mut session, KeyCode::Backspace);
    assert_state(&mut session, "わたし", 3);
    left(&mut session, 2);
    press(&mut session, KeyCode::Down);
    let list = candidates(&mut session);
    assert!(
        list.iter().any(|surface| surface == "ta"),
        "わ 與 た 之間 ↓ 要能拆出 ta：{list:?}"
    );
    select_surface(&mut session, "ta");
    assert_state(&mut session, "わtaし", 3);
}
