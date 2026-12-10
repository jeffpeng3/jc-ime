//! `render_latin_plans` 切片越界的 production panic 迴歸測試。
//!
//! `keys-fuzz-golden` 用隨機按鍵序列打到（確定性，非 flake）：Mode::Mixed
//! 依序打 `@ / <S-x> ! u <S-d> Up <S-k> \ ) r m` 這 12 鍵，`Session::press`
//! 在 `rebuild → rebuild_mixed → apply_latin_split` 裡 panic：
//!
//! ```text
//! panic at crates/ht-core/src/session/mixed.rs render_latin_plans
//!   end byte index 3 is out of bounds for string of length 2
//! ```
//!
//! 根因：最後兩鍵結束日文推斷 run。`leave_ja_run_for_mixed` 把按鍵流整段
//! 重播成推斷期間吃掉的原始羅馬字按鍵（`"@/X!u"` → `"rm"`），但
//! `literal_spans` 還留著相對舊按鍵流的位元組位移（Shift 固定的 `X`，
//! `(2,3)`）；`apply_literal_spans` 幫沒被覆蓋的過期 span 生成字面計畫，
//! `render_latin_plans` 對長度 2 的 `"rm"` 切 `text[2..3]` 就 panic。
//!
//! 修法：按鍵流被整段替換時清掉 `literal_spans`（與其他整段重播路徑同一
//! 個慣例）；產生端也不幫放不進目前按鍵流的 span 生成字面計畫。
//!
//! 這 12 鍵是 fuzzer 找到的最小重現：前 11 鍵的任何前綴都不 panic。

use std::sync::Arc;

use ht_core::key::{Key, KeyCode};
use ht_core::mixed::English;
use ht_core::session::{Session, SessionConfig};
use ht_core::Mode;

/// 觸發 panic 的 12 鍵；`<S-x>` 之類是 Shift＋字母。
fn repro_keys() -> Vec<Key> {
    vec![
        Key::char('@', false),
        Key::char('/', false),
        Key::char('x', true),
        Key::char('!', false),
        Key::char('u', false),
        Key::char('d', true),
        Key::new(KeyCode::Up, None, false),
        Key::char('k', true),
        Key::char('\\', false),
        Key::char(')', false),
        Key::char('r', false),
        Key::char('m', false),
    ]
}

fn hermetic_session() -> Session {
    let mut config = SessionConfig::new(Mode::Mixed);
    // 內建原型詞表，結果不依賴機器上的英文資料包。
    config.english = Some(Arc::new(English::new(None)));
    Session::new(config)
}

#[test]
fn fuzz_twelve_keys_does_not_panic() {
    let mut session = hermetic_session();
    for key in repro_keys() {
        session.press(key);
    }
    // 最後一鍵 `m` 結束日文推斷 run：按鍵流重播成 `"rm"`，過期的
    // literal_spans 已清掉；修復前這一步 panic。`r`／`m` 是注音符鍵
    // （ㄐ／ㄩ），空詞庫下照原始注音輸出；`D` 是先前 Shift 固定的字面。
    assert_eq!(session.preedit(), "ㄐㄩD");
    let units: Vec<(&str, &str)> = session
        .units()
        .iter()
        .map(|unit| (unit.surface.as_str(), unit.keys.as_str()))
        .collect();
    assert_eq!(units, vec![("ㄐ", "r"), ("ㄩ", "m"), ("D", "D")]);
    assert_eq!(session.commit(), "ㄐㄩD");
    assert!(session.preedit().is_empty());
}
