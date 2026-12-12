//! 合法寫法表（forms）：寬鬆對照之後的第二層同義寫法對照。
//!
//! 規則照 BopoMola `docs/spec/evaluation.md` §3.2／§3.5：判準 v2 的 L2 先在
//! 兩邊各套一次 L1（單字對照＋異體字表，見 [`crate::Lenient`]），再套本表：
//!
//! 1. 詞對（`word` 行）：`寫法<TAB>標準形`，兩者等長，由左至右最長匹配、單趟。
//! 2. 單字對（`char` 行）：`X<TAB>Y<TAB>讀音1,讀音2…`，只在該位置的讀音符合
//!    條件時把 `X` 換成 `Y`。讀音用該列的讀音（音節以空白分隔），與句子逐字
//!    對齊；音節數和字數不同時（例如含英數）只套詞對、跳過單字對。
//!
//! 表由 BopoMola 的 `tools/build_forms.py` 產生（CC BY-ND 3.0 TW），**只在本機、
//! 不進版控**；預設路徑是 `<共用資料根>/ref/bopomola/eval/forms.tsv`，可用
//! `HT_FORMS` 覆寫（由呼叫端解析，見 `ht-cli` 的 `bopomola`）。載入端不做任何
//! 轉換：壞行、重複鍵、空的讀音條件都是錯誤。

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::error::{EvalError, Result};

/// 合法寫法表與套用邏輯。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Forms {
    /// 詞對的寫法→標準形。
    words: HashMap<String, String>,
    /// 表裡最長的詞對寫法字數（以 Unicode 純量值計）。
    word_longest: usize,
    /// 單字對：X →（Y、允許的讀音）。
    chars: HashMap<char, (char, HashSet<String>)>,
}

impl Forms {
    /// 空表：套用時原樣傳回。
    pub fn new() -> Self {
        Self::default()
    }

    /// 解析合法寫法表；`#` 開頭是註解。壞行、重複鍵、空欄都帶行號報錯。
    ///
    /// `word` 行必須三欄、寫法與標準形等長且非空；`char` 行必須四欄、X 與 Y
    /// 各恰好一個字、讀音條件以 `,` 分隔且沒有空項。
    pub fn parse(path: &Path, text: &str) -> Result<Self> {
        let mut words = HashMap::new();
        let mut chars = HashMap::new();
        for (index, line) in text.lines().enumerate() {
            if line.starts_with('#') {
                continue;
            }
            let lineno = index + 1;
            let bad = |why: &str| EvalError::invalid(path, format!("forms 第 {lineno} 行{why}"));
            let fields: Vec<&str> = line.split('\t').collect();
            match fields.as_slice() {
                ["word", variant, canonical] => {
                    if variant.is_empty() || canonical.is_empty() {
                        return Err(bad("有空欄"));
                    }
                    if variant.chars().count() != canonical.chars().count() {
                        return Err(bad("的詞對寫法與標準形不等長"));
                    }
                    if words
                        .insert((*variant).to_string(), (*canonical).to_string())
                        .is_some()
                    {
                        return Err(bad("有重複的詞對寫法"));
                    }
                }
                ["char", x, y, readings] => {
                    let mut x_chars = x.chars();
                    let (Some(x_char), None) = (x_chars.next(), x_chars.next()) else {
                        return Err(bad("的單字對 X 不是恰好一個字"));
                    };
                    let mut y_chars = y.chars();
                    let (Some(y_char), None) = (y_chars.next(), y_chars.next()) else {
                        return Err(bad("的單字對 Y 不是恰好一個字"));
                    };
                    let mut allowed = HashSet::new();
                    for reading in readings.split(',') {
                        if reading.is_empty() {
                            return Err(bad("的讀音條件有空項"));
                        }
                        allowed.insert(reading.to_string());
                    }
                    if chars.insert(x_char, (y_char, allowed)).is_some() {
                        return Err(bad("有重複的單字對 X"));
                    }
                }
                _ => return Err(bad("不是 `word` 三欄或 `char` 四欄的格式")),
            }
        }
        let word_longest = words
            .keys()
            .map(|key| key.chars().count())
            .max()
            .unwrap_or(0);
        Ok(Self {
            words,
            word_longest,
            chars,
        })
    }

    /// 讀檔並解析；讀不到檔案是錯誤。
    pub fn load(path: &Path) -> Result<Self> {
        let raw = crate::error::read_bytes(path)?;
        let text = std::str::from_utf8(&raw)
            .map_err(|source| EvalError::invalid(path, format!("forms 表不是 UTF-8：{source}")))?;
        Self::parse(path, text)
    }

    /// 套用合法寫法表：先詞對（最長匹配、單趟），再單字對（看該位置的讀音）。
    ///
    /// `reading` 是這一列的讀音（音節以空白分隔）；音節數與字數不同時只套詞對。
    pub fn apply(&self, text: &str, reading: &str) -> String {
        // 第一步：詞對，由左至右最長匹配。
        let chars: Vec<char> = text.chars().collect();
        let mut out: Vec<char> = Vec::with_capacity(chars.len());
        let mut index = 0;
        while index < chars.len() {
            let limit = self.word_longest.min(chars.len() - index);
            let mut matched = None;
            for width in (1..=limit).rev() {
                let key: String = chars[index..index + width].iter().collect();
                if let Some(canonical) = self.words.get(&key) {
                    matched = Some((width, canonical));
                    break;
                }
            }
            match matched {
                Some((width, canonical)) => {
                    out.extend(canonical.chars());
                    index += width;
                }
                None => {
                    out.push(chars[index]);
                    index += 1;
                }
            }
        }

        // 第二步：單字對，看每個位置的讀音。音節數與字數不同時整步跳過。
        if self.chars.is_empty() {
            return out.into_iter().collect();
        }
        let syllables: Vec<&str> = reading.split_whitespace().collect();
        if syllables.len() != out.len() {
            return out.into_iter().collect();
        }
        for (position, ch) in out.iter_mut().enumerate() {
            let Some((canonical, allowed)) = self.chars.get(ch) else {
                continue;
            };
            if allowed.contains(syllables[position]) {
                *ch = *canonical;
            }
        }
        out.into_iter().collect()
    }

