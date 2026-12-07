//! 語言介面的動作與結果型別。
//!
//! 對應 `docs/core-invariants.md` §4。語言只回資料，不直接改 session：
//! `apply()`／`delete()`／`on_idle()` 的回傳都是「要換掉的範圍 + 新 units」，
//! 由 core 以 delete + insert 套用（I-2）。

use std::sync::Arc;
use std::time::Instant;

use super::{Cursor, Unit, UnitRange};

/// 刪除方向（§4）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Phase 3a 骨架；Phase 4 的刪除流程才會用。
pub enum Dir {
    /// 往左。
    Left,
    /// 往右。
    Right,
}

/// 套用候選的動作（§4、§7.3）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Phase 3a 骨架；Phase 4 的選字流程才會用。
pub struct ApplyAction {
    /// core 給的候選範圍；語言不得放大（I-7）。
    pub range: UnitRange,
    /// 對應 `candidates()` 的順序。
    pub choice: usize,
}

/// [`super::LanguageEngine::apply`] 的結果（§4）。
///
/// 沒有 `commit` 旗標：語言不決定要不要送出。
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Phase 3a 骨架；Phase 4 的選字流程才會用。
pub struct ApplyOutcome {
    /// 要換掉的 unit 範圍；core 驗證它落在候選範圍內且不含 `User` unit。
    pub replace: UnitRange,
    /// 新 unit；core 以 delete + insert 套用（I-2）。
    pub units: Vec<Unit>,
}

/// [`super::LanguageEngine::delete`] 的結果（§4）。
///
/// 用「替換」而不是「刪除範圍」，因為最小可刪單位可能小於一個 [`Unit`]；
/// 剩下的部分用新 units 回傳，仍然符合「Unit 不可變、apply 是
/// delete + insert」。
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Phase 3a 骨架；Phase 4 的刪除流程才會用。
pub struct DeleteOutcome {
    /// 受影響的 unit（可能只有一個）。
    pub replace: UnitRange,
    /// 剩下的 unit（0..2 個，允許把一個 unit 拆開）。
    pub units: Vec<Unit>,
    /// 刪完後的插入點提議；core 會 clamp 到合法邊界（I-1）。
    pub cursor: Cursor,
}

/// [`super::LanguageEngine::on_idle`] 的結果（§4、§7.5）。
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Phase 3a 骨架；Phase 4 的 idle 流程才會用。
pub struct IdleOutcome {
    /// 只能是 `Auto` unit 的範圍；碰到 `User` 就截斷（I-4）。
    pub replace: UnitRange,
    /// 新 unit；`keys` 必須與被替換的 unit 逐字相同（§7.5）。
    pub units: Vec<Unit>,
}

/// owned 狀態快照（§4）。
///
/// 平行 job 只能用這份快照，不得借用 `&mut Session`、把鎖或可變參照帶進
/// 平行工作。
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)] // Phase 3a 骨架；Phase 4c 的平行 feed 才會用。
pub struct LanguageSnapshot {
    /// 按鍵流。
    pub keys: Arc<str>,
    /// 顯示字串。
    pub preedit: Arc<str>,
    /// 游標。
    pub cursor: Cursor,
    /// units。
    pub units: Arc<[Unit]>,
    /// 已固定的左文，供 context scorer 使用。
    pub left_context: Arc<str>,
    /// 軟／硬預算；`None` 表示不限時。
    pub deadline: Option<Instant>,
}

impl Default for LanguageSnapshot {
    fn default() -> Self {
        Self {
            keys: Arc::from(""),
            preedit: Arc::from(""),
            cursor: Cursor::default(),
            units: Vec::new().into(),
            left_context: Arc::from(""),
            deadline: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_default_is_empty_and_owned() {
        let snapshot = LanguageSnapshot::default();
        assert!(snapshot.keys.is_empty());
        assert!(snapshot.preedit.is_empty());
        assert!(snapshot.left_context.is_empty());
        assert!(snapshot.units.is_empty());
        assert_eq!(snapshot.cursor, Cursor::new(0, 0));
        assert_eq!(snapshot.deadline, None);
    }

    #[test]
    fn outcomes_carry_range_units_and_cursor() {
        let apply = ApplyOutcome {
            replace: UnitRange::new(1, 2),
            units: Vec::new(),
        };
        assert_eq!(apply.replace, UnitRange::new(1, 2));
        assert!(apply.units.is_empty());

        let delete = DeleteOutcome {
            replace: UnitRange::new(0, 1),
            units: Vec::new(),
            cursor: Cursor::new(0, 0),
        };
        assert!(delete.cursor.at_boundary());

        let idle = IdleOutcome {
            replace: UnitRange::new(0, 0),
            units: Vec::new(),
        };
        assert!(idle.replace.is_empty());
    }
}
