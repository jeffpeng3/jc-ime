//! BopoMola 評測集的轉檔：把「前文|句子[|讀音]」與「一行一句」轉成 [`EvalCase`]。
//!
//! BopoMola（本機參考克隆 `/mnt/work/jc/ref/bopomola/eval`，HEAD `b310201`；
//! 位於 repo 外，不進版控）的評測集用兩類
//! 格式：
//!
//! * 管線格式 `前文|句子[|讀音]`：`dev/` 五檔、`sw/`、`probe/s2r-probe.txt`，以及
//!   產生讀音後的 `trap`／`daily`／`moedict`。`#` 與空行略過；前文可空。
//! * 一行一句：`moedict.txt` 原始檔（無前文、無讀音）。
//!
//! 讀音是注音字串（音節以空白分隔）。本模組只解析格式與欄位，**不驗證音節**：
//! `ht-eval` 不依賴 `ht-core`，音節合法性由 `ht-cli` 用 `ht-core` 的 `Syllable`
//! 驗證（見 `ht-cli` 的 `bopomola` 模組）。
//!
//! 硬性限制（見 `scripts/eval/README.md`）：
//! * `trap`／`daily`／`moedict` 沒有讀音欄，讀音由 `scripts/eval/bopomola-readings.py`
//!   用 BopoMola 的 `to_syllables`（小麥注音詞庫，MIT）產生到本機快取；本模組讀
//!   產生後的檔，不讀原始無讀音檔。
//! * 同義寫法判準：`variants.tsv`（CC BY-ND）只在本機、不進版控；評分器預設
//!   套 [`crate::Lenient`]（單字對照＋異體字表最長匹配），`--exact` 可回到
//!   精確比對。

use std::path::Path;

use crate::error::{EvalError, Result};
use crate::metrics::EvalCase;

/// BopoMola 評測集的一列。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BopomolaRow {
    /// 列識別碼（例如 `trap/3`、`moedict/42`）。
    pub id: String,
    /// 前文；可空。
    pub context: String,
    /// 要打的句子（正解）。
    pub sentence: String,
    /// 注音讀音（音節以空白分隔）；`None` 表示這個來源檔沒有讀音欄。
    pub reading: Option<String>,
    /// 逐列可接受答案（判準 L3）；預設空，由 `ht-cli bench --accept` 填入。
    pub accept: Vec<String>,
}

impl BopomolaRow {
    /// 解析管線格式 `前文|句子[|讀音]`；`#` 與空行回傳 `None`。
    ///
    /// 兩欄是「前文|句子」；三欄是「前文|句子|讀音」。少於兩欄視為壞列。
    pub fn parse_pipe(line: &str) -> Option<Self> {
        Self::split_fields(line).map(|(context, sentence, reading)| Self {
            id: String::new(),
            context,
            sentence,
            reading,
            accept: Vec::new(),
        })
    }

