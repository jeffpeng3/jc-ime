//! 英數與標點混雜的長串延遲測試。
//!
//! 這是實機回報的形狀：隨機英數加 `; ' , . /`，單鍵 25–30ms，停手後
//! 一兩秒才追上。純小寫 run 的預算測試在 `long_run_latency.rs`；這支測試
//! 另外量混合組，兩組數字分開列，確認混合路徑沒有拖慢原本的快速路徑。
//!
//! 資料包不在時整組跳過；`HT_TESTDATA` 可覆寫資料根目錄。
//! 時間斷言量**CPU time**（共用 helper `ht_testdata::cpu`），只在 release
//! 生效；wall-clock 一併記錄與印出，但不當門檻。實際驗收數字以 release
//! 為準。
//!
//! 1ms 的絕對斷言（情境測試、短／超長字串）依 2026-12-08 裁決 B 兩段式：
//! 1ms 是目標，超過只印警告；5ms 是回歸門檻，超過才失敗。Phase 4 把
//! select 搬離按鍵執行緒後再收緊。相對斷言（3x、2x、p50 成長）維持相對
//! 語意，不改成絕對值。

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ht_core::session::Session;
use ht_core::{Key, Mode};
use ht_testdata::cpu;

mod support;

/// 量測測試一次只跑一個，避免同一支測試程式內的平行負載拉高單鍵時間。
static PERF_LOCK: Mutex<()> = Mutex::new(());

fn perf_guard() -> MutexGuard<'static, ()> {
    PERF_LOCK.lock().unwrap_or_else(|error| error.into_inner())
}

fn real_session(mode: Mode) -> Option<Session> {
    support::zh_session(mode, true)
}

/// 量測用的兩種長串形狀。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// 原本就有快速路徑的純小寫 run。
    Lower,
    /// 英數加 `; ' , . /` 的混合 run。
    Mixed,
}

impl Shape {
    fn name(self) -> &'static str {
        match self {
            Shape::Lower => "lower",
            Shape::Mixed => "mixed",
        }
    }
}

const MIXED_KEYS: &str = "abc;def'ghi,jkl.mno/pqr0123456789";

/// 單鍵目標值：超過只印警告，不失敗。1ms 是使用者感受的門檻。
#[cfg(not(debug_assertions))]
const KEY_TARGET: Duration = Duration::from_millis(1);

/// 單鍵回歸門檻：超過就失敗。2026-12-08 裁決 B：248 字情境最後一鍵實測
/// CPU 1.32–3.69ms（真實計算成本），Phase 4 把 select 搬離按鍵執行緒後
/// 再收緊到 [`KEY_TARGET`]。
#[cfg(not(debug_assertions))]
const KEY_FAIL_BUDGET: Duration = Duration::from_millis(5);

fn sample_key(shape: Shape, index: usize) -> char {
    match shape {
        Shape::Lower => 'z',
        Shape::Mixed => MIXED_KEYS.as_bytes()[index % MIXED_KEYS.len()] as char,
    }
}

fn sample_text(shape: Shape, n: usize) -> String {
    (0..n).map(|index| sample_key(shape, index)).collect()
}

fn has_bopomofo(text: &str) -> bool {
    text.chars()
        .any(|ch| ('\u{3100}'..='\u{312f}').contains(&ch))
}

fn has_kana(text: &str) -> bool {
    text.chars()
        .any(|ch| ('\u{3040}'..='\u{30ff}').contains(&ch))
}

/// 單鍵量測：`cpu` 是斷言門檻，`wall` 只記錄供對照。
#[derive(Clone, Copy, Default)]
struct Sample {
    cpu: Duration,
    wall: Duration,
}

/// 一次長串量測的結果。
struct Typing {
    last: Sample,
    p50: Sample,
    preedit: String,
}

