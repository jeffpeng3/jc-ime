//! 引擎行程的端到端資料測試：真的起 `jc-engine`、送按鍵、收轉換結果。
//!
//! 需要 `JC_TESTDATA`（預設 `/mnt/work/jc/jc-ime-data`）；資料不存在時跳過。
//!
//! 子行程由共用 harness 常駐：預設設定與 `primary_language: ja` 設定各啟動
//! 一次，每個測試開自己的 session、結束 `Close`。缺資料的啟動失敗案例需要
//! 獨立行程，維持一過的 `Command::output()`。

mod support;

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use support::engine::{EngineConfig, EngineHandle, Session};

use jc_core::{Key, KeyCode};
use jc_proto::Response;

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

#[test]
fn engine_converts_zhuyin_with_data() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    // 這筆驗證注音轉出的候選清單；引擎只有混打模式，直接驗證目前行為。
    let mut session = engine(&root).session();
    press(&mut session, "ji3");
    let snapshot = state(&mut session);
    let Response::State {
        preedit,
        candidates,
        ..
    } = snapshot
    else {
        panic!("應收到 State，得到 {snapshot:?}");
    };
    assert!(!preedit.is_empty(), "組字字串不該是空的");
    assert!(
        candidates.first().is_some_and(|text| !text.is_empty()),
        "首選不該是空的：{candidates:?}"
    );
    assert_eq!(candidates.first().map(String::as_str), Some("我"));

    let reply = commit(&mut session);
    assert_eq!(reply, committed_reply("我"), "注音應轉成實際漢字");
}

/// Caps Lock 只改最後字面大小寫：注音鍵仍走注音，轉出的漢字不受影響。
///
/// 這條走真正的 `jc-engine` 與資料包，不是 core 的 mock session。
#[test]
fn caps_lock_zhuyin_runs_stay_zhuyin_with_real_engine() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut session = engine(&root).session();

    for ch in "su3cl3".chars() {
        let reply = send_key(&mut session, caps_key(ch));
        assert!(
            matches!(reply, Response::State { .. }),
            "Caps + {ch:?} 應回 State，得到 {reply:?}"
        );
    }
    let snapshot = state(&mut session);
    let Response::State { preedit, .. } = snapshot else {
        panic!("Caps + su3cl3 應收到 State，得到 {snapshot:?}");
    };
    assert_eq!(preedit, "你好", "Caps 不能讓注音鍵失效");
    assert_eq!(commit(&mut session), committed_reply("你好"));

    for ch in "w96j0".chars() {
        let reply = send_key(&mut session, caps_key(ch));
        assert!(
            matches!(reply, Response::State { .. }),
            "Caps + {ch:?} 應回 State，得到 {reply:?}"
        );
    }
    let reply = send_key(
        &mut session,
        Key::new(KeyCode::Space, None, false).with_caps(),
    );
    let Response::State { preedit, .. } = reply else {
        panic!("Caps + w96j0 + 空白應回 State，得到 {reply:?}");
    };
    assert_eq!(preedit, "台灣", "Caps 不能改變注音轉換結果");
    assert_eq!(commit(&mut session), committed_reply("台灣"));
}

/// Caps 開著時英文 run 是大寫；Caps + Shift 依系統反轉成小寫。
#[test]
fn caps_lock_english_run_and_shift_case_with_real_engine() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut session = engine(&root).session();

    for ch in "hello".chars() {
        send_key(&mut session, caps_key(ch));
    }
    let snapshot = state(&mut session);
    let Response::State { preedit, .. } = snapshot else {
        panic!("Caps + hello 應收到 State，得到 {snapshot:?}");
    };
    assert_eq!(preedit, "HELLO", "Caps 開著時英文 run 要大寫");
    assert_eq!(commit(&mut session), committed_reply("HELLO"));

    let reply = send_key(&mut session, Key::char('A', true).with_caps());
    let Response::State { preedit, .. } = reply else {
        panic!("Caps + Shift + A 應回 State，得到 {reply:?}");
    };
    assert_eq!(preedit, "a", "Caps + Shift 要依系統反轉成小寫");
    assert_eq!(commit(&mut session), committed_reply("a"));
}