    /// 解析一行一句（無 `|`）；`#` 與空行回傳 `None`。前文固定空、讀音固定 `None`。
    pub fn parse_plain(line: &str) -> Option<Self> {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return None;
        }
        Some(Self {
            id: String::new(),
            context: String::new(),
            sentence: trimmed.to_string(),
            reading: None,
            accept: Vec::new(),
        })
    }

    /// 解析學習回歸題庫的一列（Tab 分隔 `group`、`kind`、`sentence`、`same_ctx`、
    /// `reading`）。只取 `sentence`（正解）與 `reading`（輸入讀音）；`#` 註解與
    /// `group` 檔頭列回傳 `None`。少於 5 欄或讀音／句子空白視為壞列。
    pub fn parse_learn(line: &str) -> Option<Self> {
        let trimmed = line.trim_end();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return None;
        }
        let parts: Vec<&str> = trimmed.split('\t').collect();
        // 檔頭列的第一欄是 `group`。
        if parts.first().map(|s| *s == "group").unwrap_or(false) {
            return None;
        }
        // 至少要有 5 欄（group、kind、sentence、same_ctx、reading）。
        if parts.len() < 5 {
            return None;
        }
        let sentence = parts[2].trim();
        let reading = parts[4].trim();
        if sentence.is_empty() || reading.is_empty() {
            return None;
        }
        Some(Self {
            id: String::new(),
            context: String::new(),
            sentence: sentence.to_string(),
            reading: Some(reading.to_string()),
            accept: Vec::new(),
        })
    }

    /// 切出（前文、句子、讀音）；讀音欄可選。壞列回傳 `None`。
    fn split_fields(line: &str) -> Option<(String, String, Option<String>)> {
        let trimmed = line.trim_end();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return None;
        }
        let mut parts = trimmed.split('|');
        let context = parts.next()?.to_string();
        let sentence = parts.next()?.to_string();
        let reading = parts
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        // 多於三欄視為壞列（BopoMola 的列最多三欄）。
        if parts.next().is_some() {
            return None;
        }
        Some((context, sentence, reading))
    }

    /// 給定集名前綴與 1 起算的列號，補上識別碼。
    pub fn with_id(mut self, set: &str, index: usize) -> Self {
        self.id = format!("{set}/{}", index + 1);
        self
    }

    /// 轉成通用評測題目。讀音 `None` 的列無法評分，由呼叫端補讀音或跳過。
    pub fn to_eval_case(&self) -> Option<EvalCase> {
        let reading = self.reading.as_deref()?;
        Some(
            EvalCase::new(self.id.clone(), reading, self.sentence.clone())
                .with_accept(self.accept.clone()),
        )
    }
}

/// 讀取管線格式 `前文|句子[|讀音]` 的題庫，回傳已補識別碼的列。
///
/// `set` 是識別碼前綴（例如 `dev/user-reported`）。
pub fn load_pipe(path: &Path, set: &str) -> Result<Vec<BopomolaRow>> {
    Ok(load_pipe_with_lines(path, set)?
        .into_iter()
        .map(|(row, _)| row)
        .collect())
}

/// 讀取管線格式題庫，同時回傳每一列的原文（不含換行）。
///
/// 回傳的 `(row, line)` 順序與 [`load_pipe`] 完全相同；`line` 是列在檔案裡的
/// 原文，用來核對可接受答案檔記的列 SHA-256。
pub fn load_pipe_with_lines(path: &Path, set: &str) -> Result<Vec<(BopomolaRow, String)>> {
    let raw = crate::error::read_bytes(path)?;
    let text = std::str::from_utf8(&raw)
        .map_err(|source| EvalError::invalid(path, format!("UTF-8 解碼失敗：{source}")))?;
    let mut rows = Vec::new();
    for line in text.lines() {
        if let Some(mut row) = BopomolaRow::parse_pipe(line) {
            row = row.with_id(set, rows.len());
            rows.push((row, line.to_string()));
        }
    }
    Ok(rows)
}

/// 讀取「一行一句」格式的題庫，回傳已補識別碼的列。
///
/// `set` 是識別碼前綴（例如 `moedict`）。
pub fn load_plain(path: &Path, set: &str) -> Result<Vec<BopomolaRow>> {
    let raw = crate::error::read_bytes(path)?;
    let text = std::str::from_utf8(&raw)
        .map_err(|source| EvalError::invalid(path, format!("UTF-8 解碼失敗：{source}")))?;
    let mut rows = Vec::new();
    for line in text.lines() {
        if let Some(mut row) = BopomolaRow::parse_plain(line) {
            row = row.with_id(set, rows.len());
            rows.push(row);
        }
    }
    Ok(rows)
}

