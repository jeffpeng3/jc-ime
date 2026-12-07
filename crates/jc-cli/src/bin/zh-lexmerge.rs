//! 把 BopoMola 可散布詞庫併進 jc 注音詞庫的開發用轉檔器。
//!
//! **不進 release pack**：`installer/build.ps1` 只建 `--bin` 清單內的出貨
//! target，這支不在其中；shadow 產物目錄也不在 `jc-data` 的 catalog，資料包
//! 不會收。所以這支工具與它的產物都只在開發階段存在。
//!
//! 用法：
//!
//! ```sh
//! cargo run -p jc-cli --bin zh-lexmerge -- \
//!   --bopomola /mnt/work/jc/ref/bopomola \
//!   --data /mnt/work/jc/jc-ime-data \
//!   --out /mnt/work/jc/jc-ime-data/build-zh-merged
//! ```
//!
//! 合併規則、softmax、簡轉繁、衝突報告都在 `jc_data::zh::merge`（有測試）；
//! 這裡只做讀檔、寫檔與 LM 重建的接線。LM 重建用「抽出既有 unigram／bigram
//! → 加新詞偽計數 → `Compact::build` → `encode`」，`jc_core::lm` 的
//! round-trip 測試驗證既有資料位元組不變。

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use jc_cli::cli::CliError;
use jc_core::lm::Compact;
use jc_data::zh::encode::{encode_lexicon, Sample};
use jc_data::zh::merge::{build_s2t, merge, parse_bopo_tsv, parse_mcbpmf, JcEntry, MergeParams};
use jc_data::zh::{Lexicon, Lm};

/// 新詞的偽計數 unigram：固定 1e-6。
///
/// 界限：落在既有分佈 [min 3.56e-8, max 0.0427] 內、約 p85。理由：低於常用
/// 詞（我=0.005）不擠掉既有 top1，高於 UNSEEN（1e-8）讓新詞仍可被選取。
/// 所有合成值在報告裡可追溯。
const PSEUDO_COUNT: f64 = 1e-6;

