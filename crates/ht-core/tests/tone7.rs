//! 真實注音資料的回歸測試：輕聲按鍵延遲與字元邊界 panic。
//!
//! 資料包不在時整組跳過；`HT_TESTDATA` 可覆寫資料根目錄。
//!
//! 延遲預算量的是**執行緒 CPU time**（共用 helper `ht_testdata::cpu`），不是
//! wall-clock。全量 nextest 會讓多個重測試同時排隊，wall-clock 會被排程與
//! 其他測試拉長，CPU time 才反映這次按鍵真正花掉多少計算。失敗訊息同時印出
//! 兩者，方便分辨「真的算太久」與「只是被排隊」。
//!
//! ## 為什麼一個讀值不夠：Windows 的 tick 量化
//!
//! Windows 的 `GetThreadTimes` 以 `KeMaximumIncrement`（15.625ms）為單位累加
//! 執行緒 CPU，單一次讀值的記帳誤差上限就是 1 tick。0.3.5 的 CI 就是這樣紅的：
//! 真實成本 47.5ms（wall-clock）被記成 4 tick = 62.5ms，於是「每鍵 ≤ 50ms」
//! 的斷言在程式完全沒變慢的情況下落紅。
//!
//! 這裡改成量**連續窗**：同一個 session 狀態重建 `reps` 次、每次都從頭打完
//! `keys[..=i]`，整段只用一次 `cpu::now()`／`cpu::elapsed()` 收窗。窗本身的
//! 誤差上限仍是 1 tick，但換算成「每鍵成本」要再除以窗內的重複次數——
//! [`MIN_REPS`] 次把 1 tick 壓到 0.5ms 以下，佔 [`KEY_BUDGET`] 的 1%。
//! 窗同時要跨滿 [`MIN_WINDOW`]（10 tick），兩個條件都只是讓量測更穩，
//! 斷言本身仍然是「單鍵 CPU ≤ 50ms」，門檻沒有動。
//!
//! 第 i 鍵的成本 = 「打完 `keys[..=i]`」的每輪平均 − 「打完 `keys[..i]`」的
//! 每輪平均。前綴成本（含 session 重建、前幾個鍵）在兩個窗裡都有，相減就
//! 抵掉，不會被算成這一鍵的成本；而被測的鍵在哪一版變慢，就只有那一鍵的
//! 差值變大，所以「真的變慢 2 倍」一樣會紅。

use std::sync::Arc;
use std::time::{Duration, Instant};

use ht_core::lattice::{InMemoryLexicon, LexEntry};
use ht_core::session::{Session, SessionConfig};
use ht_core::{Key, Mode};
use ht_testdata::cpu;

mod support;

/// 一次按鍵允許的最長 CPU 時間；超過就是使用者感受到的卡鍵。
const KEY_BUDGET: Duration = Duration::from_millis(50);

/// Windows 執行緒 CPU 時鐘的累加單位（`KeMaximumIncrement` = 15.625ms），奈秒。
///
/// Unix 的 `CLOCK_THREAD_CPUTIME_ID` 解析度遠高於此；這個常數只是把量測窗
/// 的大小綁在**最粗的**那個平台上。
const TICK_NANOS: u64 = 15_625_000;

/// 量測窗至少要跨 10 個 tick；比這短的時候，1 tick 的記帳誤差就吃掉門檻的
/// 一大塊（3 tick 的窗被記成 4 tick 就是 31%）。
const MIN_WINDOW: Duration = Duration::from_nanos(TICK_NANOS * 10);

/// 每個量測窗至少重複幾次。窗的誤差上限是 1 tick，除以 32 之後 ≤ 0.49ms，
/// 也就是 [`KEY_BUDGET`] 的 1%；本機實測的每鍵成本遠小於此，原本只需 1 次。
const MIN_REPS: u32 = 32;

/// 重複次數的保險上限，避免被測成本趨近 0（例如按鍵被最佳化掉）時轉不停。
const MAX_REPS: u32 = 4_000;

/// 延遲預算測試打的鍵：`gp6au42k7` 會轉成「神秘的」，第 9 鍵是整串轉字。
const KEYS: &str = "gp6au42k7";

fn real_session(mode: Mode) -> Option<Session> {
    real_session_with_lm(mode, true)
}

fn real_session_with_lm(mode: Mode, with_lm: bool) -> Option<Session> {
    support::zh_session(mode, with_lm)
}

fn press(session: &mut Session, keys: &str) -> String {
    let mut preedit = String::new();
    for ch in keys.chars() {
        preedit = session.press(Key::char(ch, false)).preedit;
    }
    preedit
}