/// 讀取學習回歸題庫 `learn/cases.tsv`（Tab 分隔 5 欄），回傳已補識別碼的列。
///
/// 欄位為 `group`、`kind`、`sentence`、`same_ctx`、`reading`。只取
/// `reading`（輸入讀音，第 5 欄）與 `sentence`（正解，第 3 欄）；`group`／
/// `kind`／`same_ctx` 是 BopoMola 學習模擬的分類欄，baseline 只做
/// 讀音→句子比對，不重現學習模擬（見 `scripts/eval/README.md` 的已知限制）。
/// `#` 註解與 `group` 檔頭列略過。
pub fn load_learn(path: &Path, set: &str) -> Result<Vec<BopomolaRow>> {
    let raw = crate::error::read_bytes(path)?;
    let text = std::str::from_utf8(&raw)
        .map_err(|source| EvalError::invalid(path, format!("UTF-8 解碼失敗：{source}")))?;
    let mut rows = Vec::new();
    for line in text.lines() {
        if let Some(mut row) = BopomolaRow::parse_learn(line) {
            row = row.with_id(set, rows.len());
            rows.push(row);
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_two_columns_has_no_reading() {
        let row = BopomolaRow::parse_pipe("|輸入法常常選錯字").unwrap();
        assert_eq!(row.context, "");
        assert_eq!(row.sentence, "輸入法常常選錯字");
        assert_eq!(row.reading, None);
    }

    #[test]
    fn pipe_three_columns_has_reading() {
        let row = BopomolaRow::parse_pipe("|句子|ㄘㄨˋ ㄍㄞˇ").unwrap();
        assert_eq!(row.context, "");
        assert_eq!(row.sentence, "句子");
        assert_eq!(row.reading.as_deref(), Some("ㄘㄨˋ ㄍㄞˇ"));
    }

    #[test]
    fn pipe_with_context() {
        let row = BopomolaRow::parse_pipe("他每天都加班|常常到半夜才回家").unwrap();
        assert_eq!(row.context, "他每天都加班");
        assert_eq!(row.sentence, "常常到半夜才回家");
    }

    #[test]
    fn pipe_skips_comments_and_blank() {
        assert!(BopomolaRow::parse_pipe("# 註解").is_none());
        assert!(BopomolaRow::parse_pipe("").is_none());
        assert!(BopomolaRow::parse_pipe("   ").is_none());
    }

    #[test]
    fn pipe_rejects_too_many_columns() {
        assert!(BopomolaRow::parse_pipe("a|b|c|d").is_none());
    }

    #[test]
    fn plain_one_sentence_per_line() {
        let row = BopomolaRow::parse_plain("必須收押禁見").unwrap();
        assert_eq!(row.context, "");
        assert_eq!(row.sentence, "必須收押禁見");
        assert_eq!(row.reading, None);
        assert!(BopomolaRow::parse_plain("# 註解").is_none());
    }

    #[test]
    fn to_eval_case_needs_reading() {
        let mut row = BopomolaRow::parse_pipe("|句子").unwrap();
        assert!(row.to_eval_case().is_none());
        row.reading = Some("ㄐㄨˋ".to_string());
        let case = row.to_eval_case().unwrap();
        assert_eq!(case.reading, "ㄐㄨˋ");
        assert_eq!(case.reference, "句子");
    }

    #[test]
    fn learn_parses_reading_and_sentence() {
        // group、kind、sentence、same_ctx、reading
        let row =
            BopomolaRow::parse_learn("一體/液體\tteach\t經過液體\t\tㄐㄧㄥ ㄍㄨㄛˋ ㄌㄧˋ ㄊㄧˇ")
                .unwrap();
        assert_eq!(row.sentence, "經過液體");
        assert_eq!(row.reading.as_deref(), Some("ㄐㄧㄥ ㄍㄨㄛˋ ㄌㄧˋ ㄊㄧˇ"));
        assert_eq!(row.context, "");
    }

    #[test]
    fn learn_skips_header_and_comments() {
        assert!(BopomolaRow::parse_learn("group\tkind\tsentence\tsame_ctx\treading").is_none());
        assert!(BopomolaRow::parse_learn("# 註解").is_none());
        assert!(BopomolaRow::parse_learn("").is_none());
    }

    #[test]
    fn learn_rejects_missing_fields() {
        // 少於 5 欄。
        assert!(BopomolaRow::parse_learn("a\tb\tc").is_none());
        // 讀音空白。
        assert!(BopomolaRow::parse_learn("g\tkind\t句子\t\t").is_none());
        // 句子空白。
        assert!(BopomolaRow::parse_learn("g\tkind\t\t\tㄐㄨˋ").is_none());
    }
}
