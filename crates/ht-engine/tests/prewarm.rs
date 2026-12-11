//! 冷啟動預熱：量一次預熱本身與預熱後的第一鍵。
//!
//! 需要 `HT_TESTDATA`（預設由 git 推出的 repo 兄弟目錄 `hachitype-data`）；資料不存在時跳過。
//! 門檻用寬鬆值，讓 debug 測試在慢機器上也能跑；正式驗收請用
//! `cargo test --release -p ht-engine --test prewarm -- --nocapture`。
//!
//! 預熱成本的斷言量**程序 CPU time**（共用 helper `ht_testdata::cpu::process`）：
//! CPU 是成本門檻、wall 是卡死保險。wall-clock 在高負載下會被排程拉長：
//! 2026-12-08 整機平行負載時這支測試以 wall 6.46s 偽失敗，計算本身沒有變慢；
//! CPU time 才反映預熱真正花掉的計算成本。wall 只留 20s 當「卡死」保險，
//! 不當成本門檻。

use std::time::{Duration, Instant};

use ht_core::session::Session;
use ht_core::{Key, Mode};
use ht_engine::loader::load_engine_data;
use ht_testdata::cpu;

/// 實機上第一鍵會變慢的四音節輸入，用來量第一鍵與預熱後的最後一鍵。
const KEYS: &str = "gp6au42k7au4";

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
    let data = load_engine_data(&root).expect("載入資料");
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
    // CPU 是成本門檻（5s 保留，2026-12-08 前用 wall 5s，整機負載下 6.46s
    // 偽失敗）：預熱的計算成本不受排程影響。wall 20s 只當「卡死」保險。
    assert!(
        cpu_time < Duration::from_secs(5),
        "預熱計算成本過高：CPU {cpu_time:?}（wall {wall:?}）超過 5s"
    );
    assert!(
        wall < Duration::from_secs(20),
        "預熱卡死保險：wall {wall:?}（CPU {cpu_time:?}）超過 20s"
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
