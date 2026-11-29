//! 注音長句的每鍵延遲與尾巴視窗回歸。
//!
//! 80 個音節的逐鍵 `press` 只能重解尾巴；時間斷言只在 release 生效，
//! debug 建置只驗證行為。資料包不在時整組跳過。

use std::sync::Arc;
use std::time::{Duration, Instant};

use jc_core::lattice::{InMemoryLexicon, LexEntry};
use jc_core::score::{probability_cost, BigramLm, ScoreContext, ZhLm};
use jc_core::session::{Session, SessionConfig};
use jc_core::{Key, KeyCode, Mode};

const LONG_READINGS: &str = "ㄐㄧㄣ ㄊㄧㄢ ㄊㄧㄢ ㄑㄧˋ ㄏㄣˇ ㄏㄠˇ ㄨㄛˇ ㄒㄧㄤˇ ㄑㄩˋ \
    ㄊㄞˊ ㄅㄟˇ ㄔㄜ ㄓㄢˋ ㄈㄨˋ ㄐㄧㄣˋ ㄔ ㄨˇ ㄘㄢ ㄕㄨㄣˋ ㄅㄧㄢˋ ㄇㄞˇ ㄧ ㄅㄟ \
    ㄎㄚ ㄈㄟ ㄇㄧㄥˊ ㄊㄧㄢ ㄗㄠˇ ㄕㄤˋ ㄨㄛˇ ㄇㄣˊ ㄧ ㄑㄧˇ ㄉㄚ ㄐㄧㄝˊ ㄩㄣˋ ㄉㄠˋ \
    ㄍㄨㄥ ㄙ ㄎㄞ ㄏㄨㄟˋ ㄊㄠˇ ㄌㄨㄣˋ ㄒㄧㄣ ㄉㄜ ㄓㄨㄢ ㄢˋ ㄐㄧˋ ㄏㄨㄚˋ ㄒㄧㄚˋ ㄍㄜ \
    ㄒㄧㄥ ㄑㄧ ㄙㄢ ㄕˋ ㄆㄥˊ ㄧㄡˇ ㄉㄜ ㄕㄥ ㄖˋ ㄨㄢˇ ㄕㄤˋ ㄩㄝ ㄗㄞˋ ㄘㄢ ㄊㄧㄥ ㄔ \
    ㄈㄢˋ ㄎㄢˋ ㄉㄧㄢˋ ㄧㄥˇ ㄓㄜˋ ㄐㄧㄢˋ ㄕˋ ㄓㄣ ㄉㄜ ㄏㄣˇ ㄓㄨㄥˋ ㄧㄠˋ ㄛ";

/// 80 音節在目前統計資料上的完整輸出（臺／台與「嘚」等字形相同）。
const EXPECTED: &str = "今天天氣很好我想去臺北車站附近吃午餐順便買一杯咖啡明天早上我們一起搭捷運到公司開會討論新嘚專案計畫下哥星期三是朋友嘚生日晚上約在餐廳吃飯看電影這件事真嘚很重要喔";

fn real_session() -> Option<Session> {
    let root = jc_testdata::root()?;
    if !root.join("build-zh-bigram/manifest.json").is_file() {
        return None;
    }
    let bundle =
        jc_data::zh::Bundle::open_split(root.join("build-zh"), root.join("build-zh-bigram"))
            .expect("shipped 注音資料包要能載入");
    let lm = ZhLm::from_lm(bundle.lm);
    let mut lexicon = InMemoryLexicon::new();
    for view in bundle.lexicon.entries() {
        let unigram = lm.uni(view.surface);
        let cost = probability_cost(view.prw as f64).saturating_add(probability_cost(unigram));
        lexicon.push(LexEntry::new(
            view.surface,
            bundle.lexicon.reading(view.index),
            cost,
            0,
        ));
    }
    let mut config = SessionConfig::new(Mode::Mixed);
    config.zh_lexicon = Some(Arc::new(lexicon));
    config.zh_ctx = Some(ScoreContext {
        unknown_cost: 30_000,
        ..ScoreContext::default()
    });
    config.zh_lm = Some(Arc::new(lm));
    Some(Session::new(config))
}

