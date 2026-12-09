//! 跨語言詞（字母＋單位字）的資料表與解析器。
//!
//! 這一包只落地資料與解析，**不接引擎**：P11 的 Composite 才會用到
//! [`CrossTables`]。資料放在 `crates/jc-core/data/cross/`，由
//! [`CrossTables::from_embedded`] 以 `include_str!` 編進二進位。
//!
//! 兩張表：
//! - `letters.tsv`：26 個大寫字母 → 台灣唸字母的注音讀法（字母名第一聲，不標調）。
//! - `units.tsv`：單位字串 → 允許的前綴長度與例子。單位可以是 1–2 字，例如
//!   `罩杯`、`型腿`、`型環` 是多字單位，`型` 允許 1 或 2 個字母前綴。
//!
//! 大小寫：[`CrossTables::letter`] 查詢時接受 ASCII 小寫，會先轉成大寫再查；
//! 資料本身只收大寫。非 ASCII 字元原樣查。
//!
//! 多字單位：比對尾端後綴時一律取**最長**的單位（[`CrossTables::longest_unit_suffix`]），
//! 所以 `A罩杯` 會命中 `罩杯` 而不是單字 `罩`，`O型腿` 會命中 `型腿` 而不是 `腿`。
#![allow(dead_code)] // P11 Composite 才會使用；這一包先落地資料與解析器。

use std::collections::BTreeMap;

/// 內建的字母表（`crates/jc-core/data/cross/letters.tsv`）。
const EMBEDDED_LETTERS: &str = include_str!("../../data/cross/letters.tsv");

/// 內建的單位表（`crates/jc-core/data/cross/units.tsv`）。
const EMBEDDED_UNITS: &str = include_str!("../../data/cross/units.tsv");

/// 一個單位字串的規格：允許的前綴長度與例子。
///
/// 例：`型` 允許 1 或 2 個字母前綴（`O型`、`AB型`）；`罩杯` 只允許 1 個
/// （`A罩杯`）。`example` 只給人看，解析與比對都不讀它。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitSpec {
    /// 允許的前綴長度，只能是 1 或 2，可多值（排序後去重）。
    pub prefix_len: Vec<u8>,
    /// 例子（只供閱讀）。
    pub example: String,
}

impl UnitSpec {
    /// 是否允許 `n` 個字母的前綴。
    pub fn allows_prefix(&self, n: usize) -> bool {
        self.prefix_len.iter().any(|&p| usize::from(p) == n)
    }
}

/// 跨語言詞的兩張表：字母讀法與單位字串。
///
/// 由 [`CrossTables::parse`] 或 [`CrossTables::from_embedded`] 建立；建立後唯讀。
#[derive(Clone, Debug, Default)]
pub struct CrossTables {
    /// 大寫字母 → 注音讀法。
    letters: BTreeMap<char, String>,
    /// 單位字串 → 規格。
    units: BTreeMap<String, UnitSpec>,
    /// 單位字串的最大字元數（尾端後綴比對的上界）。
    max_unit_len: usize,
}

impl CrossTables {
    /// 解析兩份資料。`letters` 是 `letters.tsv` 內容，`units` 是 `units.tsv` 內容。
    ///
    /// `#` 開頭的行與空行略過。錯誤一律帶行號（見 [`CrossError::line`]）。
    pub fn parse(letters: &str, units: &str) -> Result<Self, CrossError> {
        let letters = parse_letters(letters)?;
        let units = parse_units(units)?;
        let max_unit_len = units.keys().map(|u| u.chars().count()).max().unwrap_or(0);
        Ok(Self {
            letters,
            units,
            max_unit_len,
        })
    }

    /// 用編進 crate 的資料建立兩張表。
    ///
    /// 內建資料是原始碼的一部分，且由測試驗證；解析失敗代表資料檔壞了，屬於
    /// 建置期錯誤，所以在這裡 panic 而不是回 `Result`。
    pub fn from_embedded() -> Self {
        Self::parse(EMBEDDED_LETTERS, EMBEDDED_UNITS)
            .expect("內建跨語言資料（crates/jc-core/data/cross/）格式必須正確")
    }

    /// 查字母讀法；ASCII 小寫會先轉成大寫。
    pub fn letter(&self, c: char) -> Option<&str> {
        self.letters
            .get(&c.to_ascii_uppercase())
            .map(String::as_str)
    }

