//! I-1…I-8 的跨語言 regression（`docs/core-invariants.md` §6）。
//!
//! 編號以 `docs/core-invariants.md` §6 為準：
//!
//! ```text
//! I-1 游標只由 core 改，且永遠是插入點
//! I-2 Unit 不可變；apply 是 delete + insert
//! I-3 keys 全程保留；不存在沒有 raw 的狀態
//! I-4 User unit 不被 auto 覆蓋
//! I-5 segments 覆蓋整段 preedit
//! I-6 State 一定帶 committed 與明確 handled
//! I-7 候選範圍由 core 決定為 cursor..end()
//! I-8 記憶的 key 是 reading + context
//! ```
//!
//! 全部走真正的 `ht-engine` 路徑，但分成兩條：
//!
//! - I-1／I-2／I-4／I-5／I-6／I-7 用 `ht-engine` 子行程（TSF 外殼的等價路徑）：
//!   `Hello` 握手後逐鍵 `Key`、`Snapshot` 取狀態、`Select` 回 `Committed`；每個案例
//!   開自己的 session、結束 `Close`，不共用 session。
//! - I-3（keys 全程保留）與 I-8（記憶）要讀 `Session::units` 與 `Session::personal`，
//!   協定的 `State` 不帶這些欄位；改用同一份引擎資料的 in-process 路徑
//!   （`load_engine_data` → `EngineData::session_config(Mode::Mixed)` → 逐鍵
//!   `Session::press`），資料只載入一次、案例間不共用 session。
//!
//! 失敗訊息一律帶案例名（`case {name}`）。
//!
//! 需要 `HT_TESTDATA`（引擎要載入注音詞典、LM 與日文 pack）；資料不存在時跳過，
//! `HT_REQUIRE_DATA=1` 會直接失敗。
//!
//! 範圍備註：
//!
//! - I-7 的「游標移到最前」案例（`ji3su3 <left>×4` 候選含 我妳／我你／你／妳）在
//!   main 上尚未成立：游標移動後未開窗清單不重建、範圍 nbest 不出現單音節候選。
//!   該案例由 cand-cursor 任務的 `crates/ht-core/tests/cand_cursor.rs` 覆蓋，這裡
//!   不重寫，只驗證 main 上成立的部分（游標在結尾時候選只涵蓋游標音節）。

mod support;

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::OnceLock;

use support::engine::{EngineConfig, EngineHandle, Session};

use ht_core::personal::{LanguageId, PersonalStore};
use ht_core::session::Session as CoreSession;
use ht_core::{Key, KeyCode, Mode};
use ht_engine::loader::EngineData;
use ht_proto::Response;

static ENGINE: OnceLock<EngineHandle> = OnceLock::new();

/// 預設資料設定的常駐引擎；整個 test binary 只啟動一次。
fn engine(root: &Path) -> &'static EngineHandle {
    ENGINE.get_or_init(|| EngineHandle::spawn(&EngineConfig::data(root)))
}

fn data() -> Option<std::path::PathBuf> {
    ht_testdata::root()
}

/// 一個案例：名稱＋在獨立 session 上跑的動作。失敗訊息一律帶 `name`。
struct Case {
    name: &'static str,
    run: fn(&mut Session, &Case),
}

/// 斷言要用的欄位，從 `Response::State` 一次取出。
struct View {
    committed: String,
    preedit: String,
    cursor_rune: usize,
    /// 引擎是否明確吃掉這次請求；新引擎的每個 State 都必須填值。
    handled: Option<bool>,
    candidates: Vec<String>,
    /// 每個片段的 (start, end, mode)，rune 位移、依序。
    segments: Vec<(usize, usize, String)>,
}

fn view(response: Response, case: &Case) -> View {
    match response {
        Response::State {
            committed,
            preedit,
            cursor_rune,
            handled,
            candidates,
            segments,
            ..
        } => View {
            committed,
            preedit,
            cursor_rune,
            handled,
            candidates,
            segments: segments
                .into_iter()
                .map(|segment| (segment.start, segment.end, segment.mode))
                .collect(),
        },
        other => panic!("case {}: 預期 State，得到 {other:?}", case.name),
    }
}

/// 逐字輸入；回傳最後一鍵的狀態。
fn type_text(session: &mut Session, text: &str, case: &Case) -> View {
    let mut last = None;
    for ch in text.chars() {
        let reply = session.key(Key::char(ch, false));
        last = Some(view(reply, case));
    }
    last.expect("type_text 需要至少一個字元")
}

fn press(session: &mut Session, code: KeyCode) -> Response {
    session.press(code)
}

fn select(session: &mut Session, index: usize) -> Response {
    session.select(index)
}

/// `Committed` 的回應：送出的文字與 commit 後的完整 post_state。
fn expect_committed(response: Response, case: &Case) -> (String, Option<Box<Response>>) {
    match response {
        Response::Committed { text, post_state } => (text, post_state),
        other => panic!("case {}: 預期 Committed，得到 {other:?}", case.name),
    }
}

/// post_state 一定要存在；外殼不得自己從舊畫面推導。
fn post_state(response: Option<Box<Response>>, case: &Case) -> View {
    let Some(post) = response else {
        panic!("case {}: Committed 一定要帶 post_state", case.name);
    };
    view(*post, case)
}

/// 片段必須依序覆蓋整段 preedit：從 0 開始、相鄰、無零寬、接到結尾；
/// 每段字串串起來等於完整 preedit。
fn assert_segments_cover(view: &View, case: &Case) {
    let preedit = view.preedit.as_str();
    let runes = preedit.chars().count();
    let chars: Vec<char> = preedit.chars().collect();
    let mut at = 0;
    for &(start, end, _) in &view.segments {
        assert!(
            start < end,
            "case {}: 出現零寬片段 ({start},{end})：preedit={preedit:?} segments={:?}",
            case.name,
            view.segments
        );
        assert_eq!(
            start, at,
            "case {}: 片段沒有接續覆蓋：preedit={preedit:?} segments={:?}",
            case.name, view.segments
        );
        at = end;
    }
    assert_eq!(
        at, runes,
        "case {}: 片段未覆蓋整段 preedit：preedit={preedit:?} segments={:?}",
        case.name, view.segments
    );
    let joined: String = view
        .segments
        .iter()
        .map(|&(start, end, _)| chars[start..end].iter().collect::<String>())
        .collect();
    assert_eq!(
        joined, preedit,
        "case {}: 片段串接要等於 preedit",
        case.name
    );
}

