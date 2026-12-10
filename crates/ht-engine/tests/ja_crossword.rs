//! 跨語言詞（拉丁字母＋日文）走引擎實際路徑的 regression。
//!
//! Mozc 匯入的 ja pack 帶有拉丁詞面的詞條（例如 `Tシャツ` 讀音 `てぃーしゃつ`、
//! `OL` 讀音 `おーえる`）。這裡用出貨資料鎖住兩個現在打得到的情況：
//!
//! - 混合 lane 以讀音 `texi-shatsu` 得到單一候選 `Tシャツ`（詞典路徑）。
//! - 只走羅馬字的日文入口（`ja_only`）以 `o-eru` 得到 `OL`；同一個讀音在
//!   預設混合 lane 會被注音搶走 `o`，只剩かな，這是 lane 路由的限制，不是
//!   詞典缺口。
//!
//! 打不到的詞（`B級グルメ`、`IT`、`PDF`、`Wi-Fi`）只記在任務報告，不寫成
//! `#[ignore]`。缺資料時走 `ht_testdata::report_missing`，`HT_REQUIRE_DATA=1`
//! 會直接失敗，不會 SKIP 後算通過。

use ht_core::session::Session;
use ht_core::{Key, Mode};

mod support;

fn session(data: &ht_engine::loader::EngineData) -> Session {
    Session::new(data.session_config(Mode::Mixed))
}

fn type_keys(session: &mut Session, keys: &str) {
    for ch in keys.chars() {
        session.press(Key::char(ch, ch.is_ascii_uppercase()));
    }
}

fn surfaces(session: &Session) -> Vec<String> {
    session
        .candidates()
        .iter()
        .map(|candidate| candidate.surface.clone())
        .collect()
}

/// `Tシャツ` 是詞典候選：讀音 `てぃーしゃつ` 一次轉成整個詞，不是 `T`＋`シャツ`
/// 兩段，也不是大寫字母的字面規則。
#[test]
fn t_shirt_is_a_dictionary_candidate() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };

    let mut s = session(data);
    type_keys(&mut s, "texi-shatsu");
    s.ja_live_idle();
    assert_eq!(s.preedit(), "Tシャツ", "讀音 てぃーしゃつ 的轉換");
    assert_eq!(
        s.units()
            .iter()
            .map(|unit| (unit.surface.clone(), unit.keys.clone()))
            .collect::<Vec<_>>(),
        [
            ("T".to_string(), "T".to_string()),
            ("シャ".to_string(), "sha".to_string()),
            ("ツ".to_string(), "tsu".to_string())
        ],
        "整個讀音是一個候選，不是逐字母字面"
    );
    let list = surfaces(&s);
    assert_eq!(list[0], "Tシャツ", "[0] 是詞典首選：{list:?}");
    assert_eq!(s.commit(), "Tシャツ");
}

/// `OL` 也是詞典候選，但只在只走羅馬字的日文入口打得到；混合 lane 的第一個
/// `o` 會被注音拿走，這裡鎖住 ja_only 的正向行為。
#[test]
fn ol_is_a_dictionary_candidate_in_romaji_only_lane() {
    let Some(data) = support::data() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };

    let mut config = data.session_config(Mode::Mixed);
    config.ja_only = true;
    let mut s = Session::new(config);
    type_keys(&mut s, "o-eru");
    s.ja_live_idle();
    assert_eq!(s.preedit(), "OL", "讀音 おーえる 的轉換");
    let list = surfaces(&s);
    assert_eq!(list[0], "OL", "[0] 是詞典首選：{list:?}");
    assert_eq!(s.commit(), "OL");
}
