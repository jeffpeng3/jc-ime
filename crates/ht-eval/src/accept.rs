//! 逐列可接受答案（accept）：判準 L3 的資料檔。
//!
//! 格式照 BopoMola `docs/spec/evaluation.md` §3.7：`#` 開頭是說明行；其餘每行
//! `列號<TAB>列 SHA-256<TAB>可接受的整句<TAB>依據`。
//!
//! * 列號從 1 起、不帶符號與前導 0；指的是一列在題庫檔裡的位置（略過註解與
//!   空行之後，與 [`crate::load_pipe`] 的列序相同）。
//! * 列 SHA-256 是那一列原文（`前文|句子|讀音` 一整行，不含換行）的 UTF-8 位元組
//!   的雜湊，小寫十六進位。題庫一改，這個值就對不上，呼叫端要報錯。
//! * 同一列可以有多行（幾個可接受的句子），這幾行的 SHA-256 必須相同、句子
//!   不得重複。
//!
//! 檔名是 `<集合>.tsv`；`<集合>.doubt.tsv` 是「正解有疑義」的清單，格式不同，
//! 不由這個模組讀。可接受答案只在本機、不進版控（句子 CC0、依據欄 BY-ND）。

use std::collections::HashMap;
use std::path::Path;

use crate::error::{EvalError, Result};

/// 一行可接受答案。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptEntry {
    /// 列號（1 起算）。
    pub row: usize,
    /// 該列原文的 SHA-256（小寫十六進位）。
    pub sha256: String,
    /// 可接受的整句。
    pub sentence: String,
    /// 依據（辭典字條與釋義片段）。
    pub basis: String,
}

/// 解析一個可接受答案檔；壞行、重複、SHA-256 格式錯都帶行號報錯。
pub fn parse_accept(path: &Path, text: &str) -> Result<Vec<AcceptEntry>> {
    let mut entries: Vec<AcceptEntry> = Vec::new();
    // 每一列號記下它的 SHA-256 與句子，用來檢查同一列的一致性。
    let mut by_row: HashMap<usize, (String, Vec<String>)> = HashMap::new();
    for (index, line) in text.lines().enumerate() {
        if line.starts_with('#') {
            continue;
        }
        let lineno = index + 1;
        let bad = |why: &str| EvalError::invalid(path, format!("accept 第 {lineno} 行{why}"));
        let fields: Vec<&str> = line.split('\t').collect();
        let [row_text, sha, sentence, basis] = fields.as_slice() else {
            return Err(bad("不是 `列號<TAB>SHA-256<TAB>句子<TAB>依據` 四欄"));
        };
        let Some(row) = parse_row(row_text) else {
            return Err(bad("的列號不是不帶符號與前導 0 的正整數"));
        };
        if sha.len() != 64
            || !sha
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(bad("的列 SHA-256 不是 64 位小寫十六進位"));
        }
        if sentence.is_empty() {
            return Err(bad("的可接受句子是空的"));
        }
        if basis.is_empty() {
            return Err(bad("的依據是空的"));
        }
        match by_row.get_mut(&row) {
            Some((known_sha, sentences)) => {
                if *known_sha != *sha {
                    return Err(bad("的列 SHA-256 與同一列前面的行不同"));
                }
                if sentences.iter().any(|known| known == sentence) {
                    return Err(bad("的可接受句子與同一列前面的行重複"));
                }
                sentences.push((*sentence).to_string());
            }
            None => {
                by_row.insert(row, ((*sha).to_string(), vec![(*sentence).to_string()]));
            }
        }
        entries.push(AcceptEntry {
            row,
            sha256: (*sha).to_string(),
            sentence: (*sentence).to_string(),
            basis: (*basis).to_string(),
        });
    }
    Ok(entries)
}

/// 讀檔並解析；讀不到檔案是錯誤。
pub fn load_accept(path: &Path) -> Result<Vec<AcceptEntry>> {
    let raw = crate::error::read_bytes(path)?;
    let text = std::str::from_utf8(&raw)
        .map_err(|source| EvalError::invalid(path, format!("accept 檔不是 UTF-8：{source}")))?;
    parse_accept(path, text)
}

/// 解析列號：十進位正整數，不帶符號與前導 0。
fn parse_row(text: &str) -> Option<usize> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let row: usize = text.parse().ok()?;
    (row.to_string() == text).then_some(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha() -> String {
        let mut text = String::new();
        for _ in 0..4 {
            text.push_str("0123456789abcdef");
        }
        text
    }

    #[test]
    fn parses_rows_and_multiple_answers() {
        let path = Path::new("accept.tsv");
        let text = format!(
            "# 說明\n1\t{a}\t甲句\t依據一\n1\t{a}\t乙句\t依據二\n3\t{b}\t丙句\t依據三\n",
            a = sha(),
            b = "f".repeat(64)
        );
        let entries = parse_accept(path, &text).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].row, 1);
        assert_eq!(entries[0].sentence, "甲句");
        assert_eq!(entries[1].sentence, "乙句");
        assert_eq!(entries[2].row, 3);
    }

    #[test]
    fn rejects_bad_rows() {
        let path = Path::new("bad-accept.tsv");
        let a = sha();
        // 欄數不對。
        let err = parse_accept(path, &format!("1\t{a}\t句子\n")).unwrap_err();
        assert!(err.to_string().contains("第 1 行"), "{err}");
        // 列號有前導 0。
        let err = parse_accept(path, &format!("01\t{a}\t句子\t依據\n")).unwrap_err();
        assert!(err.to_string().contains("第 1 行"), "{err}");
        // 列號不是數字。
        let err = parse_accept(path, &format!("x\t{a}\t句子\t依據\n")).unwrap_err();
        assert!(err.to_string().contains("第 1 行"), "{err}");
        // SHA-256 長度不對。
        let err = parse_accept(path, &format!("1\t{}\t句子\t依據\n", &a[..63])).unwrap_err();
        assert!(err.to_string().contains("第 1 行"), "{err}");
        // SHA-256 有大寫。
        let err = parse_accept(path, &format!("1\t{}\t句子\t依據\n", "A".repeat(64))).unwrap_err();
        assert!(err.to_string().contains("第 1 行"), "{err}");
        // 空句子。
        let err = parse_accept(path, &format!("1\t{a}\t\t依據\n")).unwrap_err();
        assert!(err.to_string().contains("第 1 行"), "{err}");
        // 空依據。
        let err = parse_accept(path, &format!("1\t{a}\t句子\t\n")).unwrap_err();
        assert!(err.to_string().contains("第 1 行"), "{err}");
        // 空行。
        let err = parse_accept(path, "\n").unwrap_err();
        assert!(err.to_string().contains("第 1 行"), "{err}");
    }

    #[test]
    fn same_row_needs_same_hash_and_distinct_sentences() {
        let path = Path::new("dup-accept.tsv");
        let a = sha();
        let b = "f".repeat(64);
        let err =
            parse_accept(path, &format!("1\t{a}\t甲句\t依據\n1\t{b}\t乙句\t依據\n")).unwrap_err();
        assert!(err.to_string().contains("SHA-256"), "{err}");
        let err =
            parse_accept(path, &format!("1\t{a}\t甲句\t依據\n1\t{a}\t甲句\t依據\n")).unwrap_err();
        assert!(err.to_string().contains("重複"), "{err}");
    }

    #[test]
    fn load_reports_missing_file() {
        let path =
            std::env::temp_dir().join(format!("ht-eval-accept-missing-{}.tsv", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let err = load_accept(&path).unwrap_err();
        assert!(matches!(err, EvalError::Io { .. }), "{err}");
    }
}