fn assert_has_mode(view: &View, mode: &str, what: &str, case: &Case) {
    assert!(
        view.segments
            .iter()
            .any(|(_, _, segment_mode)| segment_mode == mode),
        "case {}: {what}要有 {mode} 片段：{:?}",
        case.name,
        view.segments
    );
}

/// 由候選字面找索引；找不到直接失敗。候選順序由 core 決定，
/// 案例不背死數字，也避免清單變動時選錯字。
fn candidate_index(view: &View, surface: &str, case: &Case) -> usize {
    view.candidates
        .iter()
        .position(|candidate| candidate == surface)
        .unwrap_or_else(|| {
            panic!(
                "case {}: 候選清單缺少 {surface}：{:?}",
                case.name, view.candidates
            )
        })
}

/// segments 的 (start, end) 必須恰好等於預期清單：數量、順序相同，
/// 沒有多留的舊片段，也沒有缺漏。
fn assert_segments_exact(view: &View, ranges: &[(usize, usize)], case: &Case) {
    let actual: Vec<(usize, usize)> = view
        .segments
        .iter()
        .map(|&(start, end, _)| (start, end))
        .collect();
    let want: Vec<(usize, usize)> = ranges.to_vec();
    assert_eq!(
        actual, want,
        "case {}: segments 要恰好是 {want:?}（不能有殘留舊片段）：preedit={:?}",
        case.name, view.preedit
    );
}

// ---------------------------------------------------------------- I-1

/// 游標是插入點：字面插在游標，不是接尾端；游標停在插入內容之後。
fn i1_literal_at_cursor(session: &mut Session, case: &Case) {
    let v = view(session.literal("我"), case);
    assert_eq!(v.preedit, "我", "case {}", case.name);

    let v = view(press(session, KeyCode::ArrowLeft), case);
    assert_eq!(v.cursor_rune, 0, "case {}: 游標在「我」前面", case.name);

    let v = view(session.literal("a"), case);
    assert_eq!(
        v.preedit, "a我",
        "case {}: 字面要插在游標，不是尾巴",
        case.name
    );
    assert_eq!(v.cursor_rune, 1, "case {}: 游標停在 a 之後", case.name);
}

/// 游標是插入點：多位數 ASCII 全插在游標，不是接在「我」後面。
fn i1_ascii_at_cursor(session: &mut Session, case: &Case) {
    view(session.literal("我"), case);
    view(press(session, KeyCode::ArrowLeft), case);
    let v = type_text(session, "12345", case);
    assert_eq!(
        v.preedit, "12345我",
        "case {}: ASCII 要插在游標，不是尾巴",
        case.name
    );
    assert_eq!(v.cursor_rune, 5, "case {}: 游標停在 12345 之後", case.name);
}

/// 游標是插入點（注音 lane）：字面插在未完成注音之前，不是尾巴。
fn i1_bopomofo_at_cursor(session: &mut Session, case: &Case) {
    let v = type_text(session, "n", case);
    assert_eq!(v.preedit, "ㄙ", "case {}: n 打出未完成注音", case.name);

    let v = view(press(session, KeyCode::ArrowLeft), case);
    assert_eq!(v.cursor_rune, 0, "case {}: 游標在注音符號前面", case.name);

    let v = view(session.literal("a"), case);
    assert_eq!(
        v.preedit, "aㄙ",
        "case {}: 字面要插在游標，不是尾巴",
        case.name
    );
    assert_eq!(v.cursor_rune, 1, "case {}: 游標停在 a 之後", case.name);
}

/// 游標是插入點（日文 lane）：字面插在かな之前，不是尾巴。
fn i1_kana_at_cursor(session: &mut Session, case: &Case) {
    let v = type_text(session, "wa", case);
    if v.preedit != "わ" {
        ht_testdata::report_missing("缺少日文資料，略過かな游標插入測試");
        return;
    }

    let v = view(press(session, KeyCode::ArrowLeft), case);
    assert_eq!(v.cursor_rune, 0, "case {}: 游標在かな前面", case.name);

    let v = view(session.literal("a"), case);
    assert_eq!(
        v.preedit, "aわ",
        "case {}: 字面要插在游標，不是尾巴",
        case.name
    );
    assert_eq!(v.cursor_rune, 1, "case {}: 游標停在 a 之後", case.name);
}

/// 游標是插入點：回到結尾後照舊插在結尾。
fn i1_return_to_end(session: &mut Session, case: &Case) {
    view(session.literal("我"), case);
    view(press(session, KeyCode::ArrowLeft), case);
    view(press(session, KeyCode::ArrowRight), case);
    let v = view(session.literal("a"), case);
    assert_eq!(
        v.preedit, "我a",
        "case {}: 游標在結尾時字面接尾端",
        case.name
    );
    assert_eq!(v.cursor_rune, 2, "case {}: 游標停在 a 之後", case.name);
}

const CASES_I1: &[Case] = &[
    Case {
        name: "literal_at_cursor",
        run: i1_literal_at_cursor,
    },
    Case {
        name: "ascii_at_cursor",
        run: i1_ascii_at_cursor,
    },
    Case {
        name: "bopomofo_at_cursor",
        run: i1_bopomofo_at_cursor,
    },
    Case {
        name: "kana_at_cursor",
        run: i1_kana_at_cursor,
    },
    Case {
        name: "return_to_end_then_insert",
        run: i1_return_to_end,
    },
];

// ---------------------------------------------------------------- I-5

/// segments 覆蓋整段 preedit：未完成注音也要有片段（舊碼的 segments 是空）。
fn i5_pending_bopomofo(session: &mut Session, case: &Case) {
    let v = type_text(session, "n", case);
    assert_eq!(v.preedit, "ㄙ", "case {}", case.name);
    assert_segments_cover(&v, case);
    assert!(
        !v.segments.is_empty(),
        "case {}: 未完成注音要有片段，舊碼這裡是空：{:?}",
        case.name,
        v.segments
    );
    assert_has_mode(&v, "zhuyin", "未完成注音", case);
}

/// segments 覆蓋整段 preedit：日文轉換後接英文字面，串接等於完整 preedit。
fn i5_ja_then_latin(session: &mut Session, case: &Case) {
    let v = type_text(session, "watashi", case);
    if v.preedit != "私" {
        ht_testdata::report_missing("缺少日文資料，略過日文＋字面覆蓋測試");
        return;
    }
    let v = type_text(session, "xy", case);
    assert_eq!(
        v.preedit, "私xy",
        "case {}: 日文轉換後接英文字面",
        case.name
    );
    assert_segments_cover(&v, case);
    assert_has_mode(&v, "japanese", "私", case);
    assert_has_mode(&v, "english", "xy", case);
}

