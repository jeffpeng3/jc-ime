//! 0.1.38 實機回報第三批（R23–R26）的引擎行程測試。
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

fn hello(child: &mut Child) -> BufReader<std::process::ChildStdout> {
    let mut input = child.stdin.take().expect("stdin");
    let mut output = BufReader::new(child.stdout.take().expect("stdout"));
    write_message(
        &mut input,
        &Request::Hello {
            protocol: PROTOCOL_VERSION,
            client: "mixed-fixes3".into(),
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

fn preedit(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>) -> String {
    match request(child, output, Request::Snapshot) {
        Response::State { preedit, .. } => preedit,
        other => panic!("Snapshot 應回 State，得到 {other:?}"),
    }
}

fn candidates(child: &mut Child, output: &mut BufReader<std::process::ChildStdout>) -> Vec<String> {
    match request(child, output, Request::Snapshot) {
        Response::State { candidates, .. } => candidates,
        other => panic!("Snapshot 應回 State，得到 {other:?}"),
    }
}

/// 取得指定字面與讀音的候選索引；找不到時列出整份候選。
fn candidate_index(
    child: &mut Child,
    output: &mut BufReader<std::process::ChildStdout>,
    surface: &str,
    reading: &str,
) -> usize {
    match request(child, output, Request::Snapshot) {
        Response::State {
            candidates,
            details,
            ..
        } => candidates
            .iter()
            .zip(details.iter())
            .position(|(text, detail)| text == surface && detail.reading == reading)
            .unwrap_or_else(|| {
                let list: Vec<(&str, &str)> = candidates
                    .iter()
                    .zip(details.iter())
                    .map(|(text, detail)| (text.as_str(), detail.reading.as_str()))
                    .collect();
                panic!("候選缺 {surface}／{reading}：{list:?}")
            }),
        other => panic!("Snapshot 應回 State，得到 {other:?}"),
    }
}

fn shutdown(mut child: Child) {
    if let Some(input) = child.stdin.as_mut() {
        let _ = write_message(input, &Request::Shutdown, DEFAULT_MAX_FRAME);
        let _ = input.flush();
    }
    drop(child.stdin.take());
    let _ = child.wait();
}

/// R23：`這個ca` 再打 `s` 時，前面的中文不能變成原始注音按鍵。
#[test]
fn r23_ascii_run_does_not_unravel_finished_zhuyin() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    let zh = type_text(&mut child, &mut out, "5k4ek4");
    assert_eq!(zh.last().map(|(_, text)| text.as_str()), Some("這個"));

    let ascii = type_text(&mut child, &mut out, "case");
    for (ch, text) in &ascii {
        assert!(
            text.starts_with("這個") || *text == "這個か",
            "打 {ch:?} 後中文被拆成原始按鍵：{text:?}（序列={ascii:?}）"
        );
    }
    let s = &ascii[2];
    assert_eq!(s.1, "這個cas", "ASCII run 還沒成詞時只能讓自己維持字面");
    assert_eq!(ascii[3].1, "這個case");
    let segment_prefix: String = preedit(&mut child, &mut out).chars().take(2).collect();
    assert_eq!(segment_prefix, "這個", "前兩個 unit 必須仍是中文");
    shutdown(child);
}

/// R24：沒有組字、沒有候選時，Shift＋符號直接送出半形字元。
#[test]
fn r24_shift_symbol_commits_directly_when_idle() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    for ch in ['"', '!', '@'] {
        let reply = key(&mut child, &mut out, Key::char(ch, true));
        assert_eq!(
            reply,
            committed_reply(&ch.to_string()),
            "單打 Shift+{ch:?} 要直接送出，不能進組字"
        );
        assert_eq!(preedit(&mut child, &mut out), "", "送出後不能留下組字");
    }

    // 有組字時仍照現行規則插入字面，不直接送出。
    type_text(&mut child, &mut out, "ji3");
    let reply = key(&mut child, &mut out, Key::char('"', true));
    let Response::State { preedit, .. } = reply else {
        panic!("組字中的 Shift+符號應回 State，得到 {reply:?}");
    };
    assert_eq!(preedit, "我\"");
    shutdown(child);
}

/// R25：`ca` → ↓ → 選 `化` 再 Enter，送出換過的結果。
#[test]
fn r25_ca_down_enter_commits_selected_candidate() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "ca");
    key(&mut child, &mut out, Key::new(KeyCode::Down, None, false));
    let list = candidates(&mut child, &mut out);
    let index = list
        .iter()
        .position(|surface| surface == "化")
        .unwrap_or_else(|| panic!("候選缺 化：{list:?}"));
    for _ in 0..index {
        key(&mut child, &mut out, Key::new(KeyCode::Down, None, false));
    }
    let applied = key(&mut child, &mut out, Key::new(KeyCode::Enter, None, false));
    let Response::State { preedit, .. } = applied else {
        panic!("第一次 Enter 應套用候選，得到 {applied:?}");
    };
    assert_eq!(preedit, "化", "Enter 要套用高亮候選");
    let committed = key(&mut child, &mut out, Key::new(KeyCode::Enter, None, false));
    assert_eq!(
        committed,
        committed_reply("化"),
        "第二次 Enter 要送出換過的結果"
    );
    shutdown(child);
}

