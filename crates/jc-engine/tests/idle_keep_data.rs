//! Idle 不得清空組字，組字中的 Enter 不得被放行。
//!
//! 使用者的實際設定是 `ja_conversion: live`、`ja_neural_mode: auto`；過去
//! 只用 `--neural off` 對照，重現不了停頓重繪很慢／失敗的情況。這裡兩組
//! 都跑，neural off 的行為也要維持。
//!
//! 需要 `JC_TESTDATA`（預設 `/mnt/work/jc/jc-ime-data`）；資料不存在時跳過。
//!
//! Table-driven：原本 11 個測試函式合併成一個；子行程由共用 harness 常駐，
//! `--neural on` 與 `--neural off` 各啟動一次。案例依 `neural` 分組（on 在前、
//! off 在後），每個案例開自己的 session、結束 `Close`。失敗訊息一律帶案例名
//! （`case {name}`）。

mod support;

use std::path::Path;
use std::sync::OnceLock;

use support::engine::{EngineConfig, EngineHandle, Session};

use jc_core::{Key, KeyCode};
use jc_proto::Response;

static ENGINE_ON: OnceLock<EngineHandle> = OnceLock::new();
static ENGINE_OFF: OnceLock<EngineHandle> = OnceLock::new();

/// `--neural on` 的常駐引擎。
fn engine_on(root: &Path) -> &'static EngineHandle {
    ENGINE_ON.get_or_init(|| {
        EngineHandle::spawn(
            &EngineConfig::data(root)
                .with_neural("on")
                .with_tag("neural-on"),
        )
    })
}

/// `--neural off` 的常駐引擎。
fn engine_off(root: &Path) -> &'static EngineHandle {
    ENGINE_OFF.get_or_init(|| {
        EngineHandle::spawn(
            &EngineConfig::data(root)
                .with_neural("off")
                .with_tag("neural-off"),
        )
    })
}

/// 依 `neural` 參數選引擎；參數化案例用。
fn engine_for(neural: &str, root: &Path) -> &'static EngineHandle {
    match neural {
        "on" => engine_on(root),
        "off" => engine_off(root),
        other => panic!("neural 只接受 on 或 off，收到 {other}"),
    }
}

fn type_keys(session: &mut Session, text: &str, case: &Case) {
    for ch in text.chars() {
        let reply = session.key(Key::char(ch, false));
        assert!(
            matches!(reply, Response::State { .. }),
            "case {}: 按鍵 {ch:?} 要回 State：{reply:?}",
            case.name
        );
    }
}

fn type_text(session: &mut Session, text: &str, case: &Case) -> String {
    let mut preedit = String::new();
    for ch in text.chars() {
        let (now, _) = state(session.key(Key::char(ch, false)), case);
        preedit = now;
    }
    preedit
}

fn key(session: &mut Session, code: KeyCode) -> Response {
    session.press(code)
}

fn idle(session: &mut Session) -> Response {
    session.idle()
}

fn state(reply: Response, case: &Case) -> (String, Option<bool>) {
    let Response::State {
        preedit, handled, ..
    } = reply
    else {
        panic!("case {}: 應收到 State，得到 {reply:?}", case.name);
    };
    (preedit, handled)
}

/// 一個案例：名稱＋所屬 neural 設定＋在獨立 session 上跑的動作。
///
/// 失敗訊息一律帶 `name`；需要區分 on／off 的訊息同時帶 `neural`。
struct Case {
    name: &'static str,
    /// `--neural on|off`：這個案例跑在哪個常駐引擎。
    neural: &'static str,
    run: fn(&mut Session, &Case),
}

/// 全部案例：依 `neural` 分組（on 在前、off 在後），各案例獨立 session。
const CASES: &[Case] = &[
    Case {
        name: "idle_keeps_composition_neural_on",
        neural: "on",
        run: kyouhaii_idle_keeps_composition,
    },
    Case {
        name: "idle_keeps_composition_after_select",
        neural: "on",
        run: idle_keeps_composition_after_select,
    },
    Case {
        name: "enter_with_composition_is_handled",
        neural: "on",
        run: enter_with_composition_is_handled,
    },
    Case {
        name: "paused_idle_keeps_sentence_neural_on",
        neural: "on",
        run: paused_idle_keeps_sentence,
    },
    Case {
        name: "restore_keeps_japanese_lane",
        neural: "on",
        run: restore_keeps_japanese_lane,
    },
    Case {
        name: "restore_keeps_mixed_literal_ascii",
        neural: "on",
        run: restore_keeps_mixed_literal_ascii,
    },
    Case {
        name: "restore_mixed_tone_and_space_are_literal",
        neural: "on",
        run: restore_mixed_tone_and_space_are_literal,
    },
    Case {
        name: "restore_legacy_japanese_field_keeps_ja_lane",
        neural: "on",
        run: restore_legacy_japanese_field_keeps_ja_lane,
    },
    Case {
        name: "restore_keeps_english_lane",
        neural: "on",
        run: restore_keeps_english_lane,
    },
    Case {
        name: "idle_keeps_composition_neural_off",
        neural: "off",
        run: kyouhaii_idle_keeps_composition,
    },
    Case {
        name: "paused_idle_keeps_sentence_neural_off",
        neural: "off",
        run: paused_idle_keeps_sentence,
    },
];

