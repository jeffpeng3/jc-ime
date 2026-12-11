//! BopoMola 評測集 baseline 量測。
//!
//! 把 BopoMola（本機參考克隆 `/mnt/work/jc/ref/bopomola/eval`，repo 外、
//! 不進版控；HEAD `b310201`）的評測集
//! 餵進 `ht-eval` 的 `Converter` 介面，用目前 main 的引擎（`build-zh` 完整
//! 詞庫＋`build-zh-bigram/lm.bin`）量每集的正確率、oracle@N、平均候選排名與
//! OOV 比例。
//!
//! 指標定義（見 `scripts/eval/README.md`）：
//! * **正確率（top-1）**：候選第一項與正解相等（預設先套寬鬆對照，見
//!   [`ht_eval::Lenient`]；`--exact` 回到改動前的精確比對）。
//! * **top-5**：正解出現在前 5 個候選（歷史相容欄位）。
//! * **top-10**：正解出現在前 10 個候選；對齊 TSF 候選窗一頁 10 格。
//! * **oracle@N**：正解出現在前 N 個候選（N＝`--top`，預設 32）。
//! * **OOV 比例**：正解不在前 N 個候選（＝1－oracle@N）；這是「引擎在前 N
//!   名內無法讀到正解」的代理，不是「讀音不在詞庫」的嚴格 OOV。
//! * **平均候選排名**：正解在候選列表中的第一次出現位置（1 起算）的平均；
//!   只對有找到的案例計算，找不到案例另外計入 OOV。
//! * **CER**：Σ錯字數 ÷ Σ正解字數（`--rowstats` 的後兩欄），印成百分比，
//!   小數 2 位。
//!
//! 寬鬆對照的異體字表路徑讀 `HT_VARIANTS`（空字串等於沒設），預設是
//! `<共用資料根>/ref/bopomola/eval/variants.tsv`（由 `ht_testdata::shared_root`
//! 推出）。`--exact` 不讀表，評分回到改動前的精確比對。
//!
//! 硬性限制：
//! * `--data <詞庫>` 只給 `build-zh` 這類 unigram-only 詞庫時，會接上同層的
//!   `<詞庫>-bigram/lm.bin`（產品的 shipped 組合）；`build-zh-merged` 這種
//!   自帶 bigram 的資料包則直接用它的 `lm.bin`。
//! * `trap`／`daily`／`moedict` 的讀音由 `scripts/eval/bopomola-readings.py`
//!   用 BopoMola `to_syllables`（小麥注音詞庫，MIT）產生到本機快取
//!   `generated/`（已 gitignore）；快取不存在時該集跳過並提示。
//! * `dev/existing.txt` 的句子集合與 `trap`＋`daily` 完全相同（109＝109），但
//!   讀音標記不同；兩邊都評，重疊列為已知限制。
//! * 異體字表（`variants.tsv`，CC BY-ND）只在本機、不進版控。

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;

use crate::cli::CliError;
use crate::{converter::ZhConverter, data};

/// baseline 量測選項。
pub struct BopomolaOptions {
    /// 評測集根目錄；未指定時用 `<repo>/testdata/eval/bopomola`。
    pub root: Option<PathBuf>,
    /// 注音二進位資料包目錄；未指定時依序找 `<資料根>/build-zh` 與 golden 固定詞庫。
    /// 同層有 `<目錄>-bigram/lm.bin` 時會接上它（見 [`data::load_zh_bin_pack`]）。
    pub data: Option<PathBuf>,
    /// 取幾個候選；oracle 與平均候選排名用這個深度。
    pub top: usize,
    /// 輸出 JSON 而非表格。
    pub json: bool,
    /// 把逐題候選清單與正解排名寫成 JSON 檔；評測工具用，不影響一般輸出。
    pub cases: Option<PathBuf>,
    /// 把逐列統計寫成 rowstats 檔（`列號\t對錯\t錯字數\t正解字數`）。
    pub rowstats: Option<PathBuf>,
    /// 用精確比對（改動前的行為）；不加時預設寬鬆對照。
    pub exact: bool,
}

/// 一個評測集的載入方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Loader {
    /// 管線格式 `前文|句子[|讀音]`。
    Pipe,
    /// 學習回歸 `learn/cases.tsv`（Tab 分隔 5 欄）。
    Learn,
}

/// 一個評測集的規格。
pub(crate) struct SetSpec {
    /// 顯示名稱。
    pub(crate) name: &'static str,
    /// 相對根目錄的路徑。
    pub(crate) rel: &'static str,
    /// 載入方式。
    pub(crate) loader: Loader,
    /// `true`＝已收進 repo 的 CC0 檔，缺少時報錯；`false`＝本機快取，缺少時跳過。
    pub(crate) required: bool,
}

