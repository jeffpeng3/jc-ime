//! split-latin-zh 驗收：大寫字母＋注音尾巴的 preedit 顯示（放寬 R1）。
//!
//! 規則：只有「1–2 個大寫 ASCII 字母＋一串注音鍵、且那串構成完整音節
//! （有聲調鍵或空白收尾、音節合法）」才切；字母留 En 字面、尾巴顯示成
//! 注音符號。`Tv`、`TV`、`TVer`、`ABv` 這種英文字不能被切成注音。
//!
//! 迴歸案例（task-split-latin-zh.md）：每個都斷言 preedit 與候選。
//! cross-word 五案例（T恤/A片/A罩杯/O型/AB型）的候選契約由
//! `cross_composite.rs` 繼續把關；這裡補 preedit 與 unit 形狀。
//!
//! 資料不存在時整支跳過，照 ht-core 測試的 pattern 走 `ht_testdata`。

use std::sync::{Arc, OnceLock};

use ht_core::ja::decode::JaDecoder;
use ht_core::key::Key;
use ht_core::lang::Lang;
use ht_core::mixed::English;
use ht_core::score::ScoreContext;
use ht_core::session::{Session, SessionConfig};
use ht_core::zh::keyboard::Keyboard;
use ht_core::zh::syllable::parse_reading;
use ht_core::Mode;

mod support;

/// 注音讀音轉成標準排列按鍵；一聲（無聲調記號）結尾是空白。
fn zh_keys(reading: &str) -> String {
    let keyboard = Keyboard::standard();
    let mut keys = String::new();
    for syllable in parse_reading(reading) {
        keys.push_str(&keyboard.keys(&syllable).expect("讀音可轉按鍵"));
    }
    keys
}

struct Context {
    zh: &'static support::ZhFixture,
    ja: Arc<JaDecoder>,
    english: Arc<English>,
}

fn context() -> Option<Context> {
    let zh = support::zh_fixture()?;
    let ja = Arc::new(support::ja_decoder_copy()?.with_particle_rewrite(true));
    static ENGLISH: OnceLock<Option<Arc<English>>> = OnceLock::new();
    let english = ENGLISH
        .get_or_init(|| {
            let dir = ht_testdata::path(ht_core::mixed::ENGLISH_PACK_SUBDIR)?;
            Some(Arc::new(English::load_from(&dir).expect("english 載入")))
        })
        .clone()
        .expect("english 資料包載入失敗");
    Some(Context { zh, ja, english })
}

fn new_session(ctx: &Context) -> Session {
    let mut config = SessionConfig::new(Mode::Mixed);
    config.max_candidates = 10;
    config.zh_lexicon = Some(Arc::clone(&ctx.zh.lexicon));
    config.zh_ctx = Some(ScoreContext {
        unknown_cost: 30_000,
        ..ScoreContext::default()
    });
    config.zh_lm = Some(Arc::clone(&ctx.zh.lm));
    config.english = Some(Arc::clone(&ctx.english));
    config.ja = Some(Arc::clone(&ctx.ja));
    config.ja_live.enabled = true;
    Session::new(config)
}

fn press_upper(session: &mut Session, ch: char) {
    session.press(Key::char(ch, true));
}

fn press_keys(session: &mut Session, keys: &str) {
    for ch in keys.chars() {
        session.press(Key::char(ch, false));
    }
}

fn surfaces(session: &Session) -> Vec<String> {
    session
        .candidates()
        .iter()
        .map(|candidate| candidate.surface.clone())
        .collect()
}

