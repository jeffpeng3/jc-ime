//! 完整句輸入延遲量測（注音優先）。
//!
//! 用 release 建置跑引擎的真實路徑：`load_engine_data` →
//! `EngineData::session_config(Mode::Mixed)` → 逐鍵 `Session::press`，
//! 另外量 `choose_candidate` 與 `Enter` commit。資料包不在時整組跳過。
//!
//! 執行（`bench` profile 預設繼承 release）：
//!
//! ```sh
//! JC_TESTDATA=/mnt/work/jc/jc-ime-data \
//!   cargo bench -p jc-engine --bench input_latency
//! ```

use std::time::{Duration, Instant};

use jc_core::key::Key;
use jc_core::session::Session;
use jc_core::zh::{Keyboard, Syllable};
use jc_core::{KeyCode, Mode};

/// 注音句子：今天天氣很好我想去台北車站附近吃午餐順便買一杯咖啡
const ZH_READINGS: &str = "ㄐㄧㄣ ㄊㄧㄢ ㄊㄧㄢ ㄑㄧˋ ㄏㄣˇ ㄏㄠˇ ㄨㄛˇ ㄒㄧㄤˇ ㄑㄩˋ \
                           ㄊㄞˊ ㄅㄟˇ ㄔㄜ ㄓㄢˋ ㄈㄨˋ ㄐㄧㄣˋ ㄔ ㄨˇ ㄘㄢ ㄕㄨㄣˋ ㄅㄧㄢˋ \
                           ㄇㄞˇ ㄧ ㄅㄟ ㄎㄚ ㄈㄟ";

/// 同長度的 ASCII 句子（79 字元，含空白），當作英數 baseline。
const ASCII_SENTENCE: &str =
    "today weather is very good i want to eat lunch around taipei main station today";

/// 引擎實際轉出的完整句（臺灣字形）。
const EXPECTED_ZH: &str = "今天天氣很好我想去臺北車站附近吃午餐順便買一杯咖啡";

/// 80 個音節的長句，只用前 N 個音節量長度曲線。
const LONG_ZH_READINGS: &str = "ㄐㄧㄣ ㄊㄧㄢ ㄊㄧㄢ ㄑㄧˋ ㄏㄣˇ ㄏㄠˇ ㄨㄛˇ ㄒㄧㄤˇ ㄑㄩˋ \
    ㄊㄞˊ ㄅㄟˇ ㄔㄜ ㄓㄢˋ ㄈㄨˋ ㄐㄧㄣˋ ㄔ ㄨˇ ㄘㄢ ㄕㄨㄣˋ ㄅㄧㄢˋ ㄇㄞˇ ㄧ ㄅㄟ \
    ㄎㄚ ㄈㄟ ㄇㄧㄥˊ ㄊㄧㄢ ㄗㄠˇ ㄕㄤˋ ㄨㄛˇ ㄇㄣˊ ㄧ ㄑㄧˇ ㄉㄚ ㄐㄧㄝˊ ㄩㄣˋ ㄉㄠˋ \
    ㄍㄨㄥ ㄙ ㄎㄞ ㄏㄨㄟˋ ㄊㄠˇ ㄌㄨㄣˋ ㄒㄧㄣ ㄉㄜ ㄓㄨㄢ ㄢˋ ㄐㄧˋ ㄏㄨㄚˋ ㄒㄧㄚˋ ㄍㄜ \
    ㄒㄧㄥ ㄑㄧ ㄙㄢ ㄕˋ ㄆㄥˊ ㄧㄡˇ ㄉㄜ ㄕㄥ ㄖˋ ㄨㄢˇ ㄕㄤˋ ㄩㄝ ㄗㄞˋ ㄘㄢ ㄊㄧㄥ ㄔ \
    ㄈㄢˋ ㄎㄢˋ ㄉㄧㄢˋ ㄧㄥˇ ㄓㄜˋ ㄐㄧㄢˋ ㄕˋ ㄓㄣ ㄉㄜ ㄏㄣˇ ㄓㄨㄥˋ ㄧㄠˋ ㄛ";

