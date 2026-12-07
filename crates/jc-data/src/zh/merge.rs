//! 把 BopoMola 可散布詞庫併進 jc 的注音詞庫。
//!
//! 資料來源：`/mnt/work/jc/ref/bopomola`（HEAD `b310201`）。納入範圍與
//! 排除規則見 task brief；這裡只做純邏輯：解析 TSV、比對既有詞庫、
//! softmax 算 `P(r|w)`、產生衝突報告。讀檔與寫檔在 `jc-cli` 的開發用
//! bin（`zh-lexmerge`），不進 release pack。
//!
//! 分數規則：BopoMola 的分數是 log10 相對頻率，不照抄進 `lexicon.bin`。
//! 新詞的各讀音做 softmax：`P(r|w) = 10^score / Σ10^score`；單一讀音給
//! 1.0。既有詞以 jc 為準，只補 jc 缺的讀音。所有合成值都在報告裡可追溯。

use std::collections::{BTreeMap, BTreeSet};

/// 一筆 BopoMola 詞條。
#[derive(Debug, Clone, PartialEq)]
pub struct BopoEntry {
    /// 詞面。
    pub surface: String,
    /// 讀音音節，依順序。
    pub reading: Vec<String>,
    /// log10 相對頻率（BopoMola 的分數）。
    pub score: f64,
    /// 來源標記：`bopomola-<tag>`。
    pub origin: String,
}

/// 一筆既有 jc 詞條（從 `lexicon.bin` 讀出）。
#[derive(Debug, Clone, PartialEq)]
pub struct JcEntry {
    /// 詞面。
    pub surface: String,
    /// 讀音音節，依儲存順序。
    pub reading: Vec<String>,
    /// `P(r|w)`。
    pub prw: f32,
    /// flags（bit 0 correction、bit 1 rare）。
    pub flags: u8,
}

/// 一筆合併後的詞條。
#[derive(Debug, Clone, PartialEq)]
pub struct MergedEntry {
    /// 詞面。
    pub surface: String,
    /// 讀音音節。
    pub reading: Vec<String>,
    /// `P(r|w)`。
    pub prw: f32,
    /// flags。
    pub flags: u8,
    /// 來源：`jc` 或 `bopomola-<tag>`。
    pub origin: String,
}

/// 解析 BopoMola 的 4 欄 TSV（`讀音\t詞面\t分數\t標籤`）。
///
/// 讀音音節以 `-` 相接；`#` 註解與空行跳過。`exclude_tags` 裡的標籤列
/// 不收（例如 `萌典補詞`）。每一列的 `origin` 是 `bopomola-<標籤>`。
///
/// 回傳錯誤：欄位數不足、分數不是數字、讀音為空。
pub fn parse_bopo_tsv(text: &str, exclude_tags: &[&str]) -> Result<Vec<BopoEntry>, MergeError> {
    let mut out = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim_end_matches('\r');
        let line_number = index + 1;
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != 4 {
            return Err(MergeError::Line {
                line: line_number,
                message: format!("需要 4 欄，實際 {} 欄", fields.len()),
            });
        }
        let tag = fields[3];
        if exclude_tags.contains(&tag) {
            continue;
        }
        let reading = split_reading(fields[0], line_number)?;
        let score: f64 = fields[2].parse().map_err(|_| MergeError::Line {
            line: line_number,
            message: format!("分數 {:?} 不是數字", fields[2]),
        })?;
        out.push(BopoEntry {
            surface: fields[1].to_string(),
            reading,
            score,
            origin: format!("bopomola-{tag}"),
        });
    }
    Ok(out)
}

/// 解析 `mcbpmf-data.txt`（空白分隔：`讀音 詞面 分數`）。
///
/// `#` 註解與 `_` 開頭的控制列跳過；讀音音節以 `-` 相接。
pub fn parse_mcbpmf(text: &str) -> Result<Vec<BopoEntry>, MergeError> {
    let mut out = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim_end_matches('\r');
        let line_number = index + 1;
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('_') {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() != 3 {
            return Err(MergeError::Line {
                line: line_number,
                message: format!("需要 3 欄，實際 {} 欄", fields.len()),
            });
        }
        let reading = split_reading(fields[0], line_number)?;
        let score: f64 = fields[2].parse().map_err(|_| MergeError::Line {
            line: line_number,
            message: format!("分數 {:?} 不是數字", fields[2]),
        })?;
        out.push(BopoEntry {
            surface: fields[1].to_string(),
            reading,
            score,
            origin: "bopomola-mcbopomofo".to_string(),
        });
    }
    Ok(out)
}

