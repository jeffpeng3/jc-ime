//! 0.1.40 的 unit granularity 與「候選往後看」引擎行程測試。
//!
//! 全部走真正的 `jc-engine` 子行程（TSF 外殼的等價路徑），不是只呼叫
//! `Session::press`。需要 `JC_TESTDATA`；資料不存在時跳過。

use std::io::{BufReader, Write};
use std::process::{Child, Command, Stdio};

use jc_core::{Key, KeyCode};
use jc_proto::message::{read_message, write_message};
use jc_proto::{Request, Response, DEFAULT_MAX_FRAME, PROTOCOL_VERSION};

fn committed_reply(text: &str) -> Response {
    Response::committed(
        text,
        jc_core::Snapshot {
            rows: jc_core::candidate_layout::DEFAULT_ROWS,
            columns: jc_core::candidate_layout::VERTICAL_COLUMNS,
            ..jc_core::Snapshot::from_preedit("")
        },
    )
    .with_output_simplified(false)
}

fn spawn(root: &std::path::Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_jc-engine"))
        .args(["--data", &root.to_string_lossy()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("啟動 jc-engine")
}

/// 用 `--settings` 開 `ja_conversion: "sentence"`（逐字変換關閉）的引擎。
fn spawn_live_off(root: &std::path::Path) -> Child {
    let dir = std::env::temp_dir().join(format!("jc-live-off-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("建立暫存設定目錄");
    let settings = dir.join("settings.json");
    std::fs::write(
        &settings,
        r#"{"schema":2,"primary_language":"ja","ja_conversion":"sentence"}"#,
    )
    .expect("寫入暫存設定");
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
    Command::new(env!("CARGO_BIN_EXE_jc-engine"))
        .arg("--data")
        .arg(root)
        .arg("--settings")
        .arg(&settings)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("啟動 jc-engine")
}

fn hello(child: &mut Child) -> BufReader<std::process::ChildStdout> {
    let mut input = child.stdin.take().expect("stdin");
    let mut output = BufReader::new(child.stdout.take().expect("stdout"));
    write_message(
        &mut input,
        &Request::Hello {
            protocol: PROTOCOL_VERSION,
            client: "unit-forward".into(),
        },
        DEFAULT_MAX_FRAME,
    )
    .unwrap();
    input.flush().unwrap();
    let reply: Response = read_message(&mut output, DEFAULT_MAX_FRAME)
        .unwrap()
        .expect("要有握手回應");
    assert!(
        matches!(reply, Response::Ready { .. }),
        "握手失敗：{reply:?}"
    );
    child.stdin = Some(input);
    output
}

fn request(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
    request: Request,
) -> Response {
    let input = child.stdin.as_mut().expect("stdin");
    write_message(input, &request, DEFAULT_MAX_FRAME).unwrap();
    input.flush().unwrap();
    read_message(output, DEFAULT_MAX_FRAME)
        .unwrap()
        .expect("要有回應")
}

fn key(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>, key: Key) -> Response {
    request(child, output, Request::Key { key })
}

fn press(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
    code: KeyCode,
) -> Response {
    key(child, output, Key::new(code, None, false))
}

fn idle(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>) -> Response {
    request(child, output, Request::Idle { session: 0 })
}

fn state(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>) -> Response {
    request(child, output, Request::Snapshot)
}

fn preedit(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>) -> String {
    match state(child, output) {
        Response::State { preedit, .. } => preedit,
        other => panic!("Snapshot 應回 State，得到 {other:?}"),
    }
}

fn cursor(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>) -> usize {
    match state(child, output) {
        Response::State { cursor_rune, .. } => cursor_rune,
        other => panic!("Snapshot 應回 State，得到 {other:?}"),
    }
}

fn candidates(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>) -> Vec<String> {
    match state(child, output) {
        Response::State { candidates, .. } => candidates,
        other => panic!("Snapshot 應回 State，得到 {other:?}"),
    }
}

fn type_text(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
    text: &str,
) -> Vec<(char, String)> {
    let mut seen = Vec::new();
    for ch in text.chars() {
        let reply = key(child, output, Key::char(ch, false));
        let Response::State { preedit, .. } = reply else {
            panic!("按鍵 {ch:?} 應回 State，得到 {reply:?}");
        };
        seen.push((ch, preedit));
    }
    seen
}

fn select(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
    index: usize,
) -> Response {
    request(child, output, Request::Select { index })
}

fn select_surface(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
    surface: &str,
) -> usize {
    let list = candidates(child, output);
    let index = list
        .iter()
        .position(|text| text == surface)
        .unwrap_or_else(|| panic!("候選缺 {surface}：{list:?}"));
    select(child, output, index);
    index
}

/// 游標逐 unit 往左直到 0，回傳沿途停過的 rune 位置（含 0，由右到左）。
///
/// unit 數就是長度；`ca` 被縫成一個 unit 時只有一個位置，逐字元時有兩個。
fn unit_positions(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
) -> Vec<usize> {
    for _ in 0..40 {
        press(child, output, KeyCode::ArrowRight);
    }
    let mut positions = Vec::new();
    let mut last = usize::MAX;
    for _ in 0..40 {
        press(child, output, KeyCode::ArrowLeft);
        let at = cursor(child, output);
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

fn shutdown(mut child: Child, mut output: BufReader<std::process::ChildStdout>) {
    if let Some(input) = child.stdin.as_mut() {
        let _ = write_message(input, &Request::Shutdown, DEFAULT_MAX_FRAME);
        let _ = input.flush();
        // Shutdown 會回一份空快照；仍讀掉回應，避免依賴管線緩衝。
        let _ = read_message::<_, Response>(&mut output, DEFAULT_MAX_FRAME);
    }
    drop(child.stdin.take());
    let _ = child.wait();
}

fn data() -> Option<std::path::PathBuf> {
    let root = jc_testdata::root()?;
    Some(root)
}

/// 1：`watashi` → `わたし` → 拆字成 わ＋t＋a＋し，snapshot 的 unit 數是 4。
#[test]
fn watashi_split_literal_is_four_units() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "watashi");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "わたし");
    assert_eq!(preedit(&mut child, &mut out), "わたし");

    // 選字後游標在結尾；往左回到 た，↓ 選回原始 `ta`，把 た 拆成
    // t、a 兩個字面 unit。
    for _ in 0..2 {
        press(&mut child, &mut out, KeyCode::ArrowLeft);
    }
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "ta");
    assert_eq!(preedit(&mut child, &mut out), "わtaし", "左右鄰居要保留");

    let positions = unit_positions(&mut child, &mut out);
    assert_eq!(
        positions,
        vec![3, 2, 1, 0],
        "わtaし 必須是 わ／t／a／し 四個 unit，實際停點 {positions:?}"
    );
    shutdown(child, out);
}

/// 2：承上，游標停在 `t`，↓ 的候選含 `た`；選了變回 `わたし`。
#[test]
fn watashi_cursor_on_t_offers_ta() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "watashi");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "わたし");
    // 選字後游標在轉換段結尾；往左回到 た 再開候選。
    for _ in 0..2 {
        press(&mut child, &mut out, KeyCode::ArrowLeft);
    }
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "ta");
    assert_eq!(preedit(&mut child, &mut out), "わtaし");
    let positions = unit_positions(&mut child, &mut out);
    assert_eq!(
        positions,
        vec![3, 2, 1, 0],
        "わtaし 必須先逐字元，游標才停得到 t"
    );

    // 游標回到最前面，再往右一格停在 t。
    for _ in 0..10 {
        press(&mut child, &mut out, KeyCode::ArrowLeft);
    }
    assert_eq!(cursor(&mut child, &mut out), 0);
    press(&mut child, &mut out, KeyCode::ArrowRight);
    assert_eq!(cursor(&mut child, &mut out), 1, "游標要停在 t");

    press(&mut child, &mut out, KeyCode::Down);
    let list = candidates(&mut child, &mut out);
    let index = list
        .iter()
        .position(|surface| surface == "た")
        .unwrap_or_else(|| panic!("t 的候選缺 た：{list:?}"));
    select(&mut child, &mut out, index);
    assert_eq!(preedit(&mut child, &mut out), "わたし", "只換回被選的 span");
    shutdown(child, out);
}

