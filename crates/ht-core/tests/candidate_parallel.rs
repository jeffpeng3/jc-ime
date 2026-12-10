//! 模糊音變體固定由常駐 worker pool 分擔。
//!
//! 不再有開關：同一串按鍵在兩個預設 session 上重播，逐鍵比較完整
//! [`Snapshot`]（含每個候選的字串、讀音、成本、來源與詞性），最後再比對
//! ↓ 開窗與 Enter 送出。pool 與序列候選的逐項等價由
//! `session::core::tests::test_fuzzy_pool_output_matches_serial_item_by_item`
//! 直接比較兩條解碼路徑。資料包不在時整組跳過。

mod support;

use std::sync::Arc;

use ht_core::lattice::InMemoryLexicon;
use ht_core::score::{ScoreContext, ZhLm};
use ht_core::session::{candidate_parallel_stats, Session, SessionConfig};
use ht_core::{Key, KeyCode, Mode};

const LONG_READINGS: &str = "ㄐㄧㄣ ㄊㄧㄢ ㄊㄧㄢ ㄑㄧˋ ㄏㄣˇ ㄏㄠˇ ㄨㄛˇ ㄒㄧㄤˇ ㄑㄩˋ \
    ㄊㄞˊ ㄅㄟˇ ㄔㄜ ㄓㄢˋ ㄈㄨˋ ㄐㄧㄣˋ ㄔ ㄨˇ ㄘㄢ ㄕㄨㄣˋ ㄅㄧㄢˋ ㄇㄞˇ ㄧ ㄅㄟ \
    ㄎㄚ ㄈㄟ ㄇㄧㄥˊ ㄊㄧㄢ ㄗㄠˇ ㄕㄤˋ ㄨㄛˇ ㄇㄣˊ ㄧ ㄑㄧˇ ㄉㄚ ㄐㄧㄝˊ ㄩㄣˋ ㄉㄠˋ \
    ㄍㄨㄥ ㄙ ㄎㄞ ㄏㄨㄟˋ ㄊㄠˊ ㄌㄨㄣˋ ㄒㄧㄣ ㄉㄜ ㄓㄨㄢ ㄢˋ ㄐㄧˋ ㄏㄨㄚˋ ㄒㄧㄚˋ ㄍㄜ \
    ㄒㄧㄥ ㄑㄧ ㄙㄢ ㄕˋ ㄆㄥˊ ㄧㄡˇ ㄉㄜ ㄕㄥ ㄖˋ ㄨㄢˇ ㄕㄤˋ ㄩㄝ ㄗㄞˋ ㄘㄢ ㄊㄧㄥ ㄔ \
    ㄈㄢˋ ㄎㄢˋ ㄉㄧㄢˋ ㄧㄥˇ ㄓㄜˋ ㄐㄧㄢˋ ㄕˋ ㄓㄣ ㄉㄜ ㄏㄣˇ ㄓㄨㄥˋ ㄧㄠˋ ㄛ";

fn session(lexicon: &Arc<InMemoryLexicon>, lm: &Arc<ZhLm>) -> Session {
    let mut config = SessionConfig::new(Mode::Mixed);
    config.zh_lexicon = Some(Arc::clone(lexicon));
    config.zh_ctx = Some(ScoreContext {
        unknown_cost: 30_000,
        ..ScoreContext::default()
    });
    config.zh_lm = Some(Arc::clone(lm));
    Session::new(config)
}

fn keys(readings: &str) -> String {
    let keyboard = ht_core::zh::Keyboard::standard();
    let mut out = String::new();
    for token in readings.split_whitespace() {
        let syllable = ht_core::zh::Syllable::parse(token).expect("合法注音音節");
        out.push_str(&keyboard.keys(&syllable).expect("注音有按鍵"));
    }
    out
}

/// 在兩個預設 session 上重播同一串按鍵，逐鍵比較完整快照。
fn replay(name: &str, lexicon: &Arc<InMemoryLexicon>, lm: &Arc<ZhLm>, readings: &str) {
    let keys = keys(readings);
    let mut first = session(lexicon, lm);
    let mut second = session(lexicon, lm);
    for (index, ch) in keys.chars().enumerate() {
        let left = first.press(Key::char(ch, false));
        let right = second.press(Key::char(ch, false));
        assert_eq!(left, right, "{name} 第 {index} 鍵（{ch:?}）的完整快照不同");
    }
    let left = first.press(Key::new(KeyCode::Down, None, false));
    let right = second.press(Key::new(KeyCode::Down, None, false));
    assert_eq!(left, right, "{name} ↓ 開窗的候選不同");
    let left = first.press(Key::new(KeyCode::Enter, None, false));
    let right = second.press(Key::new(KeyCode::Enter, None, false));
    assert_eq!(left, right, "{name} Enter 後的快照不同");
    assert_eq!(first.commit(), second.commit(), "{name} 送出文字不同");
}

#[test]
fn fuzzy_batches_use_pool_without_any_settings() {
    let Some(fixture) = support::zh_fixture() else {
        ht_testdata::report_missing("缺少 build-zh-bigram，跳過候選平行測試");
        return;
    };
    let lexicon = &fixture.lexicon;
    let lm = &fixture.lm;

    // 單音節：任務預估低於門檻，走序列 fallback，也不該建立 pool。
    replay("單音節 su3", lexicon, lm, "ㄙㄨˇ");
    let stats = candidate_parallel_stats();
    assert_eq!(stats.pool_creations, 0, "單音節不該建立 pool：{stats:?}");
    assert!(
        stats.serial_fallbacks > 0,
        "單音節要留下序列 fallback：{stats:?}"
    );

    // 兩個音節：整批預估仍低於門檻，繼續走序列。
    replay("兩音節", lexicon, lm, "ㄙㄢ ㄕˋ");
    // 20 與 80 音節：不帶任何設定也要用到 pool。
    let syllables: Vec<&str> = LONG_READINGS.split_whitespace().collect();
    replay("20 音節", lexicon, lm, &syllables[..20].join(" "));
    replay("80 音節", lexicon, lm, LONG_READINGS);

    let stats = candidate_parallel_stats();
    assert_eq!(stats.pool_creations, 1, "pool 只能建立一次：{stats:?}");
    assert!(stats.parallel_batches > 0, "長句要走平行批次：{stats:?}");
    assert!(stats.parallel_jobs >= stats.parallel_batches, "{stats:?}");
}
