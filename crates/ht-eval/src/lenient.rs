//! 寬鬆對照（lenient）：單字對照＋異體字表最長匹配。
//!
//! 規則照 BopoMola `docs/spec/evaluation.md` §1.3：候選與正解各自先套單字
//! 對照，再套異體字表（每行 `異體<TAB>標準形`，由左至右最長匹配），兩邊
//! 相等就算對。
//!
//! 異體字表由 BopoMola 的 `tools/build_variants.py` 產生（CC BY-ND 3.0 TW），
//! **只在本機、不進版控**；預設路徑是
//! `<shared_root>/ref/bopomola/eval/variants.tsv`，可用 `HT_VARIANTS` 覆寫
//! （由呼叫端解析，見 `ht-cli` 的 `bopomola`）。載入端不做任何轉換：壞行、
//! 重複鍵、空的異體或標準形都是錯誤。

use std::collections::HashMap;
use std::path::Path;

use crate::error::{EvalError, Result};

/// 單字對照（S0）：寬鬆對照的第一步。
const CHAR_FROM: &str = "她妳它牠嘗周臺裏";
/// 單字對照的目標字，與 [`CHAR_FROM`] 逐字對齊。
const CHAR_TO: &str = "他你他他嚐週台裡";

/// 套用單字對照；表外的字原樣保留。
pub fn char_map(text: &str) -> String {
    text.chars()
        .map(|c| {
            CHAR_FROM
                .chars()
                .position(|from| from == c)
                .map_or(c, |index| CHAR_TO.chars().nth(index).unwrap_or(c))
        })
        .collect()
}

/// 異體字表與套用邏輯。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lenient {
    /// 異體→標準形。
    table: HashMap<String, String>,
    /// 表裡最長的異體字串長度（以 Unicode 純量值計）。
    longest: usize,
}

impl Lenient {
    /// 空表：只套單字對照。
    pub fn new() -> Self {
        Self::default()
    }

    /// 解析異體字表；`#` 開頭是註解。壞行、重複鍵、空欄都帶行號報錯。
    pub fn parse(path: &Path, text: &str) -> Result<Self> {
        let mut table = HashMap::new();
        for (index, line) in text.lines().enumerate() {
            if line.starts_with('#') {
                continue;
            }
            let bad = || {
                EvalError::invalid(
                    path,
                    format!(
                        "variants 第 {} 行不是 `異體<TAB>標準形`（空欄或重複鍵）",
                        index + 1
                    ),
                )
            };
            let mut fields = line.split('\t');
            let (Some(variant), Some(canonical), None) =
                (fields.next(), fields.next(), fields.next())
            else {
                return Err(bad());
            };
            if variant.is_empty() || canonical.is_empty() {
                return Err(bad());
            }
            if table
                .insert(variant.to_string(), canonical.to_string())
                .is_some()
            {
                return Err(bad());
            }
        }
        let longest = table
            .keys()
            .map(|key| key.chars().count())
            .max()
            .unwrap_or(0);
        Ok(Self { table, longest })
    }

    /// 讀檔並解析；讀不到檔案是錯誤。
    pub fn load(path: &Path) -> Result<Self> {
        let raw = crate::error::read_bytes(path)?;
        let text = std::str::from_utf8(&raw).map_err(|source| {
            EvalError::invalid(path, format!("variants 表不是 UTF-8：{source}"))
        })?;
        Self::parse(path, text)
    }

    /// 套用寬鬆對照：先單字對照，再由左至右最長匹配異體字表。
    pub fn apply(&self, text: &str) -> String {
        let chars: Vec<char> = char_map(text).chars().collect();
        let mut out = String::with_capacity(text.len());
        let mut index = 0;
        while index < chars.len() {
            let limit = self.longest.min(chars.len() - index);
            let mut matched = None;
            for width in (1..=limit).rev() {
                let key: String = chars[index..index + width].iter().collect();
                if let Some(canonical) = self.table.get(&key) {
                    matched = Some((width, canonical));
                    break;
                }
            }
            match matched {
                Some((width, canonical)) => {
                    out.push_str(canonical);
                    index += width;
                }
                None => {
                    out.push(chars[index]);
                    index += 1;
                }
            }
        }
        out
    }

    /// 兩邊各套一次寬鬆對照再比。
    pub fn matches(&self, candidate: &str, reference: &str) -> bool {
        self.apply(candidate) == self.apply(reference)
    }