/// 3：`ca` 拆字後是 c／a 兩個 unit；游標在 c，↓ 有 `か`，選了變 `か`。
#[test]
fn raw_ca_is_two_units_and_decodes_to_ka() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "ca");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "ca");
    assert_eq!(preedit(&mut child, &mut out), "ca");

    let positions = unit_positions(&mut child, &mut out);
    assert_eq!(positions, vec![1, 0], "raw ca 必須是 c／a 兩個 unit");

    press(&mut child, &mut out, KeyCode::Down);
    let list = candidates(&mut child, &mut out);
    let index = list
        .iter()
        .position(|surface| surface == "か")
        .unwrap_or_else(|| panic!("c 的候選缺 か：{list:?}"));
    select(&mut child, &mut out, index);
    assert_eq!(preedit(&mut child, &mut out), "か");
    shutdown(child, out);
}

/// 4：`たちばな` 游標停在 `た`，↓ 的候選含 `橘`；選了變成 `橘`。
#[test]
fn tachibana_cursor_on_ta_offers_kanji() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "tachibana");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "たちばな");
    assert_eq!(preedit(&mut child, &mut out), "たちばな");

    // 選完カーソルは轉換段結尾；← 四次で た の前に戻す。
    for _ in 0..4 {
        press(&mut child, &mut out, KeyCode::ArrowLeft);
    }
    assert_eq!(cursor(&mut child, &mut out), 0, "游標要停在 た");
    press(&mut child, &mut out, KeyCode::Down);
    let list = candidates(&mut child, &mut out);
    let index = list
        .iter()
        .position(|surface| surface == "橘")
        .unwrap_or_else(|| panic!("た 的候選缺 橘：{list:?}"));
    select(&mut child, &mut out, index);
    assert_eq!(preedit(&mut child, &mut out), "橘", "4 個 unit 一起換掉");
    shutdown(child, out);
}

/// 5：raw `ji3` 游標在 `j`，↓ 第一項是 `ji3`，且選得到「我」。
#[test]
fn raw_ji3_keeps_literal_first_and_selects_wo() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "ji3");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "ji3");
    assert_eq!(preedit(&mut child, &mut out), "ji3");

    for _ in 0..5 {
        press(&mut child, &mut out, KeyCode::ArrowLeft);
    }
    assert_eq!(cursor(&mut child, &mut out), 0);
    press(&mut child, &mut out, KeyCode::Down);
    let list = candidates(&mut child, &mut out);
    assert_eq!(list.first().map(String::as_str), Some("ji3"), "{list:?}");
    let index = list
        .iter()
        .position(|surface| surface == "我")
        .unwrap_or_else(|| panic!("raw ji3 的候選缺 我：{list:?}"));
    select(&mut child, &mut out, index);
    assert_eq!(preedit(&mut child, &mut out), "我");
    shutdown(child, out);
}

