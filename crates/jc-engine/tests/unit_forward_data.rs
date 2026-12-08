//! 0.1.40 的 unit granularity 與「候選往後看」引擎行程測試。
//!
//! 全部走真正的 `jc-engine` 子行程（TSF 外殼的等價路徑），不是只呼叫
//! `Session::press`。需要 `JC_TESTDATA`；資料不存在時跳過。
//!
//! Table-driven：原本 33 個測試函式依引擎設定分成兩組（預設／`ja_conversion:
//! sentence` 的 live 關閉），各組一個測試函式、各自常駐一個子行程；每個案例
//! 開自己的 session、結束 `Close`。失敗訊息一律帶案例名（`case {name}`）。

mod support;

use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

use support::engine::{EngineConfig, EngineHandle, Session};

use jc_core::{Key, KeyCode};
use jc_proto::Response;

static ENGINE: OnceLock<EngineHandle> = OnceLock::new();
static ENGINE_LIVE_OFF: OnceLock<EngineHandle> = OnceLock::new();

/// 預設資料設定的常駐引擎；整個 test binary 只啟動一次。
fn engine(root: &Path) -> &'static EngineHandle {
    ENGINE.get_or_init(|| EngineHandle::spawn(&EngineConfig::data(root)))
}

/// 用 `--settings` 開 `ja_conversion: "sentence"`（逐字変換關閉）的常駐引擎。
///
/// 保留原 `spawn_live_off` 的前置驗證：生效設定必須是 `ja_live: false`。
fn engine_live_off(root: &Path) -> &'static EngineHandle {
    ENGINE_LIVE_OFF.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("jc-live-off-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建立暫存設定目錄");
        let settings = dir.join("settings.json");
        std::fs::write(
            &settings,
            r#"{"schema":2,"primary_language":"ja","ja_conversion":"sentence"}"#,
        )
        .expect("寫入暫存設定");
        // `--print-settings` 也是 jc-engine 行程；拿令牌再跑，結束立刻釋放。
        let _token = jc_testdata::token::acquire_engine_token();
        let printed = Command::new(env!("CARGO_BIN_EXE_jc-engine"))
            .arg("--print-settings")
            .arg("--allow-empty-data")
            .arg("--settings")
            .arg(&settings)
            .output()
            .expect("讀取生效設定");
        let value: serde_json::Value =
            serde_json::from_slice(&printed.stdout).expect("--print-settings 必須輸出 JSON");
        assert_eq!(value["ja_live"], false, "測試必須在 ja_live 關閉下跑");
        EngineHandle::spawn(
            &EngineConfig::data(root)
                .with_settings(r#"{"schema":2,"primary_language":"ja","ja_conversion":"sentence"}"#)
                .with_tag("ja-live-off"),
        )
    })
}

fn key(session: &mut Session, key: Key) -> Response {
    session.key(key)
}

fn press(session: &mut Session, code: KeyCode) -> Response {
    session.press(code)
}

