//! `mixed-diff`：兩種分詞方式的大規模差異盤點。
//!
//! 這個子命令只做量測，不改任何轉換行為。它用固定種子產生混合輸入，對同一個
//! 字串同時跑離線 DP（[`jc_core::mixed_latin::split`]）與正式路由
//! （[`Router::convert`] 且 `mixed_latin_split: true`），把不一致的案例分類後
//! 輸出統計、代表案例與可回歸的 JSON。
//!
//! 資料載入與 `mixed-split` 相同：注音走二進位資料包或 golden 詞庫，日文走
//! 預設 pack，英文走 `English::load_default()`。

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::PathBuf;

use jc_core::mixed::{English, MixedResult, Router};
use jc_core::mixed_latin::{self, LexiconAdapter, Options as SplitOptions, Split};

use crate::cli::CliError;
use crate::data;
use crate::segment_diff::*;

/// `mixed-diff` 的參數。
#[derive(Debug, Clone)]
pub struct DiffOptions {
    /// 產生器種子；相同參數會產生完全相同的資料。
    pub seed: u64,
    /// 要產生的輸入數量。
    pub count: usize,
    /// 每桶輸出的代表案例數。
    pub top: usize,
    /// `0c-testdata` 目錄；未指定時用 `JC_TESTDATA`。
    pub testdata: Option<PathBuf>,
    /// 注音二進位資料包目錄。
    pub data: Option<PathBuf>,
    /// 輸出完整 JSON。
    pub json: bool,
    /// 把不一致案例寫成 JSON 檔。
    pub cases: Option<PathBuf>,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            seed: 1,
            count: 20_000,
            top: 3,
            testdata: None,
            data: None,
            json: false,
            cases: None,
        }
    }
}