/// 6：`hello`、`this` 逐鍵 preedit 與 0.1.39 完全相同。
///
/// 期望值是 0.1.39（base `6c2f90a`）用同一支 `jc-engine` 子行程實測後
/// 固定下來的序列；不是肉眼比對。
#[test]
fn english_words_type_the_same_as_0_1_39() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    let hello = type_text(&mut child, &mut out, "hello");
    assert_eq!(
        hello,
        [
            ('h', "ㄘ".to_string()),
            ('e', "へ".to_string()),
            ('l', "ㄘㄍㄠ".to_string()),
            ('l', "hell".to_string()),
            ('o', "hello".to_string()),
        ],
        "hello 逐鍵輸出與 0.1.39 不同"
    );
    press(&mut child, &mut out, KeyCode::Enter);
    let this = type_text(&mut child, &mut out, "this");
    assert_eq!(
        this,
        [
            ('t', "ㄔ".to_string()),
            ('h', "ㄔㄘ".to_string()),
            ('i', "ㄔひ".to_string()),
            ('s', "this".to_string()),
        ],
        "this 逐鍵輸出與 0.1.39 不同"
    );
    press(&mut child, &mut out, KeyCode::Enter);
    let hellp = type_text(&mut child, &mut out, "hellp");
    assert_eq!(
        hellp,
        [
            ('h', "ㄘ".to_string()),
            ('e', "へ".to_string()),
            ('l', "ㄘㄍㄠ".to_string()),
            ('l', "hell".to_string()),
            ('p', "hellp".to_string()),
        ],
        "hellp 逐鍵輸出與 0.1.39 不同"
    );
    press(&mut child, &mut out, KeyCode::Enter);
    let case = type_text(&mut child, &mut out, "case");
    assert_eq!(
        case,
        [
            ('c', "ㄏ".to_string()),
            ('a', "か".to_string()),
            ('s', "cas".to_string()),
            ('e', "case".to_string()),
        ],
        "case 逐鍵輸出與 0.1.39 不同"
    );
    shutdown(child, out);
}

/// 6b：raw `hello`／`this`／`hellp` 游標回到 run 起點，↓ 第一項是原字面。
///
/// 整段連續字面在起點時就是一個候選 span；第一項必須是原字面，不能只給
/// 第一個字母。
#[test]
fn raw_run_start_down_offers_whole_literal() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    for word in ["hello", "this", "hellp"] {
        type_text(&mut child, &mut out, word);
        for _ in 0..word.chars().count() {
            press(&mut child, &mut out, KeyCode::ArrowLeft);
        }
        assert_eq!(cursor(&mut child, &mut out), 0, "{word} 游標要回到開頭");
        press(&mut child, &mut out, KeyCode::Down);
        let list = candidates(&mut child, &mut out);
        assert_eq!(
            list.first().map(String::as_str),
            Some(word),
            "raw {word} 起點 ↓ 第一項要是原字面：{list:?}"
        );
        // 選回原字面並送出，換下一個詞。
        select(&mut child, &mut out, 0);
        press(&mut child, &mut out, KeyCode::Enter);
        assert_eq!(preedit(&mut child, &mut out), "");
    }
    shutdown(child, out);
}

/// 7：表情選單 `→` 一次跳下一頁、`←` 回上一頁、`↓` 仍是一格。
#[test]
fn emoji_menu_arrows_flip_pages() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    let opened = key(
        &mut child,
        &mut out,
        Key::char('\'', false).with_ctrl().with_alt(),
    );
    let Response::State {
        highlighted,
        rows,
        candidates: list,
        menu,
        ..
    } = opened
    else {
        panic!("表情選單應回 State，得到 {opened:?}");
    };
    assert!(menu.is_some(), "Ctrl+Alt+' 要開表情選單");
    assert_eq!(highlighted, 0);
    let page = rows.max(1);
    assert!(list.len() > page, "表情選單要超過一頁：{}", list.len());

    let next = press(&mut child, &mut out, KeyCode::ArrowRight);
    let Response::State { highlighted, .. } = next else {
        panic!("→ 應回 State，得到 {next:?}");
    };
    assert_eq!(highlighted, page, "→ 一次跳一整頁");

    let down = press(&mut child, &mut out, KeyCode::Down);
    let Response::State { highlighted, .. } = down else {
        panic!("↓ 應回 State，得到 {down:?}");
    };
    assert_eq!(highlighted, page + 1, "↓ 仍只移動一格");

    let back = press(&mut child, &mut out, KeyCode::ArrowLeft);
    let Response::State { highlighted, .. } = back else {
        panic!("← 應回 State，得到 {back:?}");
    };
    assert_eq!(highlighted, 1, "← 回上一頁同一個格內位置");
    shutdown(child, out);
}

/// 8：符號選單同樣是整頁翻頁。
#[test]
fn symbol_menu_arrows_flip_pages() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    let opened = key(
        &mut child,
        &mut out,
        Key::char(';', false).with_ctrl().with_alt(),
    );
    let Response::State {
        highlighted,
        rows,
        candidates: list,
        menu,
        ..
    } = opened
    else {
        panic!("符號選單應回 State，得到 {opened:?}");
    };
    assert!(menu.is_some(), "Ctrl+Alt+; 要開符號選單");
    assert_eq!(highlighted, 0);
    let page = rows.max(1);
    assert!(list.len() > page, "符號選單要超過一頁：{}", list.len());

    let next = press(&mut child, &mut out, KeyCode::ArrowRight);
    let Response::State { highlighted, .. } = next else {
        panic!("→ 應回 State，得到 {next:?}");
    };
    assert_eq!(highlighted, page, "→ 一次跳一整頁");

    let back = press(&mut child, &mut out, KeyCode::ArrowLeft);
    let Response::State { highlighted, .. } = back else {
        panic!("← 應回 State，得到 {back:?}");
    };
    assert_eq!(highlighted, 0, "← 回上一頁");
    shutdown(child, out);
}

/// 9：`わtaし` 上 Backspace 只刪掉 `a` 一個字元，不會整個 `ta` 消失。
#[test]
fn backspace_on_watashi_deletes_one_character() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "watashi");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "わたし");
    // 選字後游標在轉換段結尾；往左回到 た 再開候選。
    for _ in 0..2 {
        press(&mut child, &mut out, KeyCode::ArrowLeft);
    }
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "ta");
    assert_eq!(preedit(&mut child, &mut out), "わtaし");

    // 選回 raw `ta` 後游標在 `ta` 之後；先往左回到 t，再往右兩格到
    // し 前面（越過 t、a）。
    for _ in 0..2 {
        press(&mut child, &mut out, KeyCode::ArrowLeft);
    }
    press(&mut child, &mut out, KeyCode::ArrowRight);
    press(&mut child, &mut out, KeyCode::ArrowRight);
    assert_eq!(cursor(&mut child, &mut out), 3);
    let reply = press(&mut child, &mut out, KeyCode::Backspace);
    let Response::State { preedit, .. } = reply else {
        panic!("Backspace 應回 State，得到 {reply:?}");
    };
    assert_eq!(preedit, "わtし", "只刪掉 a，不能刪整個 ta");
    let positions = unit_positions(&mut child, &mut out);
    assert_eq!(positions, vec![2, 1, 0], "わ／t／し 三個 unit");
    shutdown(child, out);
}