fn idle(session: &mut Session) -> Response {
    session.idle()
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

fn type_text(session: &mut Session, text: &str, case: &Case) -> Vec<(char, String)> {
    let mut seen = Vec::new();
    for ch in text.chars() {
        let reply = key(session, Key::char(ch, false));
        let Response::State { preedit, .. } = reply else {
            panic!("case {}: 按鍵 {ch:?} 應回 State，得到 {reply:?}", case.name);
        };
        seen.push((ch, preedit));
    }
    seen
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

/// 游標逐 unit 往左直到 0，回傳沿途停過的 rune 位置（含 0，由右到左）。
///
/// unit 數就是長度；`ca` 被縫成一個 unit 時只有一個位置，逐字元時有兩個。
fn unit_positions(session: &mut Session, case: &Case) -> Vec<usize> {
    for _ in 0..40 {
        press(session, KeyCode::ArrowRight);
    }
    let mut positions = Vec::new();
    let mut last = usize::MAX;
    for _ in 0..40 {
        press(session, KeyCode::ArrowLeft);
        let at = cursor(session, case);
        if at == last {
            break;
        }
        positions.push(at);
        last = at;
        if at == 0 {
            break;
        }
    }
    positions
}

fn segments(session: &mut Session, case: &Case) -> Vec<(usize, usize)> {
    match state(session) {
        Response::State { segments, .. } => segments
            .into_iter()
            .map(|segment| (segment.start, segment.end))
            .collect(),
        other => panic!("case {}: Snapshot 應回 State，得到 {other:?}", case.name),
    }
}

/// 片段必須依序覆蓋整段 preedit，且不得出現零寬片段。
fn assert_segments_cover(preedit: &str, segments: &[(usize, usize)], case: &Case) {
    let runes = preedit.chars().count();
    let mut at = 0;
    for &(start, end) in segments {
        assert!(
            start < end,
            "case {}: 出現零寬片段 ({start},{end})：preedit={preedit:?} segments={segments:?}",
            case.name
        );
        assert_eq!(
            start, at,
            "case {}: 片段沒有接續覆蓋：preedit={preedit:?} segments={segments:?}",
            case.name
        );
        at = end;
    }
    assert_eq!(
        at, runes,
        "case {}: 片段未覆蓋整段 preedit：preedit={preedit:?} segments={segments:?}",
        case.name
    );
}

fn commit(session: &mut Session, case: &Case) -> String {
    let reply = press(session, KeyCode::Enter);
    match reply {
        Response::Committed { text, .. } => text,
        other => panic!("case {}: Enter 應回 Committed，得到 {other:?}", case.name),
    }
}

fn highlighted(session: &mut Session, case: &Case) -> (usize, Vec<String>) {
    match state(session) {
        Response::State {
            highlighted,
            candidates,
            ..
        } => (highlighted, candidates),
        other => panic!("case {}: Snapshot 應回 State，得到 {other:?}", case.name),
    }
}

/// 用 ↓ 移到指定候選後 Enter 套用；這是鍵盤選字路徑。
fn apply_surface_via_down(session: &mut Session, surface: &str, case: &Case) {
    press(session, KeyCode::Down);
    for _ in 0..50 {
        let (at, list) = highlighted(session, case);
        if list.get(at).map(String::as_str) == Some(surface) {
            press(session, KeyCode::Enter);
            return;
        }
        press(session, KeyCode::Down);
    }
    panic!("case {}: ↓ 找不到候選 {surface}", case.name);
}

fn backspace_preedit(session: &mut Session, case: &Case) -> String {
    let reply = press(session, KeyCode::Backspace);
    let Response::State { preedit, .. } = reply else {
        panic!("case {}: Backspace 應回 State，得到 {reply:?}", case.name);
    };
    preedit
}

fn data() -> Option<std::path::PathBuf> {
    jc_testdata::root()
}

/// 一個案例：名稱＋在獨立 session 上跑的動作。失敗訊息一律帶 `name`。
struct Case {
    name: &'static str,
    run: fn(&mut Session, &Case),
}

/// 預設設定（live 開啟）的案例；每個案例開自己的 session。
const CASES: &[Case] = &[
    Case {
        name: "watashi_split_literal_is_four_units",
        run: watashi_split_literal_is_four_units,
    },
    Case {
        name: "watashi_cursor_on_t_offers_ta",
        run: watashi_cursor_on_t_offers_ta,
    },
    Case {
        name: "raw_ca_is_two_units_and_decodes_to_ka",
        run: raw_ca_is_two_units_and_decodes_to_ka,
    },
    Case {
        name: "tachibana_cursor_on_ta_offers_kanji",
        run: tachibana_cursor_on_ta_offers_kanji,
    },
    Case {
        name: "raw_ji3_keeps_literal_first_and_selects_wo",
        run: raw_ji3_keeps_literal_first_and_selects_wo,
    },
    Case {
        name: "english_words_type_the_same_as_0_1_39",
        run: english_words_type_the_same_as_0_1_39,
    },
    Case {
        name: "raw_run_start_down_offers_whole_literal",
        run: raw_run_start_down_offers_whole_literal,
    },
    Case {
        name: "emoji_menu_arrows_flip_pages",
        run: emoji_menu_arrows_flip_pages,
    },
    Case {
        name: "symbol_menu_arrows_flip_pages",
        run: symbol_menu_arrows_flip_pages,
    },
    Case {
        name: "backspace_on_watashi_deletes_one_character",
        run: backspace_on_watashi_deletes_one_character,
    },
    Case {
        name: "pinned_unit_is_not_restored_by_forward_span",
        run: pinned_unit_is_not_restored_by_forward_span,
    },
    Case {
        name: "tachibana_candidate_count_is_bounded",
        run: tachibana_candidate_count_is_bounded,
    },
    Case {
        name: "menu_page_bounds_stop_at_ends",
        run: menu_page_bounds_stop_at_ends,
    },
    Case {
        name: "pinned_left_moves_to_unit_start_without_zero_width_segment",
        run: pinned_left_moves_to_unit_start_without_zero_width_segment,
    },
    Case {
        name: "pinned_down_after_left_keeps_last_unit_only",
        run: pinned_down_after_left_keeps_last_unit_only,
    },
    Case {
        name: "pinned_watashi_then_n_commits_n",
        run: pinned_watashi_then_n_commits_n,
    },
    Case {
        name: "pinned_watashi_applied_with_down_then_n_commits_n",
        run: pinned_watashi_applied_with_down_then_n_commits_n,
    },
    Case {
        name: "pinned_raw_ta_then_n_commits_n",
        run: pinned_raw_ta_then_n_commits_n,
    },
    Case {
        name: "pinned_tachibana_kanji_then_n_commits_n",
        run: pinned_tachibana_kanji_then_n_commits_n,
    },
    Case {
        name: "pinned_ta_then_n_commits_n",
        run: pinned_ta_then_n_commits_n,
    },
    Case {
        name: "pinned_watashi_then_n_puts_cursor_after_n",
        run: pinned_watashi_then_n_puts_cursor_after_n,
    },
    Case {
        name: "pinned_watashi_n_backspace_keeps_watashi",
        run: pinned_watashi_n_backspace_keeps_watashi,
    },
    Case {
        name: "pinned_watashi_kana_backspace_twice_keeps_watashi",
        run: pinned_watashi_kana_backspace_twice_keeps_watashi,
    },
    Case {
        name: "incomplete_romaji_prefix_survives_kana_choice",
        run: incomplete_romaji_prefix_survives_kana_choice,
    },
    Case {
        name: "live_on_idle_after_backspace_keeps_deleted_kana",
        run: live_on_idle_after_backspace_keeps_deleted_kana,
    },
    Case {
        name: "pinned_ta_then_n_backspace_keeps_watashi",
        run: pinned_ta_then_n_backspace_keeps_watashi,
    },
    Case {
        name: "pinned_watashi_n_backspace_twice_does_not_stack",
        run: pinned_watashi_n_backspace_twice_does_not_stack,
    },
    Case {
        name: "pinned_zh_wo_then_su_backspace_keeps_pending",
        run: pinned_zh_wo_then_su_backspace_keeps_pending,
    },
    Case {
        name: "pinned_zh_wo_then_su3_backspace_keeps_completed_syllable_rule",
        run: pinned_zh_wo_then_su3_backspace_keeps_completed_syllable_rule,
    },
    Case {
        name: "select_insert_commits_immediately_and_next_key_starts_composition",
        run: select_insert_commits_immediately_and_next_key_starts_composition,
    },
    Case {
        name: "select_then_backspace_keeps_zh_window_candidates",
        run: select_then_backspace_keeps_zh_window_candidates,
    },
];

/// live 關閉（`ja_conversion: sentence`）的案例；依設定分組，不與預設引擎混用。
const CASES_LIVE_OFF: &[Case] = &[
    Case {
        name: "live_off_pinned_watashi_kana_backspace_keeps_watashi",
        run: live_off_pinned_watashi_kana_backspace_keeps_watashi,
    },
    Case {
        name: "live_off_incomplete_romaji_prefix_survives_kana_choice",
        run: live_off_incomplete_romaji_prefix_survives_kana_choice,
    },
];

/// 預設設定（live 開啟）的全部案例：同一個常駐引擎、每個案例獨立 session。
#[test]
fn unit_forward_data_cases() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    for case in CASES {
        let mut session = engine(&root).session();
        (case.run)(&mut session, case);
    }
}

/// live 關閉設定的全部案例；與預設組分開，各用各的常駐引擎。
#[test]
fn unit_forward_data_live_off_cases() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    for case in CASES_LIVE_OFF {
        let mut session = engine_live_off(&root).session();
        (case.run)(&mut session, case);
    }
}

/// 1：`watashi` → `わたし` → 拆字成 わ＋t＋a＋し，snapshot 的 unit 數是 4。
fn watashi_split_literal_is_four_units(session: &mut Session, case: &Case) {
    type_text(session, "watashi", case);
    press(session, KeyCode::Down);
    select_surface(session, "わたし", case);
    assert_eq!(preedit(session, case), "わたし", "case {}", case.name);

    // 選字後游標在結尾；往左回到 た，↓ 選回原始 `ta`，把 た 拆成
    // t、a 兩個字面 unit。
    for _ in 0..2 {
        press(session, KeyCode::ArrowLeft);
    }
    press(session, KeyCode::Down);
    select_surface(session, "ta", case);
    assert_eq!(
        preedit(session, case),
        "わtaし",
        "case {}: 左右鄰居要保留",
        case.name
    );

    let positions = unit_positions(session, case);
    assert_eq!(
        positions,
        vec![3, 2, 1, 0],
        "case {}: わtaし 必須是 わ／t／a／し 四個 unit，實際停點 {positions:?}",
        case.name
    );
}

