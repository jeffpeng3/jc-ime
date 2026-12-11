//! P11 驗收：跨語言複合候選（大寫字母＋注音單位字）。
//!
//! 六項驗收（task-cross-word.md）：
//!
//! 1. `Shift+T + ㄒㄩˋ` → 候選清單裡有「T恤」，選了 commit 出「T恤」。
//! 2. `Shift+A + ㄆㄧㄢˋ` → 「A片」。
//! 3. `Shift+A + ㄓㄠˋ + ㄅㄟ` → 「A罩杯」（多字單位）。
//! 4. `Shift+O + ㄒㄧㄥˊ` → 「O型」；`Shift+A + Shift+B + ㄒㄧㄥˊ` → AB 兩個
//!    大寫都留字面，「AB型」也產生（units.tsv 的 2 字母前綴成立）。
//! 5. 純中文 `ji3su3` → 候選與 base 逐位元相同（沒有大寫字母時不產生任何
//!    composite）。
//! 6. 沒有單位字（`Shift+T + ㄒㄧㄢ`）→ 不產生 composite 候選，只留原本的。
//!
//! 資料不存在時整支跳過，照 ht-core 測試的 pattern 走 `ht_testdata`。

use std::sync::{Arc, OnceLock};

use ht_core::candidate::CandidateSource;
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

/// 打一個大寫字母（Shift＋字母）。
fn press_upper(session: &mut Session, ch: char) {
    session.press(Key::char(ch, true));
}

/// 打一串注音按鍵。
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

/// 選一個候選並回傳（立即送出的文字, 之後的 commit）。
///
/// 比照 candidate_golden 的 picks：選字本身可能立即送出（注音候選），
/// 之後的 `commit()` 取走待提交區。
fn select_and_commit(session: &mut Session, index: usize) -> (String, String) {
    let selected = session
        .choose_candidate(index)
        .unwrap_or_else(|| panic!("候選 {index} 應該能套用"))
        .preedit;
    let immediate = if session.has_pending_commit() {
        session.commit()
    } else {
        String::new()
    };
    let commit_text = session.commit();
    let _ = selected;
    (immediate, commit_text)
}

/// 找複合候選的索引；找不到時直接 panic 並列出清單。
fn composite_index(session: &Session, surface: &str) -> usize {
    let list = surfaces(session);
    list.iter()
        .position(|item| item == surface)
        .unwrap_or_else(|| panic!("{surface} 不在候選清單：{list:?}"))
}

/// 驗收 1：Shift+T + ㄒㄩˋ → 「T恤」。
#[test]
fn t_shirt() {
    let Some(ctx) = context() else { return };
    let mut session = new_session(&ctx);
    press_upper(&mut session, 'T');
    press_keys(&mut session, &zh_keys("ㄒㄩˋ"));

    let list = surfaces(&session);
    assert!(
        list.iter().any(|item| item == "T恤"),
        "候選清單應有 T恤，實際 {list:?}"
    );
    // 不搶第一名：邊界最佳單字候選（續）排在複合候選前面。
    assert_ne!(
        list.first().map(String::as_str),
        Some("T恤"),
        "T恤 不應搶到第一名：{list:?}"
    );
    let candidate = &session.candidates()[composite_index(&session, "T恤")];
    // reading = 字母讀音 + 音節讀音；keys = 原按鍵；來源用既有 variant。
    assert_eq!(candidate.reading, "ㄊㄧㄒㄩˋ", "reading 應為 ㄊㄧ＋ㄒㄩˋ");
    assert_eq!(candidate.keys.as_deref(), Some("Tvm4"), "keys 應為原按鍵");
    assert_eq!(candidate.source, CandidateSource::Lexicon);
    // span = 整段：T、v、m、4 四個 unit。
    assert_eq!(candidate.span, 4, "span 應覆蓋整段");
    assert_eq!(candidate.start, 0);
    // cost = 該邊界最佳單字候選（續 10888）+ δ 2000。
    let best = session
        .candidates()
        .iter()
        .filter(|item| item.source == CandidateSource::Lexicon)
        .map(|item| item.cost)
        .min()
        .expect("邊界應有詞典候選");
    assert_eq!(candidate.cost, best + 2000, "cost 應為最佳單字候選 + 2000");

    let index = composite_index(&session, "T恤");
    let (immediate, commit_text) = select_and_commit(&mut session, index);
    assert_eq!(immediate, "T恤", "選 T恤 應立即送出");
    assert_eq!(commit_text, "", "commit 區應已清空");
    assert_eq!(session.committed(), "T恤", "累計左文應為 T恤");
}

/// 驗收 2：Shift+A + ㄆㄧㄢˋ → 「A片」。
#[test]
fn a_movie() {
    let Some(ctx) = context() else { return };
    let mut session = new_session(&ctx);
    press_upper(&mut session, 'A');
    press_keys(&mut session, &zh_keys("ㄆㄧㄢˋ"));

    let list = surfaces(&session);
    assert!(list.iter().any(|item| item == "A片"), "實際 {list:?}");
    assert_ne!(list.first().map(String::as_str), Some("A片"));
    let candidate = &session.candidates()[composite_index(&session, "A片")];
    assert_eq!(candidate.reading, "ㄟㄆㄧㄢˋ");
    assert_eq!(candidate.keys.as_deref(), Some("Aqu04"));
    let index = composite_index(&session, "A片");
    let (immediate, _) = select_and_commit(&mut session, index);
    assert_eq!(immediate, "A片");
    assert_eq!(session.committed(), "A片");
}