/// 10：已釘住的 unit 不會被未釘住的 span 吞掉。
///
/// 選完 `た` 後游標回到 `わ`，↓ 選 `私`：整段 `わ`+`た`+`し` 換成 `私`，
/// 不能把剛釘住的 `た` 還原成 `t`+`a`（head 會留下 `わtaし`）。
#[test]
fn pinned_unit_is_not_restored_by_forward_span() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "watashi");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "わたし");
    // 選字後游標在轉換段結尾；往左回到 た 再開候選。
    for _ in 0..2 {
        press(&mut child, &mut out, KeyCode::ArrowLeft);
    }
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "ta");
    // 選回 raw 後游標在 `ta` 之後；往左回到 `ta` 再開候選。
    for _ in 0..2 {
        press(&mut child, &mut out, KeyCode::ArrowLeft);
    }
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "た");
    assert_eq!(preedit(&mut child, &mut out), "わたし");

    for _ in 0..10 {
        press(&mut child, &mut out, KeyCode::ArrowLeft);
    }
    assert_eq!(cursor(&mut child, &mut out), 0, "游標回到 わ");
    press(&mut child, &mut out, KeyCode::Down);
    let list = candidates(&mut child, &mut out);
    let index = list
        .iter()
        .position(|surface| surface == "私")
        .unwrap_or_else(|| panic!("わ 的候選缺 私：{list:?}"));
    select(&mut child, &mut out, index);
    let applied = preedit(&mut child, &mut out);
    assert_eq!(applied, "私", "選 私 要得到 私，不是 わtaし");
    assert!(
        !applied.contains("ta"),
        "被釘住的 た 不能還原成 t+a：{applied:?}"
    );
    shutdown(child, out);
}

/// 11：`たちばな` 的候選量有上限，且 `橘` 仍在第一頁前（長 span 優先）。
#[test]
fn tachibana_candidate_count_is_bounded() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "tachibana");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "たちばな");
    for _ in 0..4 {
        press(&mut child, &mut out, KeyCode::ArrowLeft);
    }
    assert_eq!(cursor(&mut child, &mut out), 0);
    press(&mut child, &mut out, KeyCode::Down);
    let list = candidates(&mut child, &mut out);
    assert!(
        list.len() <= 500,
        "たちばな 的候選不該超過 500 項，實際 {}",
        list.len()
    );
    let at = list
        .iter()
        .position(|surface| surface == "橘")
        .unwrap_or_else(|| panic!("た 的候選缺 橘：{list:?}"));
    assert!(
        at <= 10,
        "長 span 優先：橘 要在前 11 項內，實際索引 {at}（共 {} 項）",
        list.len()
    );
    eprintln!("tachibana candidates={} 橘@{at}", list.len());
    shutdown(child, out);
}

/// 12：選單頭尾停住、最後一頁不滿時不超出候選數。
#[test]
fn menu_page_bounds_stop_at_ends() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);

    // 表情選單：第一頁 ← 停住；最後一頁 → 停住。
    let opened = key(
        &mut child,
        &mut out,
        Key::char('\'', false).with_ctrl().with_alt(),
    );
    let Response::State {
        rows,
        candidates: list,
        ..
    } = opened
    else {
        panic!("表情選單應回 State，得到 {opened:?}");
    };
    let page = rows.max(1);
    let last_start = (list.len().saturating_sub(1)) / page * page;

    let first = press(&mut child, &mut out, KeyCode::ArrowLeft);
    let Response::State { highlighted, .. } = first else {
        panic!("← 應回 State，得到 {first:?}");
    };
    assert_eq!(highlighted, 0, "第一頁 ← 要停住");

    let mut at = 0usize;
    for _ in 0..list.len() / page + 2 {
        let next = press(&mut child, &mut out, KeyCode::ArrowRight);
        let Response::State { highlighted, .. } = next else {
            panic!("→ 應回 State，得到 {next:?}");
        };
        if highlighted == at {
            break;
        }
        at = highlighted;
    }
    assert_eq!(at, last_start, "→ 要停在最後一頁的起點");
    let again = press(&mut child, &mut out, KeyCode::ArrowRight);
    let Response::State { highlighted, .. } = again else {
        panic!("→ 應回 State，得到 {again:?}");
    };
    assert_eq!(highlighted, last_start, "最後一頁 → 要停住");
    assert!(highlighted < list.len(), "highlighted 不得超出候選數");

    // 符號選單：最後一頁不滿時，↓ 停在最後一項，不超出。
    let opened = key(
        &mut child,
        &mut out,
        Key::char(';', false).with_ctrl().with_alt(),
    );
    let Response::State {
        rows,
        candidates: list,
        ..
    } = opened
    else {
        panic!("符號選單應回 State，得到 {opened:?}");
    };
    let page = rows.max(1);
    let last_start = (list.len().saturating_sub(1)) / page * page;
    let mut at = 0usize;
    for _ in 0..list.len() / page + 2 {
        let next = press(&mut child, &mut out, KeyCode::ArrowRight);
        let Response::State { highlighted, .. } = next else {
            panic!("→ 應回 State，得到 {next:?}");
        };
        if highlighted == at {
            break;
        }
        at = highlighted;
    }
    assert_eq!(at, last_start, "→ 要停在最後一頁的起點");
    for _ in 0..page + 2 {
        press(&mut child, &mut out, KeyCode::Down);
    }
    let Response::State { highlighted, .. } = state(&mut child, &mut out) else {
        panic!("Snapshot 應回 State");
    };
    assert_eq!(
        highlighted,
        list.len() - 1,
        "最後一頁 ↓ 停在最後一項，不超出 {}",
        list.len()
    );
    shutdown(child, out);
}