/// 逐鍵量 `press`；回傳最後一鍵、後半段 p50 與最終 preedit。
/// p50 以 CPU time 排序取中位。
fn measure_shape(shape: Shape, n: usize) -> Option<Typing> {
    let mut session = real_session(Mode::Mixed)?;
    let mut last = Sample::default();
    let mut tail = Vec::with_capacity(n / 2 + 1);
    let mut preedit = String::new();
    for index in 0..n {
        let wall = Instant::now();
        let cpu_start = cpu::now();
        let snapshot = session.press(Key::char(sample_key(shape, index), false));
        let sample = Sample {
            cpu: cpu::elapsed(&cpu_start),
            wall: wall.elapsed(),
        };
        preedit = snapshot.preedit;
        if index + 1 == n {
            last = sample;
        }
        if index >= n / 2 {
            tail.push(sample);
        }
    }
    tail.sort_unstable_by_key(|sample| sample.cpu);
    Some(Typing {
        last,
        p50: tail[tail.len() / 2],
        preedit,
    })
}

fn type_keys(keys: &str) -> Option<String> {
    let mut session = real_session(Mode::Mixed)?;
    let mut preedit = String::new();
    for ch in keys.chars() {
        preedit = session.press(Key::char(ch, false)).preedit;
    }
    Some(preedit)
}

/// 長英文詞不能因為尾巴視窗被切成かな或注音。
#[test]
fn long_english_word_stays_literal() {
    let _guard = perf_guard();
    let word = "pneumonoultramicroscopicsilicovolcanoconiosis";
    for keys in [
        word.to_string(),
        format!("{}{word}", "z".repeat(100)),
        format!("{} {word}", "z".repeat(100)),
        format!("{}{word}", "z".repeat(64)),
    ] {
        let Some(preedit) = type_keys(&keys) else {
            ht_testdata::report_missing("缺少 build-zh-bigram，跳過長英文詞測試");
            return;
        };
        assert_eq!(preedit, keys, "長英文詞要原樣字面");
        assert!(!has_kana(&preedit), "不得出現假名：{preedit:?}");
        assert!(!has_bopomofo(&preedit), "不得出現注音：{preedit:?}");
    }
}

/// 長 run 後面的連續注音鏈要整條轉字，且下一個音節還在打時不能退回按鍵。
#[test]
fn long_run_zh_chain_matches_expected() {
    let _guard = perf_guard();
    let z = "z".repeat(100);
    let a = "a".repeat(100);
    for (keys, want) in [
        (format!("{z}ji3su3"), format!("{z}我你")),
        (format!("{z}ji3su3g4"), format!("{z}我你是")),
        (format!("{a}xji3su3"), format!("{a}x我你")),
        (format!("{z}ji3"), format!("{z}我")),
        (format!("{z}su3"), format!("{z}你")),
        (format!("{z}ji3s"), format!("{z}我s")),
        (format!("{z}ji3su"), format!("{z}我ㄋㄧ")),
        (
            format!("{z}ji3pneumonoultramicroscopicsilicovolcanoconiosis"),
            format!("{z}我pneumonoultramicroscopicsilicovolcanoconiosis"),
        ),
        (
            format!("{z}su3{}", "z".repeat(100)),
            format!("{z}su3{}", "z".repeat(100)),
        ),
    ] {
        let Some(preedit) = type_keys(&keys) else {
            ht_testdata::report_missing("缺少 build-zh-bigram，跳過注音鏈測試");
            return;
        };
        assert_eq!(preedit, want, "{keys:?}");
        assert!(!preedit.contains("ji3"), "{keys:?} 退回原始按鍵");
    }
}

/// 逐鍵量最後一鍵；256 字附近的單鍵成本，規則見 [`KEY_TARGET`]／[`KEY_FAIL_BUDGET`]。
fn measure_keys(keys: &str) -> Option<(Sample, String)> {
    let mut session = real_session(Mode::Mixed)?;
    let mut last = Sample::default();
    let mut preedit = String::new();
    for ch in keys.chars() {
        let wall = Instant::now();
        let cpu_start = cpu::now();
        let snapshot = session.press(Key::char(ch, false));
        last = Sample {
            cpu: cpu::elapsed(&cpu_start),
            wall: wall.elapsed(),
        };
        preedit = snapshot.preedit;
    }
    Some((last, preedit))
}