    /// 表裡有幾組詞對。
    pub fn word_pairs(&self) -> usize {
        self.words.len()
    }

    /// 表裡有幾組單字對。
    pub fn char_pairs(&self) -> usize {
        self.chars.len()
    }

    /// 表是否是空的。
    pub fn is_empty(&self) -> bool {
        self.words.is_empty() && self.chars.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(text: &str) -> Forms {
        Forms::parse(Path::new("forms-test.tsv"), text).unwrap()
    }

    #[test]
    fn word_pairs_use_longest_match_in_one_pass() {
        // 甲→一 與 甲乙→二二：輸入 甲乙丙 取較長的二二。
        let forms = table("word\t甲\t一\nword\t甲乙\t二二\n");
        assert_eq!(forms.apply("甲乙丙", ""), "二二丙");
        assert_eq!(forms.apply("甲丙", ""), "一丙");
        assert_eq!(forms.word_pairs(), 2);
        assert_eq!(forms.char_pairs(), 0);
    }

    #[test]
    fn char_pairs_only_apply_when_the_reading_matches() {
        let forms = table("char\t溼\t濕\tㄕ\nchar\t沈\t沉\tㄔㄣˊ\n");
        // 讀 ㄕ 才換。
        assert_eq!(forms.apply("潮溼", "ㄔㄠˊ ㄕ"), "潮濕");
        // 讀 ㄒㄧˊ 不換。
        assert_eq!(forms.apply("潮溼", "ㄔㄠˊ ㄒㄧˊ"), "潮溼");
        // 姓氏讀音不換。
        assert_eq!(forms.apply("沈先生", "ㄕㄣˇ ㄒㄧㄢ ㄕㄥ"), "沈先生");
        assert_eq!(forms.apply("沈先生", "ㄔㄣˊ ㄒㄧㄢ ㄕㄥ"), "沉先生");
    }

    #[test]
    fn char_step_skips_when_syllables_do_not_align() {
        // 含英數時音節數與字數不同：只套詞對。
        let forms = table("word\t姐姐\t姊姊\nchar\t溼\t濕\tㄕ\n");
        assert_eq!(forms.apply("姐姐 A", "ㄐㄧㄝˇ"), "姊姊 A");
        // 音節數相同時才換字。
        assert_eq!(forms.apply("潮溼", "ㄔㄠˊ ㄕ"), "潮濕");
    }

    #[test]
    fn word_pairs_run_before_char_pairs() {
        // 詞對先套，單字對看的是套完之後的字與同一個位置的讀音。
        // 若順序反過來，輸入的「姐姐」不會命中 char 規則（key 是「姊」）。
        let forms = table("word\t姐姐\t姊姊\nchar\t姊\t妹\tㄐㄧㄝˇ\n");
        assert_eq!(forms.apply("姐姐", "ㄐㄧㄝˇ ㄐㄧㄝˇ"), "妹妹");
    }

    #[test]
    fn empty_table_returns_the_text() {
        let forms = table("# 只有註解\n");
        assert!(forms.is_empty());
        assert_eq!(forms.apply("任何字", "ㄖㄣˋ ㄏㄜˊ"), "任何字");
    }

    #[test]
    fn multiple_readings_are_a_single_condition() {
        let forms = table("char\t万\t萬\tㄨㄢˋ,ㄇㄛˋ\n");
        assert_eq!(forms.apply("万", "ㄨㄢˋ"), "萬");
        assert_eq!(forms.apply("万", "ㄇㄛˋ"), "萬");
        assert_eq!(forms.apply("万", "ㄨㄢ"), "万");
    }

    #[test]
    fn bad_lines_name_the_line_number() {
        let path = Path::new("bad-forms.tsv");
        // 未知的類別。
        let err = Forms::parse(path, "# h\n單字\t甲\t乙\n").unwrap_err();
        assert!(err.to_string().contains("第 2 行"), "{err}");
        // 詞對不等長。
        let err = Forms::parse(path, "word\t甲乙\t丙\n").unwrap_err();
        assert!(err.to_string().contains("第 1 行"), "{err}");
        // 重複詞對。
        let err = Forms::parse(path, "word\t甲\t乙\nword\t甲\t丙\n").unwrap_err();
        assert!(err.to_string().contains("第 2 行"), "{err}");
        // 單字對 X 不是一個字。
        let err = Forms::parse(path, "char\t甲乙\t丙\tㄕ\n").unwrap_err();
        assert!(err.to_string().contains("第 1 行"), "{err}");
        // 讀音條件有空項。
        let err = Forms::parse(path, "char\t甲\t乙\tㄕ,\n").unwrap_err();
        assert!(err.to_string().contains("第 1 行"), "{err}");
        // 空行不是合法的資料列。
        let err = Forms::parse(path, "\n").unwrap_err();
        assert!(err.to_string().contains("第 1 行"), "{err}");
    }

    #[test]
    fn load_reports_missing_file() {
        let path =
            std::env::temp_dir().join(format!("ht-eval-forms-missing-{}.tsv", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let err = Forms::load(&path).unwrap_err();
        assert!(matches!(err, EvalError::Io { .. }), "{err}");
        assert!(err.to_string().contains("讀取失敗"), "{err}");
    }
}