fn segments(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
) -> Vec<(usize, usize)> {
    match state(child, output) {
        Response::State { segments, .. } => segments
            .into_iter()
            .map(|segment| (segment.start, segment.end))
            .collect(),
        other => panic!("Snapshot 應回 State，得到 {other:?}"),
    }
}

/// 片段必須依序覆蓋整段 preedit，且不得出現零寬片段。
fn assert_segments_cover(preedit: &str, segments: &[(usize, usize)]) {
    let runes = preedit.chars().count();
    let mut at = 0;
    for &(start, end) in segments {
        assert!(
            start < end,
            "出現零寬片段 ({start},{end})：preedit={preedit:?} segments={segments:?}"
        );
        assert_eq!(
            start, at,
            "片段沒有接續覆蓋：preedit={preedit:?} segments={segments:?}"
        );
        at = end;
    }
    assert_eq!(
        at, runes,
        "片段未覆蓋整段 preedit：preedit={preedit:?} segments={segments:?}"
    );
}

/// 13：釘住 `た` 後按 ←，游標要移到 `た` 的起點，片段不能出現零寬。
#[test]
fn pinned_left_moves_to_unit_start_without_zero_width_segment() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "watashi");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "わたし");
    // 選字後游標在轉換段結尾；往左回到 た 再開候選。
    for _ in 0..2 {
        press(&mut child, &mut out, KeyCode::ArrowLeft);
    }
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "ta");
    // 選回 raw 後游標在 `ta` 之後；往左回到 `ta` 再開候選。
    for _ in 0..2 {
        press(&mut child, &mut out, KeyCode::ArrowLeft);
    }
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "た");
    assert_eq!(preedit(&mut child, &mut out), "わたし");
    assert_eq!(cursor(&mut child, &mut out), 2, "選完 た 游標在尾端");

    press(&mut child, &mut out, KeyCode::ArrowLeft);
    let after = preedit(&mut child, &mut out);
    assert_eq!(after, "わたし", "← 不能改動字串");
    let segs = segments(&mut child, &mut out);
    assert_segments_cover(&after, &segs);
    assert_eq!(cursor(&mut child, &mut out), 1, "← 要移到 た 的起點");
    shutdown(child, out);
}

/// 14：承上，按 ← 再按 ↓ 不能把字串疊成 `わtしし`。
///
/// 尾端 ↓ 的候選只能是游標所在 unit 的解讀；選了 `し` 的讀音也只換掉
/// 那一個字。
#[test]
fn pinned_down_after_left_keeps_last_unit_only() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "watashi");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "わたし");
    // 選字後游標在轉換段結尾；往左回到 た 再開候選。
    for _ in 0..2 {
        press(&mut child, &mut out, KeyCode::ArrowLeft);
    }
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "ta");
    // 選回 raw 後游標在 `ta` 之後；往左回到 `ta` 再開候選。
    for _ in 0..2 {
        press(&mut child, &mut out, KeyCode::ArrowLeft);
    }
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "た");
    assert_eq!(preedit(&mut child, &mut out), "わたし");

    press(&mut child, &mut out, KeyCode::ArrowLeft);
    press(&mut child, &mut out, KeyCode::Down);
    let after = preedit(&mut child, &mut out);
    assert_eq!(after, "わたし", "← 再 ↓ 不能變成 わtしし");
    let segs = segments(&mut child, &mut out);
    assert_segments_cover(&after, &segs);

    // 關掉候選窗，回到尾端的 し，↓ 只換這一個 unit。
    press(&mut child, &mut out, KeyCode::Escape);
    press(&mut child, &mut out, KeyCode::ArrowRight);
    assert_eq!(cursor(&mut child, &mut out), 2, "游標回到尾端的 し");
    press(&mut child, &mut out, KeyCode::Down);
    let list = candidates(&mut child, &mut out);
    assert!(
        list.iter().any(|surface| surface == "し"),
        "尾端 ↓ 要是 し 的候選：{list:?}"
    );
    assert!(
        !list.iter().any(|surface| surface == "わtしし"),
        "尾端 ↓ 不能出現疊字候選：{list:?}"
    );
    assert_eq!(preedit(&mut child, &mut out), "わたし");
    let segs = segments(&mut child, &mut out);
    assert_segments_cover("わたし", &segs);

    select_surface(&mut child, &mut out, "氏");
    let applied = preedit(&mut child, &mut out);
    assert_eq!(applied, "わた氏", "只換掉 し，不能變長或疊字");
    let segs = segments(&mut child, &mut out);
    assert_segments_cover(&applied, &segs);
    shutdown(child, out);
}

fn commit(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>) -> String {
    let reply = press(child, output, KeyCode::Enter);
    match reply {
        Response::Committed { text, .. } => text,
        other => panic!("Enter 應回 Committed，得到 {other:?}"),
    }
}

fn highlighted(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
) -> (usize, Vec<String>) {
    match state(child, output) {
        Response::State {
            highlighted,
            candidates,
            ..
        } => (highlighted, candidates),
        other => panic!("Snapshot 應回 State，得到 {other:?}"),
    }
}

/// 用 ↓ 移到指定候選後 Enter 套用；這是鍵盤選字路徑。
fn apply_surface_via_down(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
    surface: &str,
) {
    press(child, output, KeyCode::Down);
    for _ in 0..50 {
        let (at, list) = highlighted(child, output);
        if list.get(at).map(String::as_str) == Some(surface) {
            press(child, output, KeyCode::Enter);
            return;
        }
        press(child, output, KeyCode::Down);
    }
    panic!("↓ 找不到候選 {surface}");
}

/// 15：選完 `わたし` 後打 `n`，送出邊界要把 `n` flush 成「ん」。
#[test]
fn pinned_watashi_then_n_commits_n() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "watashi");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "わたし");
    assert_eq!(preedit(&mut child, &mut out), "わたし");
    let seen = type_text(&mut child, &mut out, "n");
    assert_eq!(seen.last().map(|(_, text)| text.as_str()), Some("わたしn"));
    assert_eq!(commit(&mut child, &mut out), "わたしん");
    shutdown(child, out);
}