/// 使用者點名的情境在 256 字附近：1ms 是目標，超過只印警告；5ms 是回歸
/// 門檻，超過才失敗。248 字情境的最後一鍵（音節完成鍵）實測 CPU
/// 1.32–3.69ms，是長 literal run 後音節轉換的真實計算成本；Phase 4 把
/// select 搬離按鍵執行緒後再收緊到目標值。
///
/// 先量完全部情境並印出數字，再逐條斷言；失敗時一次看得到所有情境的
/// CPU／wall，不會只看到第一條栽掉的。
#[test]
fn long_run_scenarios_stay_within_budget() {
    let _guard = perf_guard();
    let z240 = "z".repeat(240);
    let z200 = "z".repeat(200);
    let word = "pneumonoultramicroscopicsilicovolcanoconiosis";
    let scenarios = [
        ("z240+ji3su3g4", format!("{z240}ji3su3g4"), "我你是"),
        ("z240+ji3s", format!("{z240}ji3s"), "我s"),
        ("z240+su3", format!("{z240}su3"), "你"),
        ("z200+ji3+z40", format!("{z200}ji3{}", "z".repeat(40)), ""),
        ("word+su3", format!("{word}su3"), "你"),
    ];
    let mut measured = Vec::with_capacity(scenarios.len());
    for (name, keys, suffix) in scenarios {
        let Some((last, preedit)) = measure_keys(&keys) else {
            ht_testdata::report_missing("缺少 build-zh-bigram，跳過 256 字延遲測試");
            return;
        };
        eprintln!(
            "{name}（{} 字）最後一鍵 CPU {:?}（wall {:?}）",
            keys.chars().count(),
            last.cpu,
            last.wall
        );
        measured.push((name, keys, suffix, last, preedit));
    }
    for (name, keys, suffix, last, preedit) in measured {
        assert!(
            preedit.ends_with(suffix),
            "情境 {name}（{keys:?}）尾巴不符：{:?}",
            &preedit[preedit.len().saturating_sub(24)..]
        );
        #[cfg(not(debug_assertions))]
        {
            if last.cpu > KEY_TARGET {
                eprintln!(
                    "警告：{name}（{} 字）最後一鍵 CPU {:?}（wall {:?}）超過目標 {KEY_TARGET:?}，未達失敗門檻 {KEY_FAIL_BUDGET:?}",
                    keys.chars().count(),
                    last.cpu,
                    last.wall
                );
            }
            assert!(
                last.cpu <= KEY_FAIL_BUDGET,
                "{name}（{} 字）最後一鍵 CPU {:?}（wall {:?}）超過回歸門檻 {KEY_FAIL_BUDGET:?}",
                keys.chars().count(),
                last.cpu,
                last.wall
            );
        }
        let _ = last;
    }
}

/// 20／32／64／128／256／512／1024 的每鍵耗時表；`--nocapture` 才看得到。
#[test]
fn long_run_latency_table() {
    let _guard = perf_guard();
    for shape in [Shape::Lower, Shape::Mixed] {
        for n in [20, 32, 64, 128, 256, 512, 1024] {
            let Some(typing) = measure_shape(shape, n) else {
                ht_testdata::report_missing("缺少 build-zh-bigram，跳過長串延遲表");
                return;
            };
            eprintln!(
                "{:<5} n={n:<4} last CPU {:?}（wall {:?}）  p50 CPU {:?}（wall {:?}）",
                shape.name(),
                typing.last.cpu,
                typing.last.wall,
                typing.p50.cpu,
                typing.p50.wall
            );
        }
    }
}

/// 混合標點長串必須整段字面，不能冒出 ㄎㄨㄑㄩ 這類注音。
#[test]
fn mixed_punctuation_long_run_stays_literal() {
    let _guard = perf_guard();
    for n in [32, 64, 128, 256] {
        let Some(typing) = measure_shape(Shape::Mixed, n) else {
            ht_testdata::report_missing("缺少 build-zh-bigram，跳過混合長串字面測試");
            return;
        };
        assert!(
            !has_bopomofo(&typing.preedit),
            "{n} 字混合長串出現注音：{:?}",
            typing.preedit
        );
        assert_eq!(
            typing.preedit,
            sample_text(Shape::Mixed, n),
            "{n} 字混合長串"
        );
    }
}