/// 要評的集合。`dev`／`probe/s2r-probe`／`learn` 是已收進 repo 的 CC0 檔（缺少報錯）；
/// `sw/sensitive-reading` 與 `trap`／`daily`／`moedict` 是本機取得／快取（缺少跳過並提示）。
pub(crate) const SETS: &[SetSpec] = &[
    SetSpec {
        name: "dev/user-typing",
        rel: "dev/user-typing.txt",
        loader: Loader::Pipe,
        required: true,
    },
    SetSpec {
        name: "dev/user-reported",
        rel: "dev/user-reported.txt",
        loader: Loader::Pipe,
        required: true,
    },
    SetSpec {
        name: "dev/existing",
        rel: "dev/existing.txt",
        loader: Loader::Pipe,
        required: true,
    },
    SetSpec {
        name: "dev/homophones",
        rel: "dev/homophones.txt",
        loader: Loader::Pipe,
        required: true,
    },
    SetSpec {
        name: "dev/oov",
        rel: "dev/oov.txt",
        loader: Loader::Pipe,
        required: true,
    },
    SetSpec {
        name: "sw/sensitive-reading",
        rel: "sw/sensitive-reading.txt",
        loader: Loader::Pipe,
        required: false,
    },
    SetSpec {
        name: "probe/s2r-probe",
        rel: "probe/s2r-probe.txt",
        loader: Loader::Pipe,
        required: true,
    },
    SetSpec {
        name: "learn/cases",
        rel: "learn/cases.tsv",
        loader: Loader::Learn,
        required: true,
    },
    SetSpec {
        name: "trap",
        rel: "generated/trap.readings",
        loader: Loader::Pipe,
        required: false,
    },
    SetSpec {
        name: "daily",
        rel: "generated/daily.readings",
        loader: Loader::Pipe,
        required: false,
    },
    SetSpec {
        name: "moedict",
        rel: "generated/moedict.readings",
        loader: Loader::Pipe,
        required: false,
    },
];

/// 一個集合的量測結果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct SetResult {
    /// 集合名稱。
    name: String,
    /// 實際評測的案例數（有讀音的列）。
    n: usize,
    /// 因沒有讀音而跳過的列數。
    skipped: usize,
    /// top-1 命中數。
    top1: usize,
    /// top-5 命中數。
    top5: usize,
    /// top-10 命中數；對齊候選窗第一頁 10 格。
    top10: usize,
    /// oracle@N 命中數。
    oracle: usize,
    /// OOV（正解不在前 N 名）數。
    oov: usize,
    /// 有找到正解的案例中，排名總和。
    rank_sum: usize,
    /// 有找到正解的案例數。
    rank_found: usize,
    /// 錯字數總和（rowstats 的錯字欄，判準下算對的列是 0）。
    errors: u64,
    /// 正解字數總和（rowstats 的正解字數欄）。
    gold_len: u64,
}

/// 逐題評測明細；`--cases` 用，記錄完整候選清單與正解排名。
#[derive(Debug, Clone, PartialEq, Eq)]
struct CaseDetail {
    /// 集合名稱。
    set: String,
    /// 題目識別碼。
    id: String,
    /// 前文；可空。
    context: String,
    /// 實際送進轉換器的讀音。
    reading: String,
    /// 正解。
    expected: String,
    /// 其他可接受答案（目前 BopoMola 載入器沒有這個欄位，恆為空）。
    accept: Vec<String>,
    /// 正解在候選清單中的排名（1 起算）；`None` 表示不在清單裡。
    rank: Option<usize>,
    /// 完整候選清單（深度為 `--top`）。
    candidates: Vec<(String, i32)>,
}

impl SetResult {
    /// top-1 命中率。
    fn top1_rate(&self) -> f64 {
        ratio(self.top1, self.n)
    }
    /// top-5 命中率。
    fn top5_rate(&self) -> f64 {
        ratio(self.top5, self.n)
    }
    /// top-10 命中率。
    fn top10_rate(&self) -> f64 {
        ratio(self.top10, self.n)
    }
    /// oracle@N 命中率。
    fn oracle_rate(&self) -> f64 {
        ratio(self.oracle, self.n)
    }
    /// OOV 比例。
    fn oov_rate(&self) -> f64 {
        ratio(self.oov, self.n)
    }
    /// 平均候選排名；沒有找到任何正解時回傳 `None`。
    fn avg_rank(&self) -> Option<f64> {
        if self.rank_found == 0 {
            None
        } else {
            Some(self.rank_sum as f64 / self.rank_found as f64)
        }
    }
    /// 字元錯誤率：Σ錯字數 ÷ Σ正解字數；正解字數總和 0 時回傳 0。
    fn cer_rate(&self) -> f64 {
        if self.gold_len == 0 {
            0.0
        } else {
            self.errors as f64 / self.gold_len as f64
        }
    }
}