/// segments 覆蓋整段 preedit：注音後的尾端空白有片段。
fn i5_trailing_space(session: &mut Session, case: &Case) {
    let v = type_text(session, "su3", case);
    assert_eq!(v.preedit, "你", "case {}", case.name);

    let v = view(press(session, KeyCode::Space), case);
    assert_eq!(
        v.preedit, "你 ",
        "case {}: 尾端空白要留在 preedit",
        case.name
    );
    assert_segments_cover(&v, case);
    assert!(
        v.segments
            .iter()
            .any(|&(start, end, _)| start == 1 && end == 2),
        "case {}: 尾端空白要有片段：{:?}",
        case.name,
        v.segments
    );
}

/// segments 覆蓋整段 preedit：英文與注音混打，兩種語言都有片段。
fn i5_english_and_zh(session: &mut Session, case: &Case) {
    let v = type_text(session, "hello", case);
    assert_eq!(v.preedit, "hello", "case {}", case.name);
    let v = type_text(session, "su3", case);
    assert_eq!(v.preedit, "hello你", "case {}: 混打照鍵序顯示", case.name);
    assert_segments_cover(&v, case);
    assert_has_mode(&v, "english", "hello", case);
    assert_has_mode(&v, "zhuyin", "你", case);
}

const CASES_I5: &[Case] = &[
    Case {
        name: "pending_bopomofo_has_segments",
        run: i5_pending_bopomofo,
    },
    Case {
        name: "ja_then_latin_cover",
        run: i5_ja_then_latin,
    },
    Case {
        name: "trailing_space_has_segment",
        run: i5_trailing_space,
    },
    Case {
        name: "english_and_zh_cover",
        run: i5_english_and_zh,
    },
];

// ---------------------------------------------------------------- I-6

/// State 一定帶 committed 與明確 handled：局部選字回 `Committed`，
/// post_state 完整（committed、preedit、handled 都是明確值）。
fn i6_committed_post_state(session: &mut Session, case: &Case) {
    type_text(session, ";528", case);
    let v = view(press(session, KeyCode::Space), case);
    assert_eq!(
        v.preedit, ";ㄓ搭",
        "case {}: 空白後完成音節自動轉換",
        case.name
    );
    assert_eq!(
        v.candidates.get(2).map(String::as_str),
        Some("躂"),
        "case {}: 第三項要是躂：{:?}",
        case.name,
        v.candidates
    );

    let (text, post) = expect_committed(select(session, 2), case);
    assert_eq!(text, "躂", "case {}: 只送出被選的音節", case.name);
    let v = post_state(post, case);
    assert_eq!(
        v.committed, "躂",
        "case {}: post_state 要帶送出的文字",
        case.name
    );
    assert_eq!(
        v.preedit, ";ㄓ",
        "case {}: 其他已完成的組字留在 preedit，不能被一起送出",
        case.name
    );
    assert_eq!(
        v.handled,
        Some(true),
        "case {}: post_state 要明確標成 handled",
        case.name
    );
}

/// State 一定帶 committed 與明確 handled：局部選字後下一個按鍵建立新組字，
/// 不被待提交結果吃掉，且明確標成 handled。
fn i6_key_after_partial_select(session: &mut Session, case: &Case) {
    type_text(session, ";528", case);
    view(press(session, KeyCode::Space), case);
    expect_committed(select(session, 2), case);

    let v = view(session.key(Key::char('9', false)), case);
    assert_eq!(v.committed, "", "case {}: 一般按鍵沒有送出文字", case.name);
    assert_eq!(
        v.preedit, ";ㄓㄞ",
        "case {}: 9 要接在新的注音組字，不被吃掉",
        case.name
    );
    assert_eq!(
        v.handled,
        Some(true),
        "case {}: 9 要明確標成 handled",
        case.name
    );
}

/// State 一定帶 committed 與明確 handled：無組字的方向鍵明確交還外殼。
fn i6_arrow_without_composition(session: &mut Session, case: &Case) {
    let v = view(press(session, KeyCode::ArrowLeft), case);
    assert_eq!(v.preedit, "", "case {}: 沒有組字", case.name);
    assert_eq!(v.committed, "", "case {}: 沒有送出文字", case.name);
    assert_eq!(
        v.handled,
        Some(false),
        "case {}: 無組字方向鍵要明確標成 handled=false，外殼才轉送應用程式",
        case.name
    );
}

const CASES_I6: &[Case] = &[
    Case {
        name: "committed_post_state_complete",
        run: i6_committed_post_state,
    },
    Case {
        name: "key_after_partial_select",
        run: i6_key_after_partial_select,
    },
    Case {
        name: "arrow_without_composition_not_handled",
        run: i6_arrow_without_composition,
    },
];

// ---------------------------------------------------------------- I-7

/// 候選範圍由 core 定為游標..組字結尾：游標在結尾時範圍是最後完成的音節，
/// 清單只涵蓋 `su3`，不列涵蓋前面「我」的整段候選；開窗前後一致。
///
/// 「游標移到最前」的案例不在這裡：main 上游標移動後清單不重建，
/// 由 cand-cursor 的 `crates/ht-core/tests/cand_cursor.rs` 覆蓋。
fn i7_candidates_cover_cursor_syllable(session: &mut Session, case: &Case) {
    let v = type_text(session, "ji3su3", case);
    assert_eq!(v.preedit, "我你", "case {}", case.name);
    assert_covers_only_su3(&v.candidates, "未開窗", case);

    let v = view(press(session, KeyCode::Down), case);
    assert_covers_only_su3(&v.candidates, "開窗後", case);
}

/// 清單只涵蓋游標音節（su3）：第一項是游標音節的目前值，有 su3 的其他候選，
/// 沒有任何候選涵蓋前面的「我」。
fn assert_covers_only_su3(candidates: &[String], when: &str, case: &Case) {
    assert!(
        !candidates.is_empty(),
        "case {}: {when}清單不能是空：{:?}",
        case.name,
        candidates
    );
    assert_eq!(
        candidates[0], "你",
        "case {}: {when}第一項是游標所在音節的目前值：{:?}",
        case.name, candidates
    );
    assert!(
        candidates.iter().any(|surface| surface == "妳"),
        "case {}: {when}su3 的候選要在清單裡：{:?}",
        case.name,
        candidates
    );
    assert!(
        candidates.iter().all(|surface| !surface.contains('我')),
        "case {}: {when}候選不能涵蓋前面的我：{:?}",
        case.name,
        candidates
    );
}

