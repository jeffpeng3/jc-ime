//! 語言引擎介面。
//!
//! 引擎只回資料：`interest()` 判斷這一鍵屬不屬於自己，`feed()` 產生
//! [`Hypothesis`]，`candidates()` 提供候選。畫面、組字與提交仍由
//! [`crate::session::Session`] 執行。
//!
//! Phase 3a 依 `docs/core-invariants.md` §4 補齊介面：`units()`、
//! `cursor_unit()`、`boundary()`、`snapshot()`、`candidates()`、`apply()`、
//! `delete()`、`on_idle()`。目前都是骨架（預設實作或空回傳），Phase 4 的
//! 引擎實作才會接上 production；這一包不改任何既有行為。

use std::time::Instant;

use crate::candidate::{Candidate, LearningHint};
use crate::key::Key;

use super::{
    ApplyAction, ApplyOutcome, CommitUnit, Cursor, DeleteOutcome, Dir, Hypothesis, IdleOutcome,
    InputContext, Interest, LanguageId, LanguageSnapshot, Released, StyleHint, Unit, UnitRange,
};

/// 引擎種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineKind {
    /// 參與語言假設與合併。
    Language,
    /// 前導之類的控制引擎；獨佔按鍵，不進語言合併。
    Control,
}

/// 一次重建的結果：餵完按鍵後的 units、字面與候選。
///
/// Phase 4 的 core 重建流程會用它取代 `Session` 目前分散的 lane 路徑；
/// 這一包只定形狀。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)] // Phase 4 的 core 重建流程才會讀。
pub struct Rebuild {
    /// 重建後的 units（`0..units.len()` 就是候選涵蓋的整段）。
    pub units: Vec<Unit>,
    /// units 串接的字面。
    pub surface: String,
    /// 照建議順序排好的候選。
    pub candidates: Vec<Candidate>,
    /// 不可分割的局部送出單位：一個音節一個 group。
    ///
    /// 一個音節已轉成漢字時是 1 個 unit；還是注音符號時該音節的每個符號
    /// 各一個 unit，但同屬一個 group。局部選字只送出整個 group，不切在
    /// group 中間。不變式見 [`Rebuild::assert_groups_valid`]。
    pub groups: Vec<UnitRange>,
}

impl Rebuild {
    /// 建立一份重建結果並驗 group 不變式（debug build）。
    #[cfg(test)]
    pub(crate) fn new(
        units: Vec<Unit>,
        surface: String,
        candidates: Vec<Candidate>,
        groups: Vec<UnitRange>,
    ) -> Self {
        let rebuild = Self {
            units,
            surface,
            candidates,
            groups,
        };
        rebuild.assert_groups_valid();
        rebuild
    }

    /// group 不變式：依序覆蓋 `0..units.len()`，之間不重疊、中間不留洞。
    ///
    /// 區域送出的正確性靠這份不變式：候選的 unit range 映到「覆蓋它的最小
    /// group 集合」後，移除的正好是完整音節，不會切在半個音節或漏掉符號。
    #[allow(dead_code)] // Phase 4 的 core 重建流程才會呼叫。
    pub fn assert_groups_valid(&self) {
        debug_assert!(
            self.groups
                .iter()
                .is_sorted_by_key(|group| (group.start, group.end)),
            "groups 必須依序且不逆序：{:?}",
            self.groups
        );
        let mut at = 0usize;
        for (index, group) in self.groups.iter().enumerate() {
            debug_assert!(
                group.start == at,
                "group {index} 起點 {} 必須接在前一個 group 結尾 {at}（不重疊、不留洞）",
                group.start
            );
            debug_assert!(
                group.end > group.start,
                "group {index} 不得是空範圍 {:?}",
                group
            );
            at = group.end;
        }
        debug_assert!(
            at == self.units.len(),
            "groups 必須覆蓋全部 {} 個 unit，實際蓋到 {at}",
            self.units.len()
        );
    }
}

/// 一個語言引擎。
///
/// P1 註冊的三個 adapter 都是 owned：不借用 `&mut Session`，因此可以放進
/// `Box<dyn LanguageEngine + 'static>`。§4 的新方法（`units()` 到 `on_idle()`）
/// 在 Phase 3a 只補介面與預設實作；production 仍走 `Session` 的既有路徑。
pub trait LanguageEngine: Send {
    /// 穩定 id；同一 registry 不可重複。
    fn id(&self) -> LanguageId;

    /// 引擎種類；預設是語言引擎。
    fn kind(&self) -> EngineKind {
        EngineKind::Language
    }