/// 跑一次差異盤點。
pub fn run(opts: &DiffOptions, out: &mut dyn Write) -> Result<(), CliError> {
    let golden = data::golden_dir(opts.testdata.as_deref())?;
    let dir = data::testdata_dir(opts.testdata.clone())?;
    let root = data::data_root(&dir);
    let resources = match &opts.data {
        Some(path) => data::load_zh_bin_resources(path)?,
        None => match data::load_zh_bin_from_root(&root)? {
            Some(resources) => resources,
            None => data::load_zh_resources(&golden.join("zh/data"))?,
        },
    };
    let ja = data::load_ja_decoder(&root)
        .ok()
        .map(|decoder| decoder.with_prefer_hiragana(true));
    let english = English::load_default();
    let config = jc_core::mixed::Config::default();
    let mut router = Router::new()
        .with_config(config.clone())
        .with_zh(&resources.lexicon, &resources.ctx)
        .with_english(&english);
    if let Some(decoder) = &ja {
        router = router.with_ja(decoder);
    }

    let pool = Pools::build(&english);
    let inputs = generate(&pool, opts.seed, opts.count);
    let adapter = LexiconAdapter {
        zh: Some(&resources.lexicon),
        english: Some(&english),
        config: config.clone(),
    };
    let split_opts = SplitOptions::default();

    let mut cases = Vec::with_capacity(inputs.len());
    let mut a_none = 0usize;
    for input in &inputs {
        let a = mixed_latin::split(input, &split_opts, &adapter);
        if a.is_none() {
            a_none += 1;
        }
        let b = match router.convert(input) {
            Ok(result) => BOutcome::Ok(result),
            Err(err) => BOutcome::Err(err.to_string()),
        };
        let mut case = Case {
            input: input.clone(),
            a,
            b,
            signals: Vec::new(),
        };
        if !case.agrees() {
            case.signals = classify(&case, &english);
            if case.signals.is_empty() {
                case.signals.push(Bucket::Other);
            }
        }
        cases.push(case);
    }

    let summary = Summary::new(&cases, a_none, opts);
    if opts.json {
        let value = summary.json(&cases);
        writeln!(
            out,
            "{}",
            serde_json::to_string(&value)
                .map_err(|err| CliError::Eval(format!("輸出 JSON 失敗：{err}")))?
        )?;
    } else {
        summary.write_human(out)?;
        write_examples(&cases, &summary, out)?;
    }
    if let Some(path) = &opts.cases {
        let value = summary.cases_json(&cases);
        let text = serde_json::to_string(&value)
            .map_err(|err| CliError::Eval(format!("輸出案例 JSON 失敗：{err}")))?;
        std::fs::write(path, text)
            .map_err(|err| CliError::Eval(format!("寫入 {} 失敗：{err}", path.display())))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 片段池與產生器
// ---------------------------------------------------------------------------

/// 產生器使用的片段池。
struct Pools {
    zh: Vec<String>,
    ja: Vec<String>,
    en: Vec<String>,
    short_en: Vec<String>,
    atom: Vec<String>,
    punct_mid: Vec<String>,
    punct_tail: Vec<String>,
}

impl Pools {
    fn build(english: &English) -> Self {
        let zh = zh_fragments();
        let mut ja = ja_fragments();
        let mut en = Vec::new();
        let mut short_en = Vec::new();
        for word in english.dictionary().words() {
            let text = word.text.as_str();
            if text.is_empty() || !text.chars().all(|ch| ch.is_ascii_lowercase()) {
                continue;
            }
            let len = text.chars().count();
            if (1..=2).contains(&len) {
                short_en.push(text.to_string());
            } else if len <= 12 {
                en.push(text.to_string());
            }
        }
        // 詞表可能不含 `a`、`i` 這類單字母；補上固定的短詞讓這一桶一定有樣本。
        for word in ["a", "i", "is", "to", "in", "of", "it", "we", "my", "go"] {
            if !short_en.iter().any(|existing| existing == word) {
                short_en.push(word.to_string());
            }
        }
        ja.sort();
        ja.dedup();
        en.sort();
        en.dedup();
        short_en.sort();
        short_en.dedup();
        Self {
            zh,
            ja,
            en,
            short_en,
            atom: vec![
                "5k42".to_string(),
                "Hello".to_string(),
                "ABC".to_string(),
                "API".to_string(),
                "3d".to_string(),
                "123".to_string(),
                "42".to_string(),
                "2026".to_string(),
                "v2".to_string(),
                "ＡＢＣ".to_string(),
            ],
            punct_mid: vec![
                "hello.world".to_string(),
                "abc,def".to_string(),
                "sa;ku".to_string(),
                "ab/cd".to_string(),
                "ab-cd".to_string(),
                "foo:bar".to_string(),
                "hi!there".to_string(),
                "a?b".to_string(),
                "vul3.abc".to_string(),
                "5k42.g4".to_string(),
                "hello，world".to_string(),
                "abc。def".to_string(),
            ],
            punct_tail: vec![
                "hello.".to_string(),
                "world,".to_string(),
                "abc;".to_string(),
                "foo:".to_string(),
                "ab/".to_string(),
                "cd-".to_string(),
                "hi!".to_string(),
                "no?".to_string(),
                "5k42.".to_string(),
                "vul3.".to_string(),
                "ej/;".to_string(),
                "g4n0,".to_string(),
            ],
        }
    }

    /// 依類別均勻抽一個片段，確保每個類別都會被涵蓋。
    fn pick(&self, rng: &mut Rng) -> &str {
        let buckets: [&[String]; 7] = [
            &self.zh,
            &self.ja,
            &self.en,
            &self.short_en,
            &self.atom,
            &self.punct_mid,
            &self.punct_tail,
        ];
        let bucket = buckets[rng.below(buckets.len())];
        &bucket[rng.below(bucket.len())]
    }
}

/// 大千鍵盤的按鍵反查。
fn key_table() -> HashMap<char, char> {
    let keyboard = jc_core::zh::Keyboard::standard();
    let keys = "1234567890qwertyuiopasdfghjklzxcvbnm,./;- ";
    keys.chars()
        .filter_map(|key| keyboard.symbol(key).map(|symbol| (symbol, key)))
        .collect()
}

/// 注音片段：合法音節的按鍵，含帶調、不帶調與一聲空白。
fn zh_fragments() -> Vec<String> {
    let keys = key_table();
    let mut out = Vec::new();
    for syllable in jc_core::zh::pinyin::inventory() {
        let base = syllable.as_str();
        let Some(keyed) = base
            .chars()
            .map(|symbol| keys.get(&symbol).copied())
            .collect::<Option<String>>()
        else {
            continue;
        };
        out.push(keyed.clone());
        for tone in ['6', '3', '4', '7'] {
            out.push(format!("{keyed}{tone}"));
        }
        // 一聲：一聲鍵是空白，音節後面接空白就是一聲。
        out.push(format!("{keyed} "));
    }
    out.sort();
    out.dedup();
    out
}

/// 羅馬字片段：內建對照表加上促音與 `n`／`nn`。
fn ja_fragments() -> Vec<String> {
    let mut out = Vec::new();
    for (keys, _) in jc_core::ja::input::default_romaji_table().entries() {
        if keys.is_empty() || !keys.chars().all(|ch| ch.is_ascii_lowercase()) {
            continue;
        }
        out.push(keys.to_string());
        let mut chars = keys.chars();
        if let Some(first) = chars.next() {
            if keys.chars().count() >= 2 && can_sokuon(first) {
                out.push(format!("{first}{keys}"));
            }
        }
    }
    for extra in ["n", "nn"] {
        out.push(extra.to_string());
    }
    out
}

/// 重複這個子音時是否形成促音；與 `ja::input` 的規則一致。
fn can_sokuon(ch: char) -> bool {
    matches!(
        ch,
        'b' | 'c'
            | 'd'
            | 'f'
            | 'g'
            | 'h'
            | 'j'
            | 'k'
            | 'm'
            | 'p'
            | 'q'
            | 'r'
            | 's'
            | 't'
            | 'v'
            | 'z'
    )
}

/// SplitMix64；只為產生器提供可重現的隨機序列。
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_add(0x9E37_79B9_7F4A_7C15))
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() % n as u64) as usize
        }
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next_u64() % 100 < percent
    }
}