/// 候選範圍由 core 決定：選字只送出候選涵蓋的音節，`;ㄓ` 留在 preedit。
fn i7_select_only_candidate_range(session: &mut Session, case: &Case) {
    type_text(session, ";528", case);
    view(press(session, KeyCode::Space), case);
    let (text, post) = expect_committed(select(session, 2), case);
    assert_eq!(text, "躂", "case {}: 只送出被選的音節", case.name);
    let v = post_state(post, case);
    assert_eq!(
        v.preedit, ";ㄓ",
        "case {}: 前面已完成的組字留在 preedit，不能被一起送出",
        case.name
    );
}

const CASES_I7: &[Case] = &[
    Case {
        name: "candidates_cover_cursor_syllable",
        run: i7_candidates_cover_cursor_syllable,
    },
    Case {
        name: "select_only_candidate_range",
        run: i7_select_only_candidate_range,
    },
];

// ---------------------------------------------------------------- I-2

/// apply = delete + insert：未開窗選字只送出（刪除＋插入）候選涵蓋的音節
/// group，前面的「我」留在組字區不動；segments 重算後恰好覆蓋新 preedit，
/// 被刪 group 的舊片段不留下來。
fn i2_select_commits_only_its_group(session: &mut Session, case: &Case) {
    let v = type_text(session, "ji3su3", case);
    assert_eq!(v.preedit, "我你", "case {}", case.name);
    assert_segments_cover(&v, case);

    let index = candidate_index(&v, "你", case);
    let (text, post) = expect_committed(select(session, index), case);
    assert_eq!(text, "你", "case {}: 只送出被選音節的 group", case.name);
    let v = post_state(post, case);
    assert_eq!(
        v.committed, "你",
        "case {}: post_state 要帶送出的文字",
        case.name
    );
    assert_eq!(
        v.preedit, "我",
        "case {}: 只刪掉 su3 那一段，「我」要留在組字區",
        case.name
    );
    assert_segments_cover(&v, case);
    assert_segments_exact(&v, &[(0, 1)], case);
}

/// apply = delete + insert：局部送出後繼續打字建立新組字，
/// segments 恰好是新音節的片段，已刪除 group 沒有殘留舊片段。
fn i2_select_then_type_no_stale_fragments(session: &mut Session, case: &Case) {
    let v = type_text(session, "ji3su3", case);
    let index = candidate_index(&v, "妳", case);
    let (text, post) = expect_committed(select(session, index), case);
    assert_eq!(text, "妳", "case {}: 只送出被選音節", case.name);
    let v = post_state(post, case);
    assert_eq!(
        v.preedit, "我",
        "case {}: 「我」留在組字區，只有 su3 group 被送出",
        case.name
    );
    assert_segments_cover(&v, case);
    assert_segments_exact(&v, &[(0, 1)], case);

    let v = type_text(session, "su3", case);
    assert_eq!(
        v.preedit, "我你",
        "case {}: 繼續打建立新音節，不被待提交結果吃掉",
        case.name
    );
    assert_segments_cover(&v, case);
    assert_segments_exact(&v, &[(0, 1), (1, 2)], case);

    let v = type_text(session, "j", case);
    assert_eq!(v.preedit, "我你ㄨ", "case {}: 未滿音節接在後面", case.name);
    assert_segments_cover(&v, case);
    assert_segments_exact(&v, &[(0, 1), (1, 2), (2, 3)], case);
}

/// apply = delete + insert（P4 groups）：組字含未轉漢字的注音符號（ㄓ）時，
/// 選取已轉音節的候選只刪那個音節的 group；刪除邊界落在 group 邊界，
/// 不會切到符號中間，未轉符號原樣留下。
fn i2_unconverted_syllable_commits_group_boundary(session: &mut Session, case: &Case) {
    let v = type_text(session, ";528", case);
    assert_eq!(
        v.preedit, ";ㄓㄉㄚ",
        "case {}: 打完按鍵都還是注音符號，尚未轉換",
        case.name
    );
    let v = view(press(session, KeyCode::Space), case);
    assert_eq!(
        v.preedit, ";ㄓ搭",
        "case {}: 空白完成可轉音節，ㄓ 留在組字區當未轉符號",
        case.name
    );
    assert_segments_cover(&v, case);

    let index = candidate_index(&v, "躂", case);
    let (text, post) = expect_committed(select(session, index), case);
    assert_eq!(text, "躂", "case {}: 只送出被選音節的 group", case.name);
    let v = post_state(post, case);
    assert_eq!(
        v.preedit, ";ㄓ",
        "case {}: 只刪「搭」這個 group，未轉的 ㄓ 原樣留下，刪除不落在符號中間",
        case.name
    );
    assert_segments_cover(&v, case);
    assert_segments_exact(&v, &[(0, 1), (1, 2)], case);
}

/// apply = delete + insert：連續兩次開窗選字，第二次以第一次的結果為基準
/// （刪的是第一次插入的 group），前一個音節不動，組字持續可用。
fn i2_two_selects_second_uses_first_result(session: &mut Session, case: &Case) {
    let v = type_text(session, "ji3su3", case);
    assert_eq!(v.preedit, "我你", "case {}", case.name);

    let v = view(press(session, KeyCode::Down), case);
    let index = candidate_index(&v, "妳", case);
    let v = view(select(session, index), case);
    assert_eq!(
        v.preedit, "我妳",
        "case {}: 第一次選字只換 su3 的 group",
        case.name
    );
    assert_segments_cover(&v, case);
    assert_segments_exact(&v, &[(0, 1), (1, 2)], case);

    let v = view(press(session, KeyCode::Down), case);
    let index = candidate_index(&v, "你", case);
    let v = view(select(session, index), case);
    assert_eq!(
        v.preedit, "我你",
        "case {}: 第二次選字以第一次的結果（妳）為基準，「我」不動",
        case.name
    );
    assert_segments_cover(&v, case);
    assert_segments_exact(&v, &[(0, 1), (1, 2)], case);

    let v = type_text(session, "j", case);
    assert_eq!(
        v.preedit, "我你ㄨ",
        "case {}: 兩次選字後組字仍可用",
        case.name
    );
    assert_segments_cover(&v, case);
    assert_segments_exact(&v, &[(0, 1), (1, 2), (2, 3)], case);
}

