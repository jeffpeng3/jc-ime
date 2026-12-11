//! Jinen v2 的 prefill／per-token 延遲量測（只量效能，不接 production 路徑）。
//!
//! 這個範例自己載入 GGUF 與 tokenizer，重跑與 [`ht_ja::candle::jinen::Jinen`]
//! 相同的 greedy 解碼迴圈，但逐步計時；production 的 `generate()` 不動。
//!
//! ```sh
//! cargo run -p ht-ja --release --example jinen_prof -- \
//!     --threads 8 --reps 9 --tokens 256
//! ```
//!
//! 量測定義：
//! - `prefill`：第一次 forward，輸入是整段 prompt（BOS＋62 字左文脈＋讀音），
//!   把整段 prompt 編進 KV cache，同時產生第 1 個 token。
//! - `per-token`：之後每次 forward 只吃 1 個 token，KV cache 隨長度增加。
//!   第 N 個 token 的耗時取「產生第 N 個 token 的那次 forward」。
//! - 為了量到滿 256 token 的上限，這裡忽略 EOS，固定跑滿 `--tokens` 次。

use std::time::Instant;

use candle_core::quantized::gguf_file;
use candle_core::{DType, Device, Tensor};
use candle_transformers::models::quantized_qwen3::ModelWeights;
use tokenizers::Tokenizer;

/// 外部資料根目錄（repo 的兄弟目錄，由 git 共同目錄推出）；不在 git 工作區時
/// 是空路徑，之後的 join 會變成相對於目前目錄。
fn data_root() -> std::path::PathBuf {
    ht_testdata::repo_data_root().map_or_else(std::path::PathBuf::new, std::path::Path::to_path_buf)
}

/// jinen-v2-small Q4_K_M。
fn default_gguf() -> String {
    data_root()
        .join("models/external/jinen-v2-small/jinen-v2-small-Q4_K_M.gguf")
        .to_string_lossy()
        .into_owned()
}

/// small／xsmall 詞表逐項相同；量化目錄的 xsmall tokenizer 可直接用。
fn default_tokenizer() -> String {
    data_root()
        .join("models/quant/jinen-v2-xsmall/tokenizer.json")
        .to_string_lossy()
        .into_owned()
}

/// BOS id（Qwen3，與 GGUF metadata 相同）。
const BOS_ID: u32 = 2;

/// 62 字元左文脈（本專案上限的一部分）；會截到剛好 62 字元。
const CONTEXT_BASE: &str =
    "昨日の会議では新しい企画について話し合いました。来月の発表に向けて準備を進めることになりましたので、みなさんよろしくお願いします";
/// 62 字元。
const CONTEXT_CHARS: usize = 62;

/// 片假名讀音對應的上文；挑一個實際長度的句子。
const READING: &str = "きょうはてんきがよかったのでこうえんをさんぽしました";

struct Args {
    threads: usize,
    reps: usize,
    tokens: usize,
    gguf: String,
    tokenizer: String,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            threads: 8,
            reps: 9,
            tokens: 256,
            gguf: default_gguf(),
            tokenizer: default_tokenizer(),
        }
    }
}