/// 一次連續量測窗。
#[derive(Debug)]
struct Window {
    /// 窗內重建並重打的次數。
    reps: u32,
    /// 整個窗的執行緒 CPU time。
    cpu: Duration,
    /// 整個窗的 wall-clock；只在失敗訊息裡用來分辨「算太久」與「被排隊」。
    wall: Duration,
    /// 最後一次打完的 preedit。
    preedit: String,
}

/// 量一個窗：`new_session` 每次給一個乾淨的 session，窗內重複打完 `keys`。
///
/// 起點只取一次、終點只取一次，所以整段是**單一**的連續窗，而不是每次重複
/// 各量一個小值再加總（後者會讓每個小值的 1 tick 誤差疊起來）。
fn measure_window(new_session: &mut impl FnMut() -> Session, keys: &str) -> Window {
    let cpu_start = cpu::now();
    let wall_start = Instant::now();
    let mut reps = 0u32;
    loop {
        let mut session = new_session();
        let preedit = press(&mut session, keys);
        reps += 1;
        let spent = cpu::elapsed(&cpu_start);
        if reps >= MAX_REPS || (reps >= MIN_REPS && spent >= MIN_WINDOW) {
            return Window {
                reps,
                cpu: spent,
                wall: wall_start.elapsed(),
                preedit,
            };
        }
    }
}

/// 把窗換算成「打完這串鍵一次」的 CPU time；第 i 個值是第 i 個窗與前一個窗
/// 的每輪平均之差，也就是第 i 鍵自己的成本。
///
/// 用 `i128` 是因為相鄰兩窗相減可能微幅為負（時鐘量化的雜訊），
/// `Duration` 相減會 panic；負值就是「這一鍵的量化成本小於雜訊」，本來就該過。
fn per_key_nanos(windows: &[(u32, u128)]) -> Vec<i128> {
    let mut out = Vec::with_capacity(windows.len());
    let mut prev = 0i128;
    for &(reps, cpu_nanos) in windows {
        let mean = cpu_nanos as i128 / i128::from(reps.max(1));
        out.push(mean - prev);
        prev = mean;
    }
    out
}

/// 逐鍵斷言「這一鍵的 CPU 成本 < [`KEY_BUDGET`]」，回傳整串打完的 preedit。
fn assert_within_budget(
    label: &str,
    keys: &str,
    new_session: &mut impl FnMut() -> Session,
) -> String {
    // 熱身：資料包的第一次載入（lexicon／LM）會落在第一個窗裡，先付掉。
    let mut warm = new_session();
    press(&mut warm, keys);

    let mut windows = Vec::with_capacity(keys.len());
    let mut details = Vec::with_capacity(keys.len());
    for i in 0..keys.len() {
        let window = measure_window(new_session, &keys[..=i]);
        details.push((window.reps, window.cpu, window.wall, window.preedit));
        windows.push((window.reps, window.cpu.as_nanos()));
    }

    let per_key = per_key_nanos(&windows);
    for (i, ch) in keys.char_indices() {
        let (reps, cpu, wall, _) = &details[i];
        let prev = if i == 0 {
            (1u32, Duration::ZERO)
        } else {
            (details[i - 1].0, details[i - 1].1)
        };
        let cost_ms = per_key[i] as f64 / 1e6;
        let budget_ms = KEY_BUDGET.as_secs_f64() * 1e3;
        assert!(
            per_key[i] < KEY_BUDGET.as_nanos() as i128,
            "{label}按鍵 {ch:?} 每鍵 CPU time {cost_ms:.2}ms，超過 {budget_ms:.0}ms\
             （窗 {reps} 次重複共 {cpu:?}，前綴窗 {} 次共 {:?}；wall-clock {wall:?}）；\
             目前 preedit={:?}",
            prev.0,
            prev.1,
            details[i].3,
        );
    }

    let (_, _, _, preedit) = details.pop().expect("至少要有一個窗");
    preedit
}

#[test]
fn tone7_key_stays_within_budget() {
    if real_session(Mode::Mixed).is_none() {
        ht_testdata::report_missing("缺少 build-zh-bigram，跳過延遲測試");
        return;
    }
    let mut new_session =
        || support::zh_session(Mode::Mixed, true).expect("資料包剛才檢查過，不該不見");
    let preedit = assert_within_budget("有 bigram 時", KEYS, &mut new_session);
    assert_eq!(preedit, "神秘的");
}