/// 16：用 ↓ 套用 `わたし` 後打 `n`，送出同樣要 flush 成 `わたしん`。
#[test]
fn pinned_watashi_applied_with_down_then_n_commits_n() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "watashi");
    apply_surface_via_down(&mut child, &mut out, "わたし");
    assert_eq!(preedit(&mut child, &mut out), "わたし");
    let seen = type_text(&mut child, &mut out, "n");
    assert_eq!(seen.last().map(|(_, text)| text.as_str()), Some("わたしn"));
    assert_eq!(commit(&mut child, &mut out), "わたしん");
    shutdown(child, out);
}

/// 17：選回 raw `ta`（わtaし）後打 `n`，不能吞掉 `n`。
#[test]
fn pinned_raw_ta_then_n_commits_n() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "watashi");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "わたし");
    // 選字後游標在轉換段結尾；往左回到 た 再開候選。
    for _ in 0..2 {
        press(&mut child, &mut out, KeyCode::ArrowLeft);
    }
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "ta");
    assert_eq!(preedit(&mut child, &mut out), "わtaし");
    // 選字後游標在 span 結尾；要接整段尾端先按 →。
    press(&mut child, &mut out, KeyCode::ArrowRight);
    let seen = type_text(&mut child, &mut out, "n");
    assert_eq!(seen.last().map(|(_, text)| text.as_str()), Some("わtaしn"));
    assert_eq!(commit(&mut child, &mut out), "わtaしん");
    shutdown(child, out);
}

/// 18：`橘` 釘住後打 `n`，送出邊界要 flush 成 `橘ん`。
#[test]
fn pinned_tachibana_kanji_then_n_commits_n() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "tachibana");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "たちばな");
    assert_eq!(preedit(&mut child, &mut out), "たちばな");
    for _ in 0..4 {
        press(&mut child, &mut out, KeyCode::ArrowLeft);
    }
    assert_eq!(cursor(&mut child, &mut out), 0, "游標停在 た");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "橘");
    assert_eq!(preedit(&mut child, &mut out), "橘");
    let seen = type_text(&mut child, &mut out, "n");
    assert_eq!(seen.last().map(|(_, text)| text.as_str()), Some("橘n"));
    assert_eq!(commit(&mut child, &mut out), "橘ん");
    shutdown(child, out);
}

/// 19：釘住 `た` 後打 `n`，釘住的字不能被還原成 raw `ta`，`n` 要 flush 成「ん」。
#[test]
fn pinned_ta_then_n_commits_n() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "watashi");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "わたし");
    // 選字後游標在轉換段結尾；往左回到 た 再開候選。
    for _ in 0..2 {
        press(&mut child, &mut out, KeyCode::ArrowLeft);
    }
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "ta");
    // 選回 raw 後游標在 `ta` 之後；往左回到 `ta` 再開候選。
    for _ in 0..2 {
        press(&mut child, &mut out, KeyCode::ArrowLeft);
    }
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "た");
    assert_eq!(preedit(&mut child, &mut out), "わたし");
    // 選字後游標在 span 結尾（た 之後）；要接整段尾端先按 →。
    press(&mut child, &mut out, KeyCode::ArrowRight);
    let seen = type_text(&mut child, &mut out, "n");
    assert_eq!(seen.last().map(|(_, text)| text.as_str()), Some("わたしn"));
    assert_eq!(commit(&mut child, &mut out), "わたしん");
    shutdown(child, out);
}

fn backspace_preedit(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
) -> String {
    let reply = press(child, output, KeyCode::Backspace);
    let Response::State { preedit, .. } = reply else {
        panic!("Backspace 應回 State，得到 {reply:?}");
    };
    preedit
}

/// 20：釘住 `わたし` 後打 `n`，游標必須在 `n` 之後。
///
/// 游標若停在釘住的 unit 上，Backspace 會刪到釘住的字，pending 的 `n`
/// 沒被處理，rebuild 再把舊字接回來，preedit 就疊成 `たしnn`。
#[test]
fn pinned_watashi_then_n_puts_cursor_after_n() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "watashi");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "わたし");
    type_text(&mut child, &mut out, "n");
    let preedit = preedit(&mut child, &mut out);
    assert_eq!(preedit, "わたしn");
    assert_eq!(
        cursor(&mut child, &mut out),
        preedit.chars().count(),
        "打完 n 游標要在 n 之後：preedit={preedit:?}"
    );
    shutdown(child, out);
}

/// 21：`わたし` + `n` → Backspace → 只剩 `わたし`，不疊字也不掉字。
#[test]
fn pinned_watashi_n_backspace_keeps_watashi() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "watashi");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "わたし");
    type_text(&mut child, &mut out, "n");
    assert_eq!(preedit(&mut child, &mut out), "わたしn");
    let after = backspace_preedit(&mut child, &mut out);
    assert_eq!(after, "わたし", "Backspace 只刪掉 n");
    let segs = segments(&mut child, &mut out);
    assert_segments_cover(&after, &segs);
    assert_eq!(commit(&mut child, &mut out), "わたし");
    shutdown(child, out);
}

/// 22：`わたし` + `kana` → Backspace×2 → `わたし`。
#[test]
fn pinned_watashi_kana_backspace_twice_keeps_watashi() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "watashi");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "わたし");
    let seen = type_text(&mut child, &mut out, "kana");
    let typed = seen.last().map(|(_, text)| text.as_str()).unwrap_or("");
    assert_eq!(typed, "わたしかな");
    assert_eq!(
        cursor(&mut child, &mut out),
        typed.chars().count(),
        "打完 kana 游標要在結尾"
    );
    let after_first = backspace_preedit(&mut child, &mut out);
    assert_eq!(after_first, "わたしか", "第一次 Backspace 刪掉 な");
    let after_second = backspace_preedit(&mut child, &mut out);
    assert_eq!(after_second, "わたし", "第二次 Backspace 刪掉 か");
    let segs = segments(&mut child, &mut out);
    assert_segments_cover(&after_second, &segs);
    assert_eq!(commit(&mut child, &mut out), "わたし");
    shutdown(child, out);
}

