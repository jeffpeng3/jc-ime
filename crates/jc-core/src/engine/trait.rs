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

use std::cell::RefCell;
use std::time::Instant;

use crate::candidate::{Candidate, LearningHint};
use crate::key::Key;
use crate::session::{CandidateAction, DisplayUnit, EditWindow, SessionConfig};
use crate::zh::keyboard::Keyboard;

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
    /// 跨語言複合候選（大寫字母字面＋注音單位字）的分類標記。
    ///
    /// 不參與 `feed()`／`interest()`／`units()`：沒有註冊這個種類的引擎，
    /// 路由與組字都不經過它。邊界候選產生是 [`crate::engine::glue`] 的
    /// 純函式，由混打的候選組裝在「大寫字母＋已完成注音音節」邊界直接
    /// 呼叫；解碼一律沿用注音引擎，不另長一份。
    #[allow(dead_code)] // 分類標記；註冊 Composite 引擎留到 Phase 4 的引擎註冊。
    Composite,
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

/// 一段要解的按鍵，不綁 lane。
///
/// 混打管線從自己的狀態算出「這次只要解這幾個按鍵」（例如 `;528 ` 尾巴的
/// `28 `），連同已知讀音一起交給引擎；`reading` 是切分器／顯示狀態早就
/// 算好的讀音，`None` 時引擎自己從 `keys` 還原。這讓一段按鍵可以只涵蓋
/// 組字裡的一個音節，不必是整條 lane 的 run。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SyllableKey<'a> {
    /// 原始按鍵。
    pub keys: &'a str,
    /// 已知讀音；`None` 表示由引擎自己從 `keys` 還原。
    pub reading: Option<&'a str>,
}

/// [`LanguageEngine::candidates_for`] 的唯讀輸入。
///
/// 混打的目標片段由 `Session` 的顯示狀態決定；這裡借用那些欄位，引擎只讀、
/// 不改。各引擎只用自己需要的欄位（英數忽略注音欄位，日文只讀左文）。
pub(crate) struct CandidateContext<'a> {
    /// 這段按鍵目前的顯示字面：候選的第一項。空字串時由引擎自己解碼。
    pub current: &'a str,
    /// 原始輸入候選（第二項）要用的按鍵字面；空字串時用 `keys` 串接。
    pub raw: &'a str,
    /// 整段組字的顯示 unit；注音用它把讀音換回 `start`／`span`。
    pub units: &'a [DisplayUnit],
    /// 模糊音候選快取（與注音 lane 共用同一份）。
    pub fuzzy_cache: &'a RefCell<Option<(Vec<String>, Vec<Candidate>)>>,
    /// Session 設定（學習、模糊音、候選上限）。
    pub config: &'a SessionConfig,
    /// 注音鍵盤；由 `keys` 還原讀音時使用。
    pub keyboard: Keyboard,
    /// 選字編輯窗（一般單字元音節才有）；混打尾巴的候選沒有。
    pub syllable_edit: Option<EditWindow>,
    /// 已送出的左文；日文解碼的 `JaContext::left`。
    pub left_context: &'a str,
}

/// [`LanguageEngine::candidates_for`] 的結果。
///
/// `choices` 與 `candidates` 等長；注音候選需要各自的套用動作（原始輸入、
/// 模糊音要換按鍵），英數與日文目前都回 `None`。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CandidateOffer {
    /// 候選，順序即建議順序。
    pub candidates: Vec<Candidate>,
    /// 對應的套用動作。
    pub choices: Vec<Option<CandidateAction>>,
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

    /// 不綁 lane 的候選入口：給一串按鍵片段，解這段。
    ///
    /// 與 [`Self::candidates`] 的差別是範圍：`candidates()` 的 `range` 是
    /// 引擎自己 run 的 unit 索引，隱含「這條 lane 的 run 就是整段」；
    /// 這裡直接收一段 `keys`（混打裡可能只是一個音節），由引擎自己還原
    /// 讀音、解碼並回 `start`／`span`，呼叫端不再維護另一套修剪。
    ///
    /// 預設回空：尚未接上的引擎（或控制引擎）不提供這個入口。
    fn candidates_for(
        &mut self,
        _keys: &[SyllableKey<'_>],
        _ctx: &CandidateContext<'_>,
        _hint: &LearningHint,
    ) -> CandidateOffer {
        CandidateOffer::default()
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