#[test]
fn tone7_without_bigram_stays_within_budget() {
    if real_session_with_lm(Mode::Mixed, false).is_none() {
        ht_testdata::report_missing("缺少 build-zh-bigram，跳過無 bigram 延遲測試");
        return;
    }
    let mut new_session =
        || support::zh_session(Mode::Mixed, false).expect("資料包剛才檢查過，不該不見");
    let preedit = assert_within_budget("無 bigram 時", KEYS, &mut new_session);
    assert_eq!(preedit, "神秘的");
}

#[test]
fn tone7_fourth_syllable_never_reverts_both_characters() {
    let Some(mut session) = real_session(Mode::Mixed) else {
        ht_testdata::report_missing("缺少 build-zh-bigram，跳過重算測試");
        return;
    };
    press(&mut session, "gp6au42k");
    let snapshot = session.press(Key::char('4', false));
    assert!(
        snapshot.preedit.starts_with("神秘"),
        "第四鍵不得把前兩個字同時退回原始注音：{:?}",
        snapshot.preedit
    );
}

#[test]
fn tone7_then_au4_does_not_panic() {
    let Some(mut session) = real_session(Mode::Mixed) else {
        ht_testdata::report_missing("缺少 build-zh-bigram，跳過 panic 回歸測試");
        return;
    };
    let preedit = press(&mut session, "gp6au42k7au4");
    assert!(
        preedit.starts_with("神秘"),
        "續打ㄇㄧ後仍應保留已轉換的字：{preedit:?}"
    );
}

/// 這個分支從 v0.1.21 開出，還沒有 `fix-early-zh-convert` 的多音節規則；
/// 從 v0.1.22 起，同一個 run 裡未完成的 `ㄨㄢ` 才不會提早轉字。
///
/// `j0w96` 是行為探針：有規則時停在 `ㄨㄢ台`，沒有時已經變成 `灣台`。
/// 探針只選期望值，實際輸出仍逐字比對。
fn keeps_unfinished_zhuyin() -> bool {
    let mut lex = InMemoryLexicon::new();
    lex.push(LexEntry::new("台", "ㄊㄞˊ", 0, 0));
    lex.push(LexEntry::new("灣", "ㄨㄢ", 0, 0));
    let mut config = SessionConfig::new(Mode::Mixed);
    config.zh_lexicon = Some(Arc::new(lex));
    let mut session = Session::new(config);
    press(&mut session, "j0w96") == "ㄨㄢ台"
}

#[test]
fn existing_zh_sequences_stay_stable() {
    fn assert_sequence(keys: &str, expected: &str) {
        let Some(mut session) = real_session(Mode::Mixed) else {
            ht_testdata::report_missing("缺少 build-zh-bigram，跳過既有序列測試");
            return;
        };
        assert_eq!(press(&mut session, keys), expected, "序列 {keys:?}");
    }

    assert_sequence("au42k7", "密的");
    assert_sequence("w96j0", "台ㄨㄢ");
    if keeps_unfinished_zhuyin() {
        assert_sequence("w96j0w96j0", "台ㄨㄢ台ㄨㄢ");
        assert_sequence("w96j0w96j0 ", "台ㄨㄢ台灣");
    } else {
        // v0.1.21 基底：同一個 run 的未完成音節仍會提早轉字。
        assert_sequence("w96j0w96j0", "台灣台灣");
        assert_sequence("w96j0w96j0 ", "台灣台灣");
    }
}