/// 全部案例：neural on／off 各一個常駐引擎，案例之間以獨立 session 隔離。
#[test]
fn idle_keep_data_cases() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    for case in CASES {
        let mut session = engine_for(case.neural, &root).session();
        (case.run)(&mut session, case);
    }
}

/// 停頓重繪後，非空組字仍是原本的內容；on／off 兩個案例共用，成敗訊息帶
/// 各自的 neural 設定。
fn kyouhaii_idle_keeps_composition(session: &mut Session, case: &Case) {
    type_keys(session, "kyouhaii", case);
    let (preedit, _) = state(idle(session), case);
    assert_eq!(
        preedit, "今日はいい",
        "case {}: neural {} 的 idle 不得清空組字",
        case.name, case.neural
    );
}

/// 選字後再輸入かな，停頓不得清空整段組字。
fn idle_keeps_composition_after_select(session: &mut Session, case: &Case) {
    type_keys(session, "watashi", case);
    // ↓↓↓ 走到「わたし」候選，Enter 套用並關窗。
    for _ in 0..3 {
        assert!(
            matches!(key(session, KeyCode::Down), Response::State { .. }),
            "case {}",
            case.name
        );
    }
    let (selected, _) = state(key(session, KeyCode::Enter), case);
    assert_eq!(selected, "わたし", "case {}: 選字後畫面", case.name);
    type_keys(session, "kana", case);
    let (preedit, _) = state(idle(session), case);
    assert_eq!(
        preedit, "わたしかな",
        "case {}: 選字後的 idle 不得清空組字",
        case.name
    );
}

/// 組字中的 Enter 必須有處理：第一次是提交，開著候選窗時是 handled=true。
fn enter_with_composition_is_handled(session: &mut Session, case: &Case) {
    // 沒有候選窗：Enter 提交整段，回 Committed 而不是 State handled=false。
    type_keys(session, "kyouhaii", case);
    let reply = key(session, KeyCode::Enter);
    match reply {
        Response::Committed { text, .. } => assert_eq!(text, "今日はいい", "case {}", case.name),
        Response::State { handled, .. } => {
            assert_eq!(
                handled,
                Some(true),
                "case {}: Enter 要明確標成已處理",
                case.name
            )
        }
        other => panic!(
            "case {}: Enter 應提交或標成已處理，得到 {other:?}",
            case.name
        ),
    }

    // 候選窗開著：Enter 只套用候選，組字還在，必須 handled=true。
    type_keys(session, "kyouhaii", case);
    assert!(
        matches!(key(session, KeyCode::Down), Response::State { .. }),
        "case {}",
        case.name
    );
    let (preedit, handled) = state(key(session, KeyCode::Enter), case);
    assert_eq!(
        handled,
        Some(true),
        "case {}: 候選窗開著時 Enter 不得放行",
        case.name
    );
    assert!(
        !preedit.is_empty(),
        "case {}: Enter 後組字要留著：{preedit:?}",
        case.name
    );
}

/// `t`、`e` 之後各插入一次停頓重繪：整句仍接得起來，不被切段。
///
/// on／off 兩個案例共用，成敗訊息帶各自的 neural 設定。
fn paused_idle_keeps_sentence(session: &mut Session, case: &Case) {
    let mut preedit = String::new();
    for ch in "kyouhaiitenki".chars() {
        let (now, _) = state(session.key(Key::char(ch, false)), case);
        preedit = now;
        if matches!(ch, 't' | 'e') {
            let (after_idle, _) = state(idle(session), case);
            assert!(
                after_idle.contains("今日はいい"),
                "case {}: neural {}：停頓後不得切掉前面的 {preedit:?}，得到 {after_idle:?}",
                case.name,
                case.neural
            );
            assert!(
                !after_idle.contains('ㄜ'),
                "case {}: neural {}：停頓後不得退回注音：{after_idle:?}",
                case.name,
                case.neural
            );
            preedit = after_idle;
        }
    }
    assert!(
        preedit.contains("今日は") && preedit.contains("天気") && !preedit.contains('ㄜ'),
        "case {}: neural {}：整句要接得起來：{preedit:?}",
        case.name,
        case.neural
    );
    match key(session, KeyCode::Enter) {
        Response::Committed { text, .. } => assert!(
            text.contains("今日は") && text.contains("天気"),
            "case {}: neural {}：Enter 要送出完整句子：{text:?}",
            case.name,
            case.neural
        ),
        Response::State { handled, .. } => {
            assert_eq!(
                handled,
                Some(true),
                "case {}: 組字中的 Enter 要標成已處理",
                case.name
            )
        }
        other => panic!(
            "case {}: Enter 應提交或標成已處理，得到 {other:?}",
            case.name
        ),
    }
}