fn main() {
    let args = parse_args();
    std::env::set_var("CANDLE_NUM_THREADS", args.threads.to_string());
    std::env::set_var("RAYON_NUM_THREADS", args.threads.to_string());

    let device = Device::Cpu;
    let tokenizer = Tokenizer::from_file(&args.tokenizer).unwrap_or_else(|err| {
        eprintln!("讀不到 tokenizer {}：{err}", args.tokenizer);
        std::process::exit(2);
    });
    let mut file = std::fs::File::open(&args.gguf).unwrap_or_else(|err| {
        eprintln!("開不了 GGUF {}：{err}", args.gguf);
        std::process::exit(2);
    });
    let content = gguf_file::Content::read(&mut file).unwrap();
    let mut model = ModelWeights::from_gguf(content, &mut file, &device).unwrap();

    // 62 字元左文脈；build_prompt 與 production 相同（NFKC、片假名平移）。
    let context: String = CONTEXT_BASE.chars().take(CONTEXT_CHARS).collect();
    let prompt = ht_ja::candle::jinen::build_prompt(READING, &context);
    let encoding = tokenizer.encode(prompt.as_str(), false).unwrap();
    let mut prompt_ids = Vec::with_capacity(encoding.len() + 1);
    prompt_ids.push(BOS_ID);
    prompt_ids.extend_from_slice(encoding.get_ids());

    let t0 = Instant::now();
    let _ = model.forward(
        &Tensor::from_slice(&prompt_ids, (1, prompt_ids.len()), &device).unwrap(),
        0,
    );
    model.clear_kv_cache();
    eprintln!("暖機 {:.1} ms", t0.elapsed().as_secs_f64() * 1000.0);

    eprintln!(
        "config｜threads {}｜reps {}｜tokens {}｜context {} 字｜prompt {} tokens｜reading {} 字",
        args.threads,
        args.reps,
        args.tokens,
        context.chars().count(),
        prompt_ids.len(),
        READING.chars().count(),
    );

    // 每一次 forward 的耗時（ms），依 rep 收集。
    let mut reps_forward: Vec<Vec<f64>> = Vec::with_capacity(args.reps);
    let mut reps_wall: Vec<f64> = Vec::with_capacity(args.reps);
    let mut reps_cpu: Vec<f64> = Vec::with_capacity(args.reps);

    for rep in 0..args.reps {
        model.clear_kv_cache();
        let mut input = Tensor::from_slice(&prompt_ids, (1, prompt_ids.len()), &device).unwrap();
        let mut offset = 0usize;
        let mut forward_ms = Vec::with_capacity(args.tokens);
        let cpu0 = proc_cpu_secs();
        let wall0 = Instant::now();
        for _ in 0..args.tokens {
            let width = input.dims()[1];
            let started = Instant::now();
            let logits = model.forward(&input, offset).unwrap();
            forward_ms.push(started.elapsed().as_secs_f64() * 1000.0);
            offset += width;
            let next = argmax(&logits);
            input = Tensor::from_slice(&[next], (1, 1), &device).unwrap();
        }
        let wall_ms = wall0.elapsed().as_secs_f64() * 1000.0;
        let cpu_ms = (proc_cpu_secs() - cpu0) * 1000.0;
        eprintln!(
            "  rep {}/{}｜wall {:.1} ms｜cpu {:.1} ms｜prefill {:.2} ms",
            rep + 1,
            args.reps,
            wall_ms,
            cpu_ms,
            forward_ms[0]
        );
        reps_forward.push(forward_ms);
        reps_wall.push(wall_ms);
        reps_cpu.push(cpu_ms);
    }

    // 逐步取中位數，回答「180ms／60ms 大約能跑幾個 token」。
    let timeline: Vec<f64> = (0..args.tokens)
        .map(|i| median(&reps_forward.iter().map(|f| f[i]).collect::<Vec<_>>()))
        .collect();
    let prefill_p50 = timeline[0];
    let mut cum = prefill_p50;
    let mut tokens_60 = 0usize;
    let mut tokens_180 = 0usize;
    let mut hit_60 = false;
    let mut hit_180 = false;
    for (i, dt) in timeline.iter().enumerate() {
        if i > 0 {
            cum += dt;
        }
        if !hit_60 && cum > 60.0 {
            hit_60 = true;
        } else if !hit_60 {
            tokens_60 = i + 1;
        }
        if !hit_180 && cum > 180.0 {
            hit_180 = true;
        } else if !hit_180 {
            tokens_180 = i + 1;
        }
    }

    let prefill: Vec<f64> = reps_forward.iter().map(|f| f[0]).collect();
    // 第 N 個 token = forward index N-1。
    let sample = |n: usize| -> Vec<f64> {
        reps_forward
            .iter()
            .map(|f| f[n.saturating_sub(1).min(f.len() - 1)])
            .collect()
    };
    let decode_summary = |from: usize, to: usize| -> Vec<f64> {
        reps_forward
            .iter()
            .map(|f| f[from..to].iter().sum::<f64>() / (to - from) as f64)
            .collect()
    };

    println!();
    println!(
        "## jinen-v2-small Q4_K_M｜threads {}｜reps {}｜tokens {}｜prompt {} tokens｜context {} 字",
        args.threads,
        args.reps,
        args.tokens,
        prompt_ids.len(),
        context.chars().count(),
    );
    print_row("prefill（forward 0，整段 prompt）", &prefill);
    print_row("token 1（＝prefill）", &sample(1));
    print_row("token 10", &sample(10));
    print_row("token 50", &sample(50));
    print_row("token 100", &sample(100));
    print_row("token 200", &sample(200));
    print_row("decode 第 2..256 平均", &decode_summary(1, args.tokens));
    print_row("總時間 wall（256 token）", &reps_wall);
    print_row("總時間 cpu（256 token）", &reps_cpu);
    println!();
    println!(
        "180ms 預算約可跑 {} 個 token｜60ms 預算約可跑 {} 個 token（以逐步 p50 累加、含 prefill）",
        tokens_180, tokens_60
    );
    println!(
        "prefill 佔比 {:.1}%（prefill p50 ÷ 256 token 總 wall p50）",
        100.0 * prefill_p50 / median(&reps_wall)
    );
}

fn print_row(label: &str, values: &[f64]) {
    println!(
        "{label:<34} p50 {:>8.2} ms｜max {:>8.2} ms｜min {:>8.2} ms",
        median(values),
        values.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
        values.iter().cloned().fold(f64::INFINITY, f64::min),
    );
}

fn median(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    sorted[sorted.len() / 2]
}

/// 取 logits 的 argmax（greedy，與 production 的 `top_two` 第一個值相同）。
fn argmax(logits: &Tensor) -> u32 {
    let values = logits
        .to_dtype(DType::F32)
        .and_then(|t| t.flatten_all())
        .and_then(|t| t.to_vec1::<f32>())
        .unwrap();
    let mut best = (0usize, f32::NEG_INFINITY);
    for (i, &v) in values.iter().enumerate() {
        if v > best.1 {
            best = (i, v);
        }
    }
    best.0 as u32
}

/// 行程累計 CPU 秒數（/proc/self/stat 的 utime+stime；USER_HZ＝100）。
fn proc_cpu_secs() -> f64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let Some(idx) = stat.rfind(')') else {
        return 0.0;
    };
    let fields: Vec<&str> = stat[idx + 1..].split_whitespace().collect();
    // 去掉 pid、comm 後，fields[0]=state(3)；utime=field14→index 11、stime→12。
    let utime: u64 = fields.get(11).and_then(|v| v.parse().ok()).unwrap_or(0);
    let stime: u64 = fields.get(12).and_then(|v| v.parse().ok()).unwrap_or(0);
    (utime + stime) as f64 / 100.0
}

fn parse_args() -> Args {
    let mut args = Args::default();
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut value = || it.next().unwrap_or_else(|| panic!("{flag} 需要一個值"));
        match flag.as_str() {
            "--threads" => args.threads = value().parse().unwrap(),
            "--reps" => args.reps = value().parse().unwrap(),
            "--tokens" => args.tokens = value().parse().unwrap(),
            "--gguf" => args.gguf = value(),
            "--tokenizer" => args.tokenizer = value(),
            other => panic!("未知參數 {other}"),
        }
    }
    args
}