    /// 複製這次按鍵的 O(1) lane 快照。
    ///
    /// P1 的 adapter 用它更新自己的路由狀態；`interest()` 只讀這裡。
    fn observe(&mut self, _ctx: &InputContext<'_>) {}

    /// O(1) 的興趣判斷；不得轉換、不得查字典。
    fn interest(&self, key: &Key, ctx: &InputContext<'_>) -> Interest;

    /// 吃一鍵，回傳目前這段的假設。
    ///
    /// P1 的 router 只呼叫 `interest()`；真正的 lane 執行仍留在 `Session`。
    /// 這個方法先保留給 P2，adapter 只維護自己的 shadow 狀態。
    #[allow(dead_code)] // P1 的 router 只選 lane；P2 才呼叫 feed()。
    fn feed(&mut self, key: &Key, ctx: &InputContext<'_>) -> Option<Hypothesis>;

    /// 目前的 unit 串（§3）。
    ///
    /// 預設空：Phase 3a 的 adapter 還沒有 [`Unit`] 狀態，Phase 4 才產生。
    #[allow(dead_code)] // Phase 3a 骨架；Phase 4 的引擎實作才會覆寫。
    fn units(&self) -> &[Unit] {
        &[]
    }

    /// `at` 這個游標落在哪個 unit（§3）；不在任何 unit 就回 `None`。
    #[allow(dead_code)] // Phase 3a 骨架；Phase 4 的游標流程才會呼叫。
    fn cursor_unit(&self, _at: Cursor) -> Option<usize> {
        None
    }

    /// 純函式：給 `at` 與方向，回下一個插入點提議（§4）。
    ///
    /// 不得真的移動游標；core 會 clamp 到合法 char boundary（I-1）。
    /// 預設原樣回傳：不可拆的 unit 只能停在邊界。
    #[allow(dead_code)] // Phase 3a 骨架；Phase 4 的方向鍵流程才會呼叫。
    fn boundary(&self, at: Cursor, _dir: Dir) -> Cursor {
        at
    }

    /// owned、便宜的狀態快照（§4）。
    ///
    /// 平行 job 只能用這份快照，不得借用 `&mut Session`。預設空快照。
    #[allow(dead_code)] // Phase 3a 骨架；Phase 4c 的平行 feed 才會呼叫。
    fn snapshot(&self) -> LanguageSnapshot {
        LanguageSnapshot::default()
    }

    /// 對 core 給的 `range` 產生候選，順序即建議順序（§4、I-7）。
    ///
    /// 可快取但不可改 [`Unit`]；不得放大 `range`。`hint` 是學習引擎的事前
    /// 給分（P8 才接）；預設空。注音 production 由
    /// [`crate::engine::ZhEngine::assemble_candidates`] 產生。
    #[allow(dead_code)] // Phase 3a 骨架；Phase 4 的開窗流程才會呼叫。
    fn candidates(
        &mut self,
        _range: UnitRange,
        _ctx: &InputContext<'_>,
        _hint: &LearningHint,
    ) -> Vec<Candidate> {
        Vec::new()
    }

    /// 套用 `Select`，回要換掉的 `range` 與新 units（§4、§7.3）。
    ///
    /// 語言只回 [`ApplyOutcome`]，不直接改 session 的 units、自己 commit、
    /// 自己記學習。預設空結果：無所替換。
    #[allow(dead_code)] // Phase 3a 骨架；Phase 4 的選字流程才會呼叫。
    fn apply(&mut self, _action: ApplyAction) -> ApplyOutcome {
        ApplyOutcome {
            replace: UnitRange::default(),
            units: Vec::new(),
        }
    }

    /// 對 `at` 往 `dir` 刪最小可刪單位（§4）。
    ///
    /// 回要替換的 `range`、剩餘 units 與新游標提議；不得刪整段、不得把
    /// 游標移到尾端、不得從 `surface` 反推 keys。預設無所替換、游標不動。
    #[allow(dead_code)] // Phase 3a 骨架；Phase 4 的刪除流程才會呼叫。
    fn delete(&mut self, at: Cursor, _dir: Dir) -> DeleteOutcome {
        DeleteOutcome {
            replace: UnitRange::default(),
            units: Vec::new(),
            cursor: at,
        }
    }

    /// 時間到才動作；只回可覆寫 [`Unit`] 的新版本，沒有就 `None`（§4、§7.5）。
    ///
    /// 不得 commit、移動游標、碰 `User` unit。
    #[allow(dead_code)] // Phase 3a 骨架；Phase 4b 的 live 流程才會呼叫。
    fn on_idle(&mut self, _now: Instant) -> Option<IdleOutcome> {
        None
    }

    /// Enter／空白一次送出的單位。
    #[allow(dead_code)] // P1 只保留介面；P2 的 commit 流程會用。
    fn commit_unit(&self) -> CommitUnit;

    /// 顯示風格。
    #[allow(dead_code)] // P1 只保留介面；P2 的顯示流程會用。
    fn style(&self) -> StyleHint;

    /// 把先前吃掉的按鍵交回 router；沒有就回 `None`。
    #[allow(dead_code)] // P1 的 handoff 仍由 Session 舊函式執行。
    fn release(&mut self) -> Option<Released> {
        None
    }

    /// 餵一鍵並產生整段重建結果（§4、§7.3）。
    ///
    /// 預設實作讓既有 adapter 直接可用：餵 key、取 units、對整段
    /// `0..units.len()` 取候選；`hint` 目前忽略（學習引擎 Phase 5 才接）。
    /// 候選不得放大範圍，`surface` 是 units 串接的字面。
    /// `groups` 只有注音引擎有意義（一個音節一個 group）；預設不產生。
    #[allow(dead_code)] // Phase 4 的 core 重建流程才會呼叫。
    fn rebuild(&mut self, key: &Key, ctx: &InputContext<'_>, hint: &LearningHint) -> Rebuild {
        let _ = hint;
        self.observe(ctx);
        let _ = self.feed(key, ctx);
        let units = self.units().to_vec();
        let range = UnitRange::new(0, units.len());
        let candidates = self.candidates(range, ctx, hint);
        let surface = units
            .iter()
            .map(|unit| unit.surface.as_ref())
            .collect::<String>();
        Rebuild {
            units,
            surface,
            candidates,
            groups: Vec::new(),
        }
    }

    /// 清空這次組字；取消、提交、換 session 時呼叫。
    #[allow(dead_code)] // P1 的 Session 清除仍走舊路徑。
    fn reset(&mut self) {}
}