const CASES_I2: &[Case] = &[
    Case {
        name: "select_commits_only_its_group",
        run: i2_select_commits_only_its_group,
    },
    Case {
        name: "select_then_type_no_stale_fragments",
        run: i2_select_then_type_no_stale_fragments,
    },
    Case {
        name: "unconverted_syllable_commits_group_boundary",
        run: i2_unconverted_syllable_commits_group_boundary,
    },
    Case {
        name: "two_selects_second_uses_first_result",
        run: i2_two_selects_second_uses_first_result,
    },
];

// ---------------------------------------------------------------- I-4

/// User unit 不被 auto 覆蓋：選字後繼續打字，選過的字 surface 不變。
/// 協定不暴露 provenance，「surface 不被重轉蓋回」就是 User 承諾的可觀察判準；
/// 選非首位候選（妳）才有鑑別力——選首位（你）與 auto 相同，蓋掉也看不出來。
fn i4_selected_surface_survives_typing(session: &mut Session, case: &Case) {
    let v = type_text(session, "su3", case);
    assert_eq!(v.preedit, "你", "case {}", case.name);

    let v = view(press(session, KeyCode::Down), case);
    let index = candidate_index(&v, "妳", case);
    let v = view(select(session, index), case);
    assert_eq!(
        v.preedit, "妳",
        "case {}: 開窗選字換成使用者選的字",
        case.name
    );
    assert_segments_cover(&v, case);

    let v = type_text(session, "j", case);
    assert_eq!(
        v.preedit, "妳ㄨ",
        "case {}: 選「妳」後打 ㄨ，妳 的 surface 不能被 auto 重轉蓋回「你」",
        case.name
    );
    assert_eq!(v.committed, "", "case {}: 打字沒有送出文字", case.name);
    assert_segments_cover(&v, case);
    assert_segments_exact(&v, &[(0, 1), (1, 2)], case);
}

/// User unit 不被 auto 覆蓋：游標移到選過的字前面再打字，
/// 該字不被重轉，前面的字面也不動。
fn i4_selected_surface_survives_cursor_move(session: &mut Session, case: &Case) {
    let v = type_text(session, "ji3su3", case);
    assert_eq!(v.preedit, "我你", "case {}", case.name);

    let v = view(press(session, KeyCode::Down), case);
    let index = candidate_index(&v, "妳", case);
    let v = view(select(session, index), case);
    assert_eq!(v.preedit, "我妳", "case {}", case.name);

    let v = view(press(session, KeyCode::ArrowLeft), case);
    assert_eq!(
        v.preedit, "我妳",
        "case {}: 游標移動不改任何 surface",
        case.name
    );
    assert_eq!(v.cursor_rune, 1, "case {}: 游標在「妳」前面", case.name);

    let v = type_text(session, "g", case);
    assert_eq!(
        v.preedit, "我ㄕ妳",
        "case {}: 游標前打字插在游標處，「妳」（User）不被重轉",
        case.name
    );
    assert_eq!(v.cursor_rune, 2, "case {}: 游標停在 ㄕ 之後", case.name);
    assert_segments_cover(&v, case);
    assert_segments_exact(&v, &[(0, 1), (1, 2), (2, 3)], case);
}

/// User 保護只擋 auto，不擋使用者：選過的字仍可被使用者自己再選改掉。
fn i4_user_can_reselect_own_unit(session: &mut Session, case: &Case) {
    let v = type_text(session, "su3", case);
    assert_eq!(v.preedit, "你", "case {}", case.name);
    let v = view(press(session, KeyCode::Down), case);
    let index = candidate_index(&v, "妳", case);
    let v = view(select(session, index), case);
    assert_eq!(v.preedit, "妳", "case {}", case.name);

    let v = view(press(session, KeyCode::Down), case);
    let index = candidate_index(&v, "你", case);
    let v = view(select(session, index), case);
    assert_eq!(
        v.preedit, "你",
        "case {}: 使用者自己再選可以改選過的字，保護不擋使用者操作",
        case.name
    );
    assert_segments_cover(&v, case);
    assert_segments_exact(&v, &[(0, 1)], case);
}

/// User unit 不被 auto 覆蓋：開關候選窗（重建候選清單）不改選過字的 surface。
fn i4_selected_surface_survives_window_rebuild(session: &mut Session, case: &Case) {
    let v = type_text(session, "su3", case);
    assert_eq!(v.preedit, "你", "case {}", case.name);
    let v = view(press(session, KeyCode::Down), case);
    let index = candidate_index(&v, "妳", case);
    let v = view(select(session, index), case);
    assert_eq!(v.preedit, "妳", "case {}", case.name);

    let v = view(press(session, KeyCode::Down), case);
    assert_eq!(
        v.preedit, "妳",
        "case {}: 重開候選窗（重建）不改選過字的 surface",
        case.name
    );

    let v = view(press(session, KeyCode::Escape), case);
    assert_eq!(
        v.preedit, "妳",
        "case {}: 關閉候選窗不改選過字的 surface",
        case.name
    );

    let v = view(session.state(), case);
    assert_eq!(
        v.preedit, "妳",
        "case {}: snapshot 仍帶選過字的 surface",
        case.name
    );
    assert_segments_cover(&v, case);
    assert_segments_exact(&v, &[(0, 1)], case);
}

const CASES_I4: &[Case] = &[
    Case {
        name: "selected_surface_survives_typing",
        run: i4_selected_surface_survives_typing,
    },
    Case {
        name: "selected_surface_survives_cursor_move",
        run: i4_selected_surface_survives_cursor_move,
    },
    Case {
        name: "user_can_reselect_own_unit",
        run: i4_user_can_reselect_own_unit,
    },
    Case {
        name: "selected_surface_survives_window_rebuild",
        run: i4_selected_surface_survives_window_rebuild,
    },
];

// ---------------------------------------------------------------- I-3（in-process）

/// in-process 案例：名稱＋在獨立 `Session` 上跑的動作；`data` 是共用的引擎資料，
/// 需要另開 session（帶入特定 personal store）的案例用它。
struct CoreCase {
    name: &'static str,
    run: fn(&mut CoreSession, &CoreCase, &EngineData),
}