/// 依固定種子產生輸入；同一組參數會得到完全相同的序列。
fn generate(pool: &Pools, seed: u64, count: usize) -> Vec<String> {
    let mut rng = Rng::new(seed);
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(count);
    let soft_limit = count.saturating_mul(200);
    let mut attempts = 0usize;
    while out.len() < count {
        attempts += 1;
        let fragments = 2 + rng.below(5);
        let mut text = String::new();
        for index in 0..fragments {
            if index > 0 && rng.chance(50) {
                text.push(' ');
            }
            text.push_str(pool.pick(&mut rng));
        }
        let chars = text.chars().count();
        if !(3..=40).contains(&chars) {
            continue;
        }
        if seen.insert(text.clone()) || attempts > soft_limit {
            out.push(text);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 比對
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// 統計與輸出
// ---------------------------------------------------------------------------

/// 一桶的統計。
struct BucketStat {
    bucket: Bucket,
    count: usize,
    examples: Vec<usize>,
}

/// 整次量測的摘要。
struct Summary {
    seed: u64,
    requested: usize,
    generated: usize,
    unique: usize,
    agree: usize,
    disagree: usize,
    a_none: usize,
    a_some: usize,
    both_agree: usize,
    b_error: usize,
    buckets: Vec<BucketStat>,
}

impl Summary {
    fn new(cases: &[Case], a_none: usize, opts: &DiffOptions) -> Self {
        let disagree = cases.iter().filter(|case| case.bucket().is_some()).count();
        let agree = cases.len() - disagree;
        let b_error = cases
            .iter()
            .filter(|case| matches!(case.b, BOutcome::Err(_)))
            .count();
        let unique = cases
            .iter()
            .map(|case| case.input.as_str())
            .collect::<HashSet<_>>()
            .len();
        let a_some = cases.iter().filter(|case| case.a.is_some()).count();
        let both_agree = cases
            .iter()
            .filter(|case| case.a.is_some() && case.bucket().is_none())
            .count();
        let mut counts: HashMap<Bucket, usize> = HashMap::new();
        let mut by_bucket: HashMap<Bucket, Vec<usize>> = HashMap::new();
        for (index, case) in cases.iter().enumerate() {
            if let Some(bucket) = case.bucket() {
                *counts.entry(bucket).or_default() += 1;
                by_bucket.entry(bucket).or_default().push(index);
            }
        }
        let mut buckets = Vec::new();
        for bucket in Bucket::ALL {
            let mut members = by_bucket.remove(&bucket).unwrap_or_default();
            members.sort_by(|&left, &right| {
                let left_case = &cases[left];
                let right_case = &cases[right];
                left_case
                    .input
                    .chars()
                    .count()
                    .cmp(&right_case.input.chars().count())
                    .then_with(|| left_case.input.cmp(&right_case.input))
            });
            members.truncate(opts.top);
            buckets.push(BucketStat {
                bucket,
                count: counts.get(&bucket).copied().unwrap_or(0),
                examples: members,
            });
        }
        Self {
            seed: opts.seed,
            requested: opts.count,
            generated: cases.len(),
            unique,
            agree,
            disagree,
            a_none,
            a_some,
            both_agree,
            b_error,
            buckets,
        }
    }

    fn ratio(&self, count: usize) -> f64 {
        if self.disagree == 0 {
            0.0
        } else {
            count as f64 / self.disagree as f64
        }
    }

    fn write_human(&self, out: &mut dyn Write) -> Result<(), CliError> {
        writeln!(
            out,
            "mixed-diff：seed {}、要求 {}、實際 {}（唯一 {}）",
            self.seed, self.requested, self.generated, self.unique
        )?;
        writeln!(
            out,
            "一致 {}、不一致 {}（{:.1}%）",
            self.agree,
            self.disagree,
            self.ratio(self.disagree) * 100.0
        )?;
        writeln!(
            out,
            "A 無法解析 {}、A 有結果 {}（其中一致 {}、不一致 {}）、B 轉換失敗 {}",
            self.a_none,
            self.a_some,
            self.both_agree,
            self.a_some - self.both_agree,
            self.b_error
        )?;
        writeln!(out, "分類（主分類，依優先序）：")?;
        for stat in &self.buckets {
            writeln!(
                out,
                "  {:<28} {:>7}  {:>6.2}%",
                stat.bucket.name(),
                stat.count,
                self.ratio(stat.count) * 100.0
            )?;
        }
        Ok(())
    }

    fn json(&self, cases: &[Case]) -> serde_json::Value {
        let buckets: Vec<serde_json::Value> = self
            .buckets
            .iter()
            .map(|stat| {
                serde_json::json!({
                    "name": stat.bucket.name(),
                    "count": stat.count,
                    "ratio": self.ratio(stat.count),
                    "examples": stat
                        .examples
                        .iter()
                        .map(|&index| case_json(&cases[index]))
                        .collect::<Vec<_>>(),
                })
            })
            .collect();
        let mismatch: Vec<serde_json::Value> = cases
            .iter()
            .filter(|case| case.bucket().is_some())
            .map(case_json)
            .collect();
        serde_json::json!({
            "suite": "mixed-diff",
            "seed": self.seed,
            "count": self.requested,
            "generated": self.generated,
            "unique": self.unique,
            "agree": self.agree,
            "disagree": self.disagree,
            "a_none": self.a_none,
            "a_some": self.a_some,
            "both_agree": self.both_agree,
            "both_disagree": self.a_some - self.both_agree,
            "b_error": self.b_error,
            "buckets": buckets,
            "cases": mismatch,
        })
    }

    fn cases_json(&self, cases: &[Case]) -> serde_json::Value {
        let mismatch: Vec<serde_json::Value> = cases
            .iter()
            .filter(|case| case.bucket().is_some())
            .map(case_json)
            .collect();
        serde_json::json!({
            "suite": "mixed-diff-cases",
            "seed": self.seed,
            "count": self.requested,
            "generated": self.generated,
            "unique": self.unique,
            "disagree": self.disagree,
            "cases": mismatch,
        })
    }
}

fn case_json(case: &Case) -> serde_json::Value {
    let a = case.a.as_ref().map(|split| split_json(&case.input, split));
    let b = match &case.b {
        BOutcome::Ok(result) => b_json(&case.input, result),
        BOutcome::Err(err) => serde_json::json!({ "error": err }),
    };
    serde_json::json!({
        "input": case.input,
        "bucket": case.bucket().map(Bucket::name),
        "signals": case.signals.iter().map(|bucket| bucket.name()).collect::<Vec<_>>(),
        "a": a,
        "b": b,
    })
}

fn split_json(input: &str, split: &Split) -> serde_json::Value {
    let pieces: Vec<serde_json::Value> = split
        .pieces
        .iter()
        .map(|piece| {
            serde_json::json!({
                "start": piece.start,
                "end": piece.end,
                "lang": piece.lang.as_str(),
                "reading": piece.reading,
                "text": piece.text(input),
            })
        })
        .collect();
    serde_json::json!({ "score": split.score, "pieces": pieces })
}

fn b_json(input: &str, result: &MixedResult) -> serde_json::Value {
    let segments: Vec<serde_json::Value> = result
        .segments
        .iter()
        .map(|segment| {
            serde_json::json!({
                "mode": segment.mode.code(),
                "script": segment.script.as_str(),
                "input_start": segment.input_start,
                "input_end": segment.input_end,
                "input": input.get(segment.input_start..segment.input_end).unwrap_or_default(),
                "surface": segment.surface,
            })
        })
        .collect();
    serde_json::json!({
        "surface": result.surface,
        "cost": result.cost,
        "segments": segments,
    })
}

/// 人類可讀的單行摘要。
fn describe(case: &Case) -> String {
    let a = match &case.a {
        Some(split) => split
            .pieces
            .iter()
            .map(|piece| {
                format!(
                    "{} {}..{} {:?} → {:?}",
                    piece.lang.as_str(),
                    piece.start,
                    piece.end,
                    piece.text(&case.input),
                    piece.reading
                )
            })
            .collect::<Vec<_>>()
            .join("、"),
        None => "無法解析".to_string(),
    };
    let b = match &case.b {
        BOutcome::Ok(result) => result
            .segments
            .iter()
            .map(|segment| {
                format!(
                    "{}/{} {}..{} {:?} → {:?}",
                    segment.mode.code(),
                    segment.script.as_str(),
                    segment.input_start,
                    segment.input_end,
                    case.input
                        .get(segment.input_start..segment.input_end)
                        .unwrap_or_default(),
                    segment.surface
                )
            })
            .collect::<Vec<_>>()
            .join("、"),
        BOutcome::Err(err) => format!("錯誤 {err}"),
    };
    format!("A：{a}\n      B：{b}")
}

/// 把代表案例寫成多行輸出；供報告與人工檢視使用。
fn write_examples(cases: &[Case], summary: &Summary, out: &mut dyn Write) -> Result<(), CliError> {
    for stat in &summary.buckets {
        if stat.examples.is_empty() {
            continue;
        }
        writeln!(out, "{}：", stat.bucket.name())?;
        for &index in &stat.examples {
            let case = &cases[index];
            writeln!(out, "  {:?}", case.input)?;
            writeln!(out, "      {}", describe(case))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_pools() -> Pools {
        Pools {
            zh: vec!["vul3".to_string(), "ej/ ".to_string()],
            ja: vec!["sa".to_string(), "kka".to_string()],
            en: vec!["small".to_string()],
            short_en: vec!["a".to_string()],
            atom: vec!["5k42".to_string()],
            punct_mid: vec!["hi!there".to_string()],
            punct_tail: vec!["hello.".to_string()],
        }
    }

    #[test]
    fn test_generator_is_deterministic() {
        let pool = tiny_pools();
        let first = generate(&pool, 7, 50);
        let second = generate(&pool, 7, 50);
        assert_eq!(first, second);
        assert_eq!(first.len(), 50);
        assert!(first
            .iter()
            .all(|input| (3..=40).contains(&input.chars().count())));
    }

    #[test]
    fn test_different_seed_changes_sequence() {
        let pool = tiny_pools();
        assert_ne!(generate(&pool, 1, 20), generate(&pool, 2, 20));
    }

    #[test]
    fn test_zh_fragments_cover_trailing_finals() {
        let fragments = zh_fragments();
        for suffix in [".", ",", ";", "/", "-"] {
            assert!(
                fragments.iter().any(|fragment| fragment.ends_with(suffix)),
                "缺少以 {suffix:?} 結尾的注音片段"
            );
        }
        assert!(fragments.iter().any(|fragment| fragment.ends_with(' ')));
    }

    #[test]
    fn test_ja_fragments_cover_sokuon_and_n() {
        let fragments = ja_fragments();
        assert!(fragments.iter().any(|fragment| fragment == "kka"));
        assert!(fragments.iter().any(|fragment| fragment == "n"));
        assert!(fragments.iter().any(|fragment| fragment == "nn"));
    }

    #[test]
    fn test_bucket_names_are_stable() {
        assert_eq!(
            Bucket::TrailingPunctStripped.name(),
            "trailing-punct-stripped"
        );
        assert_eq!(
            Bucket::SpaceToneVsSeparator.name(),
            "space-tone-vs-separator"
        );
        assert_eq!(Bucket::ANone.name(), "a-none");
    }
}