/// 2：承上，游標停在 `t`，↓ 的候選含 `た`；選了變回 `わたし`。
fn watashi_cursor_on_t_offers_ta(session: &mut Session, case: &Case) {
    type_text(session, "watashi", case);
    press(session, KeyCode::Down);
    select_surface(session, "わたし", case);
    // 選字後游標在轉換段結尾；往左回到 た 再開候選。
    for _ in 0..2 {
        press(session, KeyCode::ArrowLeft);
    }
    press(session, KeyCode::Down);
    select_surface(session, "ta", case);
    assert_eq!(preedit(session, case), "わtaし", "case {}", case.name);
    let positions = unit_positions(session, case);
    assert_eq!(
        positions,
        vec![3, 2, 1, 0],
        "case {}: わtaし 必須先逐字元，游標才停得到 t",
        case.name
    );

    // 游標回到最前面，再往右一格停在 t。
    for _ in 0..10 {
        press(session, KeyCode::ArrowLeft);
    }
    assert_eq!(cursor(session, case), 0, "case {}", case.name);
    press(session, KeyCode::ArrowRight);
    assert_eq!(cursor(session, case), 1, "case {}: 游標要停在 t", case.name);

    press(session, KeyCode::Down);
    let list = candidates(session, case);
    let index = list
        .iter()
        .position(|surface| surface == "た")
        .unwrap_or_else(|| panic!("case {}: t 的候選缺 た：{list:?}", case.name));
    select(session, index);
    assert_eq!(
        preedit(session, case),
        "わたし",
        "case {}: 只換回被選的 span",
        case.name
    );
}

/// 3：`ca` 拆字後是 c／a 兩個 unit；游標在 c，↓ 有 `か`，選了變 `か`。
fn raw_ca_is_two_units_and_decodes_to_ka(session: &mut Session, case: &Case) {
    type_text(session, "ca", case);
    press(session, KeyCode::Down);
    select_surface(session, "ca", case);
    assert_eq!(preedit(session, case), "ca", "case {}", case.name);

    let positions = unit_positions(session, case);
    assert_eq!(
        positions,
        vec![1, 0],
        "case {}: raw ca 必須是 c／a 兩個 unit",
        case.name
    );

    press(session, KeyCode::Down);
    let list = candidates(session, case);
    let index = list
        .iter()
        .position(|surface| surface == "か")
        .unwrap_or_else(|| panic!("case {}: c 的候選缺 か：{list:?}", case.name));
    select(session, index);
    assert_eq!(preedit(session, case), "か", "case {}", case.name);
}

/// 4：`たちばな` 游標停在 `た`，↓ 的候選含 `橘`；選了變成 `橘`。
fn tachibana_cursor_on_ta_offers_kanji(session: &mut Session, case: &Case) {
    type_text(session, "tachibana", case);
    press(session, KeyCode::Down);
    select_surface(session, "たちばな", case);
    assert_eq!(preedit(session, case), "たちばな", "case {}", case.name);

    // 選完カーソルは轉換段結尾；← 四次で た の前に戻す。
    for _ in 0..4 {
        press(session, KeyCode::ArrowLeft);
    }
    assert_eq!(
        cursor(session, case),
        0,
        "case {}: 游標要停在 た",
        case.name
    );
    press(session, KeyCode::Down);
    let list = candidates(session, case);
    let index = list
        .iter()
        .position(|surface| surface == "橘")
        .unwrap_or_else(|| panic!("case {}: た 的候選缺 橘：{list:?}", case.name));
    select(session, index);
    assert_eq!(
        preedit(session, case),
        "橘",
        "case {}: 4 個 unit 一起換掉",
        case.name
    );
}

/// 5：raw `ji3` 游標在 `j`，↓ 第一項是 `ji3`，且選得到「我」。
fn raw_ji3_keeps_literal_first_and_selects_wo(session: &mut Session, case: &Case) {
    type_text(session, "ji3", case);
    press(session, KeyCode::Down);
    select_surface(session, "ji3", case);
    assert_eq!(preedit(session, case), "ji3", "case {}", case.name);

    for _ in 0..5 {
        press(session, KeyCode::ArrowLeft);
    }
    assert_eq!(cursor(session, case), 0, "case {}", case.name);
    press(session, KeyCode::Down);
    let list = candidates(session, case);
    assert_eq!(
        list.first().map(String::as_str),
        Some("ji3"),
        "case {}: {list:?}",
        case.name
    );
    let index = list
        .iter()
        .position(|surface| surface == "我")
        .unwrap_or_else(|| panic!("case {}: raw ji3 的候選缺 我：{list:?}", case.name));
    select(session, index);
    assert_eq!(preedit(session, case), "我", "case {}", case.name);
}

/// 6：`hello`、`this` 逐鍵 preedit 與 0.1.39 完全相同。
///
/// 期望值是 0.1.39（base `6c2f90a`）用同一支 `jc-engine` 子行程實測後
/// 固定下來的序列；不是肉眼比對。
fn english_words_type_the_same_as_0_1_39(session: &mut Session, case: &Case) {
    let hello = type_text(session, "hello", case);
    assert_eq!(
        hello,
        [
            ('h', "ㄘ".to_string()),
            ('e', "へ".to_string()),
            ('l', "ㄘㄍㄠ".to_string()),
            ('l', "hell".to_string()),
            ('o', "hello".to_string()),
        ],
        "case {}: hello 逐鍵輸出與 0.1.39 不同",
        case.name
    );
    press(session, KeyCode::Enter);
    let this = type_text(session, "this", case);
    assert_eq!(
        this,
        [
            ('t', "ㄔ".to_string()),
            ('h', "ㄔㄘ".to_string()),
            ('i', "ㄔひ".to_string()),
            ('s', "this".to_string()),
        ],
        "case {}: this 逐鍵輸出與 0.1.39 不同",
        case.name
    );
    press(session, KeyCode::Enter);
    let hellp = type_text(session, "hellp", case);
    assert_eq!(
        hellp,
        [
            ('h', "ㄘ".to_string()),
            ('e', "へ".to_string()),
            ('l', "ㄘㄍㄠ".to_string()),
            ('l', "hell".to_string()),
            ('p', "hellp".to_string()),
        ],
        "case {}: hellp 逐鍵輸出與 0.1.39 不同",
        case.name
    );
    press(session, KeyCode::Enter);
    let case_word = type_text(session, "case", case);
    assert_eq!(
        case_word,
        [
            ('c', "ㄏ".to_string()),
            ('a', "か".to_string()),
            ('s', "cas".to_string()),
            ('e', "case".to_string()),
        ],
        "case {}: case 逐鍵輸出與 0.1.39 不同",
        case.name
    );
}

/// 6b：raw `hello`／`this`／`hellp` 游標回到 run 起點，↓ 第一項是原字面。
///
/// 整段連續字面在起點時就是一個候選 span；第一項必須是原字面，不能只給
/// 第一個字母。
fn raw_run_start_down_offers_whole_literal(session: &mut Session, case: &Case) {
    for word in ["hello", "this", "hellp"] {
        type_text(session, word, case);
        for _ in 0..word.chars().count() {
            press(session, KeyCode::ArrowLeft);
        }
        assert_eq!(
            cursor(session, case),
            0,
            "case {}: {word} 游標要回到開頭",
            case.name
        );
        press(session, KeyCode::Down);
        let list = candidates(session, case);
        assert_eq!(
            list.first().map(String::as_str),
            Some(word),
            "case {}: raw {word} 起點 ↓ 第一項要是原字面：{list:?}",
            case.name
        );
        // 選回原字面並送出，換下一個詞。
        select(session, 0);
        press(session, KeyCode::Enter);
        assert_eq!(preedit(session, case), "", "case {}", case.name);
    }
}

