//! 組字的最小單位與座標。
//!
//! 對應 `docs/core-invariants.md` §3 的目標型別。這是 Phase 3 起逐步採用的
//! 形狀；遷移期 `session/units.rs` 的 `DisplayUnit` 仍是 production 的真相，
//! 兩者在 Phase 4 完成替換前並存。

use std::sync::Arc;

/// 一個不可變的組字單位（§3）。
///
/// `keys` 與 `surface` 都是 [`Arc<str>`]：替換 unit 是換一個新值，不是改舊值
/// （§2「Unit 不可變」、I-2）。沒有 `reading` 欄位；讀音由語言從 `keys`
/// 即時算出，不得寫回 unit（§3）。
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Phase 3a 骨架；Phase 4 的引擎才會建構與讀取。
pub struct Unit {
    /// 原始按鍵；全程保留，不可變（I-3）。
    pub keys: Arc<str>,
    /// 顯示字面；不可變（I-2）。
    pub surface: Arc<str>,
    /// 語言與字形綁定的種類；杜絕非法組合（§3）。
    pub lang_script: LangScript,
    /// `Auto` 可被覆寫；`User` 是承諾，任何 auto 路徑不得覆蓋（I-4）。
    pub provenance: Provenance,
}

/// 游標位置：unit 索引 + 該 unit `surface` 內的 UTF-8 位元組位移（§3）。
///
/// `offset` 必須落在 char boundary。`offset > 0` 代表游標在 unit 中間；
/// 插入或刪除時由 core 把該 unit 拆成 delete + insert，[`Unit`] 本身不變
/// （I-1）。游標永遠是插入點，只由 core 改（I-1）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[allow(dead_code)] // Phase 3a 骨架；Phase 4 的游標流程才會用。
pub struct Cursor {
    /// unit 索引。
    pub unit: usize,
    /// unit `surface` 內的位元組位移；0 是 unit 邊界。
    pub offset: u16,
}

#[allow(dead_code)] // Phase 3a 的查詢協助；Phase 4 的 core 流程才會用。
impl Cursor {
    /// 建立游標。
    pub const fn new(unit: usize, offset: u16) -> Self {
        Self { unit, offset }
    }

    /// 是否停在 unit 邊界。
    pub const fn at_boundary(self) -> bool {
        self.offset == 0
    }
}

/// 半開的 unit 索引區間 `start..end`（§3）。
///
/// 音節、詞、文節一律是 [`UnitRange`]，不是新的 [`Unit`] 種類。它不是位元組
/// 也不是 rune；與 [`super::Span`]（按鍵流位元組）、rune 座標不可混用。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[allow(dead_code)] // Phase 3a 骨架；Phase 4 的候選與刪除流程才會用。
pub struct UnitRange {
    /// 起點（含）。
    pub start: usize,
    /// 終點（不含）。
    pub end: usize,
}

#[allow(dead_code)] // Phase 3a 的查詢協助；Phase 4 的 core 流程才會用。
impl UnitRange {
    /// 建立一段範圍。
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    /// 涵蓋幾個 unit。
    pub const fn len(self) -> usize {
        self.end.saturating_sub(self.start)
    }

    /// 是否為空範圍。
    pub const fn is_empty(self) -> bool {
        self.start >= self.end
    }

    /// unit `at` 是否落在範圍內。
    pub const fn contains(self, at: usize) -> bool {
        self.start <= at && at < self.end
    }
}

/// 語言與字形綁定的種類（§3）。
///
/// 沒有獨立的 `lang` 欄位：[`LangScript`] 同時保證語言與字形合法，
/// 例如 `EnLatin` 不可能搭配注音、`ZhHan` 不可能搭配拉丁字母。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[allow(dead_code)] // Phase 3a 骨架；Phase 4 的顯示流程才會用。
pub enum LangScript {
    /// 還沒轉換的注音符號本身。
    ZhBopomofo,
    /// 注音轉出的漢字。
    ZhHan,
    /// 日文かな。
    JaKana,
    /// 日文轉出的漢字。
    JaHan,
    /// 英數。
    EnLatin,
    /// 標點、空白與其他字面。
    Literal,
}

/// unit 的來源（§3）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[allow(dead_code)] // Phase 3a 骨架；Phase 4 的權限流程才會用。
pub enum Provenance {
    /// 引擎自動產生；idle、live、重轉都只能動它（I-4）。
    #[default]
    Auto,
    /// 使用者選過的字；是承諾，auto 路徑不得覆蓋（I-4）。
    User,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_equality_covers_all_four_fields() {
        // §3：Unit 相等性只看四個欄位；Arc<str> 的等值比較看內容。
        let a = Unit {
            keys: Arc::from("ji3"),
            surface: Arc::from("我"),
            lang_script: LangScript::ZhHan,
            provenance: Provenance::User,
        };
        let b = a.clone();
        assert_eq!(a, b);
        let c = Unit {
            keys: a.keys.clone(),
            surface: a.surface.clone(),
            lang_script: a.lang_script,
            provenance: Provenance::Auto,
        };
        assert_ne!(a, c, "provenance 不同就不是同一個 unit");
        assert_eq!(Provenance::default(), Provenance::Auto);
    }

    #[test]
    fn unit_range_is_half_open() {
        let range = UnitRange::new(1, 3);
        assert_eq!(range.len(), 2);
        assert!(range.contains(1));
        assert!(range.contains(2));
        assert!(!range.contains(3));
        assert!(UnitRange::new(2, 2).is_empty());
        assert!(UnitRange::default().is_empty());
    }

    #[test]
    fn cursor_offset_zero_is_a_unit_boundary() {
        assert!(Cursor::new(0, 0).at_boundary());
        assert!(!Cursor::new(0, 2).at_boundary());
        assert_eq!(Cursor::default(), Cursor::new(0, 0));
    }
}