/// 讀音音節以 `-` 相接；拆成音節陣列。空讀音回傳錯誤。
fn split_reading(reading: &str, line_number: usize) -> Result<Vec<String>, MergeError> {
    let units: Vec<String> = reading.split('-').map(|unit| unit.to_string()).collect();
    if units.is_empty() || units.iter().any(|unit| unit.is_empty()) {
        return Err(MergeError::Line {
            line: line_number,
            message: format!("讀音 {reading:?} 是空的"),
        });
    }
    Ok(units)
}

/// 同詞各讀音的 softmax：`P(r|w) = 10^score / Σ10^score`。
///
/// 單一讀音回傳 1.0。分數相同的讀音平分。回傳長度與輸入相同。
pub fn softmax_prw(scores: &[f64]) -> Vec<f32> {
    if scores.len() == 1 {
        return vec![1.0];
    }
    // 先減最大值避免 10^score 上溢（分數是負的，最大值接近 0）。
    let max = scores.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    let weights: Vec<f64> = scores.iter().map(|score| 10f64.powf(score - max)).collect();
    let total: f64 = weights.iter().sum();
    weights
        .iter()
        .map(|weight| (weight / total) as f32)
        .collect()
}

/// 合併錯誤。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MergeError {
    /// 某一行格式錯誤。
    #[error("第 {line} 行：{message}")]
    Line {
        /// 行號，從 1 開始。
        line: usize,
        /// 原因。
        message: String,
    },
}

/// 合併參數。
#[derive(Debug, Clone)]
pub struct MergeParams<'a> {
    /// 單字詞面集合（`chars.tsv`／lexicon 的單字詞條）。新詞的每個字都要
    /// 在這裡；缺字就丟掉該詞並記進報告。
    pub char_table: &'a BTreeSet<String>,
    /// 簡轉繁映射（簡體字→繁體字，只收唯一且簡≠繁的映射）。只轉換
    /// 「不在 `char_table` 且有唯一映射」的字；本次資料實測觸發 0 次，
    /// 但機制保留並有測試。
    pub s2t: &'a BTreeMap<String, String>,
}

/// 合并結果。
#[derive(Debug, Clone)]
pub struct MergeResult {
    /// 合并後的詞條（既有 + 新詞）。
    pub entries: Vec<MergedEntry>,
    /// 衝突報告。
    pub report: MergeReport,
}

/// 衝突報告。
#[derive(Debug, Clone, Default)]
pub struct MergeReport {
    /// 詞面同名不同讀音：jc 既有詞面，BopoMola 補了 jc 缺的讀音。
    pub extra_readings: Vec<ExtraReading>,
    /// 缺單字讀音而丟棄的詞。
    pub dropped: Vec<Dropped>,
    /// 新詞擠掉舊第一名：新詞的 cost 低於同讀音的既有第一名。
    pub displaced: Vec<Displacement>,
    /// 計數。
    pub counts: Counts,
}

/// 一筆「jc 既有詞面，BopoMola 補了缺的讀音」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraReading {
    /// 詞面。
    pub surface: String,
    /// 補的讀音（空白分隔，jc 原本沒有的）。
    pub readings: Vec<String>,
    /// 來源標記。
    pub origin: String,
}

/// 一筆「缺單字讀音而丟棄的詞」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dropped {
    /// 詞面。
    pub surface: String,
    /// 缺的字。
    pub missing_chars: Vec<char>,
    /// 來源標記。
    pub origin: String,
}

/// 一筆「新詞擠掉舊第一名」。
#[derive(Debug, Clone, PartialEq)]
pub struct Displacement {
    /// 讀音（空白分隔）。
    pub reading: String,
    /// 新詞詞面。
    pub new_surface: String,
    /// 新詞的 `P(r|w)`。
    pub new_prw: f32,
    /// 被擠掉的既有詞詞面。
    pub old_surface: String,
    /// 既有詞的 `P(r|w)`。
    pub old_prw: f32,
    /// 新詞 cost（越小越好）。
    pub new_cost: i64,
    /// 既有詞 cost。
    pub old_cost: i64,
}