/// 重連後用 restore 重建：preedit 保留，ja lane 仍回日文而不是注音。
fn restore_keeps_japanese_lane(session: &mut Session, case: &Case) {
    let reply = session.restore("今日はいい", "ja", None);
    let (preedit, _) = state(reply, case);
    assert_eq!(
        preedit, "今日はいい",
        "case {}: restore 要保留畫面",
        case.name
    );

    let preedit = type_text(session, "ka", case);
    assert_eq!(
        preedit, "今日はいいか",
        "case {}: ja lane 要接上，不是 ㄜ",
        case.name
    );

    // 空白 session 重來一次：不帶 ja lane 時 k 仍是注音，證明上面不是巧合。
    let reply = session.restore("", "zh", None);
    let (preedit, _) = state(reply, case);
    assert!(preedit.is_empty(), "case {}", case.name);
    let preedit = type_text(session, "k", case);
    assert_eq!(
        preedit, "ㄜ",
        "case {}: 沒有 ja lane 時回到預設注音",
        case.name
    );
}

/// mixed lane 的 CJK＋ASCII preedit 要原樣保留，後續 ASCII 也接字面。
fn restore_keeps_mixed_literal_ascii(session: &mut Session, case: &Case) {
    for (preedit, ch, expected) in [("你k", "a", "你ka"), ("a你b", "k", "a你bk")] {
        let reply = session.restore(preedit, "mixed", None);
        let (restored, _) = state(reply, case);
        assert_eq!(restored, preedit, "case {}: restore 不得改字", case.name);
        let typed = type_text(session, ch, case);
        assert_eq!(
            typed, expected,
            "case {}: restore 後的 ASCII 要接字面",
            case.name
        );
    }

    let reply = session.restore("今日はいいk", "mixed", None);
    let (restored, _) = state(reply, case);
    assert_eq!(
        restored, "今日はいいk",
        "case {}: 日文加 ASCII 尾巴不得被重解",
        case.name
    );
}

/// mixed restore 之後的聲調鍵與空白要照字面處理，不能跑到最前面。
fn restore_mixed_tone_and_space_are_literal(session: &mut Session, case: &Case) {
    let restore = |session: &mut Session| {
        let reply = session.restore("你k", "mixed", None);
        let (preedit, _) = state(reply, case);
        assert_eq!(preedit, "你k", "case {}", case.name);
    };

    restore(session);
    let typed = type_text(session, "3", case);
    assert_eq!(
        typed, "你k3",
        "case {}: 聲調鍵要接字面，不能變前綴",
        case.name
    );
    restore(session);
    let typed = type_text(session, "ji3", case);
    assert_eq!(
        typed, "你kji3",
        "case {}: 字母與聲調鍵都要接字面",
        case.name
    );

    restore(session);
    let reply = key(session, KeyCode::Space);
    let Response::Committed { text, .. } = reply else {
        panic!("case {}: 空白要結束組字並提交，得到 {reply:?}", case.name);
    };
    assert_eq!(text, "你k", "case {}: 提交不得含前導空白", case.name);
}

/// 舊外殼只送 `japanese: true` 時要當成 ja lane，日文才不會掉回注音。
fn restore_legacy_japanese_field_keeps_ja_lane(session: &mut Session, case: &Case) {
    let reply = session.send_raw(&serde_json::json!({
        "op": "restore",
        "preedit": "今日はいい",
        "japanese": true,
    }));
    let (preedit, _) = state(reply, case);
    assert_eq!(preedit, "今日はいい", "case {}", case.name);
    let preedit = type_text(session, "ka", case);
    assert_eq!(
        preedit, "今日はいいか",
        "case {}: 舊 japanese=true 要映射成 ja lane",
        case.name
    );
}

/// 英文 preedit restore 後要繼續英文字面，不能掉進注音 lane。
fn restore_keeps_english_lane(session: &mut Session, case: &Case) {
    let reply = session.restore("hello", "en", None);
    let (preedit, _) = state(reply, case);
    assert_eq!(
        preedit, "hello",
        "case {}: restore 要保留英文畫面",
        case.name
    );
    let preedit = type_text(session, "k", case);
    assert_eq!(
        preedit, "hellok",
        "case {}: 英文 lane 要接英文字面，不是 helloㄜ",
        case.name
    );
}