/// 23：`わたshi` 游標在 `s` 後面選 `ひ`；`s` 是未完成的羅馬字前綴，必須留著。
#[test]
fn incomplete_romaji_prefix_survives_kana_choice() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "watashi");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "わたし");
    // 選字後游標在轉換段結尾；往左回到 し，選回原始按鍵 `shi`。
    press(&mut child, &mut out, KeyCode::ArrowLeft);
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "shi");
    assert_eq!(preedit(&mut child, &mut out), "わたshi");
    // 往左兩格停在 `s` 後面；候選以 `hi` 為 target，選 `ひ`。
    press(&mut child, &mut out, KeyCode::ArrowLeft);
    press(&mut child, &mut out, KeyCode::ArrowLeft);
    assert_eq!(cursor(&mut child, &mut out), 3, "游標要停在 s 後面");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "ひ");
    let after = preedit(&mut child, &mut out);
    assert_eq!(after, "わたsひ", "不完整的 s 不能因為重建而消失");
    let segs = segments(&mut child, &mut out);
    assert_segments_cover(&after, &segs);
    assert_eq!(commit(&mut child, &mut out), "わたsひ");
    shutdown(child, out);
}

/// 22a：live 開啟時，Idle 不能把 Backspace 刪掉的かな轉回來。
#[test]
fn live_on_idle_after_backspace_keeps_deleted_kana() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "watashi");
    // 使用者路徑：↓ 開窗、移到 わたし、Enter 選字。
    for _ in 0..3 {
        press(&mut child, &mut out, KeyCode::Down);
    }
    press(&mut child, &mut out, KeyCode::Enter);
    assert_eq!(preedit(&mut child, &mut out), "わたし");
    idle(&mut child, &mut out);
    assert_eq!(preedit(&mut child, &mut out), "わたし");

    type_text(&mut child, &mut out, "kana");
    idle(&mut child, &mut out);
    assert_eq!(preedit(&mut child, &mut out), "わたしかな");
    assert_eq!(backspace_preedit(&mut child, &mut out), "わたしか");
    idle(&mut child, &mut out);
    assert_eq!(
        preedit(&mut child, &mut out),
        "わたしか",
        "Idle 不能復活 な"
    );
    assert_eq!(backspace_preedit(&mut child, &mut out), "わたし");
    idle(&mut child, &mut out);
    assert_eq!(preedit(&mut child, &mut out), "わたし", "Idle 不能復活 か");
    shutdown(child, out);
}

/// 22b：live 關閉（`ja_conversion: "sentence"`）時，`わたし` + `kana`
/// 的 Backspace×2 只刪尾巴。
#[test]
fn live_off_pinned_watashi_kana_backspace_keeps_watashi() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn_live_off(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "watashi");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "わたし");
    assert_eq!(preedit(&mut child, &mut out), "わたし");
    let seen = type_text(&mut child, &mut out, "kana");
    let typed = seen.last().map(|(_, text)| text.as_str()).unwrap_or("");
    assert_eq!(typed, "わたしかな");
    assert_eq!(
        backspace_preedit(&mut child, &mut out),
        "わたしか",
        "第一次 Backspace 刪掉 な"
    );
    assert_eq!(
        backspace_preedit(&mut child, &mut out),
        "わたし",
        "第二次 Backspace 刪掉 か"
    );
    assert_eq!(commit(&mut child, &mut out), "わたし");
    shutdown(child, out);
}

/// 23c：live 關閉時，`わたs|hi` 選 `ひ` 不能吃掉不完整的 `s`。
#[test]
fn live_off_incomplete_romaji_prefix_survives_kana_choice() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn_live_off(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "watashi");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "わたし");
    assert_eq!(preedit(&mut child, &mut out), "わたし");
    press(&mut child, &mut out, KeyCode::ArrowLeft);
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "shi");
    assert_eq!(preedit(&mut child, &mut out), "わたshi");
    press(&mut child, &mut out, KeyCode::ArrowLeft);
    press(&mut child, &mut out, KeyCode::ArrowLeft);
    assert_eq!(cursor(&mut child, &mut out), 3, "游標要停在 s 後面");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "ひ");
    assert_eq!(preedit(&mut child, &mut out), "わたsひ");
    assert_eq!(commit(&mut child, &mut out), "わたsひ");
    shutdown(child, out);
}

/// 23b：3 unit 的狀態（`わtaし` → `た`）打完 `n` 再 Backspace 仍是 `わたし`。
#[test]
fn pinned_ta_then_n_backspace_keeps_watashi() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "watashi");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "わたし");
    // 選字後游標在轉換段結尾；往左回到 た 再開候選。
    for _ in 0..2 {
        press(&mut child, &mut out, KeyCode::ArrowLeft);
    }
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "ta");
    // 選回 raw 後游標在 `ta` 之後；往左回到 `ta` 再開候選。
    for _ in 0..2 {
        press(&mut child, &mut out, KeyCode::ArrowLeft);
    }
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "た");
    assert_eq!(preedit(&mut child, &mut out), "わたし");
    // 選字後游標在 span 結尾（た 之後）；要接整段尾端先按 →。
    press(&mut child, &mut out, KeyCode::ArrowRight);
    type_text(&mut child, &mut out, "n");
    assert_eq!(preedit(&mut child, &mut out), "わたしn");
    let after = backspace_preedit(&mut child, &mut out);
    assert_eq!(after, "わたし", "不得變成 わしnn，也不得完全刪不掉");
    let segs = segments(&mut child, &mut out);
    assert_segments_cover(&after, &segs);
    assert_eq!(commit(&mut child, &mut out), "わたし");
    shutdown(child, out);
}