/// 一列的判準：預設寬鬆對照，`--exact` 時精確比對。
#[derive(Clone, Copy)]
pub(crate) enum Judge<'a> {
    /// 候選與正解原字串相等。
    Exact,
    /// 候選與正解各套一次寬鬆對照再比。
    Lenient(&'a ht_eval::Lenient),
}

impl Judge<'_> {
    /// 正解在判準下的正規化結果；每個候選都跟它比。
    pub(crate) fn want(&self, reference: &str) -> String {
        match self {
            Self::Exact => reference.to_string(),
            Self::Lenient(lenient) => lenient.apply(reference),
        }
    }

    /// 候選是否符合正規化後的正解。
    pub(crate) fn matches(&self, candidate: &str, want: &str) -> bool {
        match self {
            Self::Exact => candidate == want,
            Self::Lenient(lenient) => lenient.apply(candidate) == want,
        }
    }
}

/// 寬鬆對照表的路徑：`HT_VARIANTS`（空字串等於沒設）優先，否則
/// `<共用資料根>/ref/bopomola/eval/variants.tsv`。
pub(crate) fn resolve_variants_path(env: Option<OsString>) -> Result<PathBuf, CliError> {
    if let Some(value) = env.filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(value));
    }
    let root = ht_testdata::shared_root().ok_or_else(|| {
        CliError::eval("找不到共用資料根，無法定位 variants.tsv；請設定 HT_VARIANTS".to_string())
    })?;
    Ok(root
        .join("ref")
        .join("bopomola")
        .join("eval")
        .join("variants.tsv"))
}

/// 比例；分母 0 回傳 0。
fn ratio(numerator: usize, denominator: usize) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f64 / denominator as f64
    }
}

/// 解析評測集根目錄；未指定時用 repo 的 `testdata/eval/bopomola`。
pub(crate) fn resolve_root(root: &Option<PathBuf>) -> Result<PathBuf, CliError> {
    match root {
        Some(path) => {
            if !path.is_dir() {
                return Err(CliError::data(format!(
                    "找不到評測集根目錄：{}",
                    path.display()
                )));
            }
            Ok(path.clone())
        }
        None => {
            let repo = ht_testdata::repo_testdata().join("eval").join("bopomola");
            if repo.is_dir() {
                Ok(repo)
            } else {
                Err(CliError::data(format!(
                    "找不到 BopoMola 評測集根目錄：{}（可用 --root 指定）",
                    repo.display()
                )))
            }
        }
    }
}

/// 載入一個集合的列；本機快取缺少時回傳 `None`（`required` 的集合缺少時報錯）。
pub(crate) fn load_rows(
    root: &std::path::Path,
    spec: &SetSpec,
) -> Result<Option<Vec<ht_eval::BopomolaRow>>, CliError> {
    let path = root.join(spec.rel);
    if !path.is_file() {
        if spec.required {
            return Err(CliError::data(format!(
                "缺少已收進 repo 的 {}：{}",
                spec.name,
                path.display()
            )));
        }
        eprintln!(
            "提示：{name} 的資料檔 {path} 不存在，跳過；產生／取得方式見 scripts/eval/README.md",
            name = spec.name,
            path = path.display()
        );
        return Ok(None);
    }
    let rows = match spec.loader {
        Loader::Pipe => ht_eval::load_pipe(&path, spec.name)
            .map_err(|err| CliError::eval(format!("讀取 {} 失敗：{err}", path.display())))?,
        Loader::Learn => ht_eval::load_learn(&path, spec.name)
            .map_err(|err| CliError::eval(format!("讀取 {} 失敗：{err}", path.display())))?,
    };
    Ok(Some(rows))
}