/// R25：選過的字不能被下一次重建重推蓋回。
#[test]
fn r25_selected_candidate_survives_rebuild() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "ca");
    key(&mut child, &mut out, Key::new(KeyCode::Down, None, false));
    let list = candidates(&mut child, &mut out);
    let index = list
        .iter()
        .position(|surface| surface == "化")
        .unwrap_or_else(|| panic!("候選缺 化：{list:?}"));
    let selected = request(&mut child, &mut out, Request::Select { index });
    let Response::State {
        preedit: applied, ..
    } = selected
    else {
        panic!("Select 應回 State，得到 {selected:?}");
    };
    assert_eq!(applied, "化");
    // 游標移動會觸發重建；選過的字必須留著。
    key(
        &mut child,
        &mut out,
        Key::new(KeyCode::ArrowRight, None, false),
    );
    assert_eq!(preedit(&mut child, &mut out), "化", "重建把選擇蓋回去了");
    assert_eq!(
        request(&mut child, &mut out, Request::Commit),
        committed_reply("化")
    );
    shutdown(child);
}

/// R26：`わたし` 手動把 `た` 拆成 `ta` 後，游標停在 `ta` 按 ↓ 要能選回 `た`。
#[test]
fn r26_literal_kana_unit_decodes_back_and_stays() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "watashi");
    key(&mut child, &mut out, Key::new(KeyCode::Down, None, false));
    let list = candidates(&mut child, &mut out);
    let kana = list
        .iter()
        .position(|surface| surface == "わたし")
        .unwrap_or_else(|| panic!("候選缺 わたし：{list:?}"));
    request(&mut child, &mut out, Request::Select { index: kana });

    // 選字後游標在轉換段結尾；往左回到 た 再開候選。
    for _ in 0..2 {
        key(
            &mut child,
            &mut out,
            Key::new(KeyCode::ArrowLeft, None, false),
        );
    }
    key(&mut child, &mut out, Key::new(KeyCode::Down, None, false));
    let list = candidates(&mut child, &mut out);
    let raw = list
        .iter()
        .position(|surface| surface == "ta")
        .unwrap_or_else(|| panic!("た 的候選缺 ta：{list:?}"));
    request(&mut child, &mut out, Request::Select { index: raw });
    assert_eq!(preedit(&mut child, &mut out), "わtaし");

    // 0.1.40：字面最小單位是一個顯示字元，`ta` 必須是 t、a 兩格。
    let mut positions = Vec::new();
    for _ in 0..6 {
        key(
            &mut child,
            &mut out,
            Key::new(KeyCode::ArrowRight, None, false),
        );
    }
    let mut last = usize::MAX;
    for _ in 0..6 {
        key(
            &mut child,
            &mut out,
            Key::new(KeyCode::ArrowLeft, None, false),
        );
        match request(&mut child, &mut out, Request::Snapshot) {
            Response::State { cursor_rune, .. } => {
                if cursor_rune == last {
                    break;
                }
                positions.push(cursor_rune);
                last = cursor_rune;
                if cursor_rune == 0 {
                    break;
                }
            }
            other => panic!("Snapshot 應回 State，得到 {other:?}"),
        }
    }
    assert_eq!(positions, [3, 2, 1, 0], "わ／t／a／し 四個 unit");
    // 游標回到 t：再按 ↓ 要能解回 `た`。
    key(
        &mut child,
        &mut out,
        Key::new(KeyCode::ArrowRight, None, false),
    );
    key(&mut child, &mut out, Key::new(KeyCode::Down, None, false));
    let list = candidates(&mut child, &mut out);
    let back = list
        .iter()
        .position(|surface| surface == "た")
        .unwrap_or_else(|| panic!("字面 ta 的候選缺 た：{list:?}"));
    let selected = request(&mut child, &mut out, Request::Select { index: back });
    let Response::State {
        preedit: applied, ..
    } = selected
    else {
        panic!("Select 應回 State，得到 {selected:?}");
    };
    assert_eq!(applied, "わたし", "左右鄰居要保留");
    key(
        &mut child,
        &mut out,
        Key::new(KeyCode::ArrowRight, None, false),
    );
    assert_eq!(
        preedit(&mut child, &mut out),
        "わたし",
        "選字被後續重建蓋回"
    );
    shutdown(child);
}

