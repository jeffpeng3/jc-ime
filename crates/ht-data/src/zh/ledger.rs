//! 來源帳本 `sources/ledger.tsv` 與 `chars.tsv`／`words.tsv` 的 origin 解析。
//!
//! 帳本放在**資料根** `lexicon/sources/ledger.tsv`（不在 repo；repo 只放
//! 欄位定義與說明，見 `docs/data-ledger.md`）。每一列記錄一個 origin 的
//! 上游、pin、授權、tier 與備註。
//!
//! build 的硬性檢查：`chars.tsv`／`words.tsv` 出現的每個 origin 都必須在
//! 帳本裡、且 pin 非空；缺一個就讓 build 失敗（[`check_origins`]）。
//! tier 的實際決定在 [`super::merge`]（由 origin 與分數狀態），帳本的 tier
//! 欄是每個 origin 的預設層級文件。

use std::collections::{BTreeMap, BTreeSet};

/// 帳本的一列。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerRow {
    /// origin 識別字（`chars.tsv`／`words.tsv` 的 origin 欄、或 `bopomola-<tag>`）。
    pub origin: String,
    /// 上游 repo／URL。
    pub upstream: String,
    /// pin（commit 或版本）。
    pub pin: String,
    /// 授權。
    pub license: String,
    /// 預設 tier（1／2／3；逐筆變化的見 [`super::merge`] 規則）。
    pub tier: String,
    /// 備註。
    pub note: String,
}

/// 帳本／TSV 解析錯誤。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LedgerError {
    /// 某一行格式錯誤。
    #[error("第 {line} 行：{message}")]
    Line { line: usize, message: String },
    /// `chars.tsv`／`words.tsv` 的 origin 不在帳本裡，或 pin 空白。
    #[error("origin {origin:?} 不在 sources/ledger.tsv（或 pin 空白）：{message}")]
    MissingOrigin { origin: String, message: String },
}

/// 解析 `sources/ledger.tsv`（6 欄：origin｜上游｜pin｜授權｜tier｜備註）。
///
/// `#` 註解與空行跳過。欄位不足 6 欄是錯誤。
pub fn parse_ledger(text: &str) -> Result<Vec<LedgerRow>, LedgerError> {
    let mut out = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim_end_matches('\r');
        let line_number = index + 1;
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != 6 {
            return Err(LedgerError::Line {
                line: line_number,
                message: format!("需要 6 欄，實際 {} 欄", fields.len()),
            });
        }
        out.push(LedgerRow {
            origin: fields[0].to_string(),
            upstream: fields[1].to_string(),
            pin: fields[2].to_string(),
            license: fields[3].to_string(),
            tier: fields[4].to_string(),
            note: fields[5].to_string(),
        });
    }
    Ok(out)
}

/// `chars.tsv` 的 (字, 讀音) → origins 映射。
///
/// 欄位：`字｜讀音｜grade｜norm｜variant_of｜origin｜備註`。`#` 註解與空行
/// 跳過；欄位少於 6 欄是錯誤。同一 (字, 讀音) 的 origin 聯集。
pub fn chars_origin_map(
    text: &str,
) -> Result<BTreeMap<(String, String), BTreeSet<String>>, LedgerError> {
    let mut out: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim_end_matches('\r');
        let line_number = index + 1;
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() < 6 {
            return Err(LedgerError::Line {
                line: line_number,
                message: format!("需要至少 6 欄，實際 {} 欄", fields.len()),
            });
        }
        out.entry((fields[0].to_string(), fields[1].to_string()))
            .or_default()
            .extend(fields[5].split(',').map(|origin| origin.trim().to_string()));
    }
    Ok(out)
}

/// `words.tsv` 的 (詞面, 讀音) → origins 映射。
///
/// 欄位：`詞面｜讀音｜grade｜norm｜origin｜備註`。`#` 註解與空行跳過；欄位
/// 少於 5 欄是錯誤。同一 (詞面, 讀音) 的 origin 聯集。
pub fn words_origin_map(
    text: &str,
) -> Result<BTreeMap<(String, String), BTreeSet<String>>, LedgerError> {
    let mut out: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim_end_matches('\r');
        let line_number = index + 1;
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() < 5 {
            return Err(LedgerError::Line {
                line: line_number,
                message: format!("需要至少 5 欄，實際 {} 欄", fields.len()),
            });
        }
        out.entry((fields[0].to_string(), fields[1].to_string()))
            .or_default()
            .extend(fields[4].split(',').map(|origin| origin.trim().to_string()));
    }
    Ok(out)
}

