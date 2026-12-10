//! 日文題庫、`rules.json`、`baseline.json` 的讀取與評測。
//!
//! 題庫格式與 `0c-ime` 的 `testdata/ja` 相同；轉換器由 [`crate::Converter`]
//! 注入，這裡不需要 `ht-core`。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{parse_json, read_bytes, EvalError, Result};
use crate::metrics::{evaluate, EvalCase, RunOptions};
use crate::report::{CorpusRun, EngineInfo, GateResult, Report, Run, SCHEMA};
use crate::sha256::hex_digest;
use crate::Converter;

/// 日文題庫、規則與 baseline 的格式版本。
pub const JA_SCHEMA: u32 = 1;

/// 一題日文評測。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct JaCase {
    /// 題目識別碼。
    #[serde(default)]
    pub id: String,
    /// 讀音。
    pub reading: String,
    /// 主要參考詞面。
    pub surface: String,
    /// 其他可接受的詞面。
    #[serde(default)]
    pub accept: Vec<String>,
    /// 讀音的詞切分，供來源核對。
    #[serde(default)]
    pub reading_segments: Vec<String>,
    /// 參考詞切分。
    #[serde(default)]
    pub segments: Vec<String>,
    /// 標籤。
    #[serde(default)]
    pub tags: Vec<String>,
    /// 來源索引。
    #[serde(default)]
    pub source_index: Option<String>,
}

/// 一份凍結的日文題庫。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct JaCorpus {
    /// 題庫名稱。
    pub name: String,
    /// 授權。
    pub license: String,
    /// 來源。
    pub source: String,
    /// 說明。
    #[serde(default)]
    pub notes: String,
    /// 取樣種子。
    #[serde(default)]
    pub seed: Option<i64>,
    /// 來源檔雜湊。
    #[serde(default)]
    pub corpus_files: BTreeMap<String, String>,
    /// 來源題庫雜湊。
    #[serde(default)]
    pub source_sha256: Option<String>,
    /// 宣告題數。
    #[serde(default)]
    pub count: usize,
    /// 題目。
    pub items: Vec<JaCase>,
}

/// `rules.json` 對單一題庫的 pin。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CorpusRule {
    /// 檔名，相對於 `rules.json`。
    #[serde(default)]
    pub file: String,
    /// 檔案 SHA-256。
    #[serde(default)]
    pub sha256: String,
    /// 題數。
    #[serde(default)]
    pub count: usize,
    /// 計入邊界指標的題數；0 表示不檢查。
    #[serde(default)]
    pub boundary_cases: usize,
    /// 授權。
    #[serde(default)]
    pub license: String,
    /// 來源。
    #[serde(default)]
    pub source: String,
}

/// 退步容許量；只涵蓋決定性品質指標。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Gate {
    /// top-1 命中率最多允許下降多少。
    #[serde(default)]
    pub max_top1_drop: f64,
    /// top-10 命中率最多允許下降多少。
    ///
    /// 舊 `rules.json` 的 `max_top5_drop` 仍可讀；top-5 是歷史慣例，gate 已
    /// 改判 top-10（候選窗第一頁）。
    #[serde(default, alias = "max_top5_drop")]
    pub max_top10_drop: f64,
    /// 邊界完全相同的比例最多允許下降多少。
    #[serde(default)]
    pub max_boundary_exact_drop: f64,
    /// 邊界 F1 最多允許下降多少。
    #[serde(default)]
    pub max_boundary_f1_drop: f64,
}