/// 7：表情選單 `→` 一次跳下一頁、`←` 回上一頁、`↓` 仍是一格。
fn emoji_menu_arrows_flip_pages(session: &mut Session, case: &Case) {
    let opened = key(session, Key::char('\'', false).with_ctrl().with_alt());
    let Response::State {
        highlighted,
        rows,
        candidates: list,
        menu,
        ..
    } = opened
    else {
        panic!("case {}: 表情選單應回 State，得到 {opened:?}", case.name);
    };
    assert!(
        menu.is_some(),
        "case {}: Ctrl+Alt+' 要開表情選單",
        case.name
    );
    assert_eq!(highlighted, 0, "case {}", case.name);
    let page = rows.max(1);
    assert!(
        list.len() > page,
        "case {}: 表情選單要超過一頁：{}",
        case.name,
        list.len()
    );

    let next = press(session, KeyCode::ArrowRight);
    let Response::State { highlighted, .. } = next else {
        panic!("case {}: → 應回 State，得到 {next:?}", case.name);
    };
    assert_eq!(highlighted, page, "case {}: → 一次跳一整頁", case.name);

    let down = press(session, KeyCode::Down);
    let Response::State { highlighted, .. } = down else {
        panic!("case {}: ↓ 應回 State，得到 {down:?}", case.name);
    };
    assert_eq!(highlighted, page + 1, "case {}: ↓ 仍只移動一格", case.name);

    let back = press(session, KeyCode::ArrowLeft);
    let Response::State { highlighted, .. } = back else {
        panic!("case {}: ← 應回 State，得到 {back:?}", case.name);
    };
    assert_eq!(
        highlighted, 1,
        "case {}: ← 回上一頁同一個格內位置",
        case.name
    );
}

/// 8：符號選單同樣是整頁翻頁。
fn symbol_menu_arrows_flip_pages(session: &mut Session, case: &Case) {
    let opened = key(session, Key::char(';', false).with_ctrl().with_alt());
    let Response::State {
        highlighted,
        rows,
        candidates: list,
        menu,
        ..
    } = opened
    else {
        panic!("case {}: 符號選單應回 State，得到 {opened:?}", case.name);
    };
    assert!(
        menu.is_some(),
        "case {}: Ctrl+Alt+; 要開符號選單",
        case.name
    );
    assert_eq!(highlighted, 0, "case {}", case.name);
    let page = rows.max(1);
    assert!(
        list.len() > page,
        "case {}: 符號選單要超過一頁：{}",
        case.name,
        list.len()
    );

    let next = press(session, KeyCode::ArrowRight);
    let Response::State { highlighted, .. } = next else {
        panic!("case {}: → 應回 State，得到 {next:?}", case.name);
    };
    assert_eq!(highlighted, page, "case {}: → 一次跳一整頁", case.name);

    let back = press(session, KeyCode::ArrowLeft);
    let Response::State { highlighted, .. } = back else {
        panic!("case {}: ← 應回 State，得到 {back:?}", case.name);
    };
    assert_eq!(highlighted, 0, "case {}: ← 回上一頁", case.name);
}

/// 9：`わtaし` 上 Backspace 只刪掉 `a` 一個字元，不會整個 `ta` 消失。
fn backspace_on_watashi_deletes_one_character(session: &mut Session, case: &Case) {
    type_text(session, "watashi", case);
    press(session, KeyCode::Down);
    select_surface(session, "わたし", case);
    // 選字後游標在轉換段結尾；往左回到 た 再開候選。
    for _ in 0..2 {
        press(session, KeyCode::ArrowLeft);
    }
    press(session, KeyCode::Down);
    select_surface(session, "ta", case);
    assert_eq!(preedit(session, case), "わtaし", "case {}", case.name);

    // 選回 raw `ta` 後游標在 `ta` 之後；先往左回到 t，再往右兩格到
    // し 前面（越過 t、a）。
    for _ in 0..2 {
        press(session, KeyCode::ArrowLeft);
    }
    press(session, KeyCode::ArrowRight);
    press(session, KeyCode::ArrowRight);
    assert_eq!(cursor(session, case), 3, "case {}", case.name);
    let reply = press(session, KeyCode::Backspace);
    let Response::State { preedit, .. } = reply else {
        panic!("case {}: Backspace 應回 State，得到 {reply:?}", case.name);
    };
    assert_eq!(
        preedit, "わtし",
        "case {}: 只刪掉 a，不能刪整個 ta",
        case.name
    );
    let positions = unit_positions(session, case);
    assert_eq!(
        positions,
        vec![2, 1, 0],
        "case {}: わ／t／し 三個 unit",
        case.name
    );
}

/// 10：已釘住的 unit 不會被未釘住的 span 吞掉。
///
/// 選完 `た` 後游標回到 `わ`，↓ 選 `私`：整段 `わ`+`た`+`し` 換成 `私`，
/// 不能把剛釘住的 `た` 還原成 `t`+`a`（head 會留下 `わtaし`）。
fn pinned_unit_is_not_restored_by_forward_span(session: &mut Session, case: &Case) {
    type_text(session, "watashi", case);
    press(session, KeyCode::Down);
    select_surface(session, "わたし", case);
    // 選字後游標在轉換段結尾；往左回到 た 再開候選。
    for _ in 0..2 {
        press(session, KeyCode::ArrowLeft);
    }
    press(session, KeyCode::Down);
    select_surface(session, "ta", case);
    // 選回 raw 後游標在 `ta` 之後；往左回到 `ta` 再開候選。
    for _ in 0..2 {
        press(session, KeyCode::ArrowLeft);
    }
    press(session, KeyCode::Down);
    select_surface(session, "た", case);
    assert_eq!(preedit(session, case), "わたし", "case {}", case.name);

    for _ in 0..10 {
        press(session, KeyCode::ArrowLeft);
    }
    assert_eq!(cursor(session, case), 0, "case {}: 游標回到 わ", case.name);
    press(session, KeyCode::Down);
    let list = candidates(session, case);
    let index = list
        .iter()
        .position(|surface| surface == "私")
        .unwrap_or_else(|| panic!("case {}: わ 的候選缺 私：{list:?}", case.name));
    select(session, index);
    let applied = preedit(session, case);
    assert_eq!(
        applied, "私",
        "case {}: 選 私 要得到 私，不是 わtaし",
        case.name
    );
    assert!(
        !applied.contains("ta"),
        "case {}: 被釘住的 た 不能還原成 t+a：{applied:?}",
        case.name
    );
}