    /// 表裡有幾組異體對。
    pub fn len(&self) -> usize {
        self.table.len()
    }

    /// 表是否是空的。
    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(text: &str) -> Lenient {
        Lenient::parse(Path::new("variants-test.tsv"), text).unwrap()
    }

    #[test]
    fn char_map_maps_the_s0_table() {
        assert_eq!(char_map("她妳它牠嘗周臺裏"), "他你他他嚐週台裡");
        assert_eq!(char_map("他的"), "他的");
        assert_eq!(char_map(""), "");
    }

    #[test]
    fn empty_table_only_applies_char_map() {
        let lenient = table("# 只有註解\n");
        assert!(lenient.is_empty());
        assert_eq!(lenient.apply("臺裏"), "台裡");
        assert_eq!(lenient.apply(""), "");
    }

    #[test]
    fn longest_match_wins() {
        // 同時有 甲→一 與 甲乙→二：輸入 甲乙 取較長的 二。
        let lenient = table("甲\t一\n甲乙\t二\n");
        assert_eq!(lenient.apply("甲乙"), "二");
        assert_eq!(lenient.apply("甲丙"), "一丙");
        assert_eq!(lenient.len(), 2);
    }

    #[test]
    fn char_map_runs_before_the_table() {
        // 表只認得「台甲」；輸入「臺甲」要先經單字對照才匹配得到。
        let lenient = table("台甲\t乙丙\n");
        assert_eq!(lenient.apply("臺甲"), "乙丙");
        assert_eq!(char_map("臺甲"), "台甲");
    }

    #[test]
    fn unmatched_text_is_unchanged() {
        let lenient = table("甲乙\t丙丁\n");
        assert_eq!(lenient.apply("戊己"), "戊己");
        assert_eq!(lenient.apply("甲"), "甲");
    }

    #[test]
    fn matches_applies_both_sides() {
        let lenient = table("甲乙\t丙丁\n");
        assert!(lenient.matches("她甲乙", "他丙丁"));
        assert!(!lenient.matches("她甲乙", "他丙戊"));
    }

    #[test]
    fn comments_are_skipped() {
        let lenient = table("# 說明\n# 更多說明\n甲\t乙\n");
        assert_eq!(lenient.apply("甲"), "乙");
    }

    #[test]
    fn bad_lines_name_the_line_number() {
        let path = Path::new("bad.tsv");
        // 只有一欄。
        let err = Lenient::parse(path, "# h\n甲乙\n").unwrap_err();
        assert!(err.to_string().contains("第 2 行"), "{err}");
        // 三欄。
        let err = Lenient::parse(path, "甲乙\t丙\t丁\n").unwrap_err();
        assert!(err.to_string().contains("第 1 行"), "{err}");
        // 重複鍵。
        let err = Lenient::parse(path, "甲乙\t丙丁\n甲乙\t戊己\n").unwrap_err();
        assert!(err.to_string().contains("第 2 行"), "{err}");
        // 空欄。
        let err = Lenient::parse(path, "\t丙丁\n").unwrap_err();
        assert!(err.to_string().contains("第 1 行"), "{err}");
        let err = Lenient::parse(path, "甲乙\t\n").unwrap_err();
        assert!(err.to_string().contains("第 1 行"), "{err}");
        // 空行不是合法資料列。
        let err = Lenient::parse(path, "\n").unwrap_err();
        assert!(err.to_string().contains("第 1 行"), "{err}");
    }

    #[test]
    fn load_reports_missing_file() {
        let path = std::env::temp_dir().join(format!(
            "ht-eval-lenient-missing-{}.tsv",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let err = Lenient::load(&path).unwrap_err();
        assert!(matches!(err, EvalError::Io { .. }), "{err}");
        assert!(err.to_string().contains("讀取失敗"), "{err}");
    }

    #[test]
    fn load_reads_the_file() {
        let path =
            std::env::temp_dir().join(format!("ht-eval-lenient-table-{}.tsv", std::process::id()));
        std::fs::write(&path, "# h\n她妳\t他你\n").unwrap();
        let lenient = Lenient::load(&path).unwrap();
        assert_eq!(lenient.apply("她妳"), "他你");
        std::fs::remove_file(&path).unwrap();
    }
}