impl Gate {
    /// 依容許量比較兩份報告。
    ///
    /// 除指標下降外，也檢查規則與引擎雜湊、題數、缺少或新增的題庫；任何一項
    /// 不符都算失敗，避免 baseline 被悄悄移動。
    pub fn check(&self, new: &Report, baseline: &Report) -> GateResult {
        let mut problems = Vec::new();

        if !baseline.rules_sha256.is_empty() && baseline.rules_sha256 != new.rules_sha256 {
            problems.push(format!(
                "rules hash {} 與 baseline {} 不同；請刻意更新 baseline",
                new.rules_sha256, baseline.rules_sha256
            ));
        }
        for (field, got, want) in [
            (
                "lexicon",
                &new.engine.lexicon_sha256,
                &baseline.engine.lexicon_sha256,
            ),
            (
                "connection",
                &new.engine.connection_sha256,
                &baseline.engine.connection_sha256,
            ),
        ] {
            if !want.is_empty() && got != want {
                problems.push(format!(
                    "{field} hash {got} 與 baseline {want} 不同；請刻意更新 baseline"
                ));
            }
        }

        for (name, want) in &baseline.corpora {
            let Some(got) = new.corpora.get(name) else {
                problems.push(format!("{name}：報告缺少這個題庫"));
                continue;
            };
            if got.n != want.n {
                problems.push(format!("{name}：n={}，baseline 是 {}", got.n, want.n));
            }
            let mut check = |metric: &str, got: f64, want: f64, tolerance: f64| {
                if got + tolerance < want {
                    problems.push(format!("{name}：{metric} {got:.6} < baseline {want:.6}"));
                }
            };
            check(
                "top1_rate",
                got.top1_rate,
                want.top1_rate,
                self.max_top1_drop,
            );
            check(
                "top10_rate",
                got.top10_rate,
                want.top10_rate,
                self.max_top10_drop,
            );
            check(
                "boundary_exact_rate",
                got.boundary_exact_rate,
                want.boundary_exact_rate,
                self.max_boundary_exact_drop,
            );
            check(
                "boundary_f1",
                got.boundary_f1,
                want.boundary_f1,
                self.max_boundary_f1_drop,
            );
        }

        for name in new.corpora.keys() {
            if !baseline.corpora.contains_key(name) {
                problems.push(format!("{name}：baseline 沒有這個題庫"));
            }
        }

        GateResult::from_problems(problems)
    }
}

/// `ja/rules.json`。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RuleSet {
    /// 格式版本。
    pub schema: u32,
    /// 規則版本。
    pub version: String,
    /// 凍結日期。
    #[serde(default)]
    pub frozen_at: String,
    /// 引擎名稱。
    #[serde(default)]
    pub engine: String,
    /// 每次轉換取幾個候選。
    pub top_n: usize,
    /// 超過幾毫秒算 timeout。
    pub timeout_ms: u64,
    /// 題庫 pin。
    pub corpora: BTreeMap<String, CorpusRule>,
    /// 指標定義。
    #[serde(default)]
    pub metric_definitions: BTreeMap<String, String>,
    /// 退步容許量。
    #[serde(default)]
    pub gate: Gate,
    /// 檔案 SHA-256；由 loader 填入。
    #[serde(skip)]
    pub sha256: String,
}

impl RuleSet {
    /// 依 `rules.json` 的 `max_*_drop` 判定是否退步。
    pub fn gate(&self, new: &Report, baseline: &Report) -> GateResult {
        self.gate.check(new, baseline)
    }
}

/// 載入後的題庫與它的 pin。
#[derive(Debug, Clone, PartialEq)]
pub struct JaCorpusEntry {
    /// `rules.json` 的 pin。
    pub rule: CorpusRule,
    /// 題庫內容。
    pub corpus: JaCorpus,
    /// 檔案 SHA-256。
    pub sha256: String,
    /// 檔案路徑。
    pub path: PathBuf,
}

/// 讀取單一題庫並驗證。
pub fn load_ja_corpus(path: &Path) -> Result<JaCorpusEntry> {
    let raw = read_bytes(path)?;
    let corpus: JaCorpus = parse_json(path, &raw)?;
    validate_ja_corpus(path, &corpus)?;
    Ok(JaCorpusEntry {
        rule: CorpusRule::default(),
        corpus,
        sha256: hex_digest(&raw),
        path: path.to_path_buf(),
    })
}

fn validate_ja_corpus(path: &Path, corpus: &JaCorpus) -> Result<()> {
    if corpus.name.is_empty() || corpus.license.is_empty() || corpus.source.is_empty() {
        return Err(EvalError::invalid(path, "name、license、source 都是必填"));
    }
    if corpus.items.is_empty() {
        return Err(EvalError::invalid(path, "沒有 items"));
    }
    if corpus.count != 0 && corpus.count != corpus.items.len() {
        return Err(EvalError::invalid(
            path,
            format!(
                "count {} 與 {} 筆 items 不符",
                corpus.count,
                corpus.items.len()
            ),
        ));
    }
    for (index, item) in corpus.items.iter().enumerate() {
        let where_ = format!("第 {} 題", index + 1);
        if item.reading.is_empty() || item.surface.is_empty() {
            return Err(EvalError::invalid(
                path,
                format!("{where_}：reading 或 surface 是空的"),
            ));
        }
        if !item.segments.is_empty() && item.segments.concat() != item.surface {
            return Err(EvalError::invalid(
                path,
                format!("{where_}：segments 串接後不是 surface"),
            ));
        }
        if !item.reading_segments.is_empty() && item.reading_segments.concat() != item.reading {
            return Err(EvalError::invalid(
                path,
                format!("{where_}：reading_segments 串接後不是 reading"),
            ));
        }
        if item
            .reading
            .chars()
            .any(|r| matches!(r, ' ' | '\t' | '\n' | '\r'))
        {
            return Err(EvalError::invalid(
                path,
                format!("{where_}：reading 含空白"),
            ));
        }
    }
    Ok(())
}