/// 計數。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counts {
    /// 既有詞條數。
    pub existing: usize,
    /// BopoMola 輸入總列數。
    pub bopo_total: usize,
    /// 新詞詞面數（jc 原本沒有）。
    pub new_surfaces: usize,
    /// 補給既有詞面的讀音數。
    pub added_readings: usize,
    /// 丟棄的詞數。
    pub dropped: usize,
    /// 簡轉繁觸發次數。
    pub converted: usize,
    /// 新詞擠掉舊第一名的筆數。
    pub displaced: usize,
}

/// 把既有詞條與 BopoMola 詞條合并。
///
/// 規則：
/// 1. 鍵 `(詞面, 讀音)` 重複保留最高分；同詞不同讀音全留。
/// 2. jc 已存在的詞面以 jc 為準，只補 jc 缺的讀音（`prw=0.1`，與 jc 既有
///    attested 等級同值，避免擠掉既有候選）。
/// 3. 新詞的各讀音做 softmax：`P(r|w) = 10^score / Σ10^score`；單讀音 1.0。
/// 4. 新詞的每個字都要在 `char_table`；缺字就丟掉該詞並記進報告。
/// 5. 詞面含「不在 `char_table` 且有唯一簡轉繁映射」的字時，轉換為繁體。
///
/// `uni_lookup` 給定詞面回傳 unigram 機率：既有詞查 Lm，新詞回傳
/// 偽計數（由呼叫端決定）。用於「新詞擠掉舊第一名」的 cost 比較。
pub fn merge(
    existing: &[JcEntry],
    bopo: &[BopoEntry],
    params: &MergeParams<'_>,
    uni_lookup: &dyn Fn(&str) -> f64,
) -> Result<MergeResult, MergeError> {
    // 1. BopoMola 詞條去重：(詞面, 讀音) 保留最高分。
    let mut best: BTreeMap<(&str, Vec<String>), (&BopoEntry, f64)> = BTreeMap::new();
    for entry in bopo {
        let key = (entry.surface.as_str(), entry.reading.clone());
        match best.get(&key) {
            Some((_, best_score)) if *best_score >= entry.score => {}
            _ => {
                best.insert(key, (entry, entry.score));
            }
        }
    }

    // 2. 既有詞條索引。
    let mut existing_surfaces: BTreeSet<&str> = BTreeSet::new();
    let mut existing_readings: BTreeSet<(&str, String)> = BTreeSet::new();
    for entry in existing {
        existing_surfaces.insert(entry.surface.as_str());
        existing_readings.insert((entry.surface.as_str(), entry.reading.join(" ")));
    }

    // 3. 依詞面分組（去重後）。
    let mut by_surface: BTreeMap<&str, Vec<(&BopoEntry, f64)>> = BTreeMap::new();
    for ((surface, _reading), (entry, score)) in &best {
        by_surface.entry(surface).or_default().push((entry, *score));
    }

    let mut entries: Vec<MergedEntry> = Vec::with_capacity(existing.len());
    let mut report = MergeReport::default();
    report.counts.existing = existing.len();
    report.counts.bopo_total = bopo.len();

    // 既有詞條全留（jc 為準）。
    for entry in existing {
        entries.push(MergedEntry {
            surface: entry.surface.clone(),
            reading: entry.reading.clone(),
            prw: entry.prw,
            flags: entry.flags,
            origin: "jc".to_string(),
        });
    }

    // 新詞：逐詞面處理。
    let mut new_surface_count = 0usize;
    for (surface, grouped) in &by_surface {
        // 簡轉繁：只轉換「不在 char_table 且有唯一映射」的字。
        let converted = convert_surface(surface, params);
        let surface_ref = converted.as_deref().unwrap_or(surface);

        // 字元檢查：轉換後每個字都要在 char_table。
        let missing: Vec<char> = surface_ref
            .chars()
            .filter(|ch| !params.char_table.contains(&ch.to_string()))
            .collect();
        if !missing.is_empty() {
            report.dropped.push(Dropped {
                surface: surface.to_string(),
                missing_chars: missing,
                origin: grouped[0].0.origin.clone(),
            });
            continue;
        }

        if converted.is_some() {
            report.counts.converted += 1;
        }

        let is_new_surface = !existing_surfaces.contains(surface_ref);
        if is_new_surface {
            new_surface_count += 1;
        }

        // 同詞面的所有讀音：分數 → softmax。
        let scores: Vec<f64> = grouped.iter().map(|(_, score)| *score).collect();
        let prws = softmax_prw(&scores);

        for ((entry, _), prw) in grouped.iter().zip(prws.iter()) {
            let reading_str = entry.reading.join(" ");
            if existing_readings.contains(&(surface_ref, reading_str.clone())) {
                // jc 已有這個 (詞面, 讀音)：jc 為準，跳過。
                continue;
            }
            let final_prw = if is_new_surface {
                *prw // 新詞：softmax。
            } else {
                0.1 // 既有詞面：補缺的讀音，attested 等級。
            };
            entries.push(MergedEntry {
                surface: surface_ref.to_string(),
                reading: entry.reading.clone(),
                prw: final_prw,
                flags: 0,
                origin: entry.origin.clone(),
            });
            if !is_new_surface {
                report.counts.added_readings += 1;
                // 記進 extra_readings：同詞面只記一筆，讀音列在一起。
                match report
                    .extra_readings
                    .iter_mut()
                    .find(|last| last.surface == surface_ref)
                {
                    Some(last) => last.readings.push(reading_str),
                    None => report.extra_readings.push(ExtraReading {
                        surface: surface_ref.to_string(),
                        readings: vec![reading_str],
                        origin: entry.origin.clone(),
                    }),
                }
            }
        }
    }
    report.counts.new_surfaces = new_surface_count;
    report.counts.dropped = report.dropped.len();

    // 4. 新詞擠掉舊第一名：同讀音下，新詞 cost < 既有第一名 cost。
    //    同讀音的長度折扣相同（音節數相等），比較時抵消，不算。
    //    既有詞依讀音分組，算最小 cost。
    let mut old_best: BTreeMap<String, (i64, &JcEntry)> = BTreeMap::new();
    for entry in existing {
        let reading_str = entry.reading.join(" ");
        let cost = word_cost(entry.prw as f64, uni_lookup(&entry.surface));
        match old_best.get(&reading_str) {
            Some((best_cost, _)) if *best_cost <= cost => {}
            _ => {
                old_best.insert(reading_str, (cost, entry));
            }
        }
    }
    for entry in &entries {
        if entry.origin == "jc" {
            continue;
        }
        let reading_str = entry.reading.join(" ");
        let new_cost = word_cost(entry.prw as f64, uni_lookup(&entry.surface));
        if let Some((old_cost, old_entry)) = old_best.get(&reading_str) {
            if new_cost < *old_cost {
                report.displaced.push(Displacement {
                    reading: reading_str,
                    new_surface: entry.surface.clone(),
                    new_prw: entry.prw,
                    old_surface: old_entry.surface.clone(),
                    old_prw: old_entry.prw,
                    new_cost,
                    old_cost: *old_cost,
                });
            }
        }
    }
    report.counts.displaced = report.displaced.len();

    Ok(MergeResult { entries, report })
}