/// R26：注音 raw `ji3` 游標移到開頭按 ↓，要用 keys 解回「我」。
#[test]
fn r26_raw_zhuyin_run_decodes_from_cursor_start() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "ji3");
    key(&mut child, &mut out, Key::new(KeyCode::Down, None, false));
    let list = candidates(&mut child, &mut out);
    let raw = list
        .iter()
        .position(|surface| surface == "ji3")
        .unwrap_or_else(|| panic!("候選缺 raw ji3：{list:?}"));
    request(&mut child, &mut out, Request::Select { index: raw });
    assert_eq!(preedit(&mut child, &mut out), "ji3");

    for _ in 0..3 {
        key(
            &mut child,
            &mut out,
            Key::new(KeyCode::ArrowLeft, None, false),
        );
        match request(&mut child, &mut out, Request::Snapshot) {
            Response::State { cursor: 0, .. } => break,
            Response::State { .. } => {}
            other => panic!("Snapshot 應回 State，得到 {other:?}"),
        }
    }
    key(&mut child, &mut out, Key::new(KeyCode::Down, None, false));
    let list = candidates(&mut child, &mut out);
    assert_eq!(list.first().map(String::as_str), Some("ji3"), "{list:?}");
    let han = list
        .iter()
        .position(|surface| surface == "我")
        .unwrap_or_else(|| panic!("raw ji3 的候選缺 我：{list:?}"));
    assert!(han < 10, "往後看的 4 鍵讀音要排在第一頁之前：{list:?}");
    let selected = request(&mut child, &mut out, Request::Select { index: han });
    let Response::State {
        preedit: applied, ..
    } = selected
    else {
        panic!("Select 應回 State，得到 {selected:?}");
    };
    assert_eq!(applied, "我");
    key(
        &mut child,
        &mut out,
        Key::new(KeyCode::ArrowRight, None, false),
    );
    assert_eq!(preedit(&mut child, &mut out), "我");
    assert_eq!(
        request(&mut child, &mut out, Request::Commit),
        committed_reply("我")
    );
    shutdown(child);
}

/// R25 追加：選字後按 F7，一次就要清掉固定並轉成片假名。
#[test]
fn r25_f7_transforms_selected_kana_in_one_press() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "kyou");
    key(&mut child, &mut out, Key::new(KeyCode::Down, None, false));
    let list = candidates(&mut child, &mut out);
    let kana = list
        .iter()
        .position(|surface| surface == "きょう")
        .unwrap_or_else(|| panic!("候選缺 きょう：{list:?}"));
    request(&mut child, &mut out, Request::Select { index: kana });
    assert_eq!(preedit(&mut child, &mut out), "きょう");

    let reply = key(&mut child, &mut out, Key::new(KeyCode::F(7), None, false));
    let Response::State { preedit, .. } = reply else {
        panic!("F7 應回 State，得到 {reply:?}");
    };
    assert_eq!(preedit, "キョウ", "F7 第一次就要轉字形，不能只清固定");
    shutdown(child);
}

/// R25 追加：漢字候選按 F7，一次就清掉固定並轉成讀音的片假名。
#[test]
fn r25_f7_transforms_selected_kanji_in_one_press() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut child = spawn(&root);
    let mut out = hello(&mut child);
    type_text(&mut child, &mut out, "ca");
    key(&mut child, &mut out, Key::new(KeyCode::Down, None, false));
    let kanji = candidate_index(&mut child, &mut out, "化", "か");
    request(&mut child, &mut out, Request::Select { index: kanji });
    assert_eq!(preedit(&mut child, &mut out), "化");

    // F7 是平假名／片假名切換鍵：漢字要回到讀音並轉片假名，不能停在 化。
    let reply = key(&mut child, &mut out, Key::new(KeyCode::F(7), None, false));
    let Response::State { preedit, .. } = reply else {
        panic!("F7 應回 State，得到 {reply:?}");
    };
    assert_eq!(preedit, "カ", "F7 第一次就要清掉固定並轉成片假名");
    shutdown(child);
}

/// 協定形狀：空白鍵在注音路徑是字面空格，不會變成 `Committed`。
///
/// `jc-engine` 新增的 pending_commit 出口只服務「按鍵本身就把組字清空」
/// 的路徑（Shift＋符號、選單候選）；空白鍵只插入空格並保留組字，這裡釘住
/// 它仍然是 `State`，避免協定簡化誤傷既有語意。
#[test]
fn space_does_not_commit_zhuyin() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    for mode in ["zh", "mixed"] {
        let mut child = spawn(&root);
        let mut out = hello(&mut child);
        type_text(&mut child, &mut out, "5j");
        for press in 0..2 {
            let reply = key(&mut child, &mut out, Key::new(KeyCode::Space, None, false));
            let Response::State { preedit, .. } = reply else {
                panic!("{mode} 第 {press} 次空白應回 State，得到 {reply:?}");
            };
            assert!(
                preedit.contains('朱') || preedit.contains("ㄓㄨ"),
                "{mode} 空白只補聲調／插入空格，不能送出：{preedit:?}"
            );
        }
        let final_preedit = preedit(&mut child, &mut out);
        assert!(
            final_preedit.ends_with(' '),
            "{mode} 空白要留成字面空格：{final_preedit:?}"
        );
        shutdown(child);
    }
}