/// 混合標點長串的單鍵成本不能隨總長度線性上升。
///
/// 時間斷言只在 release 生效；debug 建置的常數與最佳化都慢一個量級。比較用
/// 最後一鍵的 CPU time，並給 200µs 的下限，避免單次量測抖動誤判。
#[test]
fn mixed_punctuation_long_run_cost_stays_flat() {
    let _guard = perf_guard();
    let Some(small) = measure_shape(Shape::Mixed, 64) else {
        ht_testdata::report_missing("缺少 build-zh-bigram，跳過混合長串延遲測試");
        return;
    };
    let Some(large) = measure_shape(Shape::Mixed, 256) else {
        ht_testdata::report_missing("缺少 build-zh-bigram，跳過混合長串延遲測試");
        return;
    };
    #[cfg(not(debug_assertions))]
    {
        let floor = Duration::from_micros(200);
        let budget = std::cmp::max(small.last.cpu, floor) * 3;
        assert!(
            large.last.cpu <= budget,
            "混合長串 256 字最後一鍵 CPU {:?}（wall {:?}），超過 64 字 {:?} 的三倍（預算 {budget:?}）",
            large.last.cpu,
            large.last.wall,
            small.last.cpu
        );
    }
    let _ = (small, large);
}

/// 短字串與超長字串都要維持字面且成本有界。
///
/// 20 字沒有長 run，走原本的完整規劃；512／1024 字只規劃 16 字尾巴。
/// 時間規則與情境測試相同：1ms 是目標（超過只警告），5ms 是回歸門檻
/// （超過才失敗），Phase 4 把 select 搬離按鍵執行緒後再收緊。
#[test]
fn short_and_very_long_compositions_stay_flat() {
    let _guard = perf_guard();
    for shape in [Shape::Lower, Shape::Mixed] {
        for n in [20, 512, 1024] {
            let Some(typing) = measure_shape(shape, n) else {
                ht_testdata::report_missing("缺少 build-zh-bigram，跳過短／超長字串測試");
                return;
            };
            assert_eq!(
                typing.preedit,
                sample_text(shape, n),
                "{} {n} 字要完整字面",
                shape.name()
            );
            #[cfg(not(debug_assertions))]
            {
                if typing.last.cpu > KEY_TARGET {
                    eprintln!(
                        "警告：{} {n} 字最後一鍵 CPU {:?}（wall {:?}）超過目標 {KEY_TARGET:?}，未達失敗門檻 {KEY_FAIL_BUDGET:?}",
                        shape.name(),
                        typing.last.cpu,
                        typing.last.wall
                    );
                }
                assert!(
                    typing.last.cpu <= KEY_FAIL_BUDGET,
                    "{} {n} 字最後一鍵 CPU {:?}（wall {:?}）超過回歸門檻 {KEY_FAIL_BUDGET:?}",
                    shape.name(),
                    typing.last.cpu,
                    typing.last.wall
                );
            }
        }
    }
}

/// 純小寫長串的既有快速路徑不能被混合路徑拖慢，也不能被改寫。
#[test]
fn pure_lowercase_long_run_stays_fast_and_literal() {
    let _guard = perf_guard();
    let Some(small) = measure_shape(Shape::Lower, 64) else {
        ht_testdata::report_missing("缺少 build-zh-bigram，跳過純小寫長串測試");
        return;
    };
    let Some(large) = measure_shape(Shape::Lower, 256) else {
        ht_testdata::report_missing("缺少 build-zh-bigram，跳過純小寫長串測試");
        return;
    };
    assert_eq!(large.preedit, "z".repeat(256));
    #[cfg(not(debug_assertions))]
    {
        let budget = std::cmp::max(small.last.cpu, Duration::from_millis(8)) * 3;
        assert!(
            large.last.cpu <= budget,
            "純小寫 256 字最後一鍵 CPU {:?}（wall {:?}），超過 64 字 {:?} 的三倍（預算 {budget:?}）",
            large.last.cpu,
            large.last.wall,
            small.last.cpu
        );
    }
    let _ = (small, large);
}
