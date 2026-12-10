//! 跨語言詞（字母＋單位字）的資料表、解析器與邊界候選產生。
//!
//! 跨語言複合候選走這一包：
//! - [`CrossTables`]：`crates/ht-core/data/cross/` 的兩張表，由
//!   [`CrossTables::from_embedded`] 以 `include_str!` 編進二進位。
//! - [`CrossBoundary`]／[`composite_candidates`]：「大寫字母字面＋尾巴已
//!   完成的注音音節」邊界的偵測與複合候選產生。偵測只看按鍵形狀；音節是
//!   否完成、解出什麼字由呼叫端用注音引擎判斷（不改三引擎內部解碼）。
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

use std::collections::BTreeMap;
use std::sync::OnceLock;

use crate::candidate::{Candidate, CandidateSource, LanguageId, LearningHint};
use crate::zh::keyboard::Keyboard;

/// 內建的字母表（`crates/ht-core/data/cross/letters.tsv`）。
const EMBEDDED_LETTERS: &str = include_str!("../../data/cross/letters.tsv");

/// 內建的單位表（`crates/ht-core/data/cross/units.tsv`）。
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
            .expect("內建跨語言資料（crates/ht-core/data/cross/）格式必須正確")
    }

    /// 查字母讀法；ASCII 小寫會先轉成大寫。
    pub fn letter(&self, c: char) -> Option<&str> {
        self.letters
            .get(&c.to_ascii_uppercase())
            .map(String::as_str)
    }

    /// 查單位規格。
    #[allow(dead_code)] // 公開查詢保留給呼叫端；目前只有測試直接使用。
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

/// 內建兩張表的共用實例：邊界候選只在字母邊界狀態計算，解析一次就夠。
pub fn embedded() -> &'static CrossTables {
    static TABLES: OnceLock<CrossTables> = OnceLock::new();
    TABLES.get_or_init(CrossTables::from_embedded)
}

/// 複合候選的 δ 加權：`cost = 該邊界最佳單字候選 + 這個值`。
///
/// 比注音單字候選之間的正常成本差距大，複合候選不搶同一邊界的第一名；
/// 學習折抵（[`LearningHint::rank`] 的 lift＋[`LearningHint::boost_lift`]）
/// 可以折回，學過的詞面（例如 `T恤`）成本會降回來。
pub const COMPOSITE_COST_DELTA: i32 = 2000;

/// 一個偵測到的跨語言邊界：大寫字母字面＋尾巴已完成的注音音節。
///
/// 例：`Shift+T + ㄒㄩˋ` 的按鍵流 `Tvm4` 是 `letters="T"`＋
/// `syllable_keys="vm4"`。音節是否「已完成」不由這裡判斷：本型別只看
/// 按鍵形狀，呼叫端用注音引擎還原讀音、解不出候選就不是完成的音節。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrossBoundary {
    /// 字母字面：1–2 個大寫 ASCII 字母，如 `T`、`AB`。
    pub letters: String,
    /// 注音音節的原始按鍵（按鍵流尾巴的注音符號鍵 run），如 `vm4`、`5l41o `。
    pub syllable_keys: String,
}

impl CrossBoundary {
    /// 從按鍵流偵測邊界：尾巴是注音符號鍵 run、前面是 1–2 個大寫字母。
    ///
    /// 只看按鍵形狀，不查詞典：`typed` 結尾必須是注音符號鍵（`keyboard`
    /// 查得到符號），再往前是 1–2 個大寫 ASCII 字母；其他形狀（小寫英文接
    /// 注音、純注音、三個以上字母）都回 `None`，維持原本的混打路徑。
    pub fn detect(typed: &str, keyboard: Keyboard) -> Option<Self> {
        if typed.is_empty() {
            return None;
        }
        // 尾巴 run：從尾端往左，最長的注音符號鍵後綴。
        let mut start = typed.len();
        for (at, ch) in typed.char_indices().rev() {
            if keyboard.symbol(ch).is_some() {
                start = at;
            } else {
                break;
            }
        }
        if start == typed.len() {
            // 結尾不是注音符號鍵：沒有注音尾巴。
            return None;
        }
        let letters = &typed[..start];
        let count = letters.chars().count();
        if !(1..=2).contains(&count) {
            return None;
        }
        if !letters.chars().all(|ch| ch.is_ascii_uppercase()) {
            return None;
        }
        Some(Self {
            letters: letters.to_string(),
            syllable_keys: typed[start..].to_string(),
        })
    }