/// 跑完所有集合，輸出每集分數與總表。
pub fn run(options: &BopomolaOptions, out: &mut dyn Write) -> Result<(), CliError> {
    let root = resolve_root(&options.root)?;

    // 引擎資料：優先用資料根目錄的 build-zh（完整詞庫＋bigram LM），退回 golden 固定詞庫。
    let testdata = data::testdata_dir(None)?;
    let data_root = data::data_root(&testdata);
    let (resources, source) = match &options.data {
        Some(path) => {
            let (resources, bigram) = data::load_zh_bin_pack(path)?;
            let source = match bigram {
                Some(lm) => format!("--data {}（bigram：{}）", path.display(), lm.display()),
                None => format!("--data {}", path.display()),
            };
            (resources, source)
        }
        None => match data::load_zh_bin_from_root(&data_root)? {
            Some(resources) => (
                resources,
                format!("{}（build-zh＋bigram LM）", data_root.display()),
            ),
            None => {
                let golden = data::golden_dir(None)?.join("zh").join("data");
                eprintln!(
                    "警告：找不到 {}，退回 golden 固定詞庫（結果與完整引擎不同）",
                    data_root.display()
                );
                (
                    data::load_zh_resources(&golden)?,
                    format!("golden 固定詞庫 {}", golden.display()),
                )
            }
        },
    };
    // baseline 用純統計排序（不接神經重排），確保可重現；空的 PersonalStore 不改動排序。
    data::disable_select_model();
    let converter = ZhConverter::new(resources);

    // 判準：預設寬鬆對照；`--exact` 回到改動前的精確比對，不讀 variants 表。
    let lenient = if options.exact {
        None
    } else {
        let path = resolve_variants_path(std::env::var_os("HT_VARIANTS"))?;
        let table = ht_eval::Lenient::load(&path)
            .map_err(|err| CliError::eval(format!("載入寬鬆對照表失敗：{err}")))?;
        Some((path, table))
    };
    let judge = match &lenient {
        Some((_, table)) => Judge::Lenient(table),
        None => Judge::Exact,
    };
    let judge_label = match &lenient {
        Some((path, table)) => format!(
            "寬鬆對照（{}，{} 組異體對；HT_VARIANTS 可覆寫）",
            path.display(),
            table.len()
        ),
        None => "精確比對（--exact）".to_string(),
    };

    let mut results = Vec::new();
    let mut details = Vec::new();
    let mut rowstats: Vec<(bool, String, String)> = Vec::new();
    {
        let mut scorer = Scorer {
            judge,
            set: "",
            collect: options.cases.is_some(),
            details: &mut details,
            rowstats: &mut rowstats,
        };
        for spec in SETS {
            let Some(rows) = load_rows(&root, spec)? else {
                continue;
            };
            scorer.set = spec.name;
            let mut result = measure(&converter, &rows, options.top, &mut scorer);
            result.name = spec.name.to_string();
            results.push(result);
        }
    }

    if let Some(path) = &options.rowstats {
        std::fs::write(path, ht_eval::format_rowstats(&rowstats))
            .map_err(|err| CliError::eval(format!("寫入 {} 失敗：{err}", path.display())))?;
    }
    if let Some(path) = &options.cases {
        write_cases(path, &details)?;
    }

    if options.json {
        write_json(
            &results,
            options.top,
            &source,
            &judge_label,
            options.exact,
            out,
        )?;
    } else {
        write_table(&results, options.top, &source, &judge_label, out)?;
    }
    Ok(())
}

/// 逐列計分的共用輸出與判準。
struct Scorer<'a, 'b> {
    /// 這一輪的判準。
    judge: Judge<'a>,
    /// 目前的集合名稱（`--cases` 的 `set` 欄）。
    set: &'a str,
    /// 是否收逐題明細。
    collect: bool,
    /// 逐題明細（`--cases`）。
    details: &'b mut Vec<CaseDetail>,
    /// rowstats 的列（對錯、選出的句子、正解）。
    rowstats: &'b mut Vec<(bool, String, String)>,
}

impl Scorer<'_, '_> {
    /// 對一列計分：候選清單（字面、成本）已由轉換器取得。
    ///
    /// 對錯、top-k、oracle 與排名都照判準；rowstats 的錯字數用選出的句子與
    /// 正解**原字串**算，對的列是 0。
    fn score(
        &mut self,
        result: &mut SetResult,
        row: &ht_eval::BopomolaRow,
        case: &ht_eval::EvalCase,
        ranked: &[(String, i32)],
    ) {
        result.n += 1;
        let want = self.judge.want(&case.reference);
        let found = ranked
            .iter()
            .position(|(surface, _)| self.judge.matches(surface, &want));
        let first = ranked
            .first()
            .map(|(surface, _)| surface.clone())
            .unwrap_or_default();
        let ok = found == Some(0);
        let (errors, gold_len) = ht_eval::row_stats(&first, &case.reference, ok);
        result.errors += u64::from(errors);
        result.gold_len += u64::from(gold_len);
        self.rowstats
            .push((ok, first.clone(), case.reference.clone()));

        if self.collect {
            self.details.push(CaseDetail {
                set: self.set.to_string(),
                id: case.id.clone(),
                context: row.context.clone(),
                reading: case.reading.clone(),
                expected: case.reference.clone(),
                accept: case.accept.clone(),
                rank: found.map(|position| position + 1),
                candidates: ranked.to_vec(),
            });
        }

        if ok {
            result.top1 += 1;
        }
        if ranked
            .iter()
            .take(5)
            .any(|(surface, _)| self.judge.matches(surface, &want))
        {
            result.top5 += 1;
        }
        if ranked
            .iter()
            .take(10)
            .any(|(surface, _)| self.judge.matches(surface, &want))
        {
            result.top10 += 1;
        }
        match found {
            Some(position) => {
                result.oracle += 1;
                // 第一次出現的位置（1 起算）。
                result.rank_sum += position + 1;
                result.rank_found += 1;
            }
            None => result.oov += 1,
        }
    }
}

