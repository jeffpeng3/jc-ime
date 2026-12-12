//! 冷啟動預熱：量一次預熱本身與預熱後的第一鍵。
//!
//! 需要 `HT_TESTDATA`（預設由 git 推出的 repo 兄弟目錄 `hachitype-data`）；資料不存在時跳過。
//! 門檻用寬鬆值，讓 debug 測試在慢機器上也能跑；正式驗收請用
//! `cargo test --release -p ht-engine --test prewarm -- --nocapture`。
//!
//! 預熱成本的斷言量**程序 CPU time**（共用 helper `ht_testdata::cpu::process`）：
//! CPU 是成本門檻、wall 是卡死保險。wall-clock 在高負載下會被排程拉長：
//! 2026-12-08 整機平行負載時這支測試以 wall 6.46s 偽失敗，計算本身沒有變慢；
//! CPU time 才反映預熱真正花掉的計算成本。wall 只留 20s（debug 300s）當
//! 「卡死」保險，不當成本門檻。
//!
//! 門檻拆成兩段：release 是載入資料 < 4s、預熱 < 2s（CPU time）。原本只量
//! 預熱 5s，載入完全沒有門檻；分開量才知道變慢的是讀檔還是預熱，兩者成本
//! 來源不同（IO／解析 vs 模型與詞典預熱）。2026-12-12 本機實測載入 CPU
//! 3.08s，所以載入留 4s；預熱 CPU 72ms，2s 已比原本的 5s 收緊。
//!
//! **正式驗收用 release**。debug 解析慢一個數量級（單獨跑載入 23–27s，多
//! checker 並行時 CPU 31s／wall 73s），載入成本對產品沒有意義，所以 debug
//! **不量載入 CPU**，只留 300s wall 卡死保險；debug 的預熱也放寬到 30s CPU。
//! release 的兩個門檻可用 `HT_PREWARM_LOAD_SECS`／`HT_PREWARM_WARM_SECS`
//! 覆寫（秒，可帶小數），預設維持 4／2。

use std::time::{Duration, Instant};

use ht_core::session::Session;
use ht_core::{Key, Mode};
use ht_engine::loader::load_engine_data;
use ht_testdata::cpu;

/// 實機上第一鍵會變慢的四音節輸入，用來量第一鍵與預熱後的最後一鍵。
const KEYS: &str = "gp6au42k7au4";

/// 從環境變數讀秒數；缺值或不是有限非負數時回 `None`（用預設）。
fn secs_from_env(name: &str) -> Option<Duration> {
    let secs: f64 = std::env::var(name).ok()?.parse().ok()?;
    (secs.is_finite() && secs >= 0.0).then(|| Duration::from_secs_f64(secs))
}

fn type_keys(session: &mut Session, keys: &str) -> (String, f64) {
    let mut last = 0.0;
    let mut preedit = String::new();
    for ch in keys.chars() {
        let started = Instant::now();
        preedit = session.press(Key::char(ch, false)).preedit;
        last = started.elapsed().as_secs_f64() * 1000.0;
    }
    (preedit, last)
}

#[test]
fn prewarm_warms_first_key_and_keeps_select_model() {
    let Some(root) = ht_testdata::root() else {
        ht_testdata::report_missing("缺少測試資料：HT_TESTDATA");
        return;
    };
    let load_cpu_started = cpu::process::now();
    let load_wall_started = Instant::now();
    let data = load_engine_data(&root).expect("載入資料");
    let load_wall = load_wall_started.elapsed();
    let load_cpu = cpu::process::elapsed(&load_cpu_started);
    println!(
        "載入資料 wall={:.1}ms CPU={:.1}ms",
        load_wall.as_secs_f64() * 1000.0,
        load_cpu.as_secs_f64() * 1000.0
    );
    let mut config = data.session_config(Mode::Mixed);
    // 對齊引擎 `EffectiveSettings` 的預設候選數；候選越多，select 第一次
    // 推論越接近實機。
    config.max_candidates = ht_core::session::DEFAULT_MAX_CANDIDATES;
    let had_model = ht_core::zh::select::installed().is_some();

    let cpu_started = cpu::process::now();
    let wall_started = Instant::now();
    let stats = data.prewarm(&config);
    let wall = wall_started.elapsed();
    let cpu_time = cpu::process::elapsed(&cpu_started);

    println!("{}", stats.log_line());
    println!(
        "pipeline={:.1}ms 量測總時間 wall={:.1}ms CPU={:.1}ms",
        stats.pipeline.as_secs_f64() * 1000.0,
        wall.as_secs_f64() * 1000.0,
        cpu_time.as_secs_f64() * 1000.0
    );
    assert!(stats.decode.as_nanos() > 0, "第一次解碼要有耗時");
    assert!(stats.lexicon.as_nanos() > 0, "詞典掃描要有耗時");
    // 兩段門檻：release 是載入 4s、預熱 2s；可用環境變數覆寫。debug 不量
    // 載入 CPU（debug 解析成本對產品沒有意義），只留 wall 卡死保險；預熱
    // 在 debug 放寬到 30s。wall 是排程保險，不當成本門檻。
    let debug = cfg!(debug_assertions);
    let load_cpu_budget =
        secs_from_env("HT_PREWARM_LOAD_SECS").or_else(|| (!debug).then(|| Duration::from_secs(4)));
    let prewarm_cpu_budget = secs_from_env("HT_PREWARM_WARM_SECS")
        .unwrap_or(Duration::from_secs(if debug { 30 } else { 2 }));
    let wall_budget = Duration::from_secs(if debug { 300 } else { 20 });
    println!(
        "門檻：load_cpu={load_cpu_budget:?} warm_cpu={prewarm_cpu_budget:?} wall={wall_budget:?}"
    );
    if let Some(budget) = load_cpu_budget {
        assert!(
            load_cpu < budget,
            "載入資料計算成本過高：CPU {load_cpu:?}（wall {load_wall:?}）超過 {budget:?}"
        );
    }
    assert!(
        load_wall < wall_budget,
        "載入資料卡死保險：wall {load_wall:?}（CPU {load_cpu:?}）超過 {wall_budget:?}"
    );
    assert!(
        cpu_time < prewarm_cpu_budget,
        "預熱計算成本過高：CPU {cpu_time:?}（wall {wall:?}）超過 {prewarm_cpu_budget:?}"
    );
    assert!(
        wall < wall_budget,
        "預熱卡死保險：wall {wall:?}（CPU {cpu_time:?}）超過 {wall_budget:?}"
    );
    if had_model {
        assert!(
            ht_core::zh::select::installed().is_some(),
            "預熱後要把原本的 select 模型裝回去"
        );
    }

    let mut samples = Vec::new();
    for _ in 0..5 {
        let mut session = Session::new(config.clone());
        let (preedit, last) = type_keys(&mut session, KEYS);
        assert!(!preedit.is_empty(), "第一鍵要有組字結果");
        samples.push(last);
    }
    let cold = samples[0];
    samples.sort_by(f64::total_cmp);
    let median = samples[samples.len() / 2];
    println!("第一鍵 first={cold:.1}ms median={median:.1}ms all={samples:?}",);
    assert!(median < 500.0, "預熱後第一鍵中位數過高：{median:.1}ms");
}