/// 11：`たちばな` 的候選量有上限，且 `橘` 仍在第一頁前（長 span 優先）。
fn tachibana_candidate_count_is_bounded(session: &mut Session, case: &Case) {
    type_text(session, "tachibana", case);
    press(session, KeyCode::Down);
    select_surface(session, "たちばな", case);
    for _ in 0..4 {
        press(session, KeyCode::ArrowLeft);
    }
    assert_eq!(cursor(session, case), 0, "case {}", case.name);
    press(session, KeyCode::Down);
    let list = candidates(session, case);
    assert!(
        list.len() <= 500,
        "case {}: たちばな 的候選不該超過 500 項，實際 {}",
        case.name,
        list.len()
    );
    let at = list
        .iter()
        .position(|surface| surface == "橘")
        .unwrap_or_else(|| panic!("case {}: た 的候選缺 橘：{list:?}", case.name));
    assert!(
        at <= 10,
        "case {}: 長 span 優先：橘 要在前 11 項內，實際索引 {at}（共 {} 項）",
        case.name,
        list.len()
    );
    eprintln!(
        "case {}: tachibana candidates={} 橘@{at}",
        case.name,
        list.len()
    );
}

/// 12：選單頭尾停住、最後一頁不滿時不超出候選數。
fn menu_page_bounds_stop_at_ends(session: &mut Session, case: &Case) {
    // 表情選單：第一頁 ← 停住；最後一頁 → 停住。
    let opened = key(session, Key::char('\'', false).with_ctrl().with_alt());
    let Response::State {
        rows,
        candidates: list,
        ..
    } = opened
    else {
        panic!("case {}: 表情選單應回 State，得到 {opened:?}", case.name);
    };
    let page = rows.max(1);
    let last_start = (list.len().saturating_sub(1)) / page * page;

    let first = press(session, KeyCode::ArrowLeft);
    let Response::State { highlighted, .. } = first else {
        panic!("case {}: ← 應回 State，得到 {first:?}", case.name);
    };
    assert_eq!(highlighted, 0, "case {}: 第一頁 ← 要停住", case.name);

    let mut at = 0usize;
    for _ in 0..list.len() / page + 2 {
        let next = press(session, KeyCode::ArrowRight);
        let Response::State { highlighted, .. } = next else {
            panic!("case {}: → 應回 State，得到 {next:?}", case.name);
        };
        if highlighted == at {
            break;
        }
        at = highlighted;
    }
    assert_eq!(at, last_start, "case {}: → 要停在最後一頁的起點", case.name);
    let again = press(session, KeyCode::ArrowRight);
    let Response::State { highlighted, .. } = again else {
        panic!("case {}: → 應回 State，得到 {again:?}", case.name);
    };
    assert_eq!(
        highlighted, last_start,
        "case {}: 最後一頁 → 要停住",
        case.name
    );
    assert!(
        highlighted < list.len(),
        "case {}: highlighted 不得超出候選數",
        case.name
    );

    // 符號選單：最後一頁不滿時，↓ 停在最後一項，不超出。
    let opened = key(session, Key::char(';', false).with_ctrl().with_alt());
    let Response::State {
        rows,
        candidates: list,
        ..
    } = opened
    else {
        panic!("case {}: 符號選單應回 State，得到 {opened:?}", case.name);
    };
    let page = rows.max(1);
    let last_start = (list.len().saturating_sub(1)) / page * page;
    let mut at = 0usize;
    for _ in 0..list.len() / page + 2 {
        let next = press(session, KeyCode::ArrowRight);
        let Response::State { highlighted, .. } = next else {
            panic!("case {}: → 應回 State，得到 {next:?}", case.name);
        };
        if highlighted == at {
            break;
        }
        at = highlighted;
    }
    assert_eq!(at, last_start, "case {}: → 要停在最後一頁的起點", case.name);
    for _ in 0..page + 2 {
        press(session, KeyCode::Down);
    }
    let Response::State { highlighted, .. } = state(session) else {
        panic!("case {}: Snapshot 應回 State", case.name);
    };
    assert_eq!(
        highlighted,
        list.len() - 1,
        "case {}: 最後一頁 ↓ 停在最後一項，不超出 {}",
        case.name,
        list.len()
    );
}

/// 13：釘住 `た` 後按 ←，游標要移到 `た` 的起點，片段不能出現零寬。
fn pinned_left_moves_to_unit_start_without_zero_width_segment(session: &mut Session, case: &Case) {
    type_text(session, "watashi", case);
    press(session, KeyCode::Down);
    select_surface(session, "わたし", case);
    // 選字後游標在轉換段結尾；往左回到 た 再開候選。
    for _ in 0..2 {
        press(session, KeyCode::ArrowLeft);
    }
    press(session, KeyCode::Down);
    select_surface(session, "ta", case);
    // 選回 raw 後游標在 `ta` 之後；往左回到 `ta` 再開候選。
    for _ in 0..2 {
        press(session, KeyCode::ArrowLeft);
    }
    press(session, KeyCode::Down);
    select_surface(session, "た", case);
    assert_eq!(preedit(session, case), "わたし", "case {}", case.name);
    assert_eq!(
        cursor(session, case),
        2,
        "case {}: 選完 た 游標在尾端",
        case.name
    );

    press(session, KeyCode::ArrowLeft);
    let after = preedit(session, case);
    assert_eq!(after, "わたし", "case {}: ← 不能改動字串", case.name);
    let segs = segments(session, case);
    assert_segments_cover(&after, &segs, case);
    assert_eq!(
        cursor(session, case),
        1,
        "case {}: ← 要移到 た 的起點",
        case.name
    );
}

/// 14：承上，按 ← 再按 ↓ 不能把字串疊成 `わtしし`。
///
/// 尾端 ↓ 的候選只能是游標所在 unit 的解讀；選了 `し` 的讀音也只換掉
/// 那一個字。
fn pinned_down_after_left_keeps_last_unit_only(session: &mut Session, case: &Case) {
    type_text(session, "watashi", case);
    press(session, KeyCode::Down);
    select_surface(session, "わたし", case);
    // 選字後游標在轉換段結尾；往左回到 た 再開候選。
    for _ in 0..2 {
        press(session, KeyCode::ArrowLeft);
    }
    press(session, KeyCode::Down);
    select_surface(session, "ta", case);
    // 選回 raw 後游標在 `ta` 之後；往左回到 `ta` 再開候選。
    for _ in 0..2 {
        press(session, KeyCode::ArrowLeft);
    }
    press(session, KeyCode::Down);
    select_surface(session, "た", case);
    assert_eq!(preedit(session, case), "わたし", "case {}", case.name);

    press(session, KeyCode::ArrowLeft);
    press(session, KeyCode::Down);
    let after = preedit(session, case);
    assert_eq!(
        after, "わたし",
        "case {}: ← 再 ↓ 不能變成 わtしし",
        case.name
    );
    let segs = segments(session, case);
    assert_segments_cover(&after, &segs, case);

    // 關掉候選窗，回到尾端的 し，↓ 只換這一個 unit。
    press(session, KeyCode::Escape);
    press(session, KeyCode::ArrowRight);
    assert_eq!(
        cursor(session, case),
        2,
        "case {}: 游標回到尾端的 し",
        case.name
    );
    press(session, KeyCode::Down);
    let list = candidates(session, case);
    assert!(
        list.iter().any(|surface| surface == "し"),
        "case {}: 尾端 ↓ 要是 し 的候選：{list:?}",
        case.name
    );
    assert!(
        !list.iter().any(|surface| surface == "わtしし"),
        "case {}: 尾端 ↓ 不能出現疊字候選：{list:?}",
        case.name
    );
    assert_eq!(preedit(session, case), "わたし", "case {}", case.name);
    let segs = segments(session, case);
    assert_segments_cover("わたし", &segs, case);

    select_surface(session, "氏", case);
    let applied = preedit(session, case);
    assert_eq!(
        applied, "わた氏",
        "case {}: 只換掉 し，不能變長或疊字",
        case.name
    );
    let segs = segments(session, case);
    assert_segments_cover(&applied, &segs, case);
}