/// 讀取 `rules.json` 並計算檔案雜湊。
pub fn load_rules(path: &Path) -> Result<RuleSet> {
    let raw = read_bytes(path)?;
    let mut rules: RuleSet = parse_json(path, &raw)?;
    if rules.schema != JA_SCHEMA {
        return Err(EvalError::invalid(
            path,
            format!("schema {}，本版支援 {}", rules.schema, JA_SCHEMA),
        ));
    }
    if rules.version.is_empty() || rules.top_n == 0 || rules.timeout_ms == 0 {
        return Err(EvalError::invalid(
            path,
            "version、top_n、timeout_ms 都是必填",
        ));
    }
    if rules.corpora.is_empty() {
        return Err(EvalError::invalid(path, "沒有 corpora"));
    }
    for (name, rule) in &rules.corpora {
        if rule.file.is_empty() || rule.sha256.is_empty() || rule.count == 0 {
            return Err(EvalError::invalid(
                path,
                format!("題庫 {name} 需要 file、sha256、count"),
            ));
        }
    }
    rules.sha256 = hex_digest(&raw);
    Ok(rules)
}

/// 依 `rules.json` 載入所有題庫，順序固定為名稱排序。
pub fn load_ja_corpus_set(rules: &RuleSet, rules_path: &Path) -> Result<Vec<JaCorpusEntry>> {
    let base = rules_path.parent().unwrap_or(Path::new("."));
    let mut out = Vec::with_capacity(rules.corpora.len());
    for (name, rule) in &rules.corpora {
        let mut path = PathBuf::from(&rule.file);
        if path.is_relative() {
            path = base.join(path);
        }
        let mut entry = load_ja_corpus(&path)?;
        check_against_rule(&entry, name, rule)?;
        entry.rule = rule.clone();
        out.push(entry);
    }
    Ok(out)
}

