//! 引擎行程的端到端資料測試：真的起 `ht-engine`、送按鍵、收轉換結果。
//!
//! 需要 `HT_TESTDATA`（預設由 git 推出的 repo 兄弟目錄 `hachitype-data`）；資料不存在時跳過。
//!
//! Table-driven：原本 8 個資料案例合併成一個測試函式，依設定分組（預設設定
//! 在前、`primary_language: ja` 在後）；子行程由共用 harness 常駐，兩組設定
//! 各啟動一次，每個案例開自己的 session、結束 `Close`。失敗訊息一律帶案例名
//! （`case {name}`）。缺資料的啟動失敗案例需要獨立行程，維持一過的
//! `Command::output()`，獨立保留。

mod support;

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use support::engine::{EngineConfig, EngineHandle, Session};

use ht_core::{Key, KeyCode};
use ht_proto::Response;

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
static ENGINE_JA: OnceLock<EngineHandle> = OnceLock::new();

/// 預設資料設定的常駐引擎。
fn engine(root: &Path) -> &'static EngineHandle {
    ENGINE.get_or_init(|| EngineHandle::spawn(&EngineConfig::data(root)))
}

/// `primary_language: ja` 設定的常駐引擎（逐鍵預覽與疊字回歸用）。
fn engine_ja(root: &Path) -> &'static EngineHandle {
    ENGINE_JA.get_or_init(|| {
        EngineHandle::spawn(
            &EngineConfig::data(root)
                .with_settings(r#"{"schema":2,"primary_language":"ja"}"#)
                .with_tag("ja-primary"),
        )
    })
}

/// 依案例設定選常駐引擎；預設設定與 `primary_language: ja` 各啟動一次。
fn engine_for(case: &Case, root: &Path) -> &'static EngineHandle {
    if case.ja {
        engine_ja(root)
    } else {
        engine(root)
    }
}

fn press(session: &mut Session, text: &str) {
    for ch in text.chars() {
        session.key(Key::char(ch, false));
    }
}

fn send_key(session: &mut Session, key: Key) -> Response {
    session.key(key)
}

fn state(session: &mut Session) -> Response {
    session.state()
}

fn commit(session: &mut Session) -> Response {
    session.commit()
}

/// 外殼在 Caps Lock 開著時送出的按鍵：文字仍是基礎小寫，Caps 只是一個旗標。
fn caps_key(ch: char) -> Key {
    Key::char(ch, false).with_caps()
}

/// 一個案例：名稱＋所屬設定（`ja`＝`primary_language: ja`）＋在獨立 session
/// 上跑的動作。失敗訊息一律帶 `name`。
struct Case {
    name: &'static str,
    /// 跑在 `primary_language: ja` 的常駐引擎上。
    ja: bool,
    run: fn(&mut Session, &Case),
}

/// 全部案例：依設定分組（預設在前、ja 在後），各案例獨立 session。
const CASES: &[Case] = &[
    Case {
        name: "engine_converts_zhuyin_with_data",
        ja: false,
        run: engine_converts_zhuyin_with_data,
    },
    Case {
        name: "caps_lock_zhuyin_runs_stay_zhuyin_with_real_engine",
        ja: false,
        run: caps_lock_zhuyin_runs_stay_zhuyin_with_real_engine,
    },
    Case {
        name: "caps_lock_english_run_and_shift_case_with_real_engine",
        ja: false,
        run: caps_lock_english_run_and_shift_case_with_real_engine,
    },
    Case {
        name: "engine_converts_japanese_with_data",
        ja: false,
        run: engine_converts_japanese_with_data,
    },
    Case {
        name: "cursor_arrows_and_backspace_on_real_data",
        ja: false,
        run: cursor_arrows_and_backspace_on_real_data,
    },
    Case {
        name: "backspace_at_end_then_delete_stays",
        ja: false,
        run: backspace_at_end_then_delete_stays,
    },
    Case {
        name: "japanese_live_preview_advances_on_every_key",
        ja: true,
        run: japanese_live_preview_advances_on_every_key,
    },
    Case {
        name: "japanese_tab_enter_does_not_duplicate_prefix",
        ja: true,
        run: japanese_tab_enter_does_not_duplicate_prefix,
    },
];

/// 全部資料案例：依設定各用一個常駐引擎、案例之間獨立 session，依序跑完。
#[test]
fn engine_data_cases() {
    let Some(root) = ht_testdata::root() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    for case in CASES {
        let mut session = engine_for(case, &root).session();
        (case.run)(&mut session, case);
    }
}

