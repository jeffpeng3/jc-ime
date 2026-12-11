//! BopoMola 評測集 baseline 量測。
//!
//! 把 BopoMola（本機參考克隆 `/mnt/work/jc/ref/bopomola/eval`，repo 外、
//! 不進版控；HEAD `b310201`）的評測集
//! 餵進 `ht-eval` 的 `Converter` 介面，用目前 main 的引擎（`build-zh` 完整
//! 詞庫＋`build-zh-bigram/lm.bin`）量每集的正確率、oracle@N、平均候選排名與
//! OOV 比例。
//!
//! 指標定義（見 `scripts/eval/README.md`）：
//! * **正確率（top-1）**：候選第一項與正解完全相同。
//! * **top-5**：正解出現在前 5 個候選（歷史相容欄位）。
//! * **top-10**：正解出現在前 10 個候選；對齊 TSF 候選窗一頁 10 格。
//! * **oracle@N**：正解出現在前 N 個候選（N＝`--top`，預設 32）。
//! * **OOV 比例**：正解不在前 N 個候選（＝1－oracle@N）；這是「引擎在前 N
//!   名內無法讀到正解」的代理，不是「讀音不在詞庫」的嚴格 OOV。
//! * **平均候選排名**：正解在候選列表中的第一次出現位置（1 起算）的平均；
//!   只對有找到的案例計算，找不到案例另外計入 OOV。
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
//! * 同義寫法判準（`variants.tsv`／`forms.tsv`，CC BY-ND）只在本機；目前評分
//!   器只做精確比對，lenient 比對列為已知限制。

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
}

/// 一個評測集的載入方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Loader {
    /// 管線格式 `前文|句子[|讀音]`。
    Pipe,
    /// 學習回歸 `learn/cases.tsv`（Tab 分隔 5 欄）。
    Learn,
}

/// 一個評測集的規格。
struct SetSpec {
    /// 顯示名稱。
    name: &'static str,
    /// 相對根目錄的路徑。
    rel: &'static str,
    /// 載入方式。
    loader: Loader,
    /// `true`＝已收進 repo 的 CC0 檔，缺少時報錯；`false`＝本機快取，缺少時跳過。
    required: bool,
}

/// 要評的集合。`dev`／`probe/s2r-probe`／`learn` 是已收進 repo 的 CC0 檔（缺少報錯）；
/// `sw/sensitive-reading` 與 `trap`／`daily`／`moedict` 是本機取得／快取（缺少跳過並提示）。
const SETS: &[SetSpec] = &[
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
}

/// 比例；分母 0 回傳 0。
fn ratio(numerator: usize, denominator: usize) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f64 / denominator as f64
    }
}

/// 跑完所有集合，輸出每集分數與總表。
pub fn run(options: &BopomolaOptions, out: &mut dyn Write) -> Result<(), CliError> {
    let root = match &options.root {
        Some(path) => {
            if !path.is_dir() {
                return Err(CliError::data(format!(
                    "找不到評測集根目錄：{}",
                    path.display()
                )));
            }
            path.clone()
        }
        None => {
            let repo = ht_testdata::repo_testdata().join("eval").join("bopomola");
            if repo.is_dir() {
                repo
            } else {
                return Err(CliError::data(format!(
                    "找不到 BopoMola 評測集根目錄：{}（可用 --root 指定）",
                    repo.display()
                )));
            }
        }
    };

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

    let mut results = Vec::new();
    let mut details = Vec::new();
    for spec in SETS {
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
            continue;
        }
        let rows = match spec.loader {
            Loader::Pipe => ht_eval::load_pipe(&path, spec.name)
                .map_err(|err| CliError::eval(format!("讀取 {} 失敗：{err}", path.display())))?,
            Loader::Learn => ht_eval::load_learn(&path, spec.name)
                .map_err(|err| CliError::eval(format!("讀取 {} 失敗：{err}", path.display())))?,
        };
        let mut result = measure(
            &converter,
            &rows,
            options.top,
            spec.name,
            options.cases.is_some(),
            &mut details,
        )?;
        result.name = spec.name.to_string();
        results.push(result);
    }

    if let Some(path) = &options.cases {
        write_cases(path, &details)?;
    }

    if options.json {
        write_json(&results, options.top, &source, out)?;
    } else {
        write_table(&results, options.top, &source, out)?;
    }
    Ok(())
}