/// I-5：segments 相鄰、無洞、無重疊，串接等於整段 preedit。
fn assert_segments_cover(session: &Session, label: &str) {
    let snapshot = session.snapshot();
    let preedit = snapshot.preedit.as_str();
    let mut at = 0usize;
    for segment in &snapshot.segments {
        assert_eq!(segment.start, at, "{label}：片段要相鄰、不能有洞");
        assert!(
            segment.end > segment.start,
            "{label}：片段不能是空的：{segment:?}"
        );
        assert!(
            preedit.is_char_boundary(segment.start) && preedit.is_char_boundary(segment.end),
            "{label}：片段要落在字元邊界"
        );
        at = segment.end;
    }
    assert_eq!(at, preedit.len(), "{label}：片段要覆蓋整段 preedit");
    let joined: String = snapshot
        .segments
        .iter()
        .map(|segment| &preedit[segment.start..segment.end])
        .collect();
    assert_eq!(joined, preedit, "{label}：片段串接要等於 preedit");
}

/// I-1：游標在結尾（下一個字插在這裡）；Left 後游標左移一格。
fn assert_cursor_at_end(session: &Session, label: &str) {
    let snapshot = session.snapshot();
    let runes = snapshot.preedit.chars().count();
    assert_eq!(
        snapshot.cursor_rune, runes,
        "{label}：游標應在結尾（插入點），實際 {}",
        snapshot.cursor_rune
    );
}

// ---------------------------------------------------------------------------
// 放寬的案例：大寫字母＋完整注音音節 → preedit 顯示注音符號
// ---------------------------------------------------------------------------

/// Shift+T + ㄒㄩˋ → preedit「Tㄒㄩˋ」、候選有 恤／T恤；
/// units 是 T＋三個注音符號（4 個），I-1／I-5 不破。
#[test]
fn t_shirt_preedit_is_bopomofo() {
    let Some(ctx) = context() else { return };
    let mut session = new_session(&ctx);
    press_upper(&mut session, 'T');
    press_keys(&mut session, &zh_keys("ㄒㄩˋ"));

    let snapshot = session.snapshot();
    assert_eq!(snapshot.preedit, "Tㄒㄩˋ", "preedit 應為 Tㄒㄩˋ");
    assert_segments_cover(&session, "Tvm4");
    assert_cursor_at_end(&session, "Tvm4");

    // unit 形狀：T 一個 En 字面 unit＋ㄒㄩˋ 逐符號三個注音 unit。
    let units: Vec<(String, Lang)> = session
        .units()
        .iter()
        .map(|unit| (unit.surface.clone(), unit.lang))
        .collect();
    assert_eq!(
        units,
        vec![
            ("T".to_string(), Lang::Mixed),
            ("ㄒ".to_string(), Lang::Zh),
            ("ㄩ".to_string(), Lang::Zh),
            ("ˋ".to_string(), Lang::Zh),
        ],
        "units 應為 T＋注音符號，實際 {units:?}"
    );
    // keys 全程保留（I-3）：串接仍等於原始按鍵流。
    let keys: String = session
        .units()
        .iter()
        .map(|unit| unit.keys.as_str())
        .collect();
    assert_eq!(keys, "Tvm4", "unit keys 串接應為原按鍵 Tvm4");

    // 候選：與 base 逐位元相同（fill_cross_boundary_candidates 走同一條路），
    // 恤／T恤 都還在（cross_composite.rs 繼續驗契約）。
    let actual: Vec<(String, i32)> = session
        .candidates()
        .iter()
        .map(|candidate| (candidate.surface.clone(), candidate.cost))
        .collect();
    let expected: Vec<(String, i32)> = [
        ("續", 0),
        ("vm4", 0),
        ("旭", 11679),
        ("序", 11731),
        ("緒", 12789),
        ("恤", 13284),
        ("敘", 13349),
        ("蓄", 13380),
        ("絮", 14541),
        ("婿", 14993),
        ("勗", 15985),
        ("ㄒㄩˋ", 0),
        ("vm", 0),
        ("T恤", 2000),
    ]
    .into_iter()
    .map(|(surface, cost)| (surface.to_string(), cost))
    .collect();
    assert_eq!(actual, expected, "Tvm4 候選與 base 不符");
}