fn engine_converts_zhuyin_with_data(session: &mut Session, case: &Case) {
    // 這筆驗證注音轉出的候選清單；引擎只有混打模式，直接驗證目前行為。
    press(session, "ji3");
    let snapshot = state(session);
    let Response::State {
        preedit,
        candidates,
        ..
    } = snapshot
    else {
        panic!("case {}: 應收到 State，得到 {snapshot:?}", case.name);
    };
    assert!(
        !preedit.is_empty(),
        "case {}: 組字字串不該是空的",
        case.name
    );
    assert!(
        candidates.first().is_some_and(|text| !text.is_empty()),
        "case {}: 首選不該是空的：{candidates:?}",
        case.name
    );
    assert_eq!(
        candidates.first().map(String::as_str),
        Some("我"),
        "case {}",
        case.name
    );

    let reply = commit(session);
    assert_eq!(
        reply,
        committed_reply("我"),
        "case {}: 注音應轉成實際漢字",
        case.name
    );
}

/// Caps Lock 只改最後字面大小寫：注音鍵仍走注音，轉出的漢字不受影響。
///
/// 這條走真正的 `ht-engine` 與資料包，不是 core 的 mock session。
fn caps_lock_zhuyin_runs_stay_zhuyin_with_real_engine(session: &mut Session, case: &Case) {
    for ch in "su3cl3".chars() {
        let reply = send_key(session, caps_key(ch));
        assert!(
            matches!(reply, Response::State { .. }),
            "case {}: Caps + {ch:?} 應回 State，得到 {reply:?}",
            case.name
        );
    }
    let snapshot = state(session);
    let Response::State { preedit, .. } = snapshot else {
        panic!(
            "case {}: Caps + su3cl3 應收到 State，得到 {snapshot:?}",
            case.name
        );
    };
    assert_eq!(preedit, "你好", "case {}: Caps 不能讓注音鍵失效", case.name);
    assert_eq!(
        commit(session),
        committed_reply("你好"),
        "case {}",
        case.name
    );

    for ch in "w96j0".chars() {
        let reply = send_key(session, caps_key(ch));
        assert!(
            matches!(reply, Response::State { .. }),
            "case {}: Caps + {ch:?} 應回 State，得到 {reply:?}",
            case.name
        );
    }
    let reply = send_key(session, Key::new(KeyCode::Space, None, false).with_caps());
    let Response::State { preedit, .. } = reply else {
        panic!(
            "case {}: Caps + w96j0 + 空白應回 State，得到 {reply:?}",
            case.name
        );
    };
    assert_eq!(
        preedit, "台灣",
        "case {}: Caps 不能改變注音轉換結果",
        case.name
    );
    assert_eq!(
        commit(session),
        committed_reply("台灣"),
        "case {}",
        case.name
    );
}

/// Caps 開著時英文 run 是大寫；Caps + Shift 依系統反轉成小寫。
fn caps_lock_english_run_and_shift_case_with_real_engine(session: &mut Session, case: &Case) {
    for ch in "hello".chars() {
        send_key(session, caps_key(ch));
    }
    let snapshot = state(session);
    let Response::State { preedit, .. } = snapshot else {
        panic!(
            "case {}: Caps + hello 應收到 State，得到 {snapshot:?}",
            case.name
        );
    };
    assert_eq!(
        preedit, "HELLO",
        "case {}: Caps 開著時英文 run 要大寫",
        case.name
    );
    assert_eq!(
        commit(session),
        committed_reply("HELLO"),
        "case {}",
        case.name
    );

    let reply = send_key(session, Key::char('A', true).with_caps());
    let Response::State { preedit, .. } = reply else {
        panic!(
            "case {}: Caps + Shift + A 應回 State，得到 {reply:?}",
            case.name
        );
    };
    assert_eq!(
        preedit, "a",
        "case {}: Caps + Shift 要依系統反轉成小寫",
        case.name
    );
    assert_eq!(commit(session), committed_reply("a"), "case {}", case.name);
}

fn engine_converts_japanese_with_data(session: &mut Session, case: &Case) {
    press(session, "nihongo");
    let snapshot = state(session);
    let Response::State {
        preedit,
        candidates,
        ..
    } = snapshot
    else {
        panic!("case {}: 應收到 State，得到 {snapshot:?}", case.name);
    };
    assert!(
        !preedit.is_empty(),
        "case {}: 日文組字不該是空的",
        case.name
    );
    assert!(
        candidates.first().is_some_and(|text| !text.is_empty()),
        "case {}: 日文首選不該是空的：{candidates:?}",
        case.name
    );
}