/// 對一集的列逐題轉換並計指標；明細與 rowstats 由 [`Scorer`] 收集。
fn measure(
    converter: &ZhConverter,
    rows: &[ht_eval::BopomolaRow],
    top: usize,
    scorer: &mut Scorer<'_, '_>,
) -> SetResult {
    let mut result = SetResult::default();
    for row in rows {
        let Some(case) = row.to_eval_case() else {
            result.skipped += 1;
            continue;
        };
        let ranked: Vec<(String, i32)> = converter
            .nbest(&case.reading, top)
            .into_iter()
            .map(|candidate| (candidate.surface, candidate.cost))
            .collect();
        scorer.score(&mut result, row, &case, &ranked);
    }
    result
}

/// 把逐題明細寫成 JSON；欄位順序固定，方便 diff。
fn write_cases(path: &std::path::Path, details: &[CaseDetail]) -> Result<(), CliError> {
    let cases: Vec<serde_json::Value> = details
        .iter()
        .map(|detail| {
            serde_json::json!({
                "set": detail.set,
                "id": detail.id,
                "context": detail.context,
                "reading": detail.reading,
                "expected": detail.expected,
                "accept": detail.accept,
                "rank": detail.rank,
                "candidates": detail
                    .candidates
                    .iter()
                    .map(|(surface, cost)| serde_json::json!({
                        "surface": surface,
                        "cost": cost,
                    }))
                    .collect::<Vec<_>>(),
            })
        })
        .collect();
    let text = serde_json::to_string_pretty(&cases)
        .map_err(|err| CliError::eval(format!("輸出逐題明細 JSON 失敗：{err}")))?;
    std::fs::write(path, text + "\n")
        .map_err(|err| CliError::eval(format!("寫入 {} 失敗：{err}", path.display())))?;
    Ok(())
}

/// 輸出表格。
fn write_table(
    results: &[SetResult],
    top: usize,
    source: &str,
    judge: &str,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    writeln!(out, "BopoMola 評測集 baseline（引擎資料：{source}）")?;
    writeln!(out, "判準：{judge}")?;
    writeln!(out, "指標：正確率＝top-1；oracle@{top}＝正解在前 {top} 名；OOV＝正解不在前 {top} 名；平均排名只對有找到的案例計算；CER＝Σ錯字數÷Σ正解字數")?;
    writeln!(out)?;
    writeln!(
        out,
        "{:<22} {:>4} {:>8} {:>8} {:>8} {:>10} {:>8} {:>9} {:>5} {:>8}",
        "集合", "n", "正確率", "top5", "top10", "oracle", "OOV", "平均排名", "跳過", "CER"
    )?;
    let mut total = SetResult::default();
    for result in results {
        writeln!(
            out,
            "{:<22} {:>4} {:>7.1}% {:>7.1}% {:>7.1}% {:>9.1}% {:>7.1}% {:>9} {:>5} {:>7.2}%",
            result.name,
            result.n,
            result.top1_rate() * 100.0,
            result.top5_rate() * 100.0,
            result.top10_rate() * 100.0,
            result.oracle_rate() * 100.0,
            result.oov_rate() * 100.0,
            match result.avg_rank() {
                Some(rank) => format!("{rank:.2}"),
                None => "—".to_string(),
            },
            result.skipped,
            result.cer_rate() * 100.0,
        )?;
        total.n += result.n;
        total.top1 += result.top1;
        total.top5 += result.top5;
        total.top10 += result.top10;
        total.oracle += result.oracle;
        total.oov += result.oov;
        total.rank_sum += result.rank_sum;
        total.rank_found += result.rank_found;
        total.skipped += result.skipped;
        total.errors += result.errors;
        total.gold_len += result.gold_len;
    }
    writeln!(out)?;
    writeln!(
        out,
        "{:<22} {:>4} {:>7.1}% {:>7.1}% {:>7.1}% {:>9.1}% {:>7.1}% {:>9} {:>5} {:>7.2}%",
        "總計",
        total.n,
        total.top1_rate() * 100.0,
        total.top5_rate() * 100.0,
        total.top10_rate() * 100.0,
        total.oracle_rate() * 100.0,
        total.oov_rate() * 100.0,
        match total.avg_rank() {
            Some(rank) => format!("{rank:.2}"),
            None => "—".to_string(),
        },
        total.skipped,
        total.cer_rate() * 100.0,
    )?;
    Ok(())
}