    /// 字母的注音讀音：每個字母查 [`CrossTables::letter`] 串起來。
    ///
    /// `T` → `ㄊㄧ`；`AB` → `ㄟㄅㄧ`。查不到的字母跳過（資料只收大寫，
    /// [`CrossBoundary::detect`] 已保證是大寫字母，正常不會發生）。
    pub fn letter_reading(&self, tables: &CrossTables) -> String {
        self.letters
            .chars()
            .filter_map(|ch| tables.letter(ch))
            .collect()
    }
}

/// 產生邊界複合候選：字母＋注音解出的單位字詞。
///
/// `decoded` 是注音引擎對 [`CrossBoundary::syllable_keys`] 解出的候選
/// （順序即引擎順序）。對每個詞典詞面用 [`CrossTables::longest_unit_suffix`]
/// 做尾端比對：解出「恤」或「襯恤」都能接，只要尾端單位允許的字母前綴長度
/// 符合 [`CrossBoundary::letters`] 的字母數（`罩杯` 只允許 1，`型` 允許 1、2）。
///
/// 每筆複合候選：
/// - `surface` = 字母＋詞面（`T`＋`恤` → `T恤`）；
/// - `reading` = 字母讀音＋該詞的讀音（`ㄊㄧ`＋`ㄒㄩˋ` → `ㄊㄧㄒㄩˋ`）；
/// - `keys` = 字母的原按鍵＋音節按鍵（`T`＋`vm4` → `Tvm4`）；
/// - `cost` = 該邊界最佳單字候選（詞典候選的最小 cost）＋
///   [`COMPOSITE_COST_DELTA`]，再折抵 [`LearningHint::rank`] 的 lift 與
///   [`LearningHint::boost_lift`]；
/// - `source` 用既有的 [`CandidateSource::Lexicon`]，不新增 variant。
///
/// `span`／`start` 不在這裡填：呼叫端（混打候選組裝）重建後由統一的
/// `stamp_candidate_ranges` 蓋成整段。沒有單位字尾的詞面不產生候選，
/// 全部不匹配時回空清單——呼叫端據此維持原本行為。
pub fn composite_candidates(
    boundary: &CrossBoundary,
    decoded: &[Candidate],
    hint: &LearningHint,
) -> Vec<Candidate> {
    let tables = embedded();
    let prefix_len = boundary.letters.chars().count();
    // 該邊界最佳單字候選：詞典候選的最小 cost；沒有詞典候選時不產生複合。
    let Some(best) = decoded
        .iter()
        .filter(|candidate| candidate.source == CandidateSource::Lexicon)
        .map(|candidate| candidate.cost)
        .min()
    else {
        return Vec::new();
    };
    let base = best.saturating_add(COMPOSITE_COST_DELTA);
    let letter_reading = boundary.letter_reading(tables);
    let mut out: Vec<Candidate> = Vec::new();
    for candidate in decoded {
        if candidate.source != CandidateSource::Lexicon {
            continue;
        }
        let Some((_unit, spec)) = tables.longest_unit_suffix(&candidate.surface) else {
            continue;
        };
        if !spec.allows_prefix(prefix_len) {
            continue;
        }
        let surface = format!("{}{}", boundary.letters, candidate.surface);
        if out.iter().any(|kept| kept.surface == surface) {
            continue;
        }
        let reading = format!("{letter_reading}{}", candidate.reading);
        let keys = format!("{}{}", boundary.letters, boundary.syllable_keys);
        let rank = hint.rank(&surface, &reading);
        let cost = base
            .saturating_sub(rank.lift)
            .saturating_sub(hint.boost_lift(&surface, &reading));
        out.push(
            Candidate::new(surface, reading, cost, CandidateSource::Lexicon)
                .with_keys(keys)
                .with_language(LanguageId::Zh),
        );
    }
    // 複合候選之間依成本排序；位置由呼叫端接在邊界候選後面，不搶第一名。
    out.sort_by_key(|candidate| candidate.cost);
    out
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
    #[allow(dead_code)] // 公開查詢保留給呼叫端；目前只有測試直接使用。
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
    use crate::candidate::{BoostKey, BoostKind};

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

    // ------------------------------------------------------------------
    // 邊界偵測（CrossBoundary::detect）
    // ------------------------------------------------------------------

    fn keyboard() -> Keyboard {
        Keyboard::standard()
    }

    #[test]
    fn detect_finds_uppercase_letter_plus_zhuyin_tail() {
        let cases = [
            ("Tvm4", "T", "vm4"),
            ("Aqu04", "A", "qu04"),
            ("A5l41o ", "A", "5l41o "),
            ("Ovu/6", "O", "vu/6"),
            ("ABvu/6", "AB", "vu/6"),
        ];
        for (typed, letters, syllable_keys) in cases {
            let boundary = CrossBoundary::detect(typed, keyboard())
                .unwrap_or_else(|| panic!("{typed:?} 應該偵測到邊界"));
            assert_eq!(boundary.letters, letters, "{typed:?}");
            assert_eq!(boundary.syllable_keys, syllable_keys, "{typed:?}");
        }
    }

    #[test]
    fn detect_rejects_non_boundary_shapes() {
        // 純注音（沒有字母前綴）、小寫英文接注音、三個字母、結尾非注音符號鍵、
        // 空字串：都不是跨語言邊界。
        // 注意：`T4x`、`T4 ` 這種按鍵形狀是邊界（字母＋注音符號鍵尾巴），
        // 音節解不解得出來由呼叫端用引擎判斷，不在 detect 責任裡。
        for typed in [
            "ji3su3", "helloji3", "su3", "vm4", "ABCvu/6", "T", "Tvm4!", "AB", "", "tv m",
        ] {
            assert!(
                CrossBoundary::detect(typed, keyboard()).is_none(),
                "{typed:?} 不應該偵測到邊界"
            );
        }
    }

    #[test]
    fn letter_reading_concatenates_letters() {
        let boundary = CrossBoundary {
            letters: "T".to_string(),
            syllable_keys: "vm4".to_string(),
        };
        assert_eq!(boundary.letter_reading(embedded()), "ㄊㄧ");
        let boundary = CrossBoundary {
            letters: "AB".to_string(),
            syllable_keys: "vu/6".to_string(),
        };
        assert_eq!(boundary.letter_reading(embedded()), "ㄟㄅㄧ");
    }

    // ------------------------------------------------------------------
    // 邊界候選產生（composite_candidates）
    // ------------------------------------------------------------------

    fn decoded(surface: &str, reading: &str, cost: i32) -> Candidate {
        Candidate::new(surface, reading, cost, CandidateSource::Lexicon)
    }

    #[test]
    fn composite_uses_longest_unit_suffix_and_delta() {
        let boundary = CrossBoundary {
            letters: "T".to_string(),
            syllable_keys: "vm4".to_string(),
        };
        // ㄒㄩˋ 的解碼候選：最佳單字 續 10888；恤 13284 尾端是單位字。
        let candidates = [
            decoded("續", "ㄒㄩˋ", 10888),
            decoded("旭", "ㄒㄩˋ", 11679),
            decoded("恤", "ㄒㄩˋ", 13284),
        ];
        let out = composite_candidates(&boundary, &candidates, &LearningHint::none());
        assert_eq!(out.len(), 1, "只有 恤 尾端是單位字：{out:?}");
        let candidate = &out[0];
        assert_eq!(candidate.surface, "T恤");
        assert_eq!(
            candidate.reading, "ㄊㄧㄒㄩˋ",
            "reading = 字母讀音＋音節讀音"
        );
        assert_eq!(candidate.keys.as_deref(), Some("Tvm4"), "keys = 原按鍵");
        assert_eq!(candidate.source, CandidateSource::Lexicon);
        assert_eq!(
            candidate.cost,
            10888 + COMPOSITE_COST_DELTA,
            "cost = 最佳單字候選 + δ"
        );
    }

    #[test]
    fn composite_respects_prefix_length() {
        // 罩杯 只允許 1 個字母前綴：A罩杯 產生，AB罩杯 不產生。
        let boundary = CrossBoundary {
            letters: "A".to_string(),
            syllable_keys: "5l41o ".to_string(),
        };
        let candidates = [decoded("罩杯", "ㄓㄠˋ ㄅㄟ", 14702)];
        let out = composite_candidates(&boundary, &candidates, &LearningHint::none());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].surface, "A罩杯");

        let boundary = CrossBoundary {
            letters: "AB".to_string(),
            syllable_keys: "5l41o ".to_string(),
        };
        let out = composite_candidates(&boundary, &candidates, &LearningHint::none());
        assert!(out.is_empty(), "罩杯 不允許 2 字母前綴：{out:?}");

        // 型 允許 1、2：O型 與 AB型 都產生。
        let boundary = CrossBoundary {
            letters: "AB".to_string(),
            syllable_keys: "vu/6".to_string(),
        };
        let candidates = [decoded("型", "ㄒㄧㄥˊ", 9524)];
        let out = composite_candidates(&boundary, &candidates, &LearningHint::none());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].surface, "AB型");
        assert_eq!(out[0].cost, 9524 + COMPOSITE_COST_DELTA);
    }

    #[test]
    fn composite_empty_without_unit_suffix_or_lexicon() {
        let boundary = CrossBoundary {
            letters: "T".to_string(),
            syllable_keys: "vu0 ".to_string(),
        };
        // ㄒㄧㄢ 解出的字沒有單位字尾。
        let candidates = [
            decoded("先", "ㄒㄧㄢ", 9024),
            decoded("鮮", "ㄒㄧㄢ", 11868),
        ];
        assert!(composite_candidates(&boundary, &candidates, &LearningHint::none()).is_empty());
        // 沒有詞典候選（只有字面）時也不產生。
        let literal = Candidate::new("先", "ㄒㄧㄢ", 0, CandidateSource::Literal);
        assert!(composite_candidates(&boundary, &[literal], &LearningHint::none()).is_empty());
    }

    #[test]
    fn composite_learning_lift_offsets_delta() {
        let boundary = CrossBoundary {
            letters: "T".to_string(),
            syllable_keys: "vm4".to_string(),
        };
        let candidates = [decoded("續", "ㄒㄩˋ", 10888), decoded("恤", "ㄒㄩˋ", 13284)];
        // rank 表是 prepare 折進來的詞面折抵表；這裡直接塞一個 lift 驗折抵。
        let mut hint = LearningHint::none();
        std::sync::Arc::get_mut(&mut hint.rank)
            .expect("新建立的 hint 應為唯一擁有者")
            .lift
            .insert("T恤".to_string(), 5000);
        let out = composite_candidates(&boundary, &candidates, &hint);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].surface, "T恤");
        assert_eq!(
            out[0].cost,
            10888 + COMPOSITE_COST_DELTA - 5000,
            "學習 boost 應折抵成本"
        );
    }

    /// P8c：複合候選的成本同時折抵 `rank.lift` 與 `boost_lift`。
    ///
    /// 與 `rank_zh_hypotheses` 同一條排序鍵：`(group, cost - rank.lift -
    /// boost_lift)`；這裡沒有 group，成本直接從 δ 加權的基底扣。
    #[test]
    fn composite_boost_lift_offsets_delta_too() {
        let boundary = CrossBoundary {
            letters: "T".to_string(),
            syllable_keys: "vm4".to_string(),
        };
        let candidates = [decoded("續", "ㄒㄩˋ", 10888), decoded("恤", "ㄒㄩˋ", 13284)];
        let mut hint = LearningHint::none();
        std::sync::Arc::get_mut(&mut hint.rank)
            .expect("新建立的 hint 應為唯一擁有者")
            .lift
            .insert("T恤".to_string(), 1000);
        // 詞面 boost 1500：boost_lift = surface（尾端空，context 查不到）。
        hint.add_boost(
            BoostKey::new(BoostKind::Surface, "T恤"),
            crate::learn::hint::BOOST_LIFT_CAP,
        );
        let out = composite_candidates(&boundary, &candidates, &hint);
        assert_eq!(out.len(), 1);
        assert_eq!(
            out[0].cost,
            10888 + COMPOSITE_COST_DELTA - 1000 - 1500,
            "rank.lift 與 boost_lift 都應折抵"
        );
    }
}