/// 模擬驗證：Linux 上拿不到 Windows 的 `GetThreadTimes`，所以把「1 tick 的
/// 記帳誤差」直接加在量測值上，跑同一套 [`per_key_nanos`] 換算。
///
/// 真值用本機 debug 實測的累積成本（`MEASURED_PREFIX_NS`），再整體乘上
/// 倍率模擬「程式變慢」。誤差模型是 `measured = true ± 1 tick`：`GetThreadTimes`
/// 以 tick 累加，單一窗的邊界誤差不可能超過一個 tick，而 `±1` 已經是這個
/// 模型的最壞情況。
#[test]
fn simulated_tick_quantisation_keeps_the_budget_honest() {
    /// 本機 debug 實測「打完前 i+1 鍵」的累積 CPU time（奈秒，無 bigram）。
    /// 第 9 鍵（`7`，整串轉字）約 20ms，其餘都 ≤ 5ms。
    const MEASURED_PREFIX_NS: [u64; 9] = [
        275_712, 758_752, 3_789_520, 3_815_360, 3_838_064, 8_678_720, 8_728_080, 8_777_376,
        28_840_224,
    ];
    /// 模擬次數。
    const ROUNDS: u32 = 512;
    let budget = KEY_BUDGET.as_nanos() as i128;

    /// 決定性的 LCG，讓模擬可重現。
    struct Lcg(u64);

    impl Lcg {
        fn unit(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 11) as f64) / ((1u64 << 53) as f64)
        }

        /// ±1 tick 的均勻雜訊。
        fn noise_nanos(&mut self) -> f64 {
            (self.unit() * 2.0 - 1.0) * TICK_NANOS as f64
        }
    }

    /// 真值乘以 `factor` 之後，照 [`MIN_WINDOW`]／[`MIN_REPS`] 的規則取窗並加上
    /// tick 雜訊，回傳每鍵成本（奈秒）。`reps` 一起回傳，方便斷言窗有多長。
    fn simulate(factor: f64, rng: &mut Lcg) -> (Vec<i128>, Vec<u32>) {
        let mut windows = Vec::with_capacity(MEASURED_PREFIX_NS.len());
        let mut reps_used = Vec::with_capacity(MEASURED_PREFIX_NS.len());
        for measured in MEASURED_PREFIX_NS {
            let true_ns = measured as f64 * factor;
            let mut reps = MIN_REPS;
            if true_ns > 0.0 {
                let needed = (MIN_WINDOW.as_nanos() as f64 / true_ns).ceil();
                reps = reps.max(needed.min(f64::from(MAX_REPS)) as u32);
            }
            let window = true_ns * f64::from(reps) + rng.noise_nanos();
            let window = window.max(0.0).round() as u128;
            windows.push((reps, window));
            reps_used.push(reps);
        }
        (per_key_nanos(&windows), reps_used)
    }

    let mut rng = Lcg(0x5EED_1234_ABCD_9876);

    // a 正常成本（第 9 鍵約 20ms）：任何一次模擬都要過。
    for round in 0..ROUNDS {
        let (per_key, _) = simulate(1.0, &mut rng);
        assert!(
            per_key.iter().all(|&cost| cost < budget),
            "第 {round} 次模擬：正常成本（20ms）不該超過 50ms，得到 {per_key:?}"
        );
    }

    // b 2 倍成本（第 9 鍵約 40ms）：仍然要過。
    for round in 0..ROUNDS {
        let (per_key, _) = simulate(2.0, &mut rng);
        assert!(
            per_key.iter().all(|&cost| cost < budget),
            "第 {round} 次模擬：2 倍成本（40ms）不該超過 50ms，得到 {per_key:?}"
        );
    }

    // c 3 倍成本（第 9 鍵約 60ms）：每一次模擬都要紅。
    for round in 0..ROUNDS {
        let (per_key, _) = simulate(3.0, &mut rng);
        let last = per_key[MEASURED_PREFIX_NS.len() - 1];
        assert!(
            last >= budget,
            "第 {round} 次模擬：3 倍成本（60ms）必須被擋下，第 9 鍵卻只有 {last} ns"
        );
    }

    // d 舊做法（每鍵一個窗、reps = 1）在 Windows 的真實成本下會偽紅：本機實測
    // 20.06ms 換到 Windows debug 約 47.5ms，加 1 tick 就是 63ms。新的窗在同一個
    // 成本下不能紅 —— 這就是 0.3.5 CI 紅與修好之後的差別。
    let windows_like = 47_500_000.0 / (MEASURED_PREFIX_NS[8] - MEASURED_PREFIX_NS[7]) as f64;
    let (new_per_key, new_reps) = simulate(windows_like, &mut rng);
    assert!(
        new_per_key.iter().all(|&cost| cost < budget),
        "47.5ms 的真實成本若被判定超過 50ms，就是量化誤差又跑回來了：{new_per_key:?}"
    );
    assert!(
        new_reps.iter().all(|&reps| reps >= MIN_REPS),
        "每個窗都至少要重複 {MIN_REPS} 次：{new_reps:?}"
    );

    let mut old_red = 0;
    for _ in 0..ROUNDS {
        let mut prev_true = 0.0;
        let mut worst = 0.0f64;
        for measured in MEASURED_PREFIX_NS {
            let true_ns = measured as f64 * windows_like;
            // 舊做法：一鍵一個窗，所以每鍵的誤差就是整個 1 tick。
            let cost = true_ns - prev_true + rng.noise_nanos();
            prev_true = true_ns;
            worst = worst.max(cost);
        }
        if worst >= budget as f64 {
            old_red += 1;
        }
    }
    assert!(
        old_red > 0,
        "模擬沒有重現舊做法（單鍵一個窗）的偽紅，這個對照就失去意義"
    );
}