/// overlay-add 要排除的標籤（CC BY-ND 3.0 TW，不可改作）。
const OVERLAY_EXCLUDE: &[&str] = &["萌典補詞"];

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("zh-lexmerge：{err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), CliError> {
    let options = Options::parse(std::env::args().skip(1).collect())?;

    // 1. 讀既有詞庫。
    let lexicon_path = options.data.join("build-zh").join("lexicon.bin");
    let lexicon = Lexicon::open(&lexicon_path)
        .map_err(|err| CliError::data(format!("{lexicon_path:?}：{err}")))?;
    let existing: Vec<JcEntry> = lexicon
        .entries()
        .map(|entry| {
            let flags = u8::from(entry.correction) | (u8::from(entry.rare) << 1);
            JcEntry {
                surface: entry.surface.to_string(),
                reading: lexicon
                    .reading_units(entry.index)
                    .into_iter()
                    .map(String::from)
                    .collect(),
                prw: entry.prw,
                flags,
            }
        })
        .collect();
    let char_table: BTreeSet<String> = lexicon
        .entries()
        .filter(|entry| entry.surface.chars().count() == 1)
        .map(|entry| entry.surface.to_string())
        .collect();
    eprintln!("既有詞條 {}，單字 {}。", existing.len(), char_table.len());

    // 2. 簡轉繁映射（OpenCC TSCharacters 反向，只收唯一且簡≠繁）。
    let s2t_path = options.data.join("opencc").join("TSCharacters.txt");
    let s2t_text = std::fs::read_to_string(&s2t_path)
        .map_err(|err| CliError::data(format!("{s2t_path:?}：{err}")))?;
    let s2t = build_s2t(&s2t_text);
    eprintln!("簡轉繁映射 {} 筆。", s2t.len());

    // 3. 解析 BopoMola 檔案。
    let bopo = read_bopo(&options.bopomola)?;
    eprintln!("BopoMola 詞條 {} 筆。", bopo.len());

    // 4. 合併。
    //    uni_lookup：既有詞查 Lm，新詞回傳偽計數。
    let lm_path = options.data.join("build-zh-bigram").join("lm.bin");
    let lm = Lm::open(&lm_path).map_err(|err| CliError::data(format!("{lm_path:?}：{err}")))?;
    let existing_surfaces: BTreeSet<&str> = existing
        .iter()
        .map(|entry| entry.surface.as_str())
        .collect();
    let params = MergeParams {
        char_table: &char_table,
        s2t: &s2t,
    };
    let result = merge(&existing, &bopo, &params, &|surface| {
        if existing_surfaces.contains(surface) {
            lm.uni(surface)
        } else {
            PSEUDO_COUNT
        }
    })
    .map_err(|err| CliError::data(format!("合併失敗：{err}")))?;
    eprintln!(
        "合并後詞條 {}，新詞詞面 {}，補讀音 {}，丟棄 {}，簡轉繁 {}，擠掉 {}。",
        result.entries.len(),
        result.report.counts.new_surfaces,
        result.report.counts.added_readings,
        result.report.counts.dropped,
        result.report.counts.converted,
        result.report.counts.displaced,
    );

    // 5. 寫 shadow lexicon.bin。
    std::fs::create_dir_all(&options.out)
        .map_err(|err| CliError::data(format!("建立 {:?}：{err}", options.out)))?;
    let samples: Vec<Sample> = result
        .entries
        .iter()
        .map(|entry| {
            let refs: Vec<&str> = entry.reading.iter().map(String::as_str).collect();
            Sample::flags(&entry.surface, &refs, entry.prw, entry.flags)
        })
        .collect();
    let lexicon_bytes = encode_lexicon(&samples);
    let lexicon_out = options.out.join("lexicon.bin");
    std::fs::write(&lexicon_out, &lexicon_bytes)
        .map_err(|err| CliError::data(format!("寫入 {lexicon_out:?}：{err}")))?;
    eprintln!("shadow lexicon.bin：{} 位元組。", lexicon_bytes.len());

    // 6. 重建 shadow lm.bin：抽出既有 unigram／bigram，加新詞偽計數。
    let (lm_bytes, bigram_count) = rebuild_lm(&lm_path, &result.entries, &existing_surfaces)?;
    let lm_out = options.out.join("lm.bin");
    std::fs::write(&lm_out, &lm_bytes)
        .map_err(|err| CliError::data(format!("寫入 {lm_out:?}：{err}")))?;
    eprintln!("shadow lm.bin：{} 位元組。", lm_bytes.len());

    // 7. manifest.json。
    write_manifest(&options, &lexicon_bytes, &lm_bytes, &result, bigram_count)?;

    // 8. 衝突報告。
    write_report(&options, &result)?;

    Ok(())
}

/// 讀 BopoMola 各檔。
fn read_bopo(bopomola: &Path) -> Result<Vec<jc_data::zh::merge::BopoEntry>, CliError> {
    let mut out = Vec::new();
    let lexicon_dir = bopomola.join("data").join("lexicon");
    let packs_dir = bopomola.join("data").join("packs");

    let parse = |path: &Path, exclude: &[&str]| -> Result<Vec<_>, CliError> {
        let text = read_file(path)?;
        parse_bopo_tsv(&text, exclude)
            .map_err(|err| CliError::data(format!("解析 {}：{err}", path.display())))
    };

    // overlay-add：排除萌典補詞。
    out.extend(parse(
        &lexicon_dir.join("overlay-add.tsv"),
        OVERLAY_EXCLUDE,
    )?);
    // sandhi-add：全收。
    out.extend(parse(&lexicon_dir.join("sandhi-add.tsv"), &[])?);
    // names-add：全收。
    out.extend(parse(&lexicon_dir.join("names-add.tsv"), &[])?);
    // 主題包：acg／it／beauty。
    out.extend(parse(&packs_dir.join("acg-add.tsv"), &[])?);
    out.extend(parse(&packs_dir.join("it-add.tsv"), &[])?);
    out.extend(parse(&packs_dir.join("beauty-add.tsv"), &[])?);
    // mcbpmf 差分：jc 已既有基底，merge 的 jc 為準會處理差分。
    let mcbpmf_path = lexicon_dir.join("mcbpmf-data.txt");
    let mcbpmf_text = read_file(&mcbpmf_path)?;
    out.extend(
        parse_mcbpmf(&mcbpmf_text)
            .map_err(|err| CliError::data(format!("解析 {}：{err}", mcbpmf_path.display())))?,
    );
    Ok(out)
}