/// 掃描題庫目錄，載入目錄下的每一份日文題庫。
///
/// 題庫探索以目錄內容為準：目錄下每個帶 `items` 陣列、能解析成 [`JaCorpus`]
/// 的 `.json` 都是一份題庫，檔名與題庫名都不寫死。`rules.json` 有 pin 的
/// 題庫沿用 pin 驗證（sha256、題數、授權、來源）；沒有 pin 的題庫只做欄位
/// 驗證，讓新題庫可以先量分數再凍結進 `rules.json`。
///
/// `rules.json`、`baseline.json` 這類沒有 `items` 的檔案會被跳過；有 pin 的
/// 題庫檔若不存在或不是題庫，直接報錯，避免題庫悄悄消失。
pub fn load_ja_corpus_dir(dir: &Path, rules: &RuleSet) -> Result<Vec<JaCorpusEntry>> {
    let mut pinned: BTreeMap<PathBuf, (&str, &CorpusRule)> = BTreeMap::new();
    for (name, rule) in &rules.corpora {
        let mut path = PathBuf::from(&rule.file);
        if path.is_relative() {
            path = dir.join(path);
        }
        pinned.insert(path, (name.as_str(), rule));
    }

    let listing = std::fs::read_dir(dir).map_err(|source| EvalError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    let mut files = Vec::new();
    for entry in listing {
        let entry = entry.map_err(|source| EvalError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "json") || !path.is_file() {
            continue;
        }
        files.push(path);
    }
    // pin 可能指向子目錄的檔案；那些檔案不在頂層掃描結果裡，補進來。
    for path in pinned.keys() {
        if path.is_file() && !files.contains(path) {
            files.push(path.clone());
        }
    }
    files.sort();

    let mut out = Vec::new();
    let mut names = BTreeSet::new();
    let mut loaded = BTreeSet::new();
    for path in files {
        let raw = read_bytes(&path)?;
        let probe: serde_json::Value = parse_json(&path, &raw)?;
        if !probe.get("items").is_some_and(serde_json::Value::is_array) {
            continue;
        }
        let corpus: JaCorpus = parse_json(&path, &raw)?;
        validate_ja_corpus(&path, &corpus)?;
        if !names.insert(corpus.name.clone()) {
            return Err(EvalError::invalid(
                &path,
                format!("題庫名稱 {:?} 重複；目錄裡只能有一份", corpus.name),
            ));
        }
        let sha256 = hex_digest(&raw);
        let mut entry = JaCorpusEntry {
            rule: CorpusRule::default(),
            corpus,
            sha256,
            path: path.clone(),
        };
        match pinned.get(&path) {
            Some((name, rule)) => {
                check_against_rule(&entry, name, rule)?;
                entry.rule = (*rule).clone();
            }
            None => {
                entry.rule = CorpusRule {
                    file: path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    sha256: entry.sha256.clone(),
                    count: entry.corpus.items.len(),
                    boundary_cases: entry
                        .corpus
                        .items
                        .iter()
                        .filter(|item| !item.segments.is_empty())
                        .count(),
                    license: entry.corpus.license.clone(),
                    source: entry.corpus.source.clone(),
                };
            }
        }
        loaded.insert(path);
        out.push(entry);
    }

    for (path, (name, _)) in &pinned {
        if !loaded.contains(path) {
            return Err(EvalError::invalid(
                path,
                format!("rules.json 的 {name} 指向這裡，但目錄裡沒有這份題庫"),
            ));
        }
    }
    Ok(out)
}

/// 檢查題庫是否仍然符合 `rules.json` 的 pin。
fn check_against_rule(entry: &JaCorpusEntry, name: &str, rule: &CorpusRule) -> Result<()> {
    let path = &entry.path;
    if entry.sha256 != rule.sha256 {
        return Err(EvalError::invalid(
            path,
            format!("sha256 {} 與 rules pin {} 不符", entry.sha256, rule.sha256),
        ));
    }
    if entry.corpus.name != name {
        return Err(EvalError::invalid(
            path,
            format!(
                "題庫名稱 {:?} 與 rules key {:?} 不符",
                entry.corpus.name, name
            ),
        ));
    }
    if entry.corpus.items.len() != rule.count {
        return Err(EvalError::invalid(
            path,
            format!("{} 題，rules pin {}", entry.corpus.items.len(), rule.count),
        ));
    }
    let scored = entry
        .corpus
        .items
        .iter()
        .filter(|item| !item.segments.is_empty())
        .count();
    if rule.boundary_cases != 0 && scored != rule.boundary_cases {
        return Err(EvalError::invalid(
            path,
            format!("{scored} 題有邊界，rules pin {}", rule.boundary_cases),
        ));
    }
    if !rule.license.is_empty() && entry.corpus.license != rule.license {
        return Err(EvalError::invalid(
            path,
            format!("license {:?} 與 rules pin 不符", entry.corpus.license),
        ));
    }
    if !rule.source.is_empty() && entry.corpus.source != rule.source {
        return Err(EvalError::invalid(
            path,
            format!("source {:?} 與 rules pin 不符", entry.corpus.source),
        ));
    }
    Ok(())
}

/// 讀取 `baseline.json`；形狀與 [`Report`] 相同。
pub fn load_baseline(path: &Path) -> Result<Report> {
    let raw = read_bytes(path)?;
    let baseline: Report = parse_json(path, &raw)?;
    if baseline.schema != SCHEMA {
        return Err(EvalError::invalid(
            path,
            format!("schema {}，本版支援 {}", baseline.schema, SCHEMA),
        ));
    }
    if baseline.rules_sha256.is_empty() || baseline.corpora.is_empty() {
        return Err(EvalError::invalid(path, "rules_sha256 與 corpora 都是必填"));
    }
    Ok(baseline)
}

impl From<&JaCase> for EvalCase {
    fn from(item: &JaCase) -> Self {
        EvalCase {
            id: item.id.clone(),
            reading: item.reading.clone(),
            reference: item.surface.clone(),
            accept: item.accept.clone(),
            segments: item.segments.clone(),
        }
    }
}

impl RunOptions {
    /// 依 `rules.json` 的 `top_n` 與 `timeout_ms` 建立參數。
    pub fn from_rules(rules: &RuleSet) -> Self {
        Self::new(rules.top_n, rules.timeout_ms)
    }
}

/// 跑完一組日文題庫，回傳聚合報告與逐題結果。
pub fn run_ja(
    converter: &dyn Converter,
    rules: &RuleSet,
    corpora: &[JaCorpusEntry],
    engine: EngineInfo,
    options: &RunOptions,
) -> Run {
    let mut options = *options;
    if options.top_n == 0 {
        options.top_n = rules.top_n;
    }
    if options.timeout_ms == 0 {
        options.timeout_ms = rules.timeout_ms;
    }

    let mut report = Report::new(engine, rules.sha256.clone());
    let mut runs = Vec::with_capacity(corpora.len());
    for entry in corpora {
        let cases: Vec<EvalCase> = entry.corpus.items.iter().map(EvalCase::from).collect();
        let evaluation = evaluate(converter, &cases, &options);
        report.insert(entry.corpus.name.clone(), evaluation.metrics);
        runs.push(CorpusRun {
            name: entry.corpus.name.clone(),
            license: entry.corpus.license.clone(),
            source: entry.corpus.source.clone(),
            sha256: entry.sha256.clone(),
            items: evaluation.items,
        });
    }
    Run {
        report,
        corpora: runs,
    }
}

/// 檢查 Anthy 題庫只使用 `corpus.1.txt`，並確認題目都來自凍結的 fixture。
///
/// `fixture` 是 T03 的 `anthy_sample200.json`；沒給時只檢查題庫自身的
/// `corpus_files` 與授權。
pub fn check_ja_corpus_provenance(entries: &[JaCorpusEntry], fixture: Option<&Path>) -> Result<()> {
    let Some(anthy) = entries.iter().find(|e| e.corpus.name == "anthy-corpus1") else {
        return Err(EvalError::invalid(
            Path::new("<corpora>"),
            "缺少 anthy-corpus1 題庫",
        ));
    };
    if !anthy
        .corpus
        .license
        .to_lowercase()
        .contains("public domain")
    {
        return Err(EvalError::invalid(
            &anthy.path,
            format!("license {:?} 不是 public domain", anthy.corpus.license),
        ));
    }
    if anthy.corpus.corpus_files.len() != 1 {
        return Err(EvalError::invalid(
            &anthy.path,
            format!(
                "corpus_files 有 {} 筆，只允許 corpus.1.txt",
                anthy.corpus.corpus_files.len()
            ),
        ));
    }
    let Some(source_hash) = anthy.corpus.corpus_files.get("corpus.1.txt") else {
        return Err(EvalError::invalid(
            &anthy.path,
            "corpus_files 沒有記錄 corpus.1.txt 的雜湊",
        ));
    };
    if source_hash.is_empty() {
        return Err(EvalError::invalid(&anthy.path, "corpus.1.txt 的雜湊是空的"));
    }

    let Some(fixture) = fixture else {
        return Ok(());
    };
    let raw = read_bytes(fixture)?;
    #[derive(Deserialize)]
    struct Fixture {
        #[serde(default)]
        corpus_files: BTreeMap<String, String>,
        #[serde(default)]
        items: Vec<FixtureItem>,
    }
    #[derive(Deserialize)]
    struct FixtureItem {
        reading: String,
        surface: String,
    }
    let pinned: Fixture = parse_json(fixture, &raw)?;
    if pinned.corpus_files.len() != 1 {
        return Err(EvalError::invalid(
            fixture,
            format!(
                "fixture 列出 {} 個來源檔，只允許 corpus.1.txt",
                pinned.corpus_files.len()
            ),
        ));
    }
    if pinned.corpus_files.get("corpus.1.txt") != Some(source_hash) {
        return Err(EvalError::invalid(
            fixture,
            "fixture 的 corpus.1.txt 雜湊與題庫不符",
        ));
    }
    let want: BTreeSet<(&str, &str)> = pinned
        .items
        .iter()
        .map(|x| (x.reading.as_str(), x.surface.as_str()))
        .collect();
    for item in &anthy.corpus.items {
        if !want.contains(&(item.reading.as_str(), item.surface.as_str())) {
            return Err(EvalError::invalid(
                &anthy.path,
                format!("題目 {:?} 不在 T03 corpus.1 fixture 內", item.surface),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::CorpusMetrics;

    struct ByReading;

    impl Converter for ByReading {
        fn convert(&self, reading: &str, top_n: usize) -> Vec<String> {
            let candidates: &[&str] = match reading {
                "きょう" => &["今日"],
                "がっこう" => &["學校", "学校"],
                _ => &[],
            };
            candidates
                .iter()
                .take(top_n)
                .map(|s| (*s).to_string())
                .collect()
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ht-eval-ja-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_corpus(dir: &Path, json: &str) -> PathBuf {
        let path = dir.join("corpus.json");
        std::fs::write(&path, json).unwrap();
        path
    }

    #[test]
    fn count_mismatch_is_rejected() {
        let dir = temp_dir("count");
        let path = write_corpus(
            &dir,
            r#"{"name":"x","license":"CC0","source":"test","count":2,
                "items":[{"id":"a","reading":"あ","surface":"亜"}]}"#,
        );
        let err = load_ja_corpus(&path).unwrap_err().to_string();
        assert!(err.contains("count 2"), "{err}");
    }

    #[test]
    fn segments_must_join_surface() {
        let dir = temp_dir("segments");
        let path = write_corpus(
            &dir,
            r#"{"name":"x","license":"CC0","source":"test","count":1,
                "items":[{"id":"a","reading":"あい","surface":"愛",
                          "segments":["愛","い"]}]}"#,
        );
        let err = load_ja_corpus(&path).unwrap_err().to_string();
        assert!(err.contains("segments 串接"), "{err}");
    }

    #[test]
    fn reading_whitespace_is_rejected() {
        let dir = temp_dir("space");
        let path = write_corpus(
            &dir,
            r#"{"name":"x","license":"CC0","source":"test","count":1,
                "items":[{"id":"a","reading":"あ い","surface":"愛"}]}"#,
        );
        let err = load_ja_corpus(&path).unwrap_err().to_string();
        assert!(err.contains("空白"), "{err}");
    }

    #[test]
    fn run_is_deterministic_and_scores_accept_variants() {
        let rules = RuleSet {
            schema: JA_SCHEMA,
            version: "test".into(),
            top_n: 5,
            timeout_ms: 100,
            sha256: "rules".into(),
            ..Default::default()
        };
        let corpus = JaCorpus {
            name: "fixture".into(),
            license: "CC0".into(),
            source: "test".into(),
            count: 2,
            items: vec![
                JaCase {
                    id: "a".into(),
                    reading: "きょう".into(),
                    surface: "今日".into(),
                    ..Default::default()
                },
                JaCase {
                    id: "b".into(),
                    reading: "がっこう".into(),
                    surface: "学校".into(),
                    accept: vec!["學校".into()],
                    segments: vec!["学".into(), "校".into()],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let entries = vec![JaCorpusEntry {
            rule: CorpusRule::default(),
            corpus,
            sha256: "corpus".into(),
            path: PathBuf::from("fixture.json"),
        }];
        let converter = ByReading;
        let mut first = run_ja(
            &converter,
            &rules,
            &entries,
            EngineInfo::default(),
            &RunOptions::from_rules(&rules),
        );
        let mut second = run_ja(
            &converter,
            &rules,
            &entries,
            EngineInfo::default(),
            &RunOptions::from_rules(&rules),
        );
        // latency 是牆鐘時間，不能拿來比；其餘指標必須完全一致。
        for report in [&mut first.report, &mut second.report] {
            for metrics in report.corpora.values_mut() {
                metrics.latency_p50_ms = 0.0;
                metrics.latency_p95_ms = 0.0;
            }
        }
        assert_eq!(first.report.corpora, second.report.corpora);
        assert_eq!(first.report.corpora["fixture"].top1_rate, 1.0);
        assert_eq!(first.report.corpora["fixture"].top5_rate, 1.0);
        assert_eq!(first.report.corpora["fixture"].boundary_n, 1);
        assert_eq!(first.report.corpora["fixture"].boundary_exact_rate, 0.0);
    }

    #[test]
    fn gate_flags_missing_and_extra_corpora() {
        let mut base = Report::new(EngineInfo::default(), "rules");
        base.insert(
            "a",
            CorpusMetrics {
                n: 2,
                top1_rate: 0.5,
                ..Default::default()
            },
        );
        base.insert(
            "b",
            CorpusMetrics {
                n: 2,
                top1_rate: 0.5,
                ..Default::default()
            },
        );

        let mut now = Report::new(EngineInfo::default(), "rules");
        now.insert(
            "a",
            CorpusMetrics {
                n: 2,
                top1_rate: 0.5,
                ..Default::default()
            },
        );
        now.insert("c", CorpusMetrics::default());

        let result = Gate::default().check(&now, &base);
        assert!(!result.passed);
        assert!(
            result.problems.iter().any(|p| p.contains("b：")),
            "{:?}",
            result.problems
        );
        assert!(
            result.problems.iter().any(|p| p.contains("c：")),
            "{:?}",
            result.problems
        );
    }

    #[test]
    fn gate_judges_top10_not_top5() {
        let mut base = Report::new(EngineInfo::default(), "rules");
        base.insert(
            "a",
            CorpusMetrics {
                n: 10,
                top1_rate: 0.5,
                top5_rate: 0.9,
                top10_rate: 0.9,
                ..Default::default()
            },
        );
        let mut now = Report::new(EngineInfo::default(), "rules");
        now.insert(
            "a",
            CorpusMetrics {
                n: 10,
                top1_rate: 0.5,
                // top-5 掉下去但 top-10 沒掉：gate 只看 top-10，應通過。
                top5_rate: 0.8,
                top10_rate: 0.9,
                ..Default::default()
            },
        );
        assert!(Gate::default().check(&now, &base).passed);

        let mut dropped = now.clone();
        dropped.corpora.get_mut("a").unwrap().top10_rate = 0.8;
        let result = Gate::default().check(&dropped, &base);
        assert!(!result.passed);
        assert!(
            result.problems.iter().any(|p| p.contains("top10_rate")),
            "{:?}",
            result.problems
        );
    }

    #[test]
    fn gate_reads_legacy_max_top5_drop() {
        let gate: Gate = serde_json::from_str(r#"{"max_top5_drop":0.25}"#).unwrap();
        assert_eq!(gate.max_top10_drop, 0.25);
        let gate: Gate = serde_json::from_str(r#"{"max_top10_drop":0.5}"#).unwrap();
        assert_eq!(gate.max_top10_drop, 0.5);
    }

    #[test]
    fn gate_allows_drop_within_tolerance() {
        let mut base = Report::new(EngineInfo::default(), "rules");
        base.insert(
            "a",
            CorpusMetrics {
                n: 10,
                top1_rate: 0.8,
                ..Default::default()
            },
        );
        let mut now = Report::new(EngineInfo::default(), "rules");
        now.insert(
            "a",
            CorpusMetrics {
                n: 10,
                top1_rate: 0.75,
                ..Default::default()
            },
        );

        let strict = Gate::default().check(&now, &base);
        assert!(!strict.passed);
        let relaxed = Gate {
            max_top1_drop: 0.1,
            ..Default::default()
        };
        assert!(relaxed.check(&now, &base).passed);
    }

    #[test]
    fn rule_set_gate_uses_gate_field() {
        let rules = RuleSet {
            gate: Gate {
                max_top1_drop: 0.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut base = Report::new(EngineInfo::default(), "r");
        base.insert(
            "a",
            CorpusMetrics {
                n: 1,
                top1_rate: 1.0,
                ..Default::default()
            },
        );
        let mut now = Report::new(EngineInfo::default(), "r");
        now.insert(
            "a",
            CorpusMetrics {
                n: 1,
                top1_rate: 0.0,
                ..Default::default()
            },
        );
        assert!(!rules.gate(&now, &base).passed);
    }

    /// 寫一份只 pin 指定題庫的 `rules.json`；sha256 取當下的檔案內容。
    fn write_rule_set(dir: &Path, entries: &[(&str, &str)]) {
        let raw = std::fs::read(dir.join("fixture/pin.json")).unwrap();
        let sha = crate::sha256::hex_digest(&raw);
        let mut corpora = String::new();
        for (name, file) in entries {
            if !corpora.is_empty() {
                corpora.push(',');
            }
            corpora.push_str(&format!(
                r#""{name}":{{"file":"fixture/{file}","sha256":"{sha}","count":2}}"#
            ));
        }
        std::fs::write(
            dir.join("rules.json"),
            format!(
                r#"{{"schema":1,"version":"t","top_n":5,"timeout_ms":100,"corpora":{{{corpora}}}}}"#
            ),
        )
        .unwrap();
    }

    #[test]
    fn dir_scan_finds_unpinned_corpora() {
        let dir = temp_dir("scan");
        std::fs::create_dir_all(dir.join("fixture")).unwrap();
        std::fs::write(
            dir.join("fixture/pin.json"),
            r#"{"name":"pin","license":"CC0","source":"t","count":2,
                "items":[{"id":"a","reading":"あい","surface":"愛"},
                         {"id":"b","reading":"あお","surface":"青"}]}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("extra.json"),
            r#"{"name":"extra","license":"CC0","source":"t","count":1,
                "items":[{"id":"c","reading":"うみ","surface":"海"}]}"#,
        )
        .unwrap();
        // 沒有 items 的檔案要跳過，不能當成題庫。
        std::fs::write(
            dir.join("baseline.json"),
            r#"{"schema":1,"rules_sha256":"x","engine":{},"corpora":{}}"#,
        )
        .unwrap();
        write_rule_set(&dir, &[("pin", "pin.json")]);

        let rules_path = dir.join("rules.json");
        let rules = load_rules(&rules_path).unwrap();
        let entries = load_ja_corpus_dir(&dir, &rules).unwrap();
        let names: Vec<&str> = entries.iter().map(|e| e.corpus.name.as_str()).collect();
        assert_eq!(names, vec!["extra", "pin"]);
        let extra = entries.iter().find(|e| e.corpus.name == "extra").unwrap();
        assert_eq!(extra.rule.file, "extra.json");
        assert_eq!(extra.rule.count, 1);
        let pin = entries.iter().find(|e| e.corpus.name == "pin").unwrap();
        assert_eq!(pin.rule.count, 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn dir_scan_rejects_pinned_hash_mismatch() {
        let dir = temp_dir("scan-sha");
        std::fs::create_dir_all(dir.join("fixture")).unwrap();
        std::fs::write(
            dir.join("fixture/pin.json"),
            r#"{"name":"pin","license":"CC0","source":"t","count":1,
                "items":[{"id":"a","reading":"あい","surface":"愛"}]}"#,
        )
        .unwrap();
        write_rule_set(&dir, &[("pin", "pin.json")]);
        let rules = load_rules(&dir.join("rules.json")).unwrap();
        std::fs::write(
            dir.join("fixture/pin.json"),
            r#"{"name":"pin","license":"CC0","source":"t","count":1,
                "items":[{"id":"a","reading":"あい","surface":"藍"}]}"#,
        )
        .unwrap();
        let err = load_ja_corpus_dir(&dir, &rules).unwrap_err().to_string();
        assert!(err.contains("rules pin"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn dir_scan_rejects_missing_pinned_file() {
        let dir = temp_dir("scan-missing");
        std::fs::create_dir_all(dir.join("fixture")).unwrap();
        std::fs::write(
            dir.join("fixture/pin.json"),
            r#"{"name":"pin","license":"CC0","source":"t","count":1,
                "items":[{"id":"a","reading":"あい","surface":"愛"}]}"#,
        )
        .unwrap();
        write_rule_set(&dir, &[("pin", "pin.json")]);
        std::fs::remove_file(dir.join("fixture/pin.json")).unwrap();
        let rules = load_rules(&dir.join("rules.json")).unwrap();
        let err = load_ja_corpus_dir(&dir, &rules).unwrap_err().to_string();
        assert!(err.contains("目錄裡沒有這份題庫"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn real_ja_dir_discovers_ajimee() {
        let rules_path = ht_testdata::require_data!("ht-testdata/ja/rules.json");
        let rules = load_rules(&rules_path).unwrap();
        let dir = rules_path.parent().unwrap();
        let entries = load_ja_corpus_dir(dir, &rules).unwrap();
        let names: Vec<&str> = entries.iter().map(|e| e.corpus.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["ajimee-200", "anthy-corpus1", "hard-cases", "modern-500"]
        );
        let ajimee = entries
            .iter()
            .find(|e| e.corpus.name == "ajimee-200")
            .unwrap();
        assert_eq!(ajimee.corpus.items.len(), 200);
        assert_eq!(ajimee.rule.boundary_cases, 0);
        assert!(!ajimee.corpus.items[0].accept.is_empty());
    }

    #[test]
    fn real_corpora_match_rules_pins() {
        let rules_path = ht_testdata::require_data!("ht-testdata/ja/rules.json");
        let rules = load_rules(&rules_path).unwrap();
        assert_eq!(rules.top_n, 5);
        assert_eq!(rules.timeout_ms, 100);
        assert_eq!(rules.corpora.len(), 4);

        let corpora = load_ja_corpus_set(&rules, &rules_path).unwrap();
        assert_eq!(corpora.len(), 4);
        let modern = corpora
            .iter()
            .find(|c| c.corpus.name == "modern-500")
            .unwrap();
        assert_eq!(modern.corpus.items.len(), 500);
        let anthy = corpora
            .iter()
            .find(|c| c.corpus.name == "anthy-corpus1")
            .unwrap();
        assert_eq!(anthy.corpus.items.len(), 200);
        assert_eq!(
            anthy
                .corpus
                .items
                .iter()
                .filter(|i| !i.segments.is_empty())
                .count(),
            199
        );
    }

    #[test]
    fn real_baseline_loads() {
        let path = ht_testdata::require_data!("ht-testdata/ja/baseline.json");
        let baseline = load_baseline(&path).unwrap();
        assert_eq!(baseline.schema, SCHEMA);
        assert_eq!(baseline.corpora.len(), 4);
        let modern = &baseline.corpora["modern-500"];
        assert_eq!(modern.n, 500);
        assert!(modern.boundary_n > 0);
    }

    #[test]
    fn real_baseline_gates_itself_and_top10_covers_top5() {
        let rules_path = ht_testdata::require_data!("ht-testdata/ja/rules.json");
        let rules = load_rules(&rules_path).unwrap();
        let baseline =
            load_baseline(&ht_testdata::require_data!("ht-testdata/ja/baseline.json")).unwrap();
        assert!(
            rules.gate(&baseline, &baseline).passed,
            "{:?}",
            rules.gate(&baseline, &baseline).problems
        );
        for (name, metrics) in &baseline.corpora {
            assert!(
                metrics.top10_rate >= metrics.top5_rate,
                "{name} 的 top10 {} 小於 top5 {}",
                metrics.top10_rate,
                metrics.top5_rate
            );
        }
    }
}