/// 輸出 JSON。
fn write_json(
    results: &[SetResult],
    top: usize,
    source: &str,
    judge: &str,
    exact: bool,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let mut total = SetResult::default();
    let mut sets = Vec::new();
    for result in results {
        sets.push(serde_json::json!({
            "name": result.name,
            "n": result.n,
            "skipped": result.skipped,
            "top1": result.top1,
            "top5": result.top5,
            "top10": result.top10,
            "oracle": result.oracle,
            "oov": result.oov,
            "top1_rate": result.top1_rate(),
            "top5_rate": result.top5_rate(),
            "top10_rate": result.top10_rate(),
            "oracle_rate": result.oracle_rate(),
            "oov_rate": result.oov_rate(),
            "avg_rank": result.avg_rank(),
            "errors": result.errors,
            "gold_len": result.gold_len,
            "cer": result.cer_rate(),
        }));
        total.n += result.n;
        total.top1 += result.top1;
        total.top5 += result.top5;
        total.top10 += result.top10;
        total.oracle += result.oracle;
        total.oov += result.oov;
        total.rank_sum += result.rank_sum;
        total.rank_found += result.rank_found;
        total.skipped += result.skipped;
        total.errors += result.errors;
        total.gold_len += result.gold_len;
    }
    let json = serde_json::json!({
        "source": source,
        "top": top,
        "judge": judge,
        "exact": exact,
        "sets": sets,
        "total": {
            "n": total.n,
            "top1_rate": total.top1_rate(),
            "top5_rate": total.top5_rate(),
            "top10_rate": total.top10_rate(),
            "oracle_rate": total.oracle_rate(),
            "oov_rate": total.oov_rate(),
            "avg_rank": total.avg_rank(),
            "errors": total.errors,
            "gold_len": total.gold_len,
            "cer": total.cer_rate(),
        },
    });
    writeln!(
        out,
        "{}",
        serde_json::to_string_pretty(&json).unwrap_or_default()
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 已收進 repo 的 CC0 集合；路徑相對於 `testdata/eval/bopomola`。
    /// 列數為載入後的可評分列數（與 `measure` 的 `n` 一致）。
    const COMMITTED: &[(&str, &str, Loader, usize)] = &[
        ("dev/user-typing", "dev/user-typing.txt", Loader::Pipe, 76),
        (
            "dev/user-reported",
            "dev/user-reported.txt",
            Loader::Pipe,
            203,
        ),
        ("dev/existing", "dev/existing.txt", Loader::Pipe, 109),
        ("dev/homophones", "dev/homophones.txt", Loader::Pipe, 165),
        ("dev/oov", "dev/oov.txt", Loader::Pipe, 25),
        ("probe/s2r-probe", "probe/s2r-probe.txt", Loader::Pipe, 83),
        ("learn/cases", "learn/cases.tsv", Loader::Learn, 70),
    ];

    /// 載入一個已收進 repo 的集合；缺檔時跳過（回傳 `None`）。
    fn load_set(rel: &str, loader: Loader) -> Option<Vec<ht_eval::BopomolaRow>> {
        let path = ht_testdata::repo_testdata()
            .join("eval")
            .join("bopomola")
            .join(rel);
        if !path.is_file() {
            return None;
        }
        Some(match loader {
            Loader::Pipe => ht_eval::load_pipe(&path, rel).ok()?,
            Loader::Learn => ht_eval::load_learn(&path, rel).ok()?,
        })
    }

    #[test]
    fn committed_sets_load_with_expected_rows() {
        let mut checked = 0;
        for (name, rel, loader, expected) in COMMITTED {
            let Some(rows) = load_set(rel, *loader) else {
                panic!("缺少已收進 repo 的 {name}（{rel}）；repo 不完整");
            };
            assert_eq!(rows.len(), *expected, "{name} 的列數應為 {expected}");
            // 每一列都應有讀音（可評分）。
            for row in &rows {
                assert!(
                    row.to_eval_case().is_some(),
                    "{name} 的列 {} 缺少讀音",
                    row.id
                );
            }
            checked += 1;
        }
        assert_eq!(checked, COMMITTED.len(), "應載入全部已收進 repo 的集合");
    }

    /// 產品把 bigram 放在 `<詞庫>-bigram/lm.bin`；`--data` 指定的詞庫目錄
    /// 若同層有這個檔案，應接上它，否則 `build-zh` 的 unigram-only `lm.bin`
    /// 會被載入器直接拒絕。
    #[test]
    fn data_pack_attaches_sibling_bigram() {
        let root =
            std::env::temp_dir().join(format!("ht-cli-bopomola-sibling-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let pack = root.join("build-zh");
        let bigram = root.join("build-zh-bigram");
        std::fs::create_dir_all(&pack).unwrap();
        std::fs::create_dir_all(&bigram).unwrap();
        std::fs::write(bigram.join("lm.bin"), b"stub").unwrap();

        assert_eq!(
            data::sibling_bigram_lm(&pack),
            Some(bigram.join("lm.bin")),
            "同層的 <詞庫>-bigram/lm.bin 應被採用"
        );
        assert_eq!(
            data::sibling_bigram_lm(&bigram),
            None,
            "沒有 <詞庫>-bigram 同層目錄時不應猜測"
        );

        std::fs::remove_dir_all(&root).unwrap();
    }

    /// 實際 shipped 的資料應載到 bigram；`--data build-zh` 要靠同層的
    /// `build-zh-bigram`。`build-zh-merged` 是 `zh-lexmerge` 的開發者產物，
    /// 不在 shipped 清單、也不進資料包：本機有就一併驗（用資料包自己的
    /// `lm.bin`），沒有就跳過，不該因它讓 CI 變紅。
    #[test]
    fn shipped_data_packs_load_with_bigram() {
        for rel in ["build-zh", "build-zh-merged"] {
            let Some(dir) = ht_testdata::path(rel) else {
                if rel == "build-zh-merged" {
                    ht_testdata::report_optional_missing(&format!("{rel}/lexicon.bin"));
                } else {
                    ht_testdata::report_missing(&format!("{rel}/lexicon.bin"));
                }
                continue;
            };
            let (resources, bigram) =
                data::load_zh_bin_pack(&dir).unwrap_or_else(|err| panic!("{rel} 載入失敗：{err}"));
            let count = resources.lm.as_ref().map(|lm| lm.bigrams()).unwrap_or(0);
            assert!(count > 0, "{rel} 應載到 bigram，實際 {count} 筆");
            if rel == "build-zh" {
                assert!(
                    bigram.is_some(),
                    "build-zh 應接上同層 build-zh-bigram/lm.bin"
                );
            }
        }
    }

    #[test]
    fn case_details_write_rank_and_candidates() {
        let path =
            std::env::temp_dir().join(format!("ht-cli-bopomola-cases-{}", std::process::id()));
        let detail = CaseDetail {
            set: "probe/s2r-probe".to_string(),
            id: "probe/s2r-probe/1".to_string(),
            context: String::new(),
            reading: "ㄨㄛˇ".to_string(),
            expected: "我".to_string(),
            accept: Vec::new(),
            rank: Some(2),
            candidates: vec![("你".to_string(), 10), ("我".to_string(), 20)],
        };
        write_cases(&path, &[detail]).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value[0]["rank"], 2, "正解排名應寫成 1 起算的整數");
        assert_eq!(value[0]["reading"], "ㄨㄛˇ");
        assert_eq!(
            value[0]["candidates"][1]["surface"], "我",
            "候選清單應保持原本順序"
        );
        assert_eq!(value[0]["candidates"][1]["cost"], 20);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn generated_sets_skip_when_missing() {
        // 產生讀音是本機快取（gitignore）；不存在時應跳過而非報錯。
        let root = ht_testdata::repo_testdata().join("eval").join("bopomola");
        for rel in [
            "generated/trap.readings",
            "generated/daily.readings",
            "generated/moedict.readings",
        ] {
            let path = root.join(rel);
            if path.is_file() {
                let rows = ht_eval::load_pipe(&path, rel).expect("產生讀音檔應可解析");
                assert!(!rows.is_empty(), "{rel} 不應為空");
            }
        }
    }

    fn table(text: &str) -> ht_eval::Lenient {
        ht_eval::Lenient::parse(std::path::Path::new("variants-test.tsv"), text).unwrap()
    }

    fn row(sentence: &str) -> ht_eval::BopomolaRow {
        ht_eval::BopomolaRow {
            id: "t/1".to_string(),
            context: String::new(),
            sentence: sentence.to_string(),
            reading: Some("ㄊㄚ".to_string()),
        }
    }

    /// 對一列計分；候選成本固定 0（判準只看字面）。
    fn score(
        gold: &str,
        candidates: &[&str],
        judge: &Judge<'_>,
    ) -> (SetResult, Vec<(bool, String, String)>) {
        let row = row(gold);
        let case = row.to_eval_case().unwrap();
        let ranked: Vec<(String, i32)> = candidates
            .iter()
            .map(|surface| ((*surface).to_string(), 0))
            .collect();
        let mut result = SetResult::default();
        let mut details = Vec::new();
        let mut rowstats = Vec::new();
        let mut scorer = Scorer {
            judge: *judge,
            set: "t",
            collect: false,
            details: &mut details,
            rowstats: &mut rowstats,
        };
        scorer.score(&mut result, &row, &case, &ranked);
        (result, rowstats)
    }

    #[test]
    fn lenient_char_map_counts_variant_as_correct() {
        let lenient = table("");
        let judge = Judge::Lenient(&lenient);
        let (result, rowstats) = score("她很好", &["他很好", "她很好"], &judge);
        assert_eq!(result.n, 1);
        assert_eq!(result.top1, 1);
        assert_eq!(result.oracle, 1);
        assert_eq!(
            rowstats,
            vec![(true, "他很好".to_string(), "她很好".to_string())]
        );
        assert_eq!(ht_eval::format_rowstats(&rowstats), "1\t1\t0\t3\n");
    }

    #[test]
    fn exact_judge_restores_precise_comparison() {
        let (result, rowstats) = score("她很好", &["他很好", "她很好"], &Judge::Exact);
        assert_eq!(result.top1, 0, "精確比對不算異體字");
        assert_eq!(result.top5, 1, "正解仍在候選清單裡");
        assert_eq!(result.oov, 0);
        assert_eq!(
            rowstats,
            vec![(false, "他很好".to_string(), "她很好".to_string())]
        );
        assert_eq!(ht_eval::format_rowstats(&rowstats), "1\t0\t1\t3\n");
    }

    #[test]
    fn lenient_uses_longest_variant_match() {
        let lenient = table("甲乙\t丙丁\n甲\t戊\n");
        let judge = Judge::Lenient(&lenient);
        let (result, rowstats) = score("他甲乙", &["她丙丁"], &judge);
        assert_eq!(result.top1, 1);
        assert!(rowstats[0].0);
        // 只有較短的甲→戊 可用時，字串不會等於正解。
        let (result, _) = score("他甲乙", &["他戊乙"], &judge);
        assert_eq!(result.top1, 0);
    }

    #[test]
    fn rank_and_windows_use_the_judge() {
        let lenient = table("");
        let judge = Judge::Lenient(&lenient);
        let (result, rowstats) = score("她很好", &["你", "他很好"], &judge);
        assert_eq!(result.top1, 0);
        assert_eq!(result.top5, 1);
        assert_eq!(result.top10, 1);
        assert_eq!(result.oracle, 1);
        assert_eq!(result.rank_sum, 2, "排名是第一次符合判準的位置");
        assert_eq!(result.rank_found, 1);
        assert_eq!(
            rowstats,
            vec![(false, "你".to_string(), "她很好".to_string())]
        );
        // 錯字數是選出的句子與正解原字串的距離。
        assert_eq!(ht_eval::format_rowstats(&rowstats), "1\t0\t3\t3\n");
    }

    #[test]
    fn cer_is_errors_over_gold_length() {
        let result = SetResult {
            errors: 3,
            gold_len: 5,
            ..SetResult::default()
        };
        assert!((result.cer_rate() - 0.6).abs() < 1e-12);
        let empty = SetResult::default();
        assert_eq!(empty.cer_rate(), 0.0);
    }

    #[test]
    fn table_and_json_report_judge_and_cer() {
        let result = SetResult {
            name: "t".to_string(),
            n: 2,
            top1: 1,
            errors: 2,
            gold_len: 4,
            ..SetResult::default()
        };
        let mut table = Vec::new();
        write_table(
            std::slice::from_ref(&result),
            32,
            "src",
            "判準甲",
            &mut table,
        )
        .unwrap();
        let table = String::from_utf8(table).unwrap();
        assert!(table.contains("判準：判準甲"), "{table}");
        assert!(table.contains("50.0%"), "{table}");
        assert!(table.contains("50.00%"), "CER 2÷4：{table}");

        let mut json = Vec::new();
        write_json(&[result], 32, "src", "判準甲", false, &mut json).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&json).unwrap();
        assert_eq!(value["judge"], "判準甲");
        assert_eq!(value["exact"], false);
        assert_eq!(value["sets"][0]["errors"], 2);
        assert_eq!(value["sets"][0]["gold_len"], 4);
        assert!((value["sets"][0]["cer"].as_f64().unwrap() - 0.5).abs() < 1e-12);
        assert!((value["total"]["cer"].as_f64().unwrap() - 0.5).abs() < 1e-12);
    }

    #[test]
    fn variants_path_honours_env_and_falls_back_to_shared_root() {
        use std::ffi::OsString;
        assert_eq!(
            resolve_variants_path(Some(OsString::from("/tmp/custom.tsv"))).unwrap(),
            PathBuf::from("/tmp/custom.tsv")
        );
        // 空字串等於沒設。
        assert_eq!(
            resolve_variants_path(None).ok(),
            resolve_variants_path(Some(OsString::new())).ok()
        );
        match ht_testdata::shared_root() {
            Some(root) => assert_eq!(
                resolve_variants_path(None).unwrap(),
                root.join("ref")
                    .join("bopomola")
                    .join("eval")
                    .join("variants.tsv")
            ),
            None => assert!(resolve_variants_path(None).is_err()),
        }
    }
}