    /// 查單位規格。
    pub fn unit(&self, s: &str) -> Option<&UnitSpec> {
        self.units.get(s)
    }

    /// 回傳 `s` 尾端最長的匹配單位（含單位字串本身與規格）。
    ///
    /// 由長到短比對，所以多字單位（`罩杯`、`型腿`、`型環`）優先於單字；沒有
    /// 任何單位是後綴時回 `None`。
    pub fn longest_unit_suffix<'a>(&self, s: &'a str) -> Option<(&'a str, &UnitSpec)> {
        let boundaries: Vec<usize> = s.char_indices().map(|(i, _)| i).collect();
        let total = boundaries.len();
        let limit = self.max_unit_len.min(total);
        for n in (1..=limit).rev() {
            let candidate = &s[boundaries[total - n]..];
            if let Some(spec) = self.units.get(candidate) {
                return Some((candidate, spec));
            }
        }
        None
    }
}

/// 跨語言資料解析失敗。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CrossError {
    /// 某一行不是預期的欄位數。
    #[error("{table} 第 {line} 行的欄位數不對（應為 {expected}）：{line_text:?}")]
    Format {
        /// 出錯的資料檔。
        table: &'static str,
        /// 行號，從 1 開始。
        line: usize,
        /// 預期的欄位格式。
        expected: &'static str,
        /// 原始內容。
        line_text: String,
    },
    /// `letters.tsv` 的字母不是單一 ASCII 字母。
    #[error("letters.tsv 第 {line} 行的字母不是單一 ASCII 字母：{value:?}")]
    Letter {
        /// 行號。
        line: usize,
        /// 原始內容。
        value: String,
    },
    /// `letters.tsv` 的字母重複。
    #[error("letters.tsv 第 {line} 行的字母重複：{letter:?}")]
    DuplicateLetter {
        /// 行號。
        line: usize,
        /// 重複的字母。
        letter: char,
    },
    /// `letters.tsv` 的讀音含非注音字元。
    #[error("letters.tsv 第 {line} 行的讀音含非注音字元：{reading:?}")]
    NonBopomofo {
        /// 行號。
        line: usize,
        /// 原始讀音。
        reading: String,
    },
    /// `units.tsv` 的單位字串長度不是 1–2 字。
    #[error("units.tsv 第 {line} 行的單位字串長度不是 1–2 字：{unit:?}")]
    UnitLength {
        /// 行號。
        line: usize,
        /// 原始單位字串。
        unit: String,
    },
    /// `units.tsv` 的前綴長度不是 1 或 2。
    #[error("units.tsv 第 {line} 行的前綴長度不是 1 或 2：{value:?}")]
    PrefixLen {
        /// 行號。
        line: usize,
        /// 原始前綴長度欄位。
        value: String,
    },
    /// `units.tsv` 的單位字串重複。
    #[error("units.tsv 第 {line} 行的單位字串重複：{unit:?}")]
    DuplicateUnit {
        /// 行號。
        line: usize,
        /// 重複的單位字串。
        unit: String,
    },
}

impl CrossError {
    /// 出錯的行號（從 1 開始）。
    pub fn line(&self) -> usize {
        match self {
            CrossError::Format { line, .. }
            | CrossError::Letter { line, .. }
            | CrossError::DuplicateLetter { line, .. }
            | CrossError::NonBopomofo { line, .. }
            | CrossError::UnitLength { line, .. }
            | CrossError::PrefixLen { line, .. }
            | CrossError::DuplicateUnit { line, .. } => *line,
        }
    }
}

/// 是否為注音符號（聲母或韻母，ㄅ..ㄩ）。
///
/// 不含聲調符號：字母名一律第一聲、資料不標調，讀音只由注音字母組成。
fn is_bopomofo(c: char) -> bool {
    ('\u{3105}'..='\u{3129}').contains(&c)
}