/// 日文逐鍵預覽的端到端驗證：用真實引擎與 ja pack 送 `watashi` 七個鍵，
/// 每個回應都要比上一鍵更進一步；未完成的羅馬字必須留在 preedit 尾巴。
fn japanese_live_preview_advances_on_every_key(session: &mut Session, case: &Case) {
    let mut seen = Vec::new();
    for ch in "watashi".chars() {
        let reply = session.key(Key::char(ch, false));
        let Response::State { preedit, .. } = reply else {
            panic!("case {}: 按鍵 {ch:?} 應回 State，得到 {reply:?}", case.name);
        };
        assert!(
            !preedit.is_empty(),
            "case {}: 按鍵 {ch:?} 的 preedit 不該是空的",
            case.name
        );
        seen.push((ch, preedit));
    }
    for pair in seen.windows(2) {
        assert_ne!(
            pair[0].1, pair[1].1,
            "case {}: 按鍵 {:?} → {:?} 沒有進展：{:?}",
            case.name, pair[0].0, pair[1].0, seen
        );
    }
    assert!(
        seen.iter()
            .any(|(_, preedit)| preedit.chars().any(|ch| ch.is_ascii_lowercase())),
        "case {}: 逐鍵預覽要看到尚未完成的羅馬字：{seen:?}",
        case.name
    );
    assert_ne!(
        seen.last().map(|(_, preedit)| preedit.as_str()),
        Some("watashi"),
        "case {}: 最後一鍵應已進入轉換，而不是原樣羅馬字：{seen:?}",
        case.name
    );
}

/// 實機疊字回歸：`watashi` → F6 → `a` → Tab → Enter 不得把「わたし」接兩次。
fn japanese_tab_enter_does_not_duplicate_prefix(session: &mut Session, case: &Case) {
    let mut preedits = Vec::new();
    for ch in "watashi".chars() {
        let reply = session.key(Key::char(ch, false));
        let Response::State { preedit, .. } = reply else {
            panic!("case {}: 按鍵 {ch:?} 應回 State，得到 {reply:?}", case.name);
        };
        preedits.push(preedit);
    }
    for (label, key) in [
        ("F6", Key::new(KeyCode::F(6), None, false)),
        ("a", Key::char('a', false)),
        ("Tab", Key::new(KeyCode::Tab, None, false)),
    ] {
        let reply = session.key(key);
        let Response::State { preedit, .. } = reply else {
            panic!("case {}: {label} 應回 State，得到 {reply:?}", case.name);
        };
        preedits.push(preedit);
    }
    assert_eq!(
        preedits,
        [
            "w",
            "わ",
            "わt",
            "わた",
            "わたs",
            "わたsh",
            "私",
            "わたし",
            "わたしあ",
            "わたしあ"
        ],
        "case {}: 每個中間 preedit 都要逐鍵前進，Tab 不能疊字",
        case.name
    );
    for preedit in &preedits {
        assert!(
            !preedit.contains("わたしわたし"),
            "case {}: preedit 疊字：{preedit:?}；序列={preedits:?}",
            case.name
        );
    }
    let reply = session.key(Key::new(KeyCode::Enter, None, false));
    assert_eq!(
        reply,
        committed_reply("わたしあ"),
        "case {}: Enter 應送出一次わたしあ；preedits={preedits:?}",
        case.name
    );
}