fn read_file(path: &Path) -> Result<String, CliError> {
    std::fs::read_to_string(path).map_err(|err| CliError::data(format!("{path:?}：{err}")))
}

/// 重建 shadow lm.bin。回傳（編碼後位元組, bigram 數）。
///
/// 抽出既有 unigram（`Lm::unigrams`）與 bigram（`Compact::each_bigram`），
/// 加新詞偽計數，`Compact::build` → `encode`。`jc_core::lm` 的
/// round-trip 測試驗證既有資料位元組不變。
fn rebuild_lm(
    lm_path: &Path,
    entries: &[jc_data::zh::merge::MergedEntry],
    existing_surfaces: &BTreeSet<&str>,
) -> Result<(Vec<u8>, usize), CliError> {
    let bytes =
        std::fs::read(lm_path).map_err(|err| CliError::data(format!("{lm_path:?}：{err}")))?;
    let compact = Compact::decode(&bytes)
        .map_err(|err| CliError::data(format!("解碼 {lm_path:?}：{err}")))?;
    let lm = Lm::open(lm_path).map_err(|err| CliError::data(format!("開啟 {lm_path:?}：{err}")))?;

    let mut uni: HashMap<String, f64> = HashMap::new();
    for (word, prob) in lm.unigrams() {
        uni.insert(word.to_string(), prob);
    }
    let mut bi: HashMap<(String, String), f64> = HashMap::new();
    compact.each_bigram(|left, right, prob| {
        bi.insert((left.to_string(), right.to_string()), prob);
    });
    eprintln!("既有 LM：{} 詞、{} bigram。", uni.len(), bi.len());

    // 加新詞偽計數：新詞面（不在既有詞面集合）才加。
    let mut added = 0usize;
    for entry in entries {
        if entry.origin == "jc" {
            continue;
        }
        if existing_surfaces.contains(entry.surface.as_str()) {
            continue; // 既有詞面已有 unigram。
        }
        if uni.contains_key(&entry.surface) {
            continue; // 同詞面多讀音：只加一次。
        }
        uni.insert(entry.surface.clone(), PSEUDO_COUNT);
        added += 1;
    }
    eprintln!("新詞偽計數 {} 詞。", added);

    let rebuilt =
        Compact::build(&uni, &bi).map_err(|err| CliError::data(format!("重建 LM：{err}")))?;
    let bigrams = rebuilt.bigrams();
    Ok((rebuilt.encode(), bigrams))
}

/// 寫 manifest.json。
fn write_manifest(
    options: &Options,
    lexicon_bytes: &[u8],
    lm_bytes: &[u8],
    result: &jc_data::zh::merge::MergeResult,
    bigram_count: usize,
) -> Result<(), CliError> {
    // 既有 manifest 的 options 沿用，加 merge 註記。
    let existing_manifest_path = options.data.join("build-zh-bigram").join("manifest.json");
    let existing_text = read_file(&existing_manifest_path)?;
    let existing_manifest: serde_json::Value = serde_json::from_str(&existing_text)
        .map_err(|err| CliError::data(format!("解析既有 manifest：{err}")))?;
    let mut options_value = existing_manifest
        .get("options")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    if let Some(obj) = options_value.as_object_mut() {
        obj.insert(
            "MergedFrom".to_string(),
            serde_json::json!("bopomola@b310201（shadow，開發階段）"),
        );
    }

    let words: BTreeSet<&str> = result
        .entries
        .iter()
        .map(|entry| entry.surface.as_str())
        .collect();
    let manifest = serde_json::json!({
        "format": 1,
        "files": {
            "lexicon.bin": {
                "sha256": jc_data::zh::format::sha256_hex(lexicon_bytes),
                "size": lexicon_bytes.len(),
            },
            "lm.bin": {
                "sha256": jc_data::zh::format::sha256_hex(lm_bytes),
                "size": lm_bytes.len(),
            },
        },
        "counts": {
            "entries": result.entries.len(),
            "words": words.len(),
            "bigrams": bigram_count,
        },
        "options": options_value,
    });
    let manifest_path = options.out.join("manifest.json");
    let text = serde_json::to_string_pretty(&manifest)
        .map_err(|err| CliError::data(format!("序列化 manifest：{err}")))?;
    std::fs::write(&manifest_path, text)
        .map_err(|err| CliError::data(format!("寫入 {manifest_path:?}：{err}")))?;
    eprintln!("寫入 {manifest_path:?}。");
    Ok(())
}