/// 對一集的列逐題轉換並計指標；`collect` 為真時把逐題明細收進 `details`
/// （`--cases` 用），否則不複製候選字串，維持一般評測的既有效能。
fn measure(
    converter: &ZhConverter,
    rows: &[ht_eval::BopomolaRow],
    top: usize,
    set: &str,
    collect: bool,
    details: &mut Vec<CaseDetail>,
) -> Result<SetResult, CliError> {
    let mut result = SetResult::default();
    for row in rows {
        let Some(case) = row.to_eval_case() else {
            result.skipped += 1;
            continue;
        };
        let ranked = converter.nbest(&case.reading, top);
        let candidates: Vec<String> = ranked.iter().map(|c| c.surface.clone()).collect();
        result.n += 1;
        let hit = candidates.iter().any(|c| c == &case.reference);
        let rank = candidates.iter().position(|c| c == &case.reference);
        if collect {
            details.push(CaseDetail {
                set: set.to_string(),
                id: case.id.clone(),
                context: row.context.clone(),
                reading: case.reading.clone(),
                expected: case.reference.clone(),
                accept: case.accept.clone(),
                rank: rank.map(|pos| pos + 1),
                candidates: ranked.iter().map(|c| (c.surface.clone(), c.cost)).collect(),
            });
        }
        if candidates.first().map(String::as_str) == Some(case.reference.as_str()) {
            result.top1 += 1;
        }
        if candidates.iter().take(5).any(|c| c == &case.reference) {
            result.top5 += 1;
        }
        if candidates.iter().take(10).any(|c| c == &case.reference) {
            result.top10 += 1;
        }
        if hit {
            result.oracle += 1;
            // 第一次出現的位置（1 起算）。
            if let Some(pos) = candidates.iter().position(|c| c == &case.reference) {
                result.rank_sum += pos + 1;
                result.rank_found += 1;
            }
        } else {
            result.oov += 1;
        }
    }
    Ok(result)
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
    out: &mut dyn Write,
) -> Result<(), CliError> {
    writeln!(out, "BopoMola 評測集 baseline（引擎資料：{source}）")?;
    writeln!(out, "指標：正確率＝top-1；oracle@{top}＝正解在前 {top} 名；OOV＝正解不在前 {top} 名；平均排名只對有找到的案例計算")?;
    writeln!(out)?;
    writeln!(
        out,
        "{:<22} {:>4} {:>8} {:>8} {:>8} {:>10} {:>8} {:>9} {:>5}",
        "集合", "n", "正確率", "top5", "top10", "oracle", "OOV", "平均排名", "跳過"
    )?;
    let mut total = SetResult::default();
    for result in results {
        writeln!(
            out,
            "{:<22} {:>4} {:>7.1}% {:>7.1}% {:>7.1}% {:>9.1}% {:>7.1}% {:>9} {:>5}",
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
    }
    writeln!(out)?;
    writeln!(
        out,
        "{:<22} {:>4} {:>7.1}% {:>7.1}% {:>7.1}% {:>9.1}% {:>7.1}% {:>9}",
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
    )?;
    Ok(())
}

/// 輸出 JSON。
fn write_json(
    results: &[SetResult],
    top: usize,
    source: &str,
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
    }
    let json = serde_json::json!({
        "source": source,
        "top": top,
        "sets": sets,
        "total": {
            "n": total.n,
            "top1_rate": total.top1_rate(),
            "top5_rate": total.top5_rate(),
            "top10_rate": total.top10_rate(),
            "oracle_rate": total.oracle_rate(),
            "oov_rate": total.oov_rate(),
            "avg_rank": total.avg_rank(),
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
}
