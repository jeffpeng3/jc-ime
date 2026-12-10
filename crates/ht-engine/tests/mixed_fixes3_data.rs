//! 0.1.38 實機回報第三批（R23–R26）的引擎行程測試。
//!
//! 全部走真正的 `ht-engine` 子行程（TSF 外殼的等價路徑），不是只呼叫
//! `Session::press`。需要 `HT_TESTDATA`；資料不存在時跳過。
//!
//! Table-driven：原本 9 個測試函式合併成一個；子行程由共用 harness 常駐，
//! 同一個資料設定只啟動一次。案例函式自己持有 `root` 並開 session（有的案例
//! 需要不只一個），失敗訊息一律帶案例名（`case {name}`）。

mod support;

use std::path::Path;
use std::sync::OnceLock;

use support::engine::{EngineConfig, EngineHandle, Session};

use ht_core::{Key, KeyCode};
use ht_proto::{Request, Response};

fn committed_reply(text: &str) -> Response {
    Response::committed(
        text,
        ht_core::Snapshot {
            rows: ht_core::candidate_layout::DEFAULT_ROWS,
            columns: ht_core::candidate_layout::VERTICAL_COLUMNS,
            ..ht_core::Snapshot::from_preedit("")
        },
    )
    .with_output_simplified(false)
}

static ENGINE: OnceLock<EngineHandle> = OnceLock::new();

/// 預設資料設定的常駐引擎；整個 test binary 只啟動一次。
fn engine(root: &Path) -> &'static EngineHandle {
    ENGINE.get_or_init(|| EngineHandle::spawn(&EngineConfig::data(root)))
}

fn key(session: &mut Session, key: Key) -> Response {
    session.key(key)
}

fn type_text(session: &mut Session, text: &str, case: &Case) -> Vec<(char, String)> {
    let mut seen = Vec::new();
    for ch in text.chars() {
        let reply = session.key(Key::char(ch, false));
        let Response::State { preedit, .. } = reply else {
            panic!("case {}: 按鍵 {ch:?} 應回 State，得到 {reply:?}", case.name);
        };
        seen.push((ch, preedit));
    }
    seen
}

fn preedit(session: &mut Session, case: &Case) -> String {
    match session.request(Request::Snapshot) {
        Response::State { preedit, .. } => preedit,
        other => panic!("case {}: Snapshot 應回 State，得到 {other:?}", case.name),
    }
}

fn candidates(session: &mut Session, case: &Case) -> Vec<String> {
    match session.request(Request::Snapshot) {
        Response::State { candidates, .. } => candidates,
        other => panic!("case {}: Snapshot 應回 State，得到 {other:?}", case.name),
    }
}

/// 取得指定字面與讀音的候選索引；找不到時列出整份候選。
fn candidate_index(session: &mut Session, surface: &str, reading: &str, case: &Case) -> usize {
    match session.request(Request::Snapshot) {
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
                panic!("case {}: 候選缺 {surface}／{reading}：{list:?}", case.name)
            }),
        other => panic!("case {}: Snapshot 應回 State，得到 {other:?}", case.name),
    }
}

/// 一個案例：名稱＋在獨立 session 上跑的動作。失敗訊息一律帶 `name`。
struct Case {
    name: &'static str,
    run: fn(&Path, &Case),
}

/// 全部案例；每個案例自己開 session。
const CASES: &[Case] = &[
    Case {
        name: "r23_ascii_run_does_not_unravel_finished_zhuyin",
        run: r23_ascii_run_does_not_unravel_finished_zhuyin,
    },
    Case {
        name: "r24_shift_symbol_commits_directly_when_idle",
        run: r24_shift_symbol_commits_directly_when_idle,
    },
    Case {
        name: "r25_ca_down_enter_commits_selected_candidate",
        run: r25_ca_down_enter_commits_selected_candidate,
    },
    Case {
        name: "r25_selected_candidate_survives_rebuild",
        run: r25_selected_candidate_survives_rebuild,
    },
    Case {
        name: "r26_literal_kana_unit_decodes_back_and_stays",
        run: r26_literal_kana_unit_decodes_back_and_stays,
    },
    Case {
        name: "r26_raw_zhuyin_run_decodes_from_cursor_start",
        run: r26_raw_zhuyin_run_decodes_from_cursor_start,
    },
    Case {
        name: "r25_f7_transforms_selected_kana_in_one_press",
        run: r25_f7_transforms_selected_kana_in_one_press,
    },
    Case {
        name: "r25_f7_transforms_selected_kanji_in_one_press",
        run: r25_f7_transforms_selected_kanji_in_one_press,
    },
    Case {
        name: "space_does_not_commit_zhuyin",
        run: space_does_not_commit_zhuyin,
    },
];