/// 15：選完 `わたし` 後打 `n`，送出邊界要把 `n` flush 成「ん」。
fn pinned_watashi_then_n_commits_n(session: &mut Session, case: &Case) {
    type_text(session, "watashi", case);
    press(session, KeyCode::Down);
    select_surface(session, "わたし", case);
    assert_eq!(preedit(session, case), "わたし", "case {}", case.name);
    let seen = type_text(session, "n", case);
    assert_eq!(
        seen.last().map(|(_, text)| text.as_str()),
        Some("わたしn"),
        "case {}",
        case.name
    );
    assert_eq!(commit(session, case), "わたしん", "case {}", case.name);
}

/// 16：用 ↓ 套用 `わたし` 後打 `n`，送出同樣要 flush 成 `わたしん`。
fn pinned_watashi_applied_with_down_then_n_commits_n(session: &mut Session, case: &Case) {
    type_text(session, "watashi", case);
    apply_surface_via_down(session, "わたし", case);
    assert_eq!(preedit(session, case), "わたし", "case {}", case.name);
    let seen = type_text(session, "n", case);
    assert_eq!(
        seen.last().map(|(_, text)| text.as_str()),
        Some("わたしn"),
        "case {}",
        case.name
    );
    assert_eq!(commit(session, case), "わたしん", "case {}", case.name);
}

/// 17：選回 raw `ta`（わtaし）後打 `n`，不能吞掉 `n`。
fn pinned_raw_ta_then_n_commits_n(session: &mut Session, case: &Case) {
    type_text(session, "watashi", case);
    press(session, KeyCode::Down);
    select_surface(session, "わたし", case);
    // 選字後游標在轉換段結尾；往左回到 た 再開候選。
    for _ in 0..2 {
        press(session, KeyCode::ArrowLeft);
    }
    press(session, KeyCode::Down);
    select_surface(session, "ta", case);
    assert_eq!(preedit(session, case), "わtaし", "case {}", case.name);
    // 選字後游標在 span 結尾；要接整段尾端先按 →。
    press(session, KeyCode::ArrowRight);
    let seen = type_text(session, "n", case);
    assert_eq!(
        seen.last().map(|(_, text)| text.as_str()),
        Some("わtaしn"),
        "case {}",
        case.name
    );
    assert_eq!(commit(session, case), "わtaしん", "case {}", case.name);
}

/// 18：`橘` 釘住後打 `n`，送出邊界要 flush 成 `橘ん`。
fn pinned_tachibana_kanji_then_n_commits_n(session: &mut Session, case: &Case) {
    type_text(session, "tachibana", case);
    press(session, KeyCode::Down);
    select_surface(session, "たちばな", case);
    assert_eq!(preedit(session, case), "たちばな", "case {}", case.name);
    for _ in 0..4 {
        press(session, KeyCode::ArrowLeft);
    }
    assert_eq!(cursor(session, case), 0, "case {}: 游標停在 た", case.name);
    press(session, KeyCode::Down);
    select_surface(session, "橘", case);
    assert_eq!(preedit(session, case), "橘", "case {}", case.name);
    let seen = type_text(session, "n", case);
    assert_eq!(
        seen.last().map(|(_, text)| text.as_str()),
        Some("橘n"),
        "case {}",
        case.name
    );
    assert_eq!(commit(session, case), "橘ん", "case {}", case.name);
}

/// 19：釘住 `た` 後打 `n`，釘住的字不能被還原成 raw `ta`，`n` 要 flush 成「ん」。
fn pinned_ta_then_n_commits_n(session: &mut Session, case: &Case) {
    type_text(session, "watashi", case);
    press(session, KeyCode::Down);
    select_surface(session, "わたし", case);
    // 選字後游標在轉換段結尾；往左回到 た 再開候選。
    for _ in 0..2 {
        press(session, KeyCode::ArrowLeft);
    }
    press(session, KeyCode::Down);
    select_surface(session, "ta", case);
    // 選回 raw 後游標在 `ta` 之後；往左回到 `ta` 再開候選。
    for _ in 0..2 {
        press(session, KeyCode::ArrowLeft);
    }
    press(session, KeyCode::Down);
    select_surface(session, "た", case);
    assert_eq!(preedit(session, case), "わたし", "case {}", case.name);
    // 選字後游標在 span 結尾（た 之後）；要接整段尾端先按 →。
    press(session, KeyCode::ArrowRight);
    let seen = type_text(session, "n", case);
    assert_eq!(
        seen.last().map(|(_, text)| text.as_str()),
        Some("わたしn"),
        "case {}",
        case.name
    );
    assert_eq!(commit(session, case), "わたしん", "case {}", case.name);
}

/// 20：釘住 `わたし` 後打 `n`，游標必須在 `n` 之後。
///
/// 游標若停在釘住的 unit 上，Backspace 會刪到釘住的字，pending 的 `n`
/// 沒被處理，rebuild 再把舊字接回來，preedit 就疊成 `たしnn`。
fn pinned_watashi_then_n_puts_cursor_after_n(session: &mut Session, case: &Case) {
    type_text(session, "watashi", case);
    press(session, KeyCode::Down);
    select_surface(session, "わたし", case);
    type_text(session, "n", case);
    let preedit = preedit(session, case);
    assert_eq!(preedit, "わたしn", "case {}", case.name);
    assert_eq!(
        cursor(session, case),
        preedit.chars().count(),
        "case {}: 打完 n 游標要在 n 之後：preedit={preedit:?}",
        case.name
    );
}

/// 21：`わたし` + `n` → Backspace → 只剩 `わたし`，不疊字也不掉字。
fn pinned_watashi_n_backspace_keeps_watashi(session: &mut Session, case: &Case) {
    type_text(session, "watashi", case);
    press(session, KeyCode::Down);
    select_surface(session, "わたし", case);
    type_text(session, "n", case);
    assert_eq!(preedit(session, case), "わたしn", "case {}", case.name);
    let after = backspace_preedit(session, case);
    assert_eq!(after, "わたし", "case {}: Backspace 只刪掉 n", case.name);
    let segs = segments(session, case);
    assert_segments_cover(&after, &segs, case);
    assert_eq!(commit(session, case), "わたし", "case {}", case.name);
}