fn percentile(values: &mut [Duration], p: f64) -> Duration {
    values.sort_unstable();
    let index = ((values.len() - 1) as f64 * p).round() as usize;
    values[index.min(values.len() - 1)]
}

fn keys_for(count: usize) -> String {
    let keyboard = jc_core::zh::Keyboard::standard();
    let mut keys = String::new();
    for reading in LONG_READINGS.split_whitespace().take(count) {
        let syllable = jc_core::zh::Syllable::parse(reading).expect("合法注音音節");
        keys.push_str(&keyboard.keys(&syllable).expect("注音有按鍵"));
    }
    keys
}

fn type_prefix(session: &mut Session, count: usize) -> (Vec<Duration>, String) {
    let mut samples = Vec::new();
    let mut preedit = String::new();
    for ch in keys_for(count).chars() {
        let started = Instant::now();
        preedit = session.press(Key::char(ch, false)).preedit;
        samples.push(started.elapsed());
    }
    (samples, preedit)
}

/// 80 音節的每鍵 p95 與 ↓ 開窗都要維持在短句的量級。
#[test]
fn long_zh_per_key_cost_stays_flat() {
    let Some(mut session) = real_session() else {
        jc_testdata::report_missing("缺少 build-zh-bigram，跳過注音長句延遲測試");
        return;
    };
    let (samples, preedit) = type_prefix(&mut session, 80);
    assert_eq!(preedit, EXPECTED, "長句輸出不得因視窗而改變");
    let units = session.units();
    assert_eq!(units.len(), 80, "80 個音節各一個 unit");
    let surfaces: String = units.iter().map(|unit| unit.surface.as_str()).collect();
    assert_eq!(surfaces, preedit, "units 串接要等於 preedit");
    assert!(
        units.iter().all(|unit| !unit.keys.is_empty()),
        "每個 unit 都要保留原始按鍵"
    );
    let last = samples.last().copied().unwrap_or_default();
    let mut values = samples;
    let p50 = percentile(&mut values, 0.50);
    let p95 = percentile(&mut values, 0.95);
    eprintln!("80 音節：p50={p50:?} p95={p95:?} last={last:?}");
    #[cfg(not(debug_assertions))]
    {
        assert!(
            p95 < Duration::from_millis(30),
            "80 音節每鍵 p95 {p95:?} 超過 30ms"
        );
        assert!(
            p50 * 2 < Duration::from_millis(20),
            "80 音節每鍵 p50 {p50:?} 已超過短句量級"
        );
    }
    let started = Instant::now();
    let opened = session.press(Key::new(KeyCode::Down, None, false));
    let open = started.elapsed();
    assert!(!opened.candidates.is_empty(), "↓ 要開候選窗");
    #[cfg(not(debug_assertions))]
    assert!(
        open < Duration::from_millis(30),
        "↓ 開窗 {open:?} 超過 30ms"
    );
    let _ = open;
}

/// 每鍵 p50 不能隨組字長度線性上升；20 與 80 音節要在同一個量級。
#[test]
fn long_zh_p50_does_not_grow_with_length() {
    let Some(mut short) = real_session() else {
        jc_testdata::report_missing("缺少 build-zh-bigram，跳過注音長句 p50 測試");
        return;
    };
    let Some(mut long) = real_session() else {
        return;
    };
    let (mut small, _) = type_prefix(&mut short, 20);
    let (mut large, _) = type_prefix(&mut long, 80);
    let small = percentile(&mut small, 0.50);
    let large = percentile(&mut large, 0.50);
    eprintln!("每鍵 p50：20 音節 {small:?}，80 音節 {large:?}");
    #[cfg(not(debug_assertions))]
    {
        let floor = Duration::from_micros(50);
        let budget = std::cmp::max(small, floor) * 2;
        assert!(
            large <= budget,
            "80 音節每鍵 p50 {large:?} 超過 20 音節 {small:?} 的兩倍（預算 {budget:?}）"
        );
    }
    let _ = (small, large);
}
