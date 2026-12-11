//! 逐列統計（rowstats）：每列一行 `列號<TAB>對錯<TAB>錯字數<TAB>正解字數`。
//!
//! 格式照 BopoMola `docs/spec/evaluation.md` §2.1：列號從 1 起、對錯是 `0`
//! 或 `1`，後兩欄是非負整數；檔內只有 ASCII 數字、tab 與換行。錯字數是選出
//! 的句子與正解**原字串**的 Levenshtein 距離（Unicode 純量值）；對的列是 0
//! （寬鬆對照算對、原字不同的列也是 0）。正解字數是正解句子的 Unicode 純量
//! 值個數。
//!
//! 整份檔只由 [`format_rowstats`] 一個純函式寫出；每一列由 [`row_stats`]
//! 算出。

use std::fmt::Write as _;

use crate::metrics::edit_distance;

/// 一列的（錯字數、正解字數）；`ok` 由呼叫端依判準決定。
pub fn row_stats(top1: &str, gold: &str, ok: bool) -> (u32, u32) {
    let errors = if ok {
        0
    } else {
        edit_distance(top1, gold) as u32
    };
    (errors, gold.chars().count() as u32)
}

/// 整份 rowstats 檔的唯一寫出函式。
///
/// `rows` 是（這一列算不算對、選出的句子、正解原字串），順序就是列號順序。
pub fn format_rowstats(rows: &[(bool, String, String)]) -> String {
    let mut out = String::new();
    for (index, (ok, top1, gold)) in rows.iter().enumerate() {
        let (errors, gold_len) = row_stats(top1, gold, *ok);
        // 格式固定；寫入 String 不會失敗。
        let _ = writeln!(
            out,
            "{}\t{}\t{errors}\t{gold_len}",
            index + 1,
            u8::from(*ok)
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ok_rows_have_zero_errors() {
        // 正解「她」、第一名「他」算對（寬鬆對照），錯字數仍是 0。
        assert_eq!(row_stats("他很好", "她很好", true), (0, 3));
        assert_eq!(row_stats("他很好", "她很好", false), (1, 3));
    }

    #[test]
    fn errors_are_scalar_levenshtein() {
        assert_eq!(row_stats("", "abc", false), (3, 3));
        assert_eq!(row_stats("abc", "abc", false), (0, 3));
        assert_eq!(row_stats("親子丼", "親子景", false), (1, 3));
        assert_eq!(row_stats("一插一刪", "一刪一插", false), (2, 4));
        // BMP 外字元算一個純量值。
        assert_eq!(row_stats("", "𠮷野家", false), (3, 3));
        assert_eq!(row_stats("𠮷野家", "𠮷野家", false), (0, 3));
    }

    #[test]
    fn format_is_numbered_from_one() {
        let rows = vec![
            (true, "a".to_string(), "a".to_string()),
            (false, "ab".to_string(), "ac".to_string()),
        ];
        assert_eq!(format_rowstats(&rows), "1\t1\t0\t1\n2\t0\t1\t2\n");
    }

    #[test]
    fn format_has_only_digits_tabs_and_newlines() {
        let rows: Vec<(bool, String, String)> = vec![
            (true, "他".to_string(), "她".to_string()),
            (false, "𠮷野家家".to_string(), "𠮷野家".to_string()),
        ];
        let text = format_rowstats(&rows);
        assert!(
            text.chars()
                .all(|c| c.is_ascii_digit() || c == '\t' || c == '\n'),
            "{text:?}"
        );
        assert_eq!(text, "1\t1\t0\t1\n2\t0\t1\t3\n");
    }

    #[test]
    fn empty_input_is_empty_output() {
        assert_eq!(format_rowstats(&[]), "");
    }
}