/// 從 `chars_origin_map`／`words_origin_map` 收集所有出現的 origin。
pub fn collect_origins(
    chars: &BTreeMap<(String, String), BTreeSet<String>>,
    words: &BTreeMap<(String, String), BTreeSet<String>>,
) -> BTreeSet<String> {
    let mut origins = BTreeSet::new();
    for map in [chars, words] {
        for sets in map.values() {
            origins.extend(sets.iter().cloned());
        }
    }
    origins
}

/// build 的硬性檢查：`chars.tsv`／`words.tsv` 的每個 origin 都在帳本裡、且
/// pin 非空。缺一個就回錯（呼叫端讓 build 失敗，不是警告）。
///
/// 回傳所有違規的 origin（照字串排序，可重現）。
pub fn check_origins(
    origins: &BTreeSet<String>,
    ledger: &[LedgerRow],
) -> Result<(), Vec<LedgerError>> {
    let pinned: std::collections::BTreeSet<&str> = ledger
        .iter()
        .filter(|row| !row.pin.trim().is_empty())
        .map(|row| row.origin.as_str())
        .collect();
    let mut errors = Vec::new();
    for origin in origins {
        if !pinned.contains(origin.as_str()) {
            errors.push(LedgerError::MissingOrigin {
                origin: origin.clone(),
                message: if ledger.iter().any(|row| row.origin == *origin) {
                    "pin 空白".to_string()
                } else {
                    "帳本沒有這個 origin".to_string()
                },
            });
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ledger_reads_six_columns() {
        let text = "# 註解\n\
                    cns11643\t全字庫 CNS11643\tProperties.zip sha256 3d56ef14cc809989…\t政府資料開放授權條款第1版\tT3\t字集來源\n";
        let rows = parse_ledger(text).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].origin, "cns11643");
        assert_eq!(rows[0].tier, "T3");
    }

    #[test]
    fn parse_ledger_rejects_wrong_column_count() {
        let text = "cns11643\t全字庫\thttp\n";
        let err = parse_ledger(text).unwrap_err();
        assert!(matches!(err, LedgerError::Line { .. }));
    }

    #[test]
    fn chars_origin_map_splits_commas() {
        // 欄位順序：字｜讀音｜grade｜norm｜variant_of｜origin
        let text = "⾡\tㄔㄨㄛˋ\tprimary\ty\t\tcns11643\n\
                    〇\tㄌㄧㄥˊ\tprimary\ty\t\tcns11643,mcbopomofo\n";
        let map = chars_origin_map(text).unwrap();
        let one: BTreeSet<String> = ["cns11643"].iter().map(|s| s.to_string()).collect();
        assert_eq!(map[&("⾡".to_string(), "ㄔㄨㄛˋ".to_string())], one);
        let two: BTreeSet<String> = ["cns11643", "mcbopomofo"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(map[&("〇".to_string(), "ㄌㄧㄥˊ".to_string())], two);
    }

    #[test]
    fn check_origins_fails_on_missing_or_unpinned() {
        let ledger = vec![LedgerRow {
            origin: "cns11643".into(),
            upstream: "u".into(),
            pin: "p".into(),
            license: "l".into(),
            tier: "T3".into(),
            note: "n".into(),
        }];
        let mut origins = BTreeSet::new();
        origins.insert("cns11643".to_string());
        assert!(check_origins(&origins, &ledger).is_ok());

        // 缺 origin
        origins.insert("mcbopomofo".to_string());
        let err = check_origins(&origins, &ledger).unwrap_err();
        assert_eq!(err.len(), 1);
        assert!(
            matches!(&err[0], LedgerError::MissingOrigin { origin, .. } if origin == "mcbopomofo")
        );

        // pin 空白
        let ledger2 = vec![LedgerRow {
            origin: "mcbopomofo".into(),
            upstream: "u".into(),
            pin: "  ".into(),
            license: "l".into(),
            tier: "T1".into(),
            note: "n".into(),
        }];
        let mut origins2 = BTreeSet::new();
        origins2.insert("mcbopomofo".to_string());
        let err2 = check_origins(&origins2, &ledger2).unwrap_err();
        assert_eq!(err2.len(), 1);
    }
}
