//! 候選平行化的逐項等價與 pool 生命週期。
//!
//! 同一串按鍵分別在 `candidate_parallel = false` 與 `true` 的 session 上
//! 重播，逐鍵比較完整 [`Snapshot`]（含每個候選的字串、讀音、成本、來源與
//! 詞性），最後再比對 ↓ 開窗與 Enter 送出。資料包不在時整組跳過。

mod support;

use std::sync::Arc;

use jc_core::lattice::InMemoryLexicon;
use jc_core::score::{ScoreContext, ZhLm};
use jc_core::session::{candidate_parallel_stats, Session, SessionConfig};
use jc_core::{Key, KeyCode, Mode};

const LONG_READINGS: &str = "ㄐㄧㄣ ㄊㄧㄢ ㄊㄧㄢ ㄑㄧˋ ㄏㄣˇ ㄏㄠˇ ㄨㄛˇ ㄒㄧㄤˇ ㄑㄩˋ \
    ㄊㄞˊ ㄅㄟˇ ㄔㄜ ㄓㄢˋ ㄈㄨˋ ㄐㄧㄣˋ ㄔ ㄨˇ ㄘㄢ ㄕㄨㄣˋ ㄅㄧㄢˋ ㄇㄞˇ ㄧ ㄅㄟ \
    ㄎㄚ ㄈㄟ ㄇㄧㄥˊ ㄊㄧㄢ ㄗㄠˇ ㄕㄤˋ ㄨㄛˇ ㄇㄣˊ ㄧ ㄑㄧˇ ㄉㄚ ㄐㄧㄝˊ ㄩㄣˋ ㄉㄠˋ \
    ㄍㄨㄥ ㄙ ㄎㄞ ㄏㄨㄟˋ ㄊㄠˊ ㄌㄨㄣˋ ㄒㄧㄣ ㄉㄜ ㄓㄨㄢ ㄢˋ ㄐㄧˋ ㄏㄨㄚˋ ㄒㄧㄚˋ ㄍㄜ \
    ㄒㄧㄥ ㄑㄧ ㄙㄢ ㄕˋ ㄆㄥˊ ㄧㄡˇ ㄉㄜ ㄕㄥ ㄖˋ ㄨㄢˇ ㄕㄤˋ ㄩㄝ ㄗㄞˋ ㄘㄢ ㄊㄧㄥ ㄔ \
    ㄈㄢˋ ㄎㄢˋ ㄉㄧㄢˋ ㄧㄥˇ ㄓㄜˋ ㄐㄧㄢˋ ㄕˋ ㄓㄣ ㄉㄜ ㄏㄣˇ ㄓㄨㄥˋ ㄧㄠˋ ㄛ";

fn session(lexicon: &Arc<InMemoryLexicon>, lm: &Arc<ZhLm>, parallel: bool) -> Session {
    let mut config = SessionConfig::new(Mode::Mixed);
    config.zh_lexicon = Some(Arc::clone(lexicon));
    config.zh_ctx = Some(ScoreContext {
        unknown_cost: 30_000,
        ..ScoreContext::default()
    });
    config.zh_lm = Some(Arc::clone(lm));
    config.candidate_parallel = parallel;
    Session::new(config)
}

fn keys(readings: &str) -> String {
    let keyboard = jc_core::zh::Keyboard::standard();
    let mut out = String::new();
    for token in readings.split_whitespace() {
        let syllable = jc_core::zh::Syllable::parse(token).expect("合法注音音節");
        out.push_str(&keyboard.keys(&syllable).expect("注音有按鍵"));
    }
    out
}

fn replay(name: &str, lexicon: &Arc<InMemoryLexicon>, lm: &Arc<ZhLm>, readings: &str) {
    let keys = keys(readings);
    let mut serial = session(lexicon, lm, false);
    let mut parallel = session(lexicon, lm, true);
    for (index, ch) in keys.chars().enumerate() {
        let left = serial.press(Key::char(ch, false));
        let right = parallel.press(Key::char(ch, false));
        assert_eq!(left, right, "{name} 第 {index} 鍵（{ch:?}）的完整快照不同");
    }
    let left = serial.press(Key::new(KeyCode::Down, None, false));
    let right = parallel.press(Key::new(KeyCode::Down, None, false));
    assert_eq!(left, right, "{name} ↓ 開窗的候選不同");
    let left = serial.press(Key::new(KeyCode::Enter, None, false));
    let right = parallel.press(Key::new(KeyCode::Enter, None, false));
    assert_eq!(left, right, "{name} Enter 後的快照不同");
    assert_eq!(serial.commit(), parallel.commit(), "{name} 送出文字不同");
}

#[test]
fn parallel_candidates_match_serial_and_pool_is_reused() {
    let Some(fixture) = support::zh_fixture() else {
        jc_testdata::report_missing("缺少 build-zh-bigram，跳過候選平行等價測試");
        return;
    };
    let lexicon = &fixture.lexicon;
    let lm = &fixture.lm;

    // 單音節：任務預估低於門檻，走序列 fallback。
    replay("單音節 su3", lexicon, lm, "ㄙㄨˇ");
    // 兩個音節：第一個會真的送進 pool 的案例。
    replay("兩音節", lexicon, lm, "ㄙㄢ ㄕˋ");
    // 長句：尾巴視窗與模糊音高峰。
    let syllables: Vec<&str> = LONG_READINGS.split_whitespace().collect();
    replay("20 音節", lexicon, lm, &syllables[..20].join(" "));
    replay("80 音節", lexicon, lm, LONG_READINGS);

    let stats = candidate_parallel_stats();
    assert_eq!(stats.pool_creations, 1, "pool 只能建立一次：{stats:?}");
    assert!(stats.parallel_batches > 0, "長句要走平行批次：{stats:?}");
    assert!(stats.parallel_jobs >= stats.parallel_batches, "{stats:?}");
    assert!(
        stats.serial_fallbacks > 0,
        "單音節要留下序列 fallback：{stats:?}"
    );
}