/// 驗收 3：Shift+A + ㄓㄠˋ + ㄅㄟ → 「A罩杯」（多字單位、兩音節）。
#[test]
fn a_cup() {
    let Some(ctx) = context() else { return };
    let mut session = new_session(&ctx);
    press_upper(&mut session, 'A');
    press_keys(&mut session, &zh_keys("ㄓㄠˋ"));
    press_keys(&mut session, &zh_keys("ㄅㄟ"));

    let list = surfaces(&session);
    assert!(list.iter().any(|item| item == "A罩杯"), "實際 {list:?}");
    assert_ne!(list.first().map(String::as_str), Some("A罩杯"));
    let candidate = &session.candidates()[composite_index(&session, "A罩杯")];
    // 多字單位：罩杯 只允許 1 個字母前綴；reading 含兩個音節。
    assert_eq!(candidate.keys.as_deref(), Some("A5l41o "));
    let index = composite_index(&session, "A罩杯");
    let (immediate, _) = select_and_commit(&mut session, index);
    assert_eq!(immediate, "A罩杯");
    assert_eq!(session.committed(), "A罩杯");
}

/// 驗收 4a：Shift+O + ㄒㄧㄥˊ → 「O型」。
#[test]
fn o_type() {
    let Some(ctx) = context() else { return };
    let mut session = new_session(&ctx);
    press_upper(&mut session, 'O');
    press_keys(&mut session, &zh_keys("ㄒㄧㄥˊ"));

    let list = surfaces(&session);
    assert!(list.iter().any(|item| item == "O型"), "實際 {list:?}");
    let index = composite_index(&session, "O型");
    let (immediate, _) = select_and_commit(&mut session, index);
    assert_eq!(immediate, "O型");
    assert_eq!(session.committed(), "O型");
}

/// 驗收 4b：Shift+A + Shift+B + ㄒㄧㄥˊ → AB 兩個大寫都留字面，「AB型」產生。
#[test]
fn ab_type_two_letter_prefix() {
    let Some(ctx) = context() else { return };
    let mut session = new_session(&ctx);
    press_upper(&mut session, 'A');
    press_upper(&mut session, 'B');
    // 前提：AB 兩個大寫都留字面（各自一個 Literal unit），沒有被吃掉。
    let units = session.units();
    assert!(
        units.len() >= 2
            && units[0].surface == "A"
            && units[1].surface == "B"
            && units[0].lang == Lang::En
            && units[1].lang == Lang::En,
        "AB 應各留一個字面 unit，實際 {:?}",
        units
            .iter()
            .map(|unit| (&unit.surface, &unit.keys))
            .collect::<Vec<_>>()
    );
    press_keys(&mut session, &zh_keys("ㄒㄧㄥˊ"));

    let list = surfaces(&session);
    assert!(
        list.iter().any(|item| item == "AB型"),
        "2 字母前綴（型允許 1,2）應產生 AB型，實際 {list:?}"
    );
    let candidate = &session.candidates()[composite_index(&session, "AB型")];
    assert_eq!(candidate.keys.as_deref(), Some("ABvu/6"));
    // 罩杯 只允許 1 個字母前綴：2 字母時多字單位不產生（型允許 2 才會產生）。
    let index = composite_index(&session, "AB型");
    let (immediate, _) = select_and_commit(&mut session, index);
    assert_eq!(immediate, "AB型");
    assert_eq!(session.committed(), "AB型");
}

/// 驗收 5：純中文 ji3su3 → 候選與 base 逐位元相同。
///
/// base 值凍結自 2026-12-11 的實測（lm-ship 換 BC13_max12 lm.bin 之後的
/// 同一份資料根）；candidate_golden fixture 的 ji3su3 案是同一份契約的逐位元
/// 版本。
#[test]
fn ji3su3_bitwise_unchanged() {
    let Some(ctx) = context() else { return };
    let mut session = new_session(&ctx);
    press_keys(&mut session, "ji3su3");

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
    // 沒有大寫字母時不產生任何 composite：清單裡沒有「字母＋漢字」字面。
    assert!(
        !actual.iter().any(|(surface, _)| {
            surface
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_uppercase())
                && surface
                    .chars()
                    .any(|ch| ('\u{4e00}'..='\u{9fff}').contains(&ch))
        }),
        "純中文不應產生複合候選：{actual:?}"
    );
}

/// 驗收 6：沒有單位字（Shift+T + ㄒㄧㄢ）→ 不產生 composite，只留原本的。
#[test]
fn no_unit_char_no_composite() {
    let Some(ctx) = context() else { return };
    let mut session = new_session(&ctx);
    press_upper(&mut session, 'T');
    press_keys(&mut session, &zh_keys("ㄒㄧㄢ"));

    let list = surfaces(&session);
    assert!(
        !list.iter().any(|surface| {
            surface.starts_with('T')
                && surface
                    .chars()
                    .any(|ch| ('\u{4e00}'..='\u{9fff}').contains(&ch))
        }),
        "ㄒㄧㄢ 解出的字沒有單位字尾，不應產生 composite：{list:?}"
    );
    // 「只留原本的」：這個狀態在 base 沒有候選（實測 2026-12-09），
    // 不產生 composite 時清單必須原狀。
    assert!(list.is_empty(), "原本沒有候選時不應新增：{list:?}");
}
