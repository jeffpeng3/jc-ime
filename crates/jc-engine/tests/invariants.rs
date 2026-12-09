//! I-1／I-5／I-6／I-7 的跨語言 regression（`docs/core-invariants.md` §6）。
//!
//! 全部走真正的 `jc-engine` 子行程（TSF 外殼的等價路徑）：`Hello` 握手後逐鍵
//! `Key`、`Snapshot` 取狀態、`Select` 回 `Committed`；每個案例開自己的 session、
//! 結束 `Close`，不共用 session。失敗訊息一律帶案例名（`case {name}`）。
//!
//! 需要 `JC_TESTDATA`（引擎要載入注音詞典、LM 與日文 pack）；資料不存在時跳過，
//! `JC_REQUIRE_DATA=1` 會直接失敗。
//!
//! 範圍：
//!
//! - I-2（apply = delete + insert）與 I-3（User unit 不被 auto 覆蓋）由本包補上：
//!   `invariants_i2_cases`、`invariants_i3_cases`。注意 `docs/core-invariants.md` §6
//!   把「User unit 不被 auto 覆蓋」編為 I-4（I-3 是「keys 全程保留」）；本檔沿用
//!   任務約定的編號，把 User unit 稱作 I-3。
//! - I-8（記憶 key）仍要等 Phase 4，這一包不寫。
//! - I-7 的「游標移到最前」案例（`ji3su3 <left>×4` 候選含 我妳／我你／你／妳）在
//!   main 上尚未成立：游標移動後未開窗清單不重建、範圍 nbest 不出現單音節候選。
//!   該案例由 cand-cursor 任務的 `crates/jc-core/tests/cand_cursor.rs` 覆蓋，這裡
//!   不重寫，只驗證 main 上成立的部分（游標在結尾時候選只涵蓋游標音節）。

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

fn data() -> Option<std::path::PathBuf> {
    jc_testdata::root()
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
        jc_testdata::report_missing("缺少日文資料，略過かな游標插入測試");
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
        jc_testdata::report_missing("缺少日文資料，略過日文＋字面覆蓋測試");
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
/// 由 cand-cursor 的 `crates/jc-core/tests/cand_cursor.rs` 覆蓋。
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

// ---------------------------------------------------------------- I-3

/// User unit 不被 auto 覆蓋：選字後繼續打字，選過的字 surface 不變。
/// 協定不暴露 provenance，「surface 不被重轉蓋回」就是 User 承諾的可觀察判準；
/// 選非首位候選（妳）才有鑑別力——選首位（你）與 auto 相同，蓋掉也看不出來。
fn i3_selected_surface_survives_typing(session: &mut Session, case: &Case) {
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
fn i3_selected_surface_survives_cursor_move(session: &mut Session, case: &Case) {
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
fn i3_user_can_reselect_own_unit(session: &mut Session, case: &Case) {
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
fn i3_selected_surface_survives_window_rebuild(session: &mut Session, case: &Case) {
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

const CASES_I3: &[Case] = &[
    Case {
        name: "selected_surface_survives_typing",
        run: i3_selected_surface_survives_typing,
    },
    Case {
        name: "selected_surface_survives_cursor_move",
        run: i3_selected_surface_survives_cursor_move,
    },
    Case {
        name: "user_can_reselect_own_unit",
        run: i3_user_can_reselect_own_unit,
    },
    Case {
        name: "selected_surface_survives_window_rebuild",
        run: i3_selected_surface_survives_window_rebuild,
    },
];

// ---------------------------------------------------------------- 執行

/// I-1 的全部案例：同一個常駐引擎、每個案例獨立 session。
#[test]
fn invariants_i1_cases() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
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
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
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
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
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
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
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
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    for case in CASES_I2 {
        let mut session = engine(&root).session();
        (case.run)(&mut session, case);
    }
}

/// I-3 的全部案例：User unit 不被 auto 覆蓋。
#[test]
fn invariants_i3_cases() {
    let Some(root) = data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    for case in CASES_I3 {
        let mut session = engine(&root).session();
        (case.run)(&mut session, case);
    }
}