#[test]
fn engine_converts_japanese_with_data() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut session = engine(&root).session();
    press(&mut session, "nihongo");
    let snapshot = state(&mut session);
    let Response::State {
        preedit,
        candidates,
        ..
    } = snapshot
    else {
        panic!("應收到 State，得到 {snapshot:?}");
    };
    assert!(!preedit.is_empty(), "日文組字不該是空的");
    assert!(
        candidates.first().is_some_and(|text| !text.is_empty()),
        "日文首選不該是空的：{candidates:?}"
    );
}

/// 日文逐鍵預覽的端到端驗證：用真實引擎與 ja pack 送 `watashi` 七個鍵，
/// 每個回應都要比上一鍵更進一步；未完成的羅馬字必須留在 preedit 尾巴。
#[test]
fn japanese_live_preview_advances_on_every_key() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut session = engine_ja(&root).session();
    let mut seen = Vec::new();
    for ch in "watashi".chars() {
        let reply = session.key(Key::char(ch, false));
        let Response::State { preedit, .. } = reply else {
            panic!("按鍵 {ch:?} 應回 State，得到 {reply:?}");
        };
        assert!(!preedit.is_empty(), "按鍵 {ch:?} 的 preedit 不該是空的");
        seen.push((ch, preedit));
    }
    for pair in seen.windows(2) {
        assert_ne!(
            pair[0].1, pair[1].1,
            "按鍵 {:?} → {:?} 沒有進展：{:?}",
            pair[0].0, pair[1].0, seen
        );
    }
    assert!(
        seen.iter()
            .any(|(_, preedit)| preedit.chars().any(|ch| ch.is_ascii_lowercase())),
        "逐鍵預覽要看到尚未完成的羅馬字：{seen:?}"
    );
    assert_ne!(
        seen.last().map(|(_, preedit)| preedit.as_str()),
        Some("watashi"),
        "最後一鍵應已進入轉換，而不是原樣羅馬字：{seen:?}"
    );
}

/// 實機疊字回歸：`watashi` → F6 → `a` → Tab → Enter 不得把「わたし」接兩次。
#[test]
fn japanese_tab_enter_does_not_duplicate_prefix() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut session = engine_ja(&root).session();
    let mut preedits = Vec::new();
    for ch in "watashi".chars() {
        let reply = session.key(Key::char(ch, false));
        let Response::State { preedit, .. } = reply else {
            panic!("按鍵 {ch:?} 應回 State，得到 {reply:?}");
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
            panic!("{label} 應回 State，得到 {reply:?}");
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
        "每個中間 preedit 都要逐鍵前進，Tab 不能疊字"
    );
    for preedit in &preedits {
        assert!(
            !preedit.contains("わたしわたし"),
            "preedit 疊字：{preedit:?}；序列={preedits:?}"
        );
    }
    let reply = session.key(Key::new(KeyCode::Enter, None, false));
    assert_eq!(
        reply,
        committed_reply("わたしあ"),
        "Enter 應送出一次わたしあ；preedits={preedits:?}"
    );
}