/// 22：`わたし` + `kana` → Backspace×2 → `わたし`。
fn pinned_watashi_kana_backspace_twice_keeps_watashi(session: &mut Session, case: &Case) {
    type_text(session, "watashi", case);
    press(session, KeyCode::Down);
    select_surface(session, "わたし", case);
    let seen = type_text(session, "kana", case);
    let typed = seen.last().map(|(_, text)| text.as_str()).unwrap_or("");
    assert_eq!(typed, "わたしかな", "case {}", case.name);
    assert_eq!(
        cursor(session, case),
        typed.chars().count(),
        "case {}: 打完 kana 游標要在結尾",
        case.name
    );
    let after_first = backspace_preedit(session, case);
    assert_eq!(
        after_first, "わたしか",
        "case {}: 第一次 Backspace 刪掉 な",
        case.name
    );
    let after_second = backspace_preedit(session, case);
    assert_eq!(
        after_second, "わたし",
        "case {}: 第二次 Backspace 刪掉 か",
        case.name
    );
    let segs = segments(session, case);
    assert_segments_cover(&after_second, &segs, case);
    assert_eq!(commit(session, case), "わたし", "case {}", case.name);
}

/// 23：`わたshi` 游標在 `s` 後面選 `ひ`；`s` 是未完成的羅馬字前綴，必須留著。
fn incomplete_romaji_prefix_survives_kana_choice(session: &mut Session, case: &Case) {
    type_text(session, "watashi", case);
    press(session, KeyCode::Down);
    select_surface(session, "わたし", case);
    // 選字後游標在轉換段結尾；往左回到 し，選回原始按鍵 `shi`。
    press(session, KeyCode::ArrowLeft);
    press(session, KeyCode::Down);
    select_surface(session, "shi", case);
    assert_eq!(preedit(session, case), "わたshi", "case {}", case.name);
    // 往左兩格停在 `s` 後面；候選以 `hi` 為 target，選 `ひ`。
    press(session, KeyCode::ArrowLeft);
    press(session, KeyCode::ArrowLeft);
    assert_eq!(
        cursor(session, case),
        3,
        "case {}: 游標要停在 s 後面",
        case.name
    );
    press(session, KeyCode::Down);
    select_surface(session, "ひ", case);
    let after = preedit(session, case);
    assert_eq!(
        after, "わたsひ",
        "case {}: 不完整的 s 不能因為重建而消失",
        case.name
    );
    let segs = segments(session, case);
    assert_segments_cover(&after, &segs, case);
    assert_eq!(commit(session, case), "わたsひ", "case {}", case.name);
}

/// 22a：live 開啟時，Idle 不能把 Backspace 刪掉的かな轉回來。
fn live_on_idle_after_backspace_keeps_deleted_kana(session: &mut Session, case: &Case) {
    type_text(session, "watashi", case);
    // 使用者路徑：↓ 開窗、移到 わたし、Enter 選字。
    for _ in 0..3 {
        press(session, KeyCode::Down);
    }
    press(session, KeyCode::Enter);
    assert_eq!(preedit(session, case), "わたし", "case {}", case.name);
    idle(session);
    assert_eq!(preedit(session, case), "わたし", "case {}", case.name);

    type_text(session, "kana", case);
    idle(session);
    assert_eq!(preedit(session, case), "わたしかな", "case {}", case.name);
    assert_eq!(
        backspace_preedit(session, case),
        "わたしか",
        "case {}",
        case.name
    );
    idle(session);
    assert_eq!(
        preedit(session, case),
        "わたしか",
        "case {}: Idle 不能復活 な",
        case.name
    );
    assert_eq!(
        backspace_preedit(session, case),
        "わたし",
        "case {}",
        case.name
    );
    idle(session);
    assert_eq!(
        preedit(session, case),
        "わたし",
        "case {}: Idle 不能復活 か",
        case.name
    );
}

/// 22b：live 關閉（`ja_conversion: "sentence"`）時，`わたし` + `kana`
/// 的 Backspace×2 只刪尾巴。
fn live_off_pinned_watashi_kana_backspace_keeps_watashi(session: &mut Session, case: &Case) {
    type_text(session, "watashi", case);
    press(session, KeyCode::Down);
    select_surface(session, "わたし", case);
    assert_eq!(preedit(session, case), "わたし", "case {}", case.name);
    let seen = type_text(session, "kana", case);
    let typed = seen.last().map(|(_, text)| text.as_str()).unwrap_or("");
    assert_eq!(typed, "わたしかな", "case {}", case.name);
    assert_eq!(
        backspace_preedit(session, case),
        "わたしか",
        "case {}: 第一次 Backspace 刪掉 な",
        case.name
    );
    assert_eq!(
        backspace_preedit(session, case),
        "わたし",
        "case {}: 第二次 Backspace 刪掉 か",
        case.name
    );
    assert_eq!(commit(session, case), "わたし", "case {}", case.name);
}

/// 23c：live 關閉時，`わたs|hi` 選 `ひ` 不能吃掉不完整的 `s`。
fn live_off_incomplete_romaji_prefix_survives_kana_choice(session: &mut Session, case: &Case) {
    type_text(session, "watashi", case);
    press(session, KeyCode::Down);
    select_surface(session, "わたし", case);
    assert_eq!(preedit(session, case), "わたし", "case {}", case.name);
    press(session, KeyCode::ArrowLeft);
    press(session, KeyCode::Down);
    select_surface(session, "shi", case);
    assert_eq!(preedit(session, case), "わたshi", "case {}", case.name);
    press(session, KeyCode::ArrowLeft);
    press(session, KeyCode::ArrowLeft);
    assert_eq!(
        cursor(session, case),
        3,
        "case {}: 游標要停在 s 後面",
        case.name
    );
    press(session, KeyCode::Down);
    select_surface(session, "ひ", case);
    assert_eq!(preedit(session, case), "わたsひ", "case {}", case.name);
    assert_eq!(commit(session, case), "わたsひ", "case {}", case.name);
}

/// 23b：3 unit 的狀態（`わtaし` → `た`）打完 `n` 再 Backspace 仍是 `わたし`。
fn pinned_ta_then_n_backspace_keeps_watashi(session: &mut Session, case: &Case) {
    type_text(session, "watashi", case);
    press(session, KeyCode::Down);
    select_surface(session, "わたし", case);
    // 選字後游標在轉換段結尾；往左回到 た 再開候選。
    for _ in 0..2 {
        press(session, KeyCode::ArrowLeft);
    }
    press(session, KeyCode::Down);
    select_surface(session, "ta", case);
    // 選回 raw 後游標在 `ta` 之後；往左回到 `ta` 再開候選。
    for _ in 0..2 {
        press(session, KeyCode::ArrowLeft);
    }
    press(session, KeyCode::Down);
    select_surface(session, "た", case);
    assert_eq!(preedit(session, case), "わたし", "case {}", case.name);
    // 選字後游標在 span 結尾（た 之後）；要接整段尾端先按 →。
    press(session, KeyCode::ArrowRight);
    type_text(session, "n", case);
    assert_eq!(preedit(session, case), "わたしn", "case {}", case.name);
    let after = backspace_preedit(session, case);
    assert_eq!(
        after, "わたし",
        "case {}: 不得變成 わしnn，也不得完全刪不掉",
        case.name
    );
    let segs = segments(session, case);
    assert_segments_cover(&after, &segs, case);
    assert_eq!(commit(session, case), "わたし", "case {}", case.name);
}