/// 簡轉繁：只轉換「不在 `char_table` 且有唯一映射」的字。
///
/// 回傳 `None` 表示不需要轉換（所有字都在 `char_table`，或沒有唯一映射）。
fn convert_surface(surface: &str, params: &MergeParams<'_>) -> Option<String> {
    let mut result = String::with_capacity(surface.len());
    let mut changed = false;
    for ch in surface.chars() {
        let key = ch.to_string();
        if !params.char_table.contains(&key) {
            if let Some(trad) = params.s2t.get(&key) {
                result.push_str(trad);
                changed = true;
                continue;
            }
        }
        result.push(ch);
    }
    if changed {
        Some(result)
    } else {
        None
    }
}

/// 詞條成本：`probability_cost(prw) + probability_cost(uni)`。
///
/// 同讀音的長度折扣相同（音節數相等），比較時抵消，不算。
fn word_cost(prw: f64, uni: f64) -> i64 {
    probability_cost(prw) + probability_cost(uni)
}

/// `probability_cost`：與 `jc_core::score::probability_cost` 同式：
/// `(-ln(p) * 1000).round().min(100_000)`。
fn probability_cost(probability: f64) -> i64 {
    if probability <= 0.0 || !probability.is_finite() {
        return 100_000;
    }
    (-probability.ln() * 1000.0).round().min(100_000.0) as i64
}