/// cross-word 五案例的 preedit（候選契約見 cross_composite.rs）。
#[test]
fn cross_word_preedits() {
    let Some(ctx) = context() else { return };
    let cases = [
        ('T', "ㄒㄩˋ", "Tㄒㄩˋ"),
        ('A', "ㄆㄧㄢˋ", "Aㄆㄧㄢˋ"),
        ('O', "ㄒㄧㄥˊ", "Oㄒㄧㄥˊ"),
    ];
    for (letter, reading, want) in cases {
        let mut session = new_session(&ctx);
        press_upper(&mut session, letter);
        press_keys(&mut session, &zh_keys(reading));
        assert_eq!(session.snapshot().preedit, want, "{letter}+{reading}");
        assert_segments_cover(&session, &format!("{letter}+{reading}"));
    }
    // 兩音節尾巴（空白收尾當一聲）：A罩杯。
    let mut session = new_session(&ctx);
    press_upper(&mut session, 'A');
    press_keys(&mut session, &zh_keys("ㄓㄠˋ"));
    press_keys(&mut session, &zh_keys("ㄅㄟ"));
    assert_eq!(session.snapshot().preedit, "Aㄓㄠˋㄅㄟ", "A罩杯按鍵流");
    assert_segments_cover(&session, "A罩杯");
    // 兩字母前綴：AB型。
    let mut session = new_session(&ctx);
    press_upper(&mut session, 'A');
    press_upper(&mut session, 'B');
    press_keys(&mut session, &zh_keys("ㄒㄧㄥˊ"));
    assert_eq!(session.snapshot().preedit, "ABㄒㄧㄥˊ", "AB型按鍵流");
    assert_segments_cover(&session, "AB型");
}

// ---------------------------------------------------------------------------
// 不切的案例：英文字不能被切成注音（R1 的核心保護）
// ---------------------------------------------------------------------------

/// Shift+T + v → preedit「Tv」：v 沒有聲調，尾巴不完整，不切。
#[test]
fn tv_not_split() {
    let Some(ctx) = context() else { return };
    let mut session = new_session(&ctx);
    press_upper(&mut session, 'T');
    press_keys(&mut session, "v");
    assert_eq!(session.snapshot().preedit, "Tv", "v 沒有聲調，不切");
    assert_segments_cover(&session, "Tv");
}

/// Shift+T + v4 → preedit「Tv4」：有聲調鍵但 ㄒˋ 不是合法音節，不切。
///
/// 定案的規則：「完整音節」除了聲調鍵／空白收尾，還要求音節在音節表內；
/// -only 聲母（ㄒ）不算完整音節。
#[test]
fn tv4_not_split() {
    let Some(ctx) = context() else { return };
    let mut session = new_session(&ctx);
    press_upper(&mut session, 'T');
    press_keys(&mut session, "v4");
    assert_eq!(session.snapshot().preedit, "Tv4", "ㄒˋ 不合法，不切");
    assert_segments_cover(&session, "Tv4");
}

/// Shift+T + V + e + r → preedit「TVer」：TVer 是日本串流服務，
/// 尾巴「er」組不出完整音節（ㄍㄐ 同類取代後停在未完成），不切。
#[test]
fn tver_not_split() {
    let Some(ctx) = context() else { return };
    let mut session = new_session(&ctx);
    press_upper(&mut session, 'T');
    press_keys(&mut session, "Ver");
    assert_eq!(session.snapshot().preedit, "TVer", "TVer 不能被切");
    assert_segments_cover(&session, "TVer");
    // 候選不能冒出注音候選：只有字面與英文補完。
    let list = surfaces(&session);
    assert!(
        !list.iter().any(|surface| surface
            .chars()
            .any(|ch| ('\u{3100}'..='\u{312F}').contains(&ch))),
        "TVer 不應產生注音符號候選：{list:?}"
    );
}