/// 24：`わたし` + `n` → Backspace×2 不得疊字。
///
/// 第一次刪 `n` 回到 `わたし`；第二次照一般 unit 刪除再少一個字（`わた`），
/// 或依實作回到 raw `watashi`。三者都不能出現 `nn` 或 `たし`。
fn pinned_watashi_n_backspace_twice_does_not_stack(session: &mut Session, case: &Case) {
    type_text(session, "watashi", case);
    press(session, KeyCode::Down);
    select_surface(session, "わたし", case);
    type_text(session, "n", case);
    assert_eq!(
        backspace_preedit(session, case),
        "わたし",
        "case {}",
        case.name
    );
    let after = backspace_preedit(session, case);
    assert!(
        after == "watashi" || after == "わたし" || after == "わた",
        "case {}: 第二次 Backspace 只能再刪掉一個 unit 或回到 raw，實際 {after:?}",
        case.name
    );
    assert!(
        !after.contains("nn") && !after.contains("たし"),
        "case {}: 不得疊字：{after:?}",
        case.name
    );
    let segs = segments(session, case);
    assert_segments_cover(&after, &segs, case);
}

/// 25：注音路徑不受影響：`ji3` → `我` → `su` → Backspace → `我ㄋ`。
///
/// `su3` 會完成音節變成 `你`，Backspace 刪整個音節是既有行為；這裡用
/// 未完成的 `su` 驗證 pending 的逐符號刪除，結果與 base 相同。
fn pinned_zh_wo_then_su_backspace_keeps_pending(session: &mut Session, case: &Case) {
    type_text(session, "ji3", case);
    press(session, KeyCode::Down);
    select_surface(session, "我", case);
    assert_eq!(preedit(session, case), "我", "case {}", case.name);
    let seen = type_text(session, "su", case);
    let typed = seen.last().map(|(_, text)| text.as_str()).unwrap_or("");
    assert_eq!(typed, "我ㄋㄧ", "case {}", case.name);
    let after = backspace_preedit(session, case);
    assert_eq!(
        after, "我ㄋ",
        "case {}: 注音路徑的 Backspace 行為不變",
        case.name
    );
    let segs = segments(session, case);
    assert_segments_cover(&after, &segs, case);
    assert_eq!(commit(session, case), "我ㄋ", "case {}", case.name);
}

/// 25b：完成的注音音節仍整個刪除，`su3` → `你` → Backspace → `我`。
fn pinned_zh_wo_then_su3_backspace_keeps_completed_syllable_rule(
    session: &mut Session,
    case: &Case,
) {
    type_text(session, "ji3", case);
    press(session, KeyCode::Down);
    select_surface(session, "我", case);
    let seen = type_text(session, "su3", case);
    let typed = seen.last().map(|(_, text)| text.as_str()).unwrap_or("");
    assert_eq!(typed, "我你", "case {}", case.name);
    let after = backspace_preedit(session, case);
    assert_eq!(
        after, "我",
        "case {}: 完成的音節照既有規則整個刪除",
        case.name
    );
    let segs = segments(session, case);
    assert_segments_cover(&after, &segs, case);
    assert_eq!(commit(session, case), "我", "case {}", case.name);
}

/// Select 的一次插入在該請求就送出；只送出候選涵蓋的音節，其他組字留在
/// preedit，下一個按鍵再接在剩下的組字後面。
fn select_insert_commits_immediately_and_next_key_starts_composition(
    session: &mut Session,
    case: &Case,
) {
    type_text(session, ";528", case);
    press(session, KeyCode::Space);
    let (_, list) = highlighted(session, case);
    assert_eq!(list[2], "躂", "case {}: 第三項要是躂：{list:?}", case.name);

    let response = select(session, 2);
    let Response::Committed { text, post_state } = &response else {
        panic!(
            "case {}: Select 應回 Committed，得到 {response:?}",
            case.name
        );
    };
    assert_eq!(
        text, "躂",
        "case {}: Select 的一次插入要直接回 Committed",
        case.name
    );
    let Some(post_state) = post_state else {
        panic!("case {}: v5 的 Committed 一定要帶 post_state", case.name);
    };
    let Response::State {
        committed,
        preedit,
        handled,
        ..
    } = post_state.as_ref()
    else {
        panic!("case {}: post_state 應是 State", case.name);
    };
    assert_eq!(
        committed, "躂",
        "case {}: post_state 要帶送出的文字",
        case.name
    );
    assert_eq!(
        preedit, ";ㄓ",
        "case {}: 選字只送出被選的音節，其他已完成的組字留在 preedit",
        case.name
    );
    assert_eq!(
        *handled,
        Some(true),
        "case {}: Select 要明確標成 handled",
        case.name
    );

    // IPC 層的 regression：select 之後的 9 必須接在剩下的組字後面建立新的
    // 注音，不能被 select 的 pending 吃掉，也不能被外殼當成沒處理而放行。
    let reply = key(session, Key::char('9', false));
    let Response::State {
        committed,
        preedit,
        handled,
        ..
    } = reply
    else {
        panic!(
            "case {}: select 後按 9 應回 State，得到 {reply:?}",
            case.name
        );
    };
    assert_eq!(
        preedit, ";ㄓㄞ",
        "case {}: 9 要接在剩下的組字後面，不能被吃掉",
        case.name
    );
    assert_eq!(committed, "", "case {}: 一般按鍵沒有送出文字", case.name);
    assert_eq!(
        handled,
        Some(true),
        "case {}: select 後的 9 要明確標成 handled",
        case.name
    );
}

/// 學習後保留 ZhWindowState：選字再 Backspace 的候選要與 base 逐項相同。
fn select_then_backspace_keeps_zh_window_candidates(session: &mut Session, case: &Case) {
    type_text(session, "5k4ek4ji394su3su35k4ji3ek4", case);
    press(session, KeyCode::ArrowLeft);
    press(session, KeyCode::ArrowLeft);
    press(session, KeyCode::Down);
    select(session, 2);
    press(session, KeyCode::Backspace);

    let Response::State {
        preedit,
        candidates,
        ..
    } = state(session)
    else {
        panic!("case {}: 快照應回 State", case.name);
    };
    assert_eq!(preedit, "這個我愛你你這個", "case {}", case.name);
    assert_eq!(
        candidates.len(),
        200,
        "case {}: 候選數要與 base 相同",
        case.name
    );
    assert_eq!(
        &candidates[..10],
        [
            "這個我愛你你這個",
            "5k4ek4ji394su3su35k4ek4",
            "這個我愛你妳這個",
            "這個我愛你你這各",
            "這個我愛你擬這個",
            "這個我愛你妳這各",
            "這個我愛你祢這個",
            "這個我愛你昵這個",
            "這個我愛你你這箇",
            "這個我愛你你這鉻",
        ],
        "case {}: 候選順序要與 base 相同",
        case.name
    );
}