/// 從 OpenCC `TSCharacters.txt`（繁→簡）建簡→繁映射。
///
/// 只收「唯一映射且簡≠繁」的字：一個簡體字只對應一個繁體字、且與本身
/// 不同才收。多對一（例如 麯／麴 都簡化為 曲）或 identity（和→和）不收，
/// 避免把正體合法字誤轉（例如「殺人曲」的「曲」被轉成「麯」）。
///
/// `#` 註解與空行跳過；格式是「繁體<Tab>簡體（空白分隔多值）」。
pub fn build_s2t(text: &str) -> BTreeMap<String, String> {
    let mut reversed: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split('\t');
        let (Some(trad), Some(simps)) = (fields.next(), fields.next()) else {
            continue;
        };
        for simp in simps.split_whitespace() {
            reversed
                .entry(simp.to_string())
                .or_default()
                .push(trad.to_string());
        }
    }
    // 只收唯一且簡≠繁。
    reversed
        .into_iter()
        .filter_map(|(simp, trads)| match trads.as_slice() {
            [only] if only != &simp => Some((simp, only.clone())),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_bopo_tsv_basic() {
        let text =
            "# 註解\nㄧ-ㄉㄧㄥ\t一丁\t-7.17149945\twikt\n\nㄧˋ-ㄉㄧㄥ\t一丁\t-7.67149945\twikt\n";
        let entries = parse_bopo_tsv(text, &[]).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].surface, "一丁");
        assert_eq!(entries[0].reading, vec!["ㄧ", "ㄉㄧㄥ"]);
        assert_eq!(entries[0].score, -7.17149945);
        assert_eq!(entries[0].origin, "bopomola-wikt");
    }

    #[test]
    fn parse_bopo_tsv_excludes_tag() {
        let text = "ㄅㄚ\t八\t-3.0\twikt\nㄇㄚㄉ\t萌典補詞\t-4.0\t萌典補詞\n";
        let entries = parse_bopo_tsv(text, &["萌典補詞"]).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].surface, "八");
    }

    #[test]
    fn parse_bopo_tsv_rejects_bad_lines() {
        let text = "ㄅㄚ\t八\t-3.0\n"; // 3 欄
        assert!(parse_bopo_tsv(text, &[]).is_err());
        let text = "ㄅㄚ-ㄅㄚ\t八\t不是數字\twikt\n";
        assert!(parse_bopo_tsv(text, &[]).is_err());
        let text = "-\t八\t-3.0\twikt\n"; // 空音節
        assert!(parse_bopo_tsv(text, &[]).is_err());
    }

    #[test]
    fn parse_mcbpmf_skips_control() {
        let text = "# format\n_ctrl_punctuation_! ！ 0.0\nㄅㄚ 八 -3.46852670\n";
        let entries = parse_mcbpmf(text).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].surface, "八");
        assert_eq!(entries[0].reading, vec!["ㄅㄚ"]);
        assert_eq!(entries[0].origin, "bopomola-mcbopomofo");
    }

    #[test]
    fn softmax_single_reading_is_one() {
        assert_eq!(softmax_prw(&[-5.0]), vec![1.0]);
    }

    #[test]
    fn softmax_normalizes() {
        // 分數差 0.5 → 頻率比 10^0.5 ≈ 3.162；正規化後 0.76 / 0.24。
        let prws = softmax_prw(&[-6.0, -6.5]);
        assert!((prws[0] - 0.76).abs() < 0.01, "got {:?}", prws[0]);
        assert!((prws[1] - 0.24).abs() < 0.01, "got {:?}", prws[1]);
        assert!((prws[0] + prws[1] - 1.0).abs() < 0.001);
    }

    #[test]
    fn softmax_equal_scores_split() {
        let prws = softmax_prw(&[-5.0, -5.0, -5.0]);
        assert!((prws[0] - 1.0 / 3.0).abs() < 0.001);
    }

    #[test]
    fn merge_new_surface_gets_softmax() {
        let existing: Vec<JcEntry> = Vec::new();
        let bopo = vec![BopoEntry {
            surface: "風之谷".to_string(),
            reading: vec!["ㄈㄥˊ".to_string(), "ㄓ".to_string(), "ㄍㄨˇ".to_string()],
            score: -5.0,
            origin: "bopomola-wikt".to_string(),
        }];
        let char_table: BTreeSet<String> =
            ["風", "之", "谷"].iter().map(|s| s.to_string()).collect();
        let s2t: BTreeMap<String, String> = BTreeMap::new();
        let params = MergeParams {
            char_table: &char_table,
            s2t: &s2t,
        };
        let result = merge(&existing, &bopo, &params, &|_| 1e-6).unwrap();
        assert_eq!(result.entries.len(), 1);
        assert_eq!(result.entries[0].surface, "風之谷");
        assert_eq!(result.entries[0].prw, 1.0); // 單讀音
        assert_eq!(result.entries[0].origin, "bopomola-wikt");
        assert_eq!(result.report.counts.new_surfaces, 1);
    }

    #[test]
    fn merge_existing_surface_keeps_jc_prw() {
        let existing = vec![JcEntry {
            surface: "八".to_string(),
            reading: vec!["ㄅㄚ".to_string()],
            prw: 1.0,
            flags: 0,
        }];
        let bopo = vec![BopoEntry {
            surface: "八".to_string(),
            reading: vec!["ㄅㄚ".to_string()],
            score: -3.0,
            origin: "bopomola-wikt".to_string(),
        }];
        let char_table: BTreeSet<String> = ["八"].iter().map(|s| s.to_string()).collect();
        let s2t: BTreeMap<String, String> = BTreeMap::new();
        let params = MergeParams {
            char_table: &char_table,
            s2t: &s2t,
        };
        let result = merge(&existing, &bopo, &params, &|_| 1e-6).unwrap();
        // jc 既有 (八, ㄅㄚ) → 跳過 BopoMola 的同讀音。
        assert_eq!(result.entries.len(), 1);
        assert_eq!(result.entries[0].prw, 1.0); // jc 為準
        assert_eq!(result.entries[0].origin, "jc");
    }

    #[test]
    fn merge_fills_missing_reading_for_existing_surface() {
        let existing = vec![JcEntry {
            surface: "八字".to_string(),
            reading: vec!["ㄅㄚ".to_string(), "ㄗˋ".to_string()],
            prw: 1.0,
            flags: 0,
        }];
        // BopoMola 補一個 jc 缺的變調讀音。
        let bopo = vec![BopoEntry {
            surface: "八字".to_string(),
            reading: vec!["ㄅㄚˊ".to_string(), "ㄗ˙".to_string()],
            score: -6.0,
            origin: "bopomola-sandhi".to_string(),
        }];
        let char_table: BTreeSet<String> = ["八", "字"].iter().map(|s| s.to_string()).collect();
        let s2t: BTreeMap<String, String> = BTreeMap::new();
        let params = MergeParams {
            char_table: &char_table,
            s2t: &s2t,
        };
        let result = merge(&existing, &bopo, &params, &|_| 1e-6).unwrap();
        // 既有詞條全留 + 補的讀音 prw=0.1。
        assert_eq!(result.entries.len(), 2);
        let added = result.entries.iter().find(|e| e.origin != "jc").unwrap();
        assert_eq!(added.prw, 0.1);
        assert_eq!(added.reading, vec!["ㄅㄚˊ", "ㄗ˙"]);
        assert_eq!(result.report.counts.added_readings, 1);
        assert_eq!(result.report.extra_readings.len(), 1);
    }

    #[test]
    fn merge_drops_word_with_missing_char() {
        let existing: Vec<JcEntry> = Vec::new();
        let bopo = vec![BopoEntry {
            surface: "𢻷字".to_string(),
            reading: vec!["ㄅㄚ".to_string(), "ㄗˋ".to_string()],
            score: -5.0,
            origin: "bopomola-mcbopomofo".to_string(),
        }];
        // 字表只有「字」，沒有「𢻷」。
        let char_table: BTreeSet<String> = ["字"].iter().map(|s| s.to_string()).collect();
        let s2t: BTreeMap<String, String> = BTreeMap::new();
        let params = MergeParams {
            char_table: &char_table,
            s2t: &s2t,
        };
        let result = merge(&existing, &bopo, &params, &|_| 1e-6).unwrap();
        assert!(result.entries.is_empty());
        assert_eq!(result.report.counts.dropped, 1);
        assert_eq!(result.report.dropped[0].missing_chars, vec!['𢻷']);
    }

    #[test]
    fn merge_converts_simplified_when_unique_and_missing() {
        let existing: Vec<JcEntry> = Vec::new();
        let bopo = vec![BopoEntry {
            surface: "党員".to_string(),
            reading: vec!["ㄉㄤˇ".to_string(), "ㄩㄢˊ".to_string()],
            score: -5.0,
            origin: "bopomola-wikt".to_string(),
        }];
        // 字表有「黨」「員」，沒有「党」。映射：党→黨。
        let char_table: BTreeSet<String> = ["黨", "員"].iter().map(|s| s.to_string()).collect();
        let mut s2t = BTreeMap::new();
        s2t.insert("党".to_string(), "黨".to_string());
        let params = MergeParams {
            char_table: &char_table,
            s2t: &s2t,
        };
        let result = merge(&existing, &bopo, &params, &|_| 1e-6).unwrap();
        assert_eq!(result.entries.len(), 1);
        assert_eq!(result.entries[0].surface, "黨員"); // 轉換為繁體
        assert_eq!(result.report.counts.converted, 1);
    }

    #[test]
    fn merge_does_not_convert_char_in_table() {
        let existing: Vec<JcEntry> = Vec::new();
        let bopo = vec![BopoEntry {
            surface: "党員".to_string(),
            reading: vec!["ㄉㄤˇ".to_string(), "ㄩㄢˊ".to_string()],
            score: -5.0,
            origin: "bopomola-wikt".to_string(),
        }];
        // 字表有「党」「員」→ 不轉換。
        let char_table: BTreeSet<String> = ["党", "員"].iter().map(|s| s.to_string()).collect();
        let mut s2t = BTreeMap::new();
        s2t.insert("党".to_string(), "黨".to_string());
        let params = MergeParams {
            char_table: &char_table,
            s2t: &s2t,
        };
        let result = merge(&existing, &bopo, &params, &|_| 1e-6).unwrap();
        assert_eq!(result.entries[0].surface, "党員"); // 不轉換
        assert_eq!(result.report.counts.converted, 0);
    }

    #[test]
    fn merge_same_reading_skipped() {
        // 既有「八」ㄅㄚ；BopoMola 也給「八」ㄅㄚ（同讀音）→ jc 為準，跳過。
        let existing = vec![JcEntry {
            surface: "八".to_string(),
            reading: vec!["ㄅㄚ".to_string()],
            prw: 1.0,
            flags: 0,
        }];
        let bopo = vec![BopoEntry {
            surface: "八".to_string(),
            reading: vec!["ㄅㄚ".to_string()],
            score: -5.0,
            origin: "bopomola-wikt".to_string(),
        }];
        let char_table: BTreeSet<String> = ["八"].iter().map(|s| s.to_string()).collect();
        let s2t: BTreeMap<String, String> = BTreeMap::new();
        let params = MergeParams {
            char_table: &char_table,
            s2t: &s2t,
        };
        let result = merge(&existing, &bopo, &params, &|_| 1e-6).unwrap();
        // 既有詞條全留，BopoMola 同讀音跳過 → 還是 1 筆。
        assert_eq!(result.entries.len(), 1);
        assert_eq!(result.entries[0].prw, 1.0);
        assert_eq!(result.report.counts.displaced, 0);
    }

    #[test]
    fn merge_reports_displacement() {
        // 既有「甲」ㄅㄚ prw=0.1（attested）、uni=1e-7 → cost=2302+16118=18420。
        // 新詞「乙」ㄅㄚ（同讀音）單讀音 → softmax prw=1.0、偽計數 uni=1e-6
        // → cost=0+13816=13816 < 18420 → 新詞擠掉舊第一名。
        let existing = vec![JcEntry {
            surface: "甲".to_string(),
            reading: vec!["ㄅㄚ".to_string()],
            prw: 0.1,
            flags: 0,
        }];
        let bopo = vec![BopoEntry {
            surface: "乙".to_string(),
            reading: vec!["ㄅㄚ".to_string()],
            score: -5.0,
            origin: "bopomola-wikt".to_string(),
        }];
        let char_table: BTreeSet<String> = ["甲", "乙"].iter().map(|s| s.to_string()).collect();
        let s2t: BTreeMap<String, String> = BTreeMap::new();
        let params = MergeParams {
            char_table: &char_table,
            s2t: &s2t,
        };
        let uni = |surface: &str| {
            if surface == "甲" {
                1e-7
            } else {
                1e-6
            }
        };
        let result = merge(&existing, &bopo, &params, &uni).unwrap();
        assert_eq!(result.report.counts.displaced, 1);
        let d = &result.report.displaced[0];
        assert_eq!(d.reading, "ㄅㄚ");
        assert_eq!(d.new_surface, "乙");
        assert_eq!(d.old_surface, "甲");
        assert!(d.new_cost < d.old_cost);
    }

    #[test]
    fn merge_no_displacement_when_new_cost_higher() {
        // 既有「甲」ㄅㄚ prw=1.0、uni=1e-3 → cost=0+6908=6908。
        // 新詞「乙」ㄅㄚ prw=1.0、uni=1e-6 → cost=0+13816=13816 > 6908
        // → 不擠掉。
        let existing = vec![JcEntry {
            surface: "甲".to_string(),
            reading: vec!["ㄅㄚ".to_string()],
            prw: 1.0,
            flags: 0,
        }];
        let bopo = vec![BopoEntry {
            surface: "乙".to_string(),
            reading: vec!["ㄅㄚ".to_string()],
            score: -5.0,
            origin: "bopomola-wikt".to_string(),
        }];
        let char_table: BTreeSet<String> = ["甲", "乙"].iter().map(|s| s.to_string()).collect();
        let s2t: BTreeMap<String, String> = BTreeMap::new();
        let params = MergeParams {
            char_table: &char_table,
            s2t: &s2t,
        };
        let uni = |surface: &str| {
            if surface == "甲" {
                1e-3
            } else {
                1e-6
            }
        };
        let result = merge(&existing, &bopo, &params, &uni).unwrap();
        assert_eq!(result.report.counts.displaced, 0);
    }

    #[test]
    fn build_s2t_keeps_unique_non_identity() {
        // TSCharacters.txt 是繁→簡；反向後簡→繁。
        let text = "# 註解\n學\t学\n黨\t党\n和\t和\n麯\t曲\n麴\t曲\n";
        let map = build_s2t(text);
        assert_eq!(map.get("学"), Some(&"學".to_string()));
        assert_eq!(map.get("党"), Some(&"黨".to_string()));
        // 和→和 是 identity，不收。
        assert_eq!(map.get("和"), None);
        // 麯／麴 都簡化為 曲：多對一，不收（避免誤轉）。
        assert_eq!(map.get("曲"), None);
    }

    #[test]
    fn merge_dedup_keeps_highest_score() {
        let existing: Vec<JcEntry> = Vec::new();
        // 同 (詞面, 讀音) 兩筆，分數不同。
        let bopo = vec![
            BopoEntry {
                surface: "測試".to_string(),
                reading: vec!["ㄘㄜˋ".to_string(), "ㄕˋ".to_string()],
                score: -5.0,
                origin: "bopomola-wikt".to_string(),
            },
            BopoEntry {
                surface: "測試".to_string(),
                reading: vec!["ㄘㄜˋ".to_string(), "ㄕˋ".to_string()],
                score: -3.0, // 較高
                origin: "bopomola-zhwiki".to_string(),
            },
        ];
        let char_table: BTreeSet<String> = ["測", "試"].iter().map(|s| s.to_string()).collect();
        let s2t: BTreeMap<String, String> = BTreeMap::new();
        let params = MergeParams {
            char_table: &char_table,
            s2t: &s2t,
        };
        let result = merge(&existing, &bopo, &params, &|_| 1e-6).unwrap();
        // 去重後只剩一筆（最高分）。
        assert_eq!(result.entries.len(), 1);
        assert_eq!(result.entries[0].origin, "bopomola-zhwiki");
    }
}