/// 逐字輸入；不取快照，案例自己讀 `Session` 狀態。
fn core_type(session: &mut CoreSession, text: &str) {
    for ch in text.chars() {
        session.press(Key::char(ch, false));
    }
}

/// 打好一整段注音讀音（空白分隔音節），走使用者的按鍵路徑。
fn core_type_reading(session: &mut CoreSession, reading: &str) {
    let keyboard = ht_core::zh::keyboard::Keyboard::standard();
    for syllable in ht_core::zh::syllable::parse_reading(reading) {
        let keys = keyboard.keys(&syllable).expect("音節應該有對應按鍵");
        core_type(session, &keys);
    }
}

fn core_left(session: &mut CoreSession) {
    session.press(Key::new(KeyCode::ArrowLeft, None, false));
}

fn core_down(session: &mut CoreSession) {
    session.press(Key::new(KeyCode::Down, None, false));
}

fn core_enter(session: &mut CoreSession) {
    session.press(Key::new(KeyCode::Enter, None, false));
}

/// 由候選字面找索引；找不到直接失敗（與子行程路徑的 `candidate_index` 同語意）。
fn core_candidate_index(session: &CoreSession, surface: &str, case: &CoreCase) -> usize {
    session
        .candidates()
        .iter()
        .position(|candidate| candidate.surface == surface)
        .unwrap_or_else(|| {
            panic!(
                "case {}: 候選清單缺少 {surface}：{:?}",
                case.name,
                session
                    .candidates()
                    .iter()
                    .map(|candidate| candidate.surface.as_str())
                    .collect::<Vec<_>>()
            )
        })
}

/// 開窗後套用候選；套用失敗直接失敗。
fn core_pick(session: &mut CoreSession, surface: &str, case: &CoreCase) {
    let index = core_candidate_index(session, surface, case);
    assert!(
        session.choose_candidate(index).is_some(),
        "case {}: choose_candidate({surface}) 套用失敗",
        case.name
    );
}

fn core_surfaces(session: &CoreSession) -> Vec<String> {
    session
        .candidates()
        .iter()
        .map(|candidate| candidate.surface.clone())
        .collect()
}

/// 用同一份引擎資料開一個新的 in-process session；`personal` 可帶入既有學習資料。
fn core_fresh_session(data: &EngineData, personal: PersonalStore) -> CoreSession {
    let mut config = data.session_config(Mode::Mixed);
    config.personal = personal;
    CoreSession::new(config)
}

/// I-3：每個 unit 的 keys 非空；keys 串接就是原始按鍵流，不存在沒有 raw 的 unit。
fn i3_every_unit_keeps_keys(session: &mut CoreSession, case: &CoreCase, _data: &EngineData) {
    core_type(session, "ji3su3");
    let units = session.units();
    assert!(!units.is_empty(), "case {}: 組字要有 unit", case.name);
    for unit in units {
        assert!(
            !unit.keys.is_empty(),
            "case {}: unit {:?} 的 keys 不能是空",
            case.name,
            unit.surface
        );
    }
    let keys: String = units.iter().map(|unit| unit.keys.as_str()).collect();
    assert_eq!(
        keys, "ji3su3",
        "case {}: keys 串接要等於原始按鍵流",
        case.name
    );
    let surface: String = units.iter().map(|unit| unit.surface.as_str()).collect();
    assert_eq!(
        surface,
        session.preedit(),
        "case {}: surface 串接要等於 preedit",
        case.name
    );
}

/// I-3：選字換掉的 unit，新 unit 的 keys 來自候選（沿用 target 的原始按鍵），
/// 不是從 surface 反推，也不是空的。
fn i3_selected_unit_keys_come_from_candidate(
    session: &mut CoreSession,
    case: &CoreCase,
    _data: &EngineData,
) {
    core_type(session, "ji3su3");
    core_down(session);
    core_pick(session, "妳", case);
    let units = session.units();
    assert_eq!(units.len(), 2, "case {}: 選字後仍是兩個 unit", case.name);
    assert_eq!(
        units[0].keys, "ji3",
        "case {}: 未選的 unit keys 原樣保留",
        case.name
    );
    assert_eq!(
        units[1].surface, "妳",
        "case {}: 選字換成使用者選的字",
        case.name
    );
    assert_eq!(
        units[1].keys, "su3",
        "case {}: 新 unit 的 keys 來自候選（target 的原始按鍵）",
        case.name
    );
}

/// I-3：かな分解候選由建立者明確帶 keys；分解後的 keys 串接仍等於原始按鍵流。
fn i3_kana_decomposition_keeps_creator_keys(
    session: &mut CoreSession,
    case: &CoreCase,
    _data: &EngineData,
) {
    core_type(session, "kyou");
    core_down(session);
    core_pick(session, "きょう", case);
    let units = session.units();
    assert!(!units.is_empty(), "case {}: 分解後要有 unit", case.name);
    for unit in units {
        assert!(
            !unit.keys.is_empty(),
            "case {}: 分解 unit {:?} 的 keys 不能是空",
            case.name,
            unit.surface
        );
    }
    let keys: String = units.iter().map(|unit| unit.keys.as_str()).collect();
    assert_eq!(
        keys, "kyou",
        "case {}: 分解後的 keys 串接要等於原始按鍵流",
        case.name
    );
    let surface: String = units.iter().map(|unit| unit.surface.as_str()).collect();
    assert_eq!(
        surface, "きょう",
        "case {}: surface 串接要等於 preedit",
        case.name
    );
}

const CASES_I3: &[CoreCase] = &[
    CoreCase {
        name: "every_unit_keeps_keys",
        run: i3_every_unit_keeps_keys,
    },
    CoreCase {
        name: "selected_unit_keys_come_from_candidate",
        run: i3_selected_unit_keys_come_from_candidate,
    },
    CoreCase {
        name: "kana_decomposition_keeps_creator_keys",
        run: i3_kana_decomposition_keeps_creator_keys,
    },
];

// ---------------------------------------------------------------- I-8（in-process）