/// 真實資料的游標回歸：`ji3`、`ji394su3`、日文 `watashi` 的左移、右移與
/// Backspace 都要落在 rune 邊界，而且不能把游標推到看不見的位置。
fn cursor_arrows_and_backspace_on_real_data(session: &mut Session, case: &Case) {
    for phrase in ["ji3", "ji394su3", "watashi"] {
        for ch in phrase.chars() {
            let reply = send_key(session, Key::char(ch, false));
            assert!(
                matches!(reply, Response::State { .. }),
                "case {}: {phrase:?} 的按鍵 {ch:?} 應回 State，得到 {reply:?}",
                case.name
            );
        }
        let snapshot = state(session);
        let Response::State {
            preedit: typed,
            cursor_rune: typed_cursor,
            ..
        } = snapshot
        else {
            panic!(
                "case {}: {phrase:?} 應收到 State，得到 {snapshot:?}",
                case.name
            );
        };
        let typed_runes = typed.chars().count();
        assert!(
            !typed.is_empty(),
            "case {}: {phrase:?} 組字不該是空的",
            case.name
        );
        assert!(
            typed_cursor <= typed_runes,
            "case {}: {phrase:?} 游標 {typed_cursor} 超出 rune 數 {typed_runes}：{typed:?}",
            case.name
        );

        let left = send_key(session, Key::new(KeyCode::ArrowLeft, None, false));
        let Response::State {
            preedit: left_text,
            cursor_rune: left_cursor,
            ..
        } = left
        else {
            panic!("case {}: {phrase:?} 左移應回 State", case.name);
        };
        assert_eq!(
            left_text, typed,
            "case {}: {phrase:?} 左移不改組字",
            case.name
        );
        assert_eq!(
            left_cursor,
            typed_cursor.saturating_sub(1),
            "case {}: {phrase:?} 左移一格",
            case.name
        );

        let right = send_key(session, Key::new(KeyCode::ArrowRight, None, false));
        let Response::State {
            preedit: right_text,
            cursor_rune: right_cursor,
            ..
        } = right
        else {
            panic!("case {}: {phrase:?} 右移應回 State", case.name);
        };
        assert_eq!(
            right_text, typed,
            "case {}: {phrase:?} 右移不改組字",
            case.name
        );
        assert_eq!(
            right_cursor,
            (left_cursor + 1).min(typed_runes),
            "case {}: {phrase:?} 右移回到原位移",
            case.name
        );

        let back = send_key(session, Key::new(KeyCode::Backspace, None, false));
        let Response::State {
            preedit: back_text,
            cursor_rune: back_cursor,
            ..
        } = back
        else {
            panic!("case {}: {phrase:?} Backspace 應回 State", case.name);
        };
        // 結尾 Backspace 刪游標左邊一個可見字元；私 對應 わたし 三個單位，
        // 一次刪完後組字清空。
        let (want_text, want_cursor) = match phrase {
            "ji3" => (String::new(), 0),
            "ji394su3" => ("我愛".to_string(), 2),
            "watashi" => (String::new(), 0),
            _ => unreachable!("未定義的測試字串"),
        };
        assert_eq!(
            back_text, want_text,
            "case {}: {phrase:?} Backspace 後組字",
            case.name
        );
        assert_eq!(
            back_cursor, want_cursor,
            "case {}: {phrase:?} Backspace 後游標",
            case.name
        );
        let _ = send_key(session, Key::new(KeyCode::Escape, None, false));
    }
}

/// 多音節結尾 Backspace 後游標要停在新的結尾，而不是退回舊的音節格。
///
/// 這是本次修正的行為：base 在 `ji394su3` 按 Backspace 後游標是 1，
/// 新實作是 2；接著按 Delete 應該是 no-op，不會再刪掉「愛」。
fn backspace_at_end_then_delete_stays(session: &mut Session, case: &Case) {
    for (phrase, want_text, want_cursor) in [("ji394su3", "我愛", 2), ("ji3su3", "我", 1)] {
        for ch in phrase.chars() {
            let _ = send_key(session, Key::char(ch, false));
        }
        let back = send_key(session, Key::new(KeyCode::Backspace, None, false));
        let Response::State {
            preedit,
            cursor_rune,
            ..
        } = back
        else {
            panic!("case {}: {phrase:?} Backspace 應回 State", case.name);
        };
        assert_eq!(
            preedit, want_text,
            "case {}: {phrase:?} Backspace 後組字",
            case.name
        );
        assert_eq!(
            cursor_rune, want_cursor,
            "case {}: {phrase:?} Backspace 後游標",
            case.name
        );

        let delete = send_key(session, Key::new(KeyCode::Delete, None, false));
        let Response::State {
            preedit: after_delete,
            cursor_rune: after_cursor,
            ..
        } = delete
        else {
            panic!("case {}: {phrase:?} Delete 應回 State", case.name);
        };
        assert_eq!(
            after_delete, want_text,
            "case {}: {phrase:?} 結尾 Delete 應 no-op",
            case.name
        );
        assert_eq!(
            after_cursor, want_cursor,
            "case {}: {phrase:?} 結尾 Delete 不改游標",
            case.name
        );
        let _ = send_key(session, Key::new(KeyCode::Escape, None, false));
    }
}

#[test]
fn missing_data_directory_reports_path() {
    // 短命的啟動失敗也是一顆 ht-engine 行程，一樣要拿令牌。
    let _token = ht_testdata::token::acquire_engine_token();
    let output = Command::new(env!("CARGO_BIN_EXE_ht-engine"))
        .args(["--data", "/no/such/ht-engine-data"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .expect("啟動 ht-engine");
    assert!(!output.status.success(), "缺資料時應該啟動失敗");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("/no/such/ht-engine-data"),
        "錯誤訊息要指出路徑：{stderr}"
    );
}

#[test]
fn missing_data_flag_and_environment_fails() {
    let _token = ht_testdata::token::acquire_engine_token();
    let output = Command::new(env!("CARGO_BIN_EXE_ht-engine"))
        .env_remove("HT_DATA")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .expect("啟動 ht-engine");
    assert!(!output.status.success(), "沒給資料來源應啟動失敗");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--data") && stderr.contains("HT_DATA"),
        "錯誤訊息要說明 --data 與 HT_DATA：{stderr}"
    );
}