fn parse_letters(text: &str) -> Result<BTreeMap<char, String>, CrossError> {
    const TABLE: &str = "letters.tsv";
    let mut map = BTreeMap::new();
    for (index, raw) in text.split('\n').enumerate() {
        let line = index + 1;
        let text = raw.trim_end_matches('\r');
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = text.split('\t').collect();
        if fields.len() != 2 {
            return Err(CrossError::Format {
                table: TABLE,
                line,
                expected: "字母<TAB>注音讀法",
                line_text: text.to_string(),
            });
        }
        let letter_field = fields[0];
        let reading = fields[1];
        let mut chars = letter_field.chars();
        let letter = match (chars.next(), chars.next()) {
            (Some(c), None) if c.is_ascii_alphabetic() => c.to_ascii_uppercase(),
            _ => {
                return Err(CrossError::Letter {
                    line,
                    value: letter_field.to_string(),
                });
            }
        };
        if reading.is_empty() || !reading.chars().all(is_bopomofo) {
            return Err(CrossError::NonBopomofo {
                line,
                reading: reading.to_string(),
            });
        }
        if map.insert(letter, reading.to_string()).is_some() {
            return Err(CrossError::DuplicateLetter { line, letter });
        }
    }
    Ok(map)
}

fn parse_units(text: &str) -> Result<BTreeMap<String, UnitSpec>, CrossError> {
    const TABLE: &str = "units.tsv";
    let mut map = BTreeMap::new();
    for (index, raw) in text.split('\n').enumerate() {
        let line = index + 1;
        let text = raw.trim_end_matches('\r');
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = text.split('\t').collect();
        if fields.len() != 3 {
            return Err(CrossError::Format {
                table: TABLE,
                line,
                expected: "單位字串<TAB>允許前綴長度<TAB>例子",
                line_text: text.to_string(),
            });
        }
        let unit = fields[0];
        let prefix_field = fields[1];
        let example = fields[2];
        let unit_chars = unit.chars().count();
        if !(1..=2).contains(&unit_chars) {
            return Err(CrossError::UnitLength {
                line,
                unit: unit.to_string(),
            });
        }
        let mut prefix_len = Vec::new();
        for part in prefix_field.split(',') {
            let value: u8 = part.trim().parse().map_err(|_| CrossError::PrefixLen {
                line,
                value: prefix_field.to_string(),
            })?;
            if value != 1 && value != 2 {
                return Err(CrossError::PrefixLen {
                    line,
                    value: prefix_field.to_string(),
                });
            }
            prefix_len.push(value);
        }
        if prefix_len.is_empty() {
            return Err(CrossError::PrefixLen {
                line,
                value: prefix_field.to_string(),
            });
        }
        prefix_len.sort_unstable();
        prefix_len.dedup();
        let spec = UnitSpec {
            prefix_len,
            example: example.to_string(),
        };
        if map.insert(unit.to_string(), spec).is_some() {
            return Err(CrossError::DuplicateUnit {
                line,
                unit: unit.to_string(),
            });
        }
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNITS: [&str; 20] = [
        "恤", "片", "群", "肝", "光", "彈", "書", "錢", "咖", "型", "腿", "罩", "貨", "金", "歌",
        "字", "柱", "漫", "版", "環",
    ];

    #[test]
    fn embedded_has_all_26_letters() {
        let tables = CrossTables::from_embedded();
        let mut count = 0;
        for c in 'A'..='Z' {
            assert!(tables.letter(c).is_some(), "缺少字母 {c}");
            count += 1;
        }
        assert_eq!(count, 26, "字母表應有 26 個字母");
        // 抽查讀法，含一個非合法音節（X = ㄝㄎㄙ）。
        assert_eq!(tables.letter('A'), Some("ㄟ"));
        assert_eq!(tables.letter('T'), Some("ㄊㄧ"));
        assert_eq!(tables.letter('X'), Some("ㄝㄎㄙ"));
    }

    #[test]
    fn letter_lookup_accepts_ascii_lowercase() {
        let tables = CrossTables::from_embedded();
        assert_eq!(tables.letter('t'), tables.letter('T'));
        assert_eq!(tables.letter('t'), Some("ㄊㄧ"));
        // 非字母原樣查，查不到。
        assert!(tables.letter('1').is_none());
        assert!(tables.letter('中').is_none());
    }

    #[test]
    fn embedded_has_every_unit_including_multi_char() {
        let tables = CrossTables::from_embedded();
        for unit in UNITS {
            assert!(tables.unit(unit).is_some(), "缺少單位 {unit}");
        }
        for unit in ["罩杯", "型腿", "型環"] {
            assert!(tables.unit(unit).is_some(), "缺少多字單位 {unit}");
        }
        // 型允許 1、2 個字母前綴；罩杯只允許 1。
        let shape = tables.unit("型").expect("型");
        assert!(shape.allows_prefix(1) && shape.allows_prefix(2));
        assert!(!shape.allows_prefix(3));
        assert!(tables.unit("罩杯").expect("罩杯").allows_prefix(1));
    }

    #[test]
    fn longest_unit_suffix_matches_tail() {
        let tables = CrossTables::from_embedded();

        let (unit, spec) = tables.longest_unit_suffix("T恤").expect("T恤");
        assert_eq!(unit, "恤");
        assert!(spec.allows_prefix(1));

        let (unit, spec) = tables.longest_unit_suffix("AB型").expect("AB型");
        assert_eq!(unit, "型");
        assert!(spec.allows_prefix(2));

        let (unit, spec) = tables.longest_unit_suffix("A罩杯").expect("A罩杯");
        assert_eq!(unit, "罩杯");
        assert!(spec.allows_prefix(1));
    }

    #[test]
    fn longest_unit_suffix_prefers_longer_unit() {
        let tables = CrossTables::from_embedded();
        // 型腿 比 腿 長、型環 比 環 長：最長後綴要勝出。
        assert_eq!(
            tables.longest_unit_suffix("O型腿").expect("O型腿").0,
            "型腿"
        );
        assert_eq!(
            tables.longest_unit_suffix("O型環").expect("O型環").0,
            "型環"
        );
        // 尾端沒有任何單位時回 None。
        assert!(tables.longest_unit_suffix("ABC").is_none());
        assert!(tables.longest_unit_suffix("").is_none());
    }

    #[test]
    fn parse_skips_comment_and_blank_lines() {
        let tables = CrossTables::parse("# 註解\n\nA\tㄟ\n", "# 註解\n恤\t1\tT恤\n").expect("解析");
        assert_eq!(tables.letter('a'), Some("ㄟ"));
        assert!(tables.unit("恤").is_some());
    }

    #[test]
    fn parse_reports_line_for_bad_field_count() {
        // 第 2 行只有一欄。
        let letters = "A\tㄟ\nB\nC\tㄒㄧ\n";
        let err = CrossTables::parse(letters, "恤\t1\tT恤\n").unwrap_err();
        assert_eq!(err.line(), 2);
        assert!(matches!(
            err,
            CrossError::Format {
                table: "letters.tsv",
                line: 2,
                ..
            }
        ));

        // units 第 2 行只有兩欄。
        let units = "恤\t1\tT恤\n片\t1\n";
        let err = CrossTables::parse("A\tㄟ\n", units).unwrap_err();
        assert_eq!(err.line(), 2);
        assert!(matches!(
            err,
            CrossError::Format {
                table: "units.tsv",
                line: 2,
                ..
            }
        ));
    }

    #[test]
    fn parse_reports_line_for_non_bopomofo_reading() {
        let letters = "A\tㄟ\nB\tabc\n";
        let err = CrossTables::parse(letters, "恤\t1\tT恤\n").unwrap_err();
        assert_eq!(err.line(), 2);
        assert!(matches!(err, CrossError::NonBopomofo { line: 2, .. }));
    }

    #[test]
    fn parse_reports_line_for_duplicate_letter() {
        let letters = "A\tㄟ\nA\tㄒㄧ\n";
        let err = CrossTables::parse(letters, "恤\t1\tT恤\n").unwrap_err();
        assert_eq!(err.line(), 2);
        assert!(matches!(
            err,
            CrossError::DuplicateLetter {
                line: 2,
                letter: 'A'
            }
        ));
    }

    #[test]
    fn parse_reports_line_for_bad_prefix_length() {
        let units = "恤\t1\tT恤\n片\t3\tA片\n";
        let err = CrossTables::parse("A\tㄟ\n", units).unwrap_err();
        assert_eq!(err.line(), 2);
        assert!(matches!(err, CrossError::PrefixLen { line: 2, .. }));

        // 非數字也是同一個錯誤。
        let units = "恤\tx\tT恤\n";
        let err = CrossTables::parse("A\tㄟ\n", units).unwrap_err();
        assert!(matches!(err, CrossError::PrefixLen { line: 1, .. }));
    }

    #[test]
    fn parse_reports_line_for_oversized_unit() {
        // 3 字單位不合規則。
        let units = "恤\t1\tT恤\n罩杯杯\t1\tA罩杯杯\n";
        let err = CrossTables::parse("A\tㄟ\n", units).unwrap_err();
        assert_eq!(err.line(), 2);
        assert!(matches!(err, CrossError::UnitLength { line: 2, .. }));
    }
}