/// 真實資料的游標回歸：`ji3`、`ji394su3`、日文 `watashi` 的左移、右移與
/// Backspace 都要落在 rune 邊界，而且不能把游標推到看不見的位置。
#[test]
fn cursor_arrows_and_backspace_on_real_data() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut session = engine(&root).session();
    for phrase in ["ji3", "ji394su3", "watashi"] {
        for ch in phrase.chars() {
            let reply = send_key(&mut session, Key::char(ch, false));
            assert!(
                matches!(reply, Response::State { .. }),
                "{phrase:?} 的按鍵 {ch:?} 應回 State，得到 {reply:?}"
            );
        }
        let snapshot = state(&mut session);
        let Response::State {
            preedit: typed,
            cursor_rune: typed_cursor,
            ..
        } = snapshot
        else {
            panic!("{phrase:?} 應收到 State，得到 {snapshot:?}");
        };
        let typed_runes = typed.chars().count();
        assert!(!typed.is_empty(), "{phrase:?} 組字不該是空的");
        assert!(
            typed_cursor <= typed_runes,
            "{phrase:?} 游標 {typed_cursor} 超出 rune 數 {typed_runes}：{typed:?}"
        );

        let left = send_key(&mut session, Key::new(KeyCode::ArrowLeft, None, false));
        let Response::State {
            preedit: left_text,
            cursor_rune: left_cursor,
            ..
        } = left
        else {
            panic!("{phrase:?} 左移應回 State");
        };
        assert_eq!(left_text, typed, "{phrase:?} 左移不改組字");
        assert_eq!(
            left_cursor,
            typed_cursor.saturating_sub(1),
            "{phrase:?} 左移一格"
        );

        let right = send_key(&mut session, Key::new(KeyCode::ArrowRight, None, false));
        let Response::State {
            preedit: right_text,
            cursor_rune: right_cursor,
            ..
        } = right
        else {
            panic!("{phrase:?} 右移應回 State");
        };
        assert_eq!(right_text, typed, "{phrase:?} 右移不改組字");
        assert_eq!(
            right_cursor,
            (left_cursor + 1).min(typed_runes),
            "{phrase:?} 右移回到原位移"
        );

        let back = send_key(&mut session, Key::new(KeyCode::Backspace, None, false));
        let Response::State {
            preedit: back_text,
            cursor_rune: back_cursor,
            ..
        } = back
        else {
            panic!("{phrase:?} Backspace 應回 State");
        };
        // 結尾 Backspace 刪游標左邊一個可見字元；私 對應 わたし 三個單位，
        // 一次刪完後組字清空。
        let (want_text, want_cursor) = match phrase {
            "ji3" => (String::new(), 0),
            "ji394su3" => ("我愛".to_string(), 2),
            "watashi" => (String::new(), 0),
            _ => unreachable!("未定義的測試字串"),
        };
        assert_eq!(back_text, want_text, "{phrase:?} Backspace 後組字");
        assert_eq!(back_cursor, want_cursor, "{phrase:?} Backspace 後游標");
        let _ = send_key(&mut session, Key::new(KeyCode::Escape, None, false));
    }
}

/// 多音節結尾 Backspace 後游標要停在新的結尾，而不是退回舊的音節格。
///
/// 這是本次修正的行為：base 在 `ji394su3` 按 Backspace 後游標是 1，
/// 新實作是 2；接著按 Delete 應該是 no-op，不會再刪掉「愛」。
#[test]
fn backspace_at_end_then_delete_stays() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let mut session = engine(&root).session();
    for (phrase, want_text, want_cursor) in [("ji394su3", "我愛", 2), ("ji3su3", "我", 1)] {
        for ch in phrase.chars() {
            let _ = send_key(&mut session, Key::char(ch, false));
        }
        let back = send_key(&mut session, Key::new(KeyCode::Backspace, None, false));
        let Response::State {
            preedit,
            cursor_rune,
            ..
        } = back
        else {
            panic!("{phrase:?} Backspace 應回 State");
        };
        assert_eq!(preedit, want_text, "{phrase:?} Backspace 後組字");
        assert_eq!(cursor_rune, want_cursor, "{phrase:?} Backspace 後游標");

        let delete = send_key(&mut session, Key::new(KeyCode::Delete, None, false));
        let Response::State {
            preedit: after_delete,
            cursor_rune: after_cursor,
            ..
        } = delete
        else {
            panic!("{phrase:?} Delete 應回 State");
        };
        assert_eq!(after_delete, want_text, "{phrase:?} 結尾 Delete 應 no-op");
        assert_eq!(after_cursor, want_cursor, "{phrase:?} 結尾 Delete 不改游標");
        let _ = send_key(&mut session, Key::new(KeyCode::Escape, None, false));
    }
}

#[test]
fn missing_data_directory_reports_path() {
    let output = Command::new(env!("CARGO_BIN_EXE_jc-engine"))
        .args(["--data", "/no/such/jc-engine-data"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .expect("啟動 jc-engine");
    assert!(!output.status.success(), "缺資料時應該啟動失敗");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("/no/such/jc-engine-data"),
        "錯誤訊息要指出路徑：{stderr}"
    );
}

#[test]
fn missing_data_flag_and_environment_fails() {
    let output = Command::new(env!("CARGO_BIN_EXE_jc-engine"))
        .env_remove("JC_DATA")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .expect("啟動 jc-engine");
    assert!(!output.status.success(), "沒給資料來源應啟動失敗");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--data") && stderr.contains("JC_DATA"),
        "錯誤訊息要說明 --data 與 JC_DATA：{stderr}"
    );
}