/// 全部案例：同一個常駐引擎、案例之間以獨立 session 隔離，依序跑完。
#[test]
fn mixed_fixes3_data_cases() {
    let Some(root) = ht_testdata::root() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    for case in CASES {
        (case.run)(&root, case);
    }
}

/// R23：`這個ca` 再打 `s` 時，前面的中文不能變成原始注音按鍵。
fn r23_ascii_run_does_not_unravel_finished_zhuyin(root: &Path, case: &Case) {
    let mut session = engine(root).session();
    let zh = type_text(&mut session, "5k4ek4", case);
    assert_eq!(
        zh.last().map(|(_, text)| text.as_str()),
        Some("這個"),
        "case {}",
        case.name
    );

    let ascii = type_text(&mut session, "case", case);
    for (ch, text) in &ascii {
        assert!(
            text.starts_with("這個") || *text == "這個か",
            "case {}: 打 {ch:?} 後中文被拆成原始按鍵：{text:?}（序列={ascii:?}）",
            case.name
        );
    }
    let s = &ascii[2];
    assert_eq!(
        s.1, "這個cas",
        "case {}: ASCII run 還沒成詞時只能讓自己維持字面",
        case.name
    );
    assert_eq!(ascii[3].1, "這個case", "case {}", case.name);
    let segment_prefix: String = preedit(&mut session, case).chars().take(2).collect();
    assert_eq!(
        segment_prefix, "這個",
        "case {}: 前兩個 unit 必須仍是中文",
        case.name
    );
}

/// R24：沒有組字、沒有候選時，Shift＋符號直接送出半形字元。
fn r24_shift_symbol_commits_directly_when_idle(root: &Path, case: &Case) {
    let mut session = engine(root).session();
    for ch in ['"', '!', '@'] {
        let reply = session.key(Key::char(ch, true));
        assert_eq!(
            reply,
            committed_reply(&ch.to_string()),
            "case {}: 單打 Shift+{ch:?} 要直接送出，不能進組字",
            case.name
        );
        assert_eq!(preedit(&mut session, case), "", "case {}", case.name);
    }

    // 有組字時仍照現行規則插入字面，不直接送出。
    type_text(&mut session, "ji3", case);
    let reply = session.key(Key::char('"', true));
    let Response::State { preedit, .. } = reply else {
        panic!(
            "case {}: 組字中的 Shift+符號應回 State，得到 {reply:?}",
            case.name
        );
    };
    assert_eq!(preedit, "我\"", "case {}", case.name);
}

/// R25：`ca` → ↓ → 選 `化` 再 Enter，送出換過的結果。
fn r25_ca_down_enter_commits_selected_candidate(root: &Path, case: &Case) {
    let mut session = engine(root).session();
    type_text(&mut session, "ca", case);
    key(&mut session, Key::new(KeyCode::Down, None, false));
    let list = candidates(&mut session, case);
    let index = list
        .iter()
        .position(|surface| surface == "化")
        .unwrap_or_else(|| panic!("case {}: 候選缺 化：{list:?}", case.name));
    for _ in 0..index {
        key(&mut session, Key::new(KeyCode::Down, None, false));
    }
    let applied = key(&mut session, Key::new(KeyCode::Enter, None, false));
    let Response::State { preedit, .. } = applied else {
        panic!(
            "case {}: 第一次 Enter 應套用候選，得到 {applied:?}",
            case.name
        );
    };
    assert_eq!(preedit, "化", "case {}: Enter 要套用高亮候選", case.name);
    let committed = key(&mut session, Key::new(KeyCode::Enter, None, false));
    assert_eq!(
        committed,
        committed_reply("化"),
        "case {}: 第二次 Enter 要送出換過的結果",
        case.name
    );
}

/// R25：選過的字不能被下一次重建重推蓋回。
fn r25_selected_candidate_survives_rebuild(root: &Path, case: &Case) {
    let mut session = engine(root).session();
    type_text(&mut session, "ca", case);
    key(&mut session, Key::new(KeyCode::Down, None, false));
    let list = candidates(&mut session, case);
    let index = list
        .iter()
        .position(|surface| surface == "化")
        .unwrap_or_else(|| panic!("case {}: 候選缺 化：{list:?}", case.name));
    let selected = session.request(Request::Select { index });
    let Response::State {
        preedit: applied, ..
    } = selected
    else {
        panic!("case {}: Select 應回 State，得到 {selected:?}", case.name);
    };
    assert_eq!(applied, "化", "case {}", case.name);
    // 游標移動會觸發重建；選過的字必須留著。
    key(&mut session, Key::new(KeyCode::ArrowRight, None, false));
    assert_eq!(
        preedit(&mut session, case),
        "化",
        "case {}: 重建把選擇蓋回去了",
        case.name
    );
    assert_eq!(
        session.request(Request::Commit),
        committed_reply("化"),
        "case {}",
        case.name
    );
}