/// I-8：apply 後證據先進 store 但還在 rollback 窗口（暫時）；commit 正式送出，
/// 下一個非撤銷鍵才把學習確認成正式紀錄。
fn i8_apply_is_transient_then_commit_confirms(
    session: &mut CoreSession,
    case: &CoreCase,
    _data: &EngineData,
) {
    core_type(session, "su3");
    core_left(session);
    core_down(session);
    core_pick(session, "妳", case);

    // apply 後：證據已進 store，但 rollback 窗口還開著（暫時證據）。
    assert_eq!(
        session.personal().uni.get("妳").copied(),
        Some(0.75),
        "case {}: apply 後應記一次手選證據",
        case.name
    );
    assert!(
        session.personal().has_pending_learning(),
        "case {}: apply 後應有暫時證據（rollback 窗口）",
        case.name
    );

    // commit：正式送出選字的內容。Enter 先把組字收成待提交，commit 取走送出。
    core_enter(session);
    session.commit();
    assert!(
        session.committed().contains("妳"),
        "case {}: commit 應送出選字：committed={:?}",
        case.name,
        session.committed()
    );
    assert_eq!(
        session.personal().uni.get("妳").copied(),
        Some(0.75),
        "case {}: commit 後學習證據仍在",
        case.name
    );

    // 下一個非撤銷鍵確認學習：rollback 窗口關閉，紀錄轉為正式。
    core_left(session);
    assert!(
        !session.personal().has_pending_learning(),
        "case {}: 非撤銷鍵後應結束 rollback 窗口",
        case.name
    );
    assert_eq!(
        session.personal().uni.get("妳").copied(),
        Some(0.75),
        "case {}: 確認後學習紀錄保留",
        case.name
    );
}

/// I-8：commit 後 undo，學習紀錄回滾到 commit 前（不是只把畫面改回去）。
/// 用被動提交（Enter 直接送出）：commit 前沒有學習紀錄，undo 後應完全回到零。
fn i8_undo_rolls_back_to_before_commit(
    session: &mut CoreSession,
    case: &CoreCase,
    _data: &EngineData,
) {
    // 注音符號：讀音夠長，Enter 直接送出會記一筆被動證據。
    let keys = "5j4up zj6cl4";
    core_type(session, keys);
    assert!(
        !session.personal().is_learned("注音符號"),
        "case {}: commit 前不應有學習紀錄",
        case.name
    );

    // commit：Enter 送出，被動學習記進 store，rollback 窗口開著。
    core_enter(session);
    session.commit();
    assert!(
        session.personal().uni.contains_key("注音符號"),
        "case {}: commit 後應有被動證據",
        case.name
    );
    assert!(
        session.personal().has_pending_learning(),
        "case {}: commit 後 rollback 窗口仍開著",
        case.name
    );

    // undo：Escape 是撤銷鍵，回滾到 commit 前。
    session.press(Key::new(KeyCode::Escape, None, false));
    assert!(
        !session.personal().has_pending_learning(),
        "case {}: undo 後應結束 rollback 窗口",
        case.name
    );
    assert!(
        !session.personal().uni.contains_key("注音符號"),
        "case {}: undo 應回滾 commit 的學習證據",
        case.name
    );
    assert!(
        !session.personal().is_learned("注音符號"),
        "case {}: undo 應回滾學習紀錄",
        case.name
    );
}

/// I-8：學習效果只在排序，不直接替換 Unit surface；候選集合不變，只有順序變。
/// 這個案例也是「rank 的 lift 改 0」的紅燈標的。
fn i8_learning_changes_only_ranking(
    _session: &mut CoreSession,
    case: &CoreCase,
    data: &EngineData,
) {
    // 在長句裡被動選「反映」六次（每次 +0.25，累積到 lift 上限 1.5）。
    // 短讀音 ㄈㄢˇ ㄧㄥˋ 的「反應」與「反映」成本差 579，小於 lift 上限，
    // 所以同一個 store 換到短讀音時，學過的詞必須真的被拉前——這是端到端
    // 行為，不只看 rank_key。BC13 之前用「注音符號／註音符號」；那組在
    // BC13 的成本差是 5,338，遠超 lift 上限，無法再驗拉前。
    let sentence = "ㄧㄡˇ ㄨㄣˋ ㄊㄧˊ ㄑㄧㄥˇ ㄒㄧㄤˋ ㄓㄨˇ ㄍㄨㄢˇ ㄈㄢˇ ㄧㄥˋ";
    let short = "ㄈㄢˇ ㄧㄥˋ";
    let mut store = PersonalStore::new();
    for _ in 0..6 {
        let mut fresh = core_fresh_session(data, store.clone());
        core_type_reading(&mut fresh, sentence);
        let index = core_candidate_index(&fresh, "反映", case);
        assert!(
            fresh.choose_candidate(index).is_some(),
            "case {}: 被動選字應套用",
            case.name
        );
        fresh.commit();
        store = fresh.personal().clone();
    }
    assert!(
        store.uni.get("反映").copied().unwrap_or(0.0) >= 1.5,
        "case {}: 學習應累積到 lift 上限：uni={:?}",
        case.name,
        store.uni
    );

    // 學習前：短讀音的首位是「反應」。
    let mut baseline_session = core_fresh_session(data, PersonalStore::new());
    core_type_reading(&mut baseline_session, short);
    let baseline = core_surfaces(&baseline_session);
    assert_eq!(
        baseline[0], "反應",
        "case {}: 學習前首位是 反應：{baseline:?}",
        case.name
    );

    // 學習後：候選集合不變、順序改變，學過的「反映」真的要排到首位。
    let mut learned_session = core_fresh_session(data, store);
    core_type_reading(&mut learned_session, short);
    let learned = core_surfaces(&learned_session);
    let baseline_set: BTreeSet<&str> = baseline.iter().map(String::as_str).collect();
    let learned_set: BTreeSet<&str> = learned.iter().map(String::as_str).collect();
    assert_eq!(
        baseline_set, learned_set,
        "case {}: 學習只改排序，候選集合不變：baseline={baseline:?} learned={learned:?}",
        case.name
    );
    let baseline_at = baseline
        .iter()
        .position(|surface| surface == "反映")
        .expect("baseline 要有 反映");
    let learned_at = learned
        .iter()
        .position(|surface| surface == "反映")
        .expect("learned 要有 反映");
    assert!(
        learned_at < baseline_at,
        "case {}: 學習後的 反映 應往前：baseline={baseline:?} learned={learned:?}",
        case.name
    );
    assert_eq!(
        learned[0], "反映",
        "case {}: 學習後的 反映 應排首位：learned={learned:?}",
        case.name
    );
    assert_ne!(
        baseline[0], "反映",
        "case {}: 學習前 反映 不應是首位：baseline={baseline:?}",
        case.name
    );
}