/// 24：`わたし` + `n` → Backspace×2 不得疊字。
///
/// 第一次刪 `n` 回到 `わたし`；第二次照一般 unit 刪除再少一個字（`わた`），
/// 或依實作回到 raw `watashi`。三者都不能出現 `nn` 或 `たし`。
#[test]
fn pinned_watashi_n_backspace_twice_does_not_stack() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "watashi");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "わたし");
    type_text(&mut child, &mut out, "n");
    assert_eq!(backspace_preedit(&mut child, &mut out), "わたし");
    let after = backspace_preedit(&mut child, &mut out);
    assert!(
        after == "watashi" || after == "わたし" || after == "わた",
        "第二次 Backspace 只能再刪掉一個 unit 或回到 raw，實際 {after:?}"
    );
    assert!(
        !after.contains("nn") && !after.contains("たし"),
        "不得疊字：{after:?}"
    );
    let segs = segments(&mut child, &mut out);
    assert_segments_cover(&after, &segs);
    shutdown(child, out);
}

/// 25：注音路徑不受影響：`ji3` → `我` → `su` → Backspace → `我ㄋ`。
///
/// `su3` 會完成音節變成 `你`，Backspace 刪整個音節是既有行為；這裡用
/// 未完成的 `su` 驗證 pending 的逐符號刪除，結果與 base 相同。
#[test]
fn pinned_zh_wo_then_su_backspace_keeps_pending() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "ji3");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "我");
    assert_eq!(preedit(&mut child, &mut out), "我");
    let seen = type_text(&mut child, &mut out, "su");
    let typed = seen.last().map(|(_, text)| text.as_str()).unwrap_or("");
    assert_eq!(typed, "我ㄋㄧ");
    let after = backspace_preedit(&mut child, &mut out);
    assert_eq!(after, "我ㄋ", "注音路徑的 Backspace 行為不變");
    let segs = segments(&mut child, &mut out);
    assert_segments_cover(&after, &segs);
    assert_eq!(commit(&mut child, &mut out), "我ㄋ");
    shutdown(child, out);
}

/// 25b：完成的注音音節仍整個刪除，`su3` → `你` → Backspace → `我`。
#[test]
fn pinned_zh_wo_then_su3_backspace_keeps_completed_syllable_rule() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "ji3");
    press(&mut child, &mut out, KeyCode::Down);
    select_surface(&mut child, &mut out, "我");
    let seen = type_text(&mut child, &mut out, "su3");
    let typed = seen.last().map(|(_, text)| text.as_str()).unwrap_or("");
    assert_eq!(typed, "我你");
    let after = backspace_preedit(&mut child, &mut out);
    assert_eq!(after, "我", "完成的音節照既有規則整個刪除");
    let segs = segments(&mut child, &mut out);
    assert_segments_cover(&after, &segs);
    assert_eq!(commit(&mut child, &mut out), "我");
    shutdown(child, out);
}

/// 乾淨的設定與個人資料目錄；候選排序不受前一個測試的學習影響。
fn spawn_clean(root: &std::path::Path, name: &str) -> Child {
    let dir = std::env::temp_dir().join(format!("jc-core-zh-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let personal = dir.join("personal");
    std::fs::create_dir_all(&personal).expect("建立乾淨個人資料目錄");
    let settings = dir.join("settings.json");
    Command::new(env!("CARGO_BIN_EXE_jc-engine"))
        .args(["--data", &root.to_string_lossy()])
        .arg("--settings")
        .arg(&settings)
        .arg("--personal-dir")
        .arg(&personal)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("啟動 jc-engine")
}

/// Select 的一次插入在該請求就送出，下一個按鍵不能把 pending 一起清掉。
#[test]
fn select_insert_commits_immediately_and_next_key_starts_composition() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn_clean(&root, "select-pending");
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, ";528");
    press(&mut child, &mut out, KeyCode::Space);
    let (_, list) = highlighted(&mut child, &mut out);
    assert_eq!(list[2], "躂", "第三項要是躂：{list:?}");

    let response = select(&mut child, &mut out, 2);
    assert_eq!(
        response,
        committed_reply("躂"),
        "Select 的一次插入要直接回 Committed"
    );
    let Response::Committed { text, post_state } = &response else {
        panic!("Select 應回 Committed，得到 {response:?}");
    };
    assert_eq!(text, "躂");
    let Some(post_state) = post_state else {
        panic!("v5 的 Committed 一定要帶 post_state");
    };
    let Response::State {
        committed,
        preedit,
        handled,
        ..
    } = post_state.as_ref()
    else {
        panic!("post_state 應是 State");
    };
    assert_eq!(committed, "躂", "post_state 要帶送出的文字");
    assert_eq!(preedit, "", "Select 送出後組字要清空");
    assert_eq!(*handled, Some(true), "Select 要明確標成 handled");

    // IPC 層的 regression：select 之後的 9 必須建立新的注音組字（ㄞ），
    // 不能被 select 的 pending 吃掉，也不能被外殼當成沒處理而放行。
    let reply = key(&mut child, &mut out, Key::char('9', false));
    let Response::State {
        committed,
        preedit,
        handled,
        ..
    } = reply
    else {
        panic!("select 後按 9 應回 State，得到 {reply:?}");
    };
    assert_eq!(preedit, "ㄞ", "9 要建立新的注音組字，不能被吃掉");
    assert_eq!(committed, "", "一般按鍵沒有送出文字");
    assert_eq!(handled, Some(true), "select 後的 9 要明確標成 handled");
    shutdown(child, out);
}

/// 學習後保留 ZhWindowState：選字再 Backspace 的候選要與 base 逐項相同。
#[test]
fn select_then_backspace_keeps_zh_window_candidates() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn_clean(&root, "zh-window-candidates");
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "5k4ek4ji394su3su35k4ji3ek4");
    press(&mut child, &mut out, KeyCode::ArrowLeft);
    press(&mut child, &mut out, KeyCode::ArrowLeft);
    press(&mut child, &mut out, KeyCode::Down);
    select(&mut child, &mut out, 2);
    press(&mut child, &mut out, KeyCode::Backspace);

    let Response::State {
        preedit,
        candidates,
        ..
    } = state(&mut child, &mut out)
    else {
        panic!("快照應回 State");
    };
    assert_eq!(preedit, "這個我愛你你這個");
    assert_eq!(candidates.len(), 200, "候選數要與 base 相同");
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
        "候選順序要與 base 相同"
    );
    shutdown(child, out);
}