fn repeats(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn repeats_plain() -> usize {
    repeats("JC_BENCH_REPEATS", 50)
}

fn repeats_select() -> usize {
    repeats("JC_BENCH_SELECT_REPEATS", 10)
}

fn key(code: KeyCode) -> Key {
    Key::new(code, None, false)
}

fn down() -> Key {
    key(KeyCode::Down)
}

fn enter() -> Key {
    key(KeyCode::Enter)
}

/// 把注音音節轉成大千按鍵；一聲會補一個空白鍵。
fn zh_keys(readings: &str) -> String {
    let keyboard = Keyboard::standard();
    let mut out = String::new();
    for token in readings.split_whitespace() {
        let syllable = Syllable::parse(token).expect("合法注音音節");
        out.push_str(&keyboard.keys(&syllable).expect("注音有按鍵"));
    }
    out
}

/// 一個階段的樣本。
#[derive(Default)]
struct Samples {
    values: Vec<Duration>,
}

impl Samples {
    fn push(&mut self, value: Duration) {
        self.values.push(value);
    }

    fn merge(&mut self, other: &Samples) {
        self.values.extend_from_slice(&other.values);
    }

    fn summary(&self) -> Summary {
        let mut sorted = self.values.clone();
        sorted.sort_unstable();
        let at = |p: f64| -> Duration {
            if sorted.is_empty() {
                return Duration::ZERO;
            }
            let index = ((sorted.len() - 1) as f64 * p).round() as usize;
            sorted[index.min(sorted.len() - 1)]
        };
        Summary {
            count: sorted.len(),
            p50: at(0.50),
            p95: at(0.95),
            max: sorted.last().copied().unwrap_or(Duration::ZERO),
            total: sorted.iter().sum(),
        }
    }
}

struct Summary {
    count: usize,
    p50: Duration,
    p95: Duration,
    max: Duration,
    total: Duration,
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

fn print_model_stats(label: &str) {
    match jc_engine::loader::select_model_stats() {
        Some(stats) => println!(
            "[zh-select {label}] calls={} p50={:.3}ms p95={:.3}ms",
            stats.calls, stats.p50_ms, stats.p95_ms
        ),
        None => println!("[zh-select {label}] 未安裝"),
    }
}

fn print_summary(label: &str, summary: &Summary) {
    println!(
        "{label:<22} n={:<6} p50={:>8.3}ms p95={:>8.3}ms max={:>8.3}ms total={:>9.3}ms",
        summary.count,
        ms(summary.p50),
        ms(summary.p95),
        ms(summary.max),
        ms(summary.total),
    );
}

fn cand_stats() -> jc_core::session::CandidateParallelStats {
    jc_core::session::candidate_parallel_stats()
}

fn print_cand_stats(
    label: &str,
    before: jc_core::session::CandidateParallelStats,
    after: jc_core::session::CandidateParallelStats,
) {
    println!(
        "[cand {label}] fuzzy={} batches={} jobs={} fallbacks={} pool_creations={}",
        after.fuzzy_calls - before.fuzzy_calls,
        after.parallel_batches - before.parallel_batches,
        after.parallel_jobs - before.parallel_jobs,
        after.serial_fallbacks - before.serial_fallbacks,
        after.pool_creations,
    );
}

/// 候選平行的 A／B／C／D 對照：同一組按鍵在序列與平行 session 交錯重播。
///
/// A 是 `su3` 單音節、B 是 20 音節、C 是 80 音節、D 是 20 音節後一個聲調鍵
/// 完成新音節。每輪交替先跑序列或平行，降低系統漂移。
fn measure_candidate_parallel() {
    use jc_core::Candidate;

    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let data = jc_engine::loader::load_engine_data(&root).expect("載入引擎資料");
    let repeats = repeats("JC_BENCH_CP_REPEATS", 10);
    let syllables: Vec<&str> = LONG_ZH_READINGS.split_whitespace().collect();
    assert_eq!(syllables.len(), 80, "長句音節數");
    let target = zh_keys(syllables[20]);
    let split = target.len() - 1;
    let (target_base, target_tone) = target.split_at(split);
    let groups: Vec<(&str, String, Option<char>)> = vec![
        ("A su3", zh_keys("ㄙㄨˇ"), None),
        ("B 20", zh_keys(&syllables[..20].join(" ")), None),
        ("C 80", zh_keys(&syllables.join(" ")), None),
        (
            "D tone",
            zh_keys(&syllables[..20].join(" ")) + target_base,
            target_tone.chars().next(),
        ),
    ];

    println!("\n== 候選平行 A/B/C/D（release，序列與平行交錯，n={repeats}） ==");
    // 先把選字模型、詞典與 pool 都走過一次；否則第一組序列樣本會替後面
    // 所有平行樣本付冷啟動成本，A 的比較就不公平。
    for parallel in [false, true] {
        let mut warm = session_with(&data, parallel);
        for ch in zh_keys(&syllables[..20].join(" ")).chars() {
            warm.press(Key::char(ch, false));
        }
    }
    for (label, keys, tone) in groups {
        let before = cand_stats();
        let mut serial_samples = Samples::default();
        let mut parallel_samples = Samples::default();
        let mut serial_out: Option<(String, Vec<Candidate>)> = None;
        let mut parallel_out: Option<(String, Vec<Candidate>)> = None;
        for round in 0..repeats {
            let order = if round % 2 == 0 {
                [false, true]
            } else {
                [true, false]
            };
            for parallel in order {
                let samples = if parallel {
                    &mut parallel_samples
                } else {
                    &mut serial_samples
                };
                let mut s = session_with(&data, parallel);
                let mut preedit = String::new();
                for ch in keys.chars() {
                    let started = Instant::now();
                    preedit = s.press(Key::char(ch, false)).preedit;
                    if tone.is_none() {
                        samples.push(started.elapsed());
                    }
                }
                if let Some(ch) = tone {
                    let started = Instant::now();
                    preedit = s.press(Key::char(ch, false)).preedit;
                    samples.push(started.elapsed());
                }
                let out = (preedit, s.candidates().to_vec());
                let slot = if parallel {
                    &mut parallel_out
                } else {
                    &mut serial_out
                };
                match slot {
                    Some(previous) => assert_eq!(*previous, out, "{label} 輸出不同"),
                    None => *slot = Some(out),
                }
            }
        }
        print_summary(&format!("{label} 序列"), &serial_samples.summary());
        print_summary(&format!("{label} 平行"), &parallel_samples.summary());
        print_cand_stats(label, before, cand_stats());
    }
}

fn session(data: &jc_engine::loader::EngineData) -> Session {
    let parallel = std::env::var("JC_BENCH_CANDIDATE_PARALLEL")
        .map(|value| value != "0" && !value.eq_ignore_ascii_case("off"))
        .unwrap_or(false);
    session_with(data, parallel)
}

fn session_with(data: &jc_engine::loader::EngineData, candidate_parallel: bool) -> Session {
    let mut config = data.session_config(Mode::Mixed);
    if std::env::var("JC_BENCH_FUZZY")
        .map(|value| value.eq_ignore_ascii_case("off"))
        .unwrap_or(false)
    {
        config.fuzzy_pairs.clear();
    }
    config.candidate_parallel = candidate_parallel;
    Session::new(config)
}

/// 日文量測用 session；`ja_only` 讓 A/B/C 組確定走日文 lane。
fn ja_session(data: &jc_engine::loader::EngineData, ja_only: bool) -> Session {
    let mut config = data.session_config(Mode::Mixed);
    config.ja_only = ja_only;
    Session::new(config)
}

/// 逐鍵打完整句；把樣本寫進 `per_key`／`whole`，回傳最後 preedit。
fn type_sentence(
    data: &jc_engine::loader::EngineData,
    keys: &str,
    per_key: &mut Samples,
    by_key: &mut Vec<Vec<Duration>>,
    whole: &mut Samples,
) -> String {
    let mut s = session(data);
    let mut preedit = String::new();
    for (index, ch) in keys.chars().enumerate() {
        let started = Instant::now();
        let snapshot = s.press(Key::char(ch, false));
        let elapsed = started.elapsed();
        per_key.push(elapsed);
        if by_key.len() <= index {
            by_key.push(Vec::new());
        }
        by_key[index].push(elapsed);
        preedit = snapshot.preedit;
    }
    let started = Instant::now();
    s.press(enter());
    let committed = s.commit();
    whole.push(started.elapsed());
    assert!(!committed.is_empty(), "Enter 後要送出文字");
    assert_eq!(committed, preedit, "送出文字要等於畫面組字");
    preedit
}

/// 逐音節打字、開候選窗、選第一項；回傳最後 preedit。
fn type_sentence_with_selection(
    data: &jc_engine::loader::EngineData,
    keys: &str,
    per_key: &mut Samples,
    choose: &mut Samples,
    whole: &mut Samples,
) -> String {
    let mut s = session(data);
    let mut preedit = String::new();
    let started_all = Instant::now();
    for ch in keys.chars() {
        let started = Instant::now();
        let snapshot = s.press(Key::char(ch, false));
        per_key.push(started.elapsed());
        preedit = snapshot.preedit;
        // 音節完成（聲調鍵或一聲空白）後選第一項，模擬逐字選字。
        if ch == ' ' || matches!(ch, '3' | '4' | '6' | '7') {
            s.press(down());
            let started = Instant::now();
            s.choose_candidate(0).expect("選第一項");
            choose.push(started.elapsed());
        }
    }
    s.press(enter());
    let committed = s.commit();
    whole.push(started_all.elapsed());
    assert!(!committed.is_empty(), "Enter 後要送出文字");
    preedit
}

fn main() {
    if std::env::var("JC_BENCH_CAND_PARALLEL")
        .map(|value| value.eq_ignore_ascii_case("report"))
        .unwrap_or(false)
    {
        measure_candidate_parallel();
        return;
    }
    if std::env::var("JC_BENCH_ENGLISH_ONLY")
        .map(|value| value != "0")
        .unwrap_or(false)
    {
        measure_english_spelling_latency();
        return;
    }
    let ja_only = std::env::var("JC_BENCH_JA_ONLY")
        .map(|value| value != "0")
        .unwrap_or(false);
    if !ja_only {
        measure_length_curve();
        measure_full_sentence_latency();
    }
    measure_ja_prefix_latency();
}

/// 英文拼字量測：按鍵、Tab 開窗、一般英文詞與注音。
///
/// A／C／D 的 `corrections` 是整組按鍵累計；B 是 Tab 那一鍵的次數。
fn measure_english_spelling_latency() {
    use jc_core::mixed::{correction_calls, reset_correction_calls};

    let Some(root) = jc_testdata::root() else {
        eprintln!("缺少測試資料：JC_TESTDATA");
        return;
    };
    let data = jc_engine::loader::load_engine_data(&root).expect("載入引擎資料");
    let repeats = repeats("JC_BENCH_EN_REPEATS", 25);

    let mut typed_key = Samples::default();
    let mut typed_calls = 0u64;
    for _ in 0..repeats {
        let mut s = session(&data);
        reset_correction_calls();
        for ch in "zzzzqqqqxxxx".chars() {
            let started = Instant::now();
            s.press(Key::char(ch, false));
            typed_key.push(started.elapsed());
        }
        typed_calls += correction_calls();
    }
    println!("[en A 按鍵 zzzzqqqqxxxx] n={repeats} corrections={typed_calls}");
    print_summary("  每鍵 press", &typed_key.summary());

    let mut open_hellp = Samples::default();
    let mut open_hellp_calls = 0u64;
    let mut open_zzzz = Samples::default();
    let mut open_zzzz_calls = 0u64;
    let mut hellp_candidates = 0usize;
    let mut zzzz_candidates = 0usize;
    for _ in 0..repeats {
        for (keys, samples, calls, count) in [
            (
                "hellp",
                &mut open_hellp,
                &mut open_hellp_calls,
                &mut hellp_candidates,
            ),
            (
                "zzzzqqqqxxxx",
                &mut open_zzzz,
                &mut open_zzzz_calls,
                &mut zzzz_candidates,
            ),
        ] {
            let mut s = session(&data);
            for ch in keys.chars() {
                s.press(Key::char(ch, false));
            }
            reset_correction_calls();
            let started = Instant::now();
            let snap = s.press(Key::new(KeyCode::Tab, None, false));
            samples.push(started.elapsed());
            *calls += correction_calls();
            *count = snap.candidates.len();
        }
    }
    println!(
        "[en B Tab hellp] n={repeats} corrections={open_hellp_calls} candidates={hellp_candidates}"
    );
    print_summary("  Tab 開窗", &open_hellp.summary());
    println!(
        "[en B Tab zzzzqqqqxxxx] n={repeats} corrections={open_zzzz_calls} candidates={zzzz_candidates}"
    );
    print_summary("  Tab 開窗", &open_zzzz.summary());

    let mut hello_key = Samples::default();
    let mut hello_calls = 0u64;
    for _ in 0..repeats {
        let mut s = session(&data);
        reset_correction_calls();
        for ch in "hello".chars() {
            let started = Instant::now();
            s.press(Key::char(ch, false));
            hello_key.push(started.elapsed());
        }
        hello_calls += correction_calls();
    }
    println!("[en C hello 按鍵] n={repeats} corrections={hello_calls}");
    print_summary("  每鍵 press", &hello_key.summary());

    let mut zh_key = Samples::default();
    let mut zh_calls = 0u64;
    let mut zh_preedit = String::new();
    for _ in 0..repeats {
        let mut s = session(&data);
        reset_correction_calls();
        for ch in "su3cl3".chars() {
            let started = Instant::now();
            let snap = s.press(Key::char(ch, false));
            zh_key.push(started.elapsed());
            zh_preedit = snap.preedit;
        }
        zh_calls += correction_calls();
    }
    println!("[en D 注音 su3cl3] n={repeats} corrections={zh_calls} preedit={zh_preedit:?}");
    print_summary("  每鍵 press", &zh_key.summary());
}

/// 長度曲線：同一句取前 5／10／20／40／80 個音節，量每鍵、↓ 開窗與選字。
fn measure_length_curve() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let data = jc_engine::loader::load_engine_data(&root).expect("載入引擎資料");
    if std::env::var("JC_BENCH_MODEL")
        .map(|value| value.eq_ignore_ascii_case("off"))
        .unwrap_or(false)
    {
        jc_engine::loader::disable_select_model();
    }
    let syllables: Vec<&str> = LONG_ZH_READINGS.split_whitespace().collect();
    assert_eq!(syllables.len(), 80, "長句音節數");
    let repeats = repeats("JC_BENCH_CURVE_REPEATS", 20);
    // 先把選字模型與詞典快取加熱，曲線只反映長度差異。
    let warm_keys = zh_keys(&syllables.join(" "));
    let mut warm = session(&data);
    for ch in warm_keys.chars() {
        warm.press(Key::char(ch, false));
    }
    print_model_stats("曲線暖機後");
    println!("\n== 長度曲線（真實引擎路徑，release，n={repeats}） ==");
    println!(
        "{:>4} {:>6} {:>10} {:>10} {:>12} {:>12} {:>12} {:>10} {:>10}",
        "音節",
        "字數",
        "每鍵p50",
        "每鍵p95",
        "最後一鍵p50",
        "↓開窗p50",
        "選字p50",
        "選字p95",
        "整句p50"
    );
    for &length in &[5usize, 10, 20, 40, 80] {
        let readings = syllables[..length].join(" ");
        let keys = zh_keys(&readings);
        let mut per_key = Samples::default();
        let mut last_key = Samples::default();
        let mut down_open = Samples::default();
        let mut choose = Samples::default();
        let mut whole = Samples::default();
        let mut last_preedit = String::new();
        for _ in 0..repeats {
            let mut s = session(&data);
            let started_all = Instant::now();
            let mut last_elapsed = Duration::ZERO;
            for ch in keys.chars() {
                let started = Instant::now();
                s.press(Key::char(ch, false));
                let elapsed = started.elapsed();
                per_key.push(elapsed);
                last_elapsed = elapsed;
            }
            last_key.push(last_elapsed);
            let started = Instant::now();
            let snapshot = s.press(down());
            down_open.push(started.elapsed());
            last_preedit = snapshot.preedit;
            assert!(!s.candidates().is_empty(), "↓ 要開候選窗");
            let started = Instant::now();
            s.choose_candidate(0).expect("選第一項");
            choose.push(started.elapsed());
            whole.push(started_all.elapsed());
        }
        let key_summary = per_key.summary();
        let last_summary = last_key.summary();
        let down_summary = down_open.summary();
        let choose_summary = choose.summary();
        let whole_summary = whole.summary();
        println!(
            "{:>4} {:>6} {:>9.3} {:>9.3} {:>11.3} {:>11.3} {:>11.3} {:>9.3} {:>9.3}",
            length,
            last_preedit.chars().count(),
            ms(key_summary.p50),
            ms(key_summary.p95),
            ms(last_summary.p50),
            ms(down_summary.p50),
            ms(choose_summary.p50),
            ms(choose_summary.p95),
            ms(whole_summary.p50),
        );
    }
    print_model_stats("曲線後");
}

fn measure_full_sentence_latency() {
    let Some(root) = jc_testdata::root() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    let data = jc_engine::loader::load_engine_data(&root).expect("載入引擎資料");
    if std::env::var("JC_BENCH_MODEL")
        .map(|value| value.eq_ignore_ascii_case("off"))
        .unwrap_or(false)
    {
        jc_engine::loader::disable_select_model();
        println!("zh-select 已停用（JC_BENCH_MODEL=off）");
    }
    print_model_stats("載入後");
    let zh_keys = zh_keys(ZH_READINGS);
    println!(
        "注音按鍵字串（{} 鍵）：{:?}",
        zh_keys.chars().count(),
        zh_keys
    );

    // 第一句在空的模型快取上跑，代表實際打一句新句子的成本。
    let mut first_key = Samples::default();
    let mut first_by_key: Vec<Vec<Duration>> = Vec::new();
    let mut first_commit = Samples::default();
    let first_preedit = type_sentence(
        &data,
        &zh_keys,
        &mut first_key,
        &mut first_by_key,
        &mut first_commit,
    );
    assert_eq!(first_preedit, EXPECTED_ZH, "首句轉換結果");
    let first_summary = first_key.summary();
    println!(
        "首句累計（79 鍵+Enter）：{:.3}ms",
        ms(first_summary.total) + ms(first_commit.summary().p50)
    );
    print_summary("zh 首句單鍵（冷快取）", &first_summary);

    let mut zh_key_samples = Samples::default();
    let mut zh_by_key: Vec<Vec<Duration>> = Vec::new();
    let mut zh_whole = Samples::default();
    let mut zh_preedit = String::new();
    let plain = repeats_plain();
    for index in 0..plain {
        zh_preedit = type_sentence(
            &data,
            &zh_keys,
            &mut zh_key_samples,
            &mut zh_by_key,
            &mut zh_whole,
        );
        if index + 1 == plain {
            println!("注音最終 preedit：{zh_preedit}");
        }
    }
    assert_eq!(zh_preedit, EXPECTED_ZH, "注音整句轉換結果");
    println!("[plain 完成：{plain} 次]");
    print_model_stats("plain 後");

    let mut zh_select_key = Samples::default();
    let mut zh_choose = Samples::default();
    let mut zh_select_whole = Samples::default();
    let select = repeats_select();
    for index in 0..select {
        let preedit = type_sentence_with_selection(
            &data,
            &zh_keys,
            &mut zh_select_key,
            &mut zh_choose,
            &mut zh_select_whole,
        );
        if index + 1 == select {
            println!("注音逐字選字 preedit：{preedit}");
        }
    }
    println!("[select 完成：{select} 次]");
    print_model_stats("select 後");

    let mut ascii_key = Samples::default();
    let mut ascii_by_key: Vec<Vec<Duration>> = Vec::new();
    let mut ascii_whole = Samples::default();
    for _ in 0..plain {
        type_sentence(
            &data,
            ASCII_SENTENCE,
            &mut ascii_key,
            &mut ascii_by_key,
            &mut ascii_whole,
        );
    }
    println!("[ascii 完成：{plain} 次]");
    print_model_stats("ascii 後");

    println!("\n== 按鍵位置 p50（zh）==");
    for index in [0usize, 1, 2, 3, 4, 9, 19, 29, 39, 49, 59, 69, 78] {
        if let Some(samples) = zh_by_key.get(index) {
            let mut values = samples.clone();
            values.sort_unstable();
            println!(
                "key[{index:>2}] p50={:>8.3}ms n={}",
                ms(values[values.len() / 2]),
                values.len()
            );
        }
    }
    println!("\n== 摘要 ==");
    print_summary("zh 單鍵 press", &zh_key_samples.summary());
    print_summary("zh 整句（打字+Enter）", &zh_whole.summary());
    print_summary("zh 逐字選字 press", &zh_select_key.summary());
    print_summary("zh 選字 choose", &zh_choose.summary());
    print_summary("zh 逐字選字整句", &zh_select_whole.summary());
    print_summary("ascii 單鍵 press", &ascii_key.summary());
    print_summary("ascii 整句（打字+Enter）", &ascii_whole.summary());

    let mut combined = zh_key_samples;
    combined.merge(&zh_choose);
    let summary = combined.summary();
    println!(
        "zh 每鍵平均（press+choose）: {:.3}ms",
        ms(summary.total) / summary.count.max(1) as f64
    );
}

/// 一個日文量測組的結果。
struct JaGroup {
    label: &'static str,
    keys: String,
    press: Summary,
    idle: Summary,
    total: Summary,
    conversions: usize,
    neural_requests: usize,
    neural_calls: u64,
    preedit: String,
}

fn run_ja_group(
    data: &jc_engine::loader::EngineData,
    label: &'static str,
    keys: &str,
    ja_only: bool,
    repeats: usize,
) -> JaGroup {
    let mut press_samples = Samples::default();
    let mut idle_samples = Samples::default();
    let mut total_samples = Samples::default();
    let mut conversions = 0usize;
    let mut neural_requests = 0usize;
    let mut neural_calls = 0u64;
    let mut last_preedit = String::new();
    for _ in 0..repeats {
        let mut s = ja_session(data, ja_only);
        let started_all = Instant::now();
        for ch in keys.chars() {
            let started = Instant::now();
            let snapshot = s.press(Key::char(ch, false));
            press_samples.push(started.elapsed());
            last_preedit = snapshot.preedit;
        }
        let started = Instant::now();
        s.ja_live_idle();
        idle_samples.push(started.elapsed());
        total_samples.push(started_all.elapsed());
        if let Some(stats) = s.ja_live_stats() {
            conversions += stats.conversions;
            neural_requests += stats.neural_requests;
        }
        if let Some(stats) = s.ja_neural_stats() {
            neural_calls += stats.calls();
        }
    }
    JaGroup {
        label,
        keys: keys.to_string(),
        press: press_samples.summary(),
        idle: idle_samples.summary(),
        total: total_samples.summary(),
        conversions,
        neural_requests,
        neural_calls,
        preedit: last_preedit,
    }
}

fn measure_ja_prefix_latency() {
    let Some(root) = jc_testdata::root() else {
        eprintln!("缺少測試資料：JC_TESTDATA");
        return;
    };
    let data = jc_engine::loader::load_engine_data(&root).expect("載入引擎資料");
    let repeats = repeats("JC_BENCH_JA_REPEATS", 25);
    let zh_keys_prefix = zh_keys("ㄐㄧㄣ ㄊㄧㄢ");
    let zh_keys_suffix = zh_keys("ㄏㄣˇ ㄏㄠˇ");
    let mixed = format!("{zh_keys_prefix}nihongo{zh_keys_suffix}");
    let groups = [
        (
            "A 正常日文",
            "nihongonobunshouwonyuuryokusimasu".to_string(),
            true,
        ),
        ("B 拼不出詞", "zzzzqqqqxxxx".to_string(), false),
        ("B2 無詞前綴", "xyaxyaxya".to_string(), true),
        ("C 外來語人名", "ko-hi-tanaka".to_string(), true),
        ("D 混打", mixed, false),
    ];
    let mut reports = Vec::new();
    for (label, keys, ja_only) in groups {
        let report = run_ja_group(&data, label, &keys, ja_only, repeats);
        println!(
            "[ja {label}] n={repeats} 鍵數={} 轉換={} neural_requests={} neural_calls={} preedit={:?}",
            report.keys.chars().count(),
            report.conversions,
            report.neural_requests,
            report.neural_calls,
            report.preedit
        );
        print_summary("  press", &report.press);
        print_summary("  idle", &report.idle);
        print_summary("  整組", &report.total);
        reports.push(report);
    }

    println!("\n== 日文前綴早退摘要 ==");
    for report in &reports {
        println!(
            "{}: press p50={:.3}ms p95={:.3}ms max={:.3}ms idle p50={:.3}ms p95={:.3}ms max={:.3}ms 轉換={} neural={}",
            report.label,
            ms(report.press.p50),
            ms(report.press.p95),
            ms(report.press.max),
            ms(report.idle.p50),
            ms(report.idle.p95),
            ms(report.idle.max),
            report.conversions,
            report.neural_requests
        );
    }
}