/// Shift+A + Shift+B + v → preedit「ABv」：尾巴不完整，不切。
#[test]
fn abv_not_split() {
    let Some(ctx) = context() else { return };
    let mut session = new_session(&ctx);
    press_upper(&mut session, 'A');
    press_upper(&mut session, 'B');
    press_keys(&mut session, "v");
    assert_eq!(session.snapshot().preedit, "ABv", "v 沒有聲調，不切");
    assert_segments_cover(&session, "ABv");
}

/// Shift+A + Shift+B + 4 → preedit「4AB」：聲調鍵前面沒有可組的注音，
/// 組不成音節，不切（base 的英數反序顯示照舊）。
#[test]
fn ab4_not_split() {
    let Some(ctx) = context() else { return };
    let mut session = new_session(&ctx);
    press_upper(&mut session, 'A');
    press_upper(&mut session, 'B');
    press_keys(&mut session, "4");
    assert_eq!(session.snapshot().preedit, "4AB", "空注音接聲調，不切");
    assert_segments_cover(&session, "4AB");
}

// ---------------------------------------------------------------------------
// 迴歸：小寫混打與純注音完全不受影響
// ---------------------------------------------------------------------------

/// 小寫 hello + ji3 → 行為不變（base 2026-12-09 實測凍結，同一份資料根）。
#[test]
fn lowercase_hello_ji3_unchanged() {
    let Some(ctx) = context() else { return };
    let mut session = new_session(&ctx);
    press_keys(&mut session, "helloji3");
    let snapshot = session.snapshot();
    assert_eq!(snapshot.preedit, "hello我", "helloji3 preedit");
    assert_segments_cover(&session, "helloji3");
    let actual: Vec<(String, i32)> = session
        .candidates()
        .iter()
        .map(|candidate| (candidate.surface.clone(), candidate.cost))
        .collect();
    let expected: Vec<(String, i32)> = [
        ("我", 0),
        ("ji3", 0),
        ("婐", 18247),
        ("捰", 18330),
        ("㦱", 18355),
        ("䂺", 18355),
        ("䰀", 18355),
        ("婑", 18355),
        ("倭", 20406),
        ("ㄨㄛˇ", 0),
        ("ji", 0),
        ("じ3", 0),
    ]
    .into_iter()
    .map(|(surface, cost)| (surface.to_string(), cost))
    .collect();
    assert_eq!(actual, expected, "helloji3 候選與 base 不符");
}

/// 純注音 ji3su3 → 完全不受影響（候選與 base 逐位元相同）。
#[test]
fn pure_zhuyin_ji3su3_unchanged() {
    let Some(ctx) = context() else { return };
    let mut session = new_session(&ctx);
    press_keys(&mut session, "ji3su3");
    let snapshot = session.snapshot();
    assert_eq!(snapshot.preedit, "我你", "ji3su3 preedit");
    assert_segments_cover(&session, "ji3su3");
    let actual: Vec<(String, i32)> = session
        .candidates()
        .iter()
        .map(|candidate| (candidate.surface.clone(), candidate.cost))
        .collect();
    let expected: Vec<(String, i32)> = [
        ("你", 13311),
        ("su3", 0),
        ("妳", 16057),
        ("伲", 17321),
        ("擬", 17436),
        ("祢", 22334),
        ("昵", 22715),
        ("薿", 23171),
        ("禰", 23437),
        ("抳", 23680),
    ]
    .into_iter()
    .map(|(surface, cost)| (surface.to_string(), cost))
    .collect();
    assert_eq!(actual, expected, "ji3su3 候選與 base 不符");
}

/// 三個以上大寫字母不切：「ABC」接注音鍵尾巴也不是跨語言邊界。
#[test]
fn three_letters_not_split() {
    let Some(ctx) = context() else { return };
    let mut session = new_session(&ctx);
    press_upper(&mut session, 'A');
    press_upper(&mut session, 'B');
    press_upper(&mut session, 'C');
    press_keys(&mut session, "vu/6");
    assert_eq!(session.snapshot().preedit, "ABCvu/6", "3 字母不切");
    assert_segments_cover(&session, "ABCvu/6");
}