/// 寫衝突報告（每類前 50 筆）。
fn write_report(
    options: &Options,
    result: &jc_data::zh::merge::MergeResult,
) -> Result<(), CliError> {
    let mut text = String::new();
    let counts = &result.report.counts;
    text.push_str(&format!(
        "BopoMola 合併報告\n\
         \n\
         既有詞條：{}\n\
         BopoMola 輸入：{}\n\
         合并後詞條：{}\n\
         新詞詞面：{}\n\
         補給既有詞面的讀音：{}\n\
         丟棄的詞：{}\n\
         簡轉繁觸發：{}\n\
         新詞擠掉舊第一名：{}\n",
        counts.existing,
        counts.bopo_total,
        result.entries.len(),
        counts.new_surfaces,
        counts.added_readings,
        counts.dropped,
        counts.converted,
        counts.displaced,
    ));

    text.push_str("\n== 詞面同名不同讀音（前 50）==\n");
    for extra in result.report.extra_readings.iter().take(50) {
        text.push_str(&format!(
            "  {}：補讀音 {}（{}\n",
            extra.surface,
            extra.readings.join("、"),
            extra.origin
        ));
    }

    text.push_str("\n== 缺單字讀音而丟棄的詞（前 50）==\n");
    for dropped in result.report.dropped.iter().take(50) {
        text.push_str(&format!(
            "  {}：缺字 {}（{}\n",
            dropped.surface,
            dropped.missing_chars.iter().collect::<String>(),
            dropped.origin
        ));
    }

    text.push_str("\n== 新詞擠掉舊第一名（前 50）==\n");
    for disp in result.report.displaced.iter().take(50) {
        text.push_str(&format!(
            "  {}：新「{}」prw={} cost={} < 舊「{}」prw={} cost={}\n",
            disp.reading,
            disp.new_surface,
            disp.new_prw,
            disp.new_cost,
            disp.old_surface,
            disp.old_prw,
            disp.old_cost
        ));
    }

    let report_path = options.out.join("report.txt");
    std::fs::write(&report_path, &text)
        .map_err(|err| CliError::data(format!("寫入 {report_path:?}：{err}")))?;
    eprintln!("寫入 {report_path:?}。");
    Ok(())
}

struct Options {
    bopomola: PathBuf,
    data: PathBuf,
    out: PathBuf,
}

impl Options {
    fn parse(args: Vec<String>) -> Result<Self, CliError> {
        let mut bopomola = PathBuf::from("/mnt/work/jc/ref/bopomola");
        let mut data = PathBuf::from("/mnt/work/jc/jc-ime-data");
        let mut out = PathBuf::from("/mnt/work/jc/jc-ime-data/build-zh-merged");
        let mut iter = args.into_iter();
        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "--bopomola" => {
                    let v = iter
                        .next()
                        .ok_or_else(|| CliError::Usage("--bopomola 需要一個值".into()))?;
                    bopomola = PathBuf::from(v);
                }
                "--data" => {
                    let v = iter
                        .next()
                        .ok_or_else(|| CliError::Usage("--data 需要一個值".into()))?;
                    data = PathBuf::from(v);
                }
                "--out" => {
                    let v = iter
                        .next()
                        .ok_or_else(|| CliError::Usage("--out 需要一個值".into()))?;
                    out = PathBuf::from(v);
                }
                other => {
                    return Err(CliError::Usage(format!("不認得的參數 {other}")));
                }
            }
        }
        Ok(Options {
            bopomola,
            data,
            out,
        })
    }
}