/// R26：`わたし` 手動把 `た` 拆成 `ta` 後，游標停在 `ta` 按 ↓ 要能選回 `た`。
fn r26_literal_kana_unit_decodes_back_and_stays(root: &Path, case: &Case) {
    let mut session = engine(root).session();
    type_text(&mut session, "watashi", case);
    key(&mut session, Key::new(KeyCode::Down, None, false));
    let list = candidates(&mut session, case);
    let kana = list
        .iter()
        .position(|surface| surface == "わたし")
        .unwrap_or_else(|| panic!("case {}: 候選缺 わたし：{list:?}", case.name));
    session.request(Request::Select { index: kana });

    // 選字後游標在轉換段結尾；往左回到 た 再開候選。
    for _ in 0..2 {
        key(&mut session, Key::new(KeyCode::ArrowLeft, None, false));
    }
    key(&mut session, Key::new(KeyCode::Down, None, false));
    let list = candidates(&mut session, case);
    let raw = list
        .iter()
        .position(|surface| surface == "ta")
        .unwrap_or_else(|| panic!("case {}: た 的候選缺 ta：{list:?}", case.name));
    session.request(Request::Select { index: raw });
    assert_eq!(preedit(&mut session, case), "わtaし", "case {}", case.name);

    // 0.1.40：字面最小單位是一個顯示字元，`ta` 必須是 t、a 兩格。
    let mut positions = Vec::new();
    for _ in 0..6 {
        key(&mut session, Key::new(KeyCode::ArrowRight, None, false));
    }
    let mut last = usize::MAX;
    for _ in 0..6 {
        key(&mut session, Key::new(KeyCode::ArrowLeft, None, false));
        match session.request(Request::Snapshot) {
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
            other => panic!("case {}: Snapshot 應回 State，得到 {other:?}", case.name),
        }
    }
    assert_eq!(
        positions,
        [3, 2, 1, 0],
        "case {}: わ／t／a／し 四個 unit",
        case.name
    );
    // 游標回到 t：再按 ↓ 要能解回 `た`。
    key(&mut session, Key::new(KeyCode::ArrowRight, None, false));
    key(&mut session, Key::new(KeyCode::Down, None, false));
    let list = candidates(&mut session, case);
    let back = list
        .iter()
        .position(|surface| surface == "た")
        .unwrap_or_else(|| panic!("case {}: 字面 ta 的候選缺 た：{list:?}", case.name));
    let selected = session.request(Request::Select { index: back });
    let Response::State {
        preedit: applied, ..
    } = selected
    else {
        panic!("case {}: Select 應回 State，得到 {selected:?}", case.name);
    };
    assert_eq!(applied, "わたし", "case {}: 左右鄰居要保留", case.name);
    key(&mut session, Key::new(KeyCode::ArrowRight, None, false));
    assert_eq!(
        preedit(&mut session, case),
        "わたし",
        "case {}: 選字被後續重建蓋回",
        case.name
    );
}