/// I-8：記憶不跨語言；zh 學到的詞只進 zh 的 namespace，ja 學到的詞只進 ja 的
/// namespace。`lang` 是 namespace，不是排序權重。
fn i8_memory_does_not_cross_languages(
    session: &mut CoreSession,
    case: &CoreCase,
    data: &EngineData,
) {
    // zh：學 風（ㄈㄥ）。
    let feng = "z/ ";
    core_type(session, feng);
    core_left(session);
    core_down(session);
    core_pick(session, "風", case);
    core_enter(session);
    session.commit();
    assert!(
        session
            .personal()
            .language_surface_count(LanguageId::Zh, "風")
            > 0,
        "case {}: zh 學習應寫進 zh namespace",
        case.name
    );
    assert_eq!(
        session
            .personal()
            .language_surface_count(LanguageId::Ja, "風"),
        0,
        "case {}: zh 學習不得寫進 ja namespace",
        case.name
    );

    // ja：學 風（kaze）。
    let mut ja_session = core_fresh_session(data, PersonalStore::new());
    core_type(&mut ja_session, "kaze");
    core_down(&mut ja_session);
    core_pick(&mut ja_session, "風", case);
    core_enter(&mut ja_session);
    ja_session.commit();
    assert!(
        ja_session
            .personal()
            .language_surface_count(LanguageId::Ja, "風")
            > 0,
        "case {}: ja 學習應寫進 ja namespace",
        case.name
    );
    assert_eq!(
        ja_session
            .personal()
            .language_surface_count(LanguageId::Zh, "風"),
        0,
        "case {}: ja 學習不得寫進 zh namespace",
        case.name
    );

    // 同一個詞面在兩個語言各自獨立：zh 的 風 不影響 ja 的 風，反之亦然。
    assert_ne!(
        session
            .personal()
            .language_surface_count(LanguageId::Zh, "風"),
        0
    );
    assert_ne!(
        ja_session
            .personal()
            .language_surface_count(LanguageId::Ja, "風"),
        0
    );
}

/// I-8：忘記（forget）之後不再被學回來；被動接受不得繞過 tombstone。
/// 這個案例也是「Store::forgotten 語言判斷改永遠 false」的紅燈標的。
fn i8_forgotten_not_relearned(session: &mut CoreSession, case: &CoreCase, _data: &EngineData) {
    // 先手選 你 學起來。
    core_type(session, "su3");
    core_left(session);
    core_down(session);
    core_pick(session, "你", case);
    assert!(
        session.personal().is_learned("你"),
        "case {}: 手選後應已學習",
        case.name
    );
    session.commit();

    // 忘記：tombstone 只寫 zh，uni／picked 清掉。
    assert!(
        session.forget_word("你"),
        "case {}: forget_word 應回報有變更",
        case.name
    );
    assert!(
        session.personal().forgotten(LanguageId::Zh, "你"),
        "case {}: 忘記後 zh 應有 tombstone",
        case.name
    );
    assert!(
        !session.personal().uni.contains_key("你"),
        "case {}: 忘記後不該留 uni",
        case.name
    );

    // 被動接受：重打同一串按鍵，Enter 送出不選字。tombstone 應擋下這次學習。
    core_type(session, "su3");
    core_enter(session);
    assert!(
        !session.personal().uni.contains_key("你"),
        "case {}: 忘記後被動學習不得寫回 uni",
        case.name
    );
    assert!(
        !session.personal().evidence_by_word.contains_key("你"),
        "case {}: 忘記後被動學習不得寫回證據",
        case.name
    );
    assert!(
        !session.personal().is_learned("你"),
        "case {}: 忘記後不得被學回來",
        case.name
    );
}

const CASES_I8: &[CoreCase] = &[
    CoreCase {
        name: "apply_is_transient_then_commit_confirms",
        run: i8_apply_is_transient_then_commit_confirms,
    },
    CoreCase {
        name: "undo_rolls_back_to_before_commit",
        run: i8_undo_rolls_back_to_before_commit,
    },
    CoreCase {
        name: "learning_changes_only_ranking",
        run: i8_learning_changes_only_ranking,
    },
    CoreCase {
        name: "memory_does_not_cross_languages",
        run: i8_memory_does_not_cross_languages,
    },
    CoreCase {
        name: "forgotten_not_relearned",
        run: i8_forgotten_not_relearned,
    },
];

// ---------------------------------------------------------------- 執行

/// I-1 的全部案例：同一個常駐引擎、每個案例獨立 session。
#[test]
fn invariants_i1_cases() {
    let Some(root) = data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    for case in CASES_I1 {
        let mut session = engine(&root).session();
        (case.run)(&mut session, case);
    }
}

/// I-5 的全部案例。
#[test]
fn invariants_i5_cases() {
    let Some(root) = data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    for case in CASES_I5 {
        let mut session = engine(&root).session();
        (case.run)(&mut session, case);
    }
}

/// I-6 的全部案例。
#[test]
fn invariants_i6_cases() {
    let Some(root) = data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    for case in CASES_I6 {
        let mut session = engine(&root).session();
        (case.run)(&mut session, case);
    }
}

/// I-7 的全部案例。
#[test]
fn invariants_i7_cases() {
    let Some(root) = data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    for case in CASES_I7 {
        let mut session = engine(&root).session();
        (case.run)(&mut session, case);
    }
}

/// I-2 的全部案例：apply = delete + insert。
#[test]
fn invariants_i2_cases() {
    let Some(root) = data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    for case in CASES_I2 {
        let mut session = engine(&root).session();
        (case.run)(&mut session, case);
    }
}

/// I-4 的全部案例：User unit 不被 auto 覆蓋。
#[test]
fn invariants_i4_cases() {
    let Some(root) = data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    for case in CASES_I4 {
        let mut session = engine(&root).session();
        (case.run)(&mut session, case);
    }
}

/// I-3 的全部案例：keys 全程保留。走 in-process 引擎路徑，每個案例獨立 session。
#[test]
fn invariants_i3_cases() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    for case in CASES_I3 {
        let mut session = CoreSession::new(data.session_config(Mode::Mixed));
        (case.run)(&mut session, case, data);
    }
}

/// I-8 的全部案例：記憶。走 in-process 引擎路徑，每個案例獨立 session。
#[test]
fn invariants_i8_cases() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    for case in CASES_I8 {
        let mut session = CoreSession::new(data.session_config(Mode::Mixed));
        (case.run)(&mut session, case, data);
    }
}