/// R26：注音 raw `ji3` 游標移到開頭按 ↓，要用 keys 解回「我」。
fn r26_raw_zhuyin_run_decodes_from_cursor_start(root: &Path, case: &Case) {
    let mut session = engine(root).session();
    type_text(&mut session, "ji3", case);
    key(&mut session, Key::new(KeyCode::Down, None, false));
    let list = candidates(&mut session, case);
    let raw = list
        .iter()
        .position(|surface| surface == "ji3")
        .unwrap_or_else(|| panic!("case {}: 候選缺 raw ji3：{list:?}", case.name));
    session.request(Request::Select { index: raw });
    assert_eq!(preedit(&mut session, case), "ji3", "case {}", case.name);

    for _ in 0..3 {
        key(&mut session, Key::new(KeyCode::ArrowLeft, None, false));
        match session.request(Request::Snapshot) {
            Response::State { cursor: 0, .. } => break,
            Response::State { .. } => {}
            other => panic!("case {}: Snapshot 應回 State，得到 {other:?}", case.name),
        }
    }
    key(&mut session, Key::new(KeyCode::Down, None, false));
    let list = candidates(&mut session, case);
    assert_eq!(
        list.first().map(String::as_str),
        Some("ji3"),
        "case {}: {list:?}",
        case.name
    );
    let han = list
        .iter()
        .position(|surface| surface == "我")
        .unwrap_or_else(|| panic!("case {}: raw ji3 的候選缺 我：{list:?}", case.name));
    assert!(
        han < 10,
        "case {}: 往後看的 4 鍵讀音要排在第一頁之前：{list:?}",
        case.name
    );
    let selected = session.request(Request::Select { index: han });
    let Response::State {
        preedit: applied, ..
    } = selected
    else {
        panic!("case {}: Select 應回 State，得到 {selected:?}", case.name);
    };
    assert_eq!(applied, "我", "case {}", case.name);
    key(&mut session, Key::new(KeyCode::ArrowRight, None, false));
    assert_eq!(preedit(&mut session, case), "我", "case {}", case.name);
    assert_eq!(
        session.request(Request::Commit),
        committed_reply("我"),
        "case {}",
        case.name
    );
}

/// R25 追加：選字後按 F7，一次就要清掉固定並轉成片假名。
fn r25_f7_transforms_selected_kana_in_one_press(root: &Path, case: &Case) {
    let mut session = engine(root).session();
    type_text(&mut session, "kyou", case);
    key(&mut session, Key::new(KeyCode::Down, None, false));
    let list = candidates(&mut session, case);
    let kana = list
        .iter()
        .position(|surface| surface == "きょう")
        .unwrap_or_else(|| panic!("case {}: 候選缺 きょう：{list:?}", case.name));
    session.request(Request::Select { index: kana });
    assert_eq!(preedit(&mut session, case), "きょう", "case {}", case.name);

    let reply = session.key(Key::new(KeyCode::F(7), None, false));
    let Response::State { preedit, .. } = reply else {
        panic!("case {}: F7 應回 State，得到 {reply:?}", case.name);
    };
    assert_eq!(
        preedit, "キョウ",
        "case {}: F7 第一次就要轉字形，不能只清固定",
        case.name
    );
}

/// R25 追加：漢字候選按 F7，一次就清掉固定並轉成讀音的片假名。
fn r25_f7_transforms_selected_kanji_in_one_press(root: &Path, case: &Case) {
    let mut session = engine(root).session();
    type_text(&mut session, "ca", case);
    key(&mut session, Key::new(KeyCode::Down, None, false));
    let kanji = candidate_index(&mut session, "化", "か", case);
    session.request(Request::Select { index: kanji });
    assert_eq!(preedit(&mut session, case), "化", "case {}", case.name);

    // F7 是平假名／片假名切換鍵：漢字要回到讀音並轉片假名，不能停在 化。
    let reply = session.key(Key::new(KeyCode::F(7), None, false));
    let Response::State { preedit, .. } = reply else {
        panic!("case {}: F7 應回 State，得到 {reply:?}", case.name);
    };
    assert_eq!(
        preedit, "カ",
        "case {}: F7 第一次就要清掉固定並轉成片假名",
        case.name
    );
}

/// 協定形狀：空白鍵在注音路徑是字面空格，不會變成 `Committed`。
///
/// `ht-engine` 新增的 pending_commit 出口只服務「按鍵本身就把組字清空」
/// 的路徑（Shift＋符號、選單候選）；空白鍵只插入空格並保留組字，這裡釘住
/// 它仍然是 `State`，避免協定簡化誤傷既有語意。
fn space_does_not_commit_zhuyin(root: &Path, case: &Case) {
    for mode in ["zh", "mixed"] {
        let mut session = engine(root).session();
        type_text(&mut session, "5j", case);
        for press in 0..2 {
            let reply = session.key(Key::new(KeyCode::Space, None, false));
            let Response::State { preedit, .. } = reply else {
                panic!(
                    "case {}: {mode} 第 {press} 次空白應回 State，得到 {reply:?}",
                    case.name
                );
            };
            assert!(
                preedit.contains('朱') || preedit.contains("ㄓㄨ"),
                "case {}: {mode} 空白只補聲調／插入空格，不能送出：{preedit:?}",
                case.name
            );
        }
        let final_preedit = preedit(&mut session, case);
        assert!(
            final_preedit.ends_with(' '),
            "case {}: {mode} 空白要留成字面空格：{final_preedit:?}",
            case.name
        );
    }
}
