//! Phase 4 安全網：逐鍵 shadow 比對。
//!
//! [`SessionConfig::shadow_hypotheses`](crate::session::SessionConfig::shadow_hypotheses)
//! 開啟時，[`Session::press`] 在既有 rebuild **之後**對目前 lane 的引擎跑一次
//! [`Router::hypothesize`](crate::engine::Router::hypothesize)，並把引擎這一鍵的
//! 三種輸出與舊路徑對照，不一致分門別類記入環形緩衝（[`SHADOW_DIFF_LIMIT`]
//! 筆），供測試與開發者檢查：
//!
//! - [`SurfaceDiff`]：顯示字面與讀音（合併後的 hypothesis vs 舊路徑的組字）。
//! - [`UnitsDiff`]：unit 串的數量與每個 unit 的 `(keys, surface, lang_script,
//!   provenance)`。舊路徑這一邊由顯示 unit 推導：注音音節的一個顯示 unit 攤成
//!   逐符號（與 [`ZhEngine`](crate::engine::ZhEngine) 的 `units()` 同粒度），
//!   日文與其他 lane 原樣。
//! - [`CandidatesDiff`]：候選字面**順序**與**共同長度前綴**。注音／日文
//!   lane 引擎這一邊是 `candidates(range)` 對整段 run 的結果；混打注音 run
//!   引擎這一邊是 `candidates_for(keys)` 對重建時記下的同一個音節片段。
//!   舊路徑這一邊是同一段 run 的完整候選清單（注音取修剪前的
//!   [`Session::zh_window`] 清單，日文取目前清單並扣掉 core 自己插入的原始
//!   羅馬字候選，混打取目前的清單）。兩邊都保留解碼順序；只有共同長度
//!   前綴逐項不同才算差異，長度差距本身不算，cap 截斷另外標記。
//! - [`MismatchDiff`]：畫面的顯示 unit 對不上引擎 hypothesis 的字面。
//!   混打注音 run 以前對不上就整鍵 `return`（人工分叉時 0 diff）；現在
//!   記一筆 [`MismatchDiff`]（畫面的 unit 推不出來，units 就不比），
//!   候選仍用 `last_mixed_candidate` 的按鍵片段照比。
//!
//! 新路徑只計算，不採用：[`Session::press`] 的回傳、[`Snapshot`] 與
//! [`Session::commit`] 完全不變；關閉時 `press()` 在 [`Session::shadow_compare`]
//! 第一行就跳開，不碰引擎、不複製字串。
//!
//! 比對範圍（任務簡報「注意」段）：
//!
//! - 只比「單一引擎自己的 hypothesis vs 該 lane 的 rebuild」。三個引擎的
//!   `Hypothesis::score` 目前都是 0，跨引擎排序還不能當真，因此這裡不比較
//!   引擎之間的順序，只看 lane 引擎自己那一條。
//! - `ja` 的 live 與 neural 不在這包比對：它們本來就不走 hypothesis。
//! - `epoch` 用 [`InputContext::epoch`](crate::engine::InputContext::epoch)
//!   （§5：引擎只蓋章，不自己遞增）。
//!
//! 目前不比對的情況（都是「兩邊本來就不同尺度」，不是引擎 bug）：
//!
//! - **純英數 lane**：[`AsciiEngine`](crate::engine::AsciiEngine) 只建模
//!   字面 run，`Session` 的混打管線會重新切段並轉換（`nih` → にㄘ、
//!   `he` → へ）。純英數 lane 直接跳過。但「整段 run 都是注音音節」的混打
//!   ZH run（例如日文 commit 後打 `su3`）會當成注音 lane 比 surface／units。
//! - **日文 lane 有未完成羅馬字**：`JaEngine` 把停在 pending 的單獨 `n`
//!   先當 `ん`（hypothesis 是當前世代的提議），`Session` 還原樣顯示按鍵。
//! - **舊路徑的注音引擎只用預設 `ScoreContext`**：`Session` 的 `zh_ctx`
//!   （與 `zh_lm`）還沒接進 `ZhEngine`，非預設的 `zh_ctx` 會讓舊路徑的
//!   解碼結果不同，因而報出真實差異。這是 Phase 4 接線前的已知限制。
//! - **引擎沒看過的組字前綴**：換 lane 前畫面已經有的字（例如「我」之後才
//!   開注音）不是引擎的輸入。`surface`／`reading` 比對扣掉這段前綴；unit 串
//!   與候選則只在「引擎看到的 run 就是整段組字」時比較，有前綴就跳過
//!   （兩邊範圍不同，比了只會是假差異）。
//! - **候選清單的 core 額外項**：原始輸入（按鍵字面）、模糊音與 phonetic
//!   候選是 `Session` 自己產生的，不是引擎 `candidates()` 的輸出。日文的
//!   原始羅馬字候選在比對前扣掉；注音取的是修剪前的完整解碼清單，本來就
//!   不含原始輸入候選。
//!
//! 每鍵的比對方式：先 `reset()` lane 引擎，再把這條 lane 吃過的整段按鍵流
//! 餵給 [`Router::hypothesize`](crate::engine::Router::hypothesize)（注音用
//! 累積的按鍵、日文用 `ja_run_keys`），取 span 最大的一條當這條 lane 的
//! 新結果。舊路徑那一邊是 rebuild 後的畫面扣掉這段 lane 之前、引擎沒看過
//! 的字面。

use crate::composition::Owner;
use crate::engine::{
    CandidateContext, Hypothesis, LangScript, LanguageId, Provenance, SyllableKey, UnitRange,
};
use crate::key::{Key, KeyCode};
use crate::lang::Lang;
use crate::session::mixed::AsciiPiece;
use crate::session::{DisplayUnit, DisplayUnitMeta, Session};
use crate::zh::keyboard::Keyboard;
use crate::zh::syllable::{class_of, Class, TONE1, UNTONED_MARK};

/// 環形緩衝上限：最多留幾筆 [`ShadowDiff`]。
pub const SHADOW_DIFF_LIMIT: usize = 64;

/// 一邊的組字結果：顯示字面與讀音。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShadowSide {
    /// 顯示字面。
    pub surface: String,
    /// 讀音；注音用空白分隔音節，日文用かな，英數為空。
    pub reading: String,
}

/// 著地假設的摘要；[`SurfaceDiff::hypotheses`] 的元素。
///
/// 不直接暴露 [`Hypothesis`]：那個型別在 `pub(crate) mod engine` 裡，公開
/// 出去會把內部型別漏到 crate 外。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShadowHypothesis {
    /// 產生這個假設的引擎 id。
    pub engine: String,
    /// 顯示字面。
    pub surface: String,
    /// 讀音。
    pub reading: String,
    /// 分數；三個引擎目前都是 0，不能當跨引擎排序用。
    pub score: i64,
}

/// unit 的語言與字形種類；[`crate::engine::Unit`] 的 `LangScript` 與顯示 unit
/// 的 `(lang, meta)` 都映射到這裡。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShadowScript {
    /// 還沒轉換的注音符號。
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

/// unit 的 provenance 鏡像；[`crate::engine::Provenance`] 的公開版本。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShadowProvenance {
    /// 引擎自動產生。
    Auto,
    /// 使用者選過的字。
    User,
}

/// 一個 unit 的比較形狀（引擎 [`crate::engine::Unit`] 的欄位）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShadowUnit {
    /// 原始按鍵。
    pub keys: String,
    /// 顯示字面。
    pub surface: String,
    /// 語言與字形種類。
    pub lang_script: ShadowScript,
    /// 所有權。
    pub provenance: ShadowProvenance,
}

/// 顯示字面／讀音不一致。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SurfaceDiff {
    /// 第幾個被比對的按鍵（從 1 起算）。
    pub key_index: usize,
    /// 這條 lane 的引擎 id。
    pub lane: String,
    /// 舊路徑（rebuild 後）的結果。
    pub expected: ShadowSide,
    /// 新路徑（`hypothesize` 合併後）的結果。
    pub actual: ShadowSide,
    /// 這次 `hypothesize` 的全部結果，除錯用。
    pub hypotheses: Vec<ShadowHypothesis>,
}

/// unit 串不一致：數量或任一 unit 的 `(keys, surface, lang_script,
/// provenance)` 不同。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitsDiff {
    /// 第幾個被比對的按鍵（從 1 起算）。
    pub key_index: usize,
    /// 這條 lane 的引擎 id。
    pub lane: String,
    /// 舊路徑推導出來的 unit 串（引擎粒度）。
    pub expected: Vec<ShadowUnit>,
    /// 引擎 `units()` 的 unit 串。
    pub actual: Vec<ShadowUnit>,
}

/// 舊路徑的顯示 unit 對不上引擎假設的字面。
///
/// 混打注音 run 的畫面尾端找不到引擎的 `surface`（人工分叉、引擎多一個字、
/// 顯示管線走鐘）時記這一筆。以前這種情況整鍵 `return`，等於看不到分叉。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MismatchDiff {
    /// 第幾個被比對的按鍵（從 1 起算）。
    pub key_index: usize,
    /// 這條 lane 的引擎 id。
    pub lane: String,
    /// 引擎這一鍵假設的顯示字面。
    pub surface: String,
    /// 比對當下的畫面；引擎的字面不是它的尾端。
    pub preedit: String,
}

/// 候選字面不一致：比**順序**與**共同長度前綴**。
///
/// 兩邊都保持解碼器給的順序（不做集合排序）。只有「共同長度 `n =
/// min(expected_len, actual_len)` 的前 `n` 項逐項 surface 不同」才算真差異；
/// 長度差距本身不算，記在 [`Self::expected_len`]／[`Self::actual_len`]。
/// 舊路徑 cap 大於引擎 cap 時（例如 production `max_candidates = 200` 對上
/// 注音引擎的 20），多出來的尾巴用 [`Self::cap_truncated`] 標記，不記成差異。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidatesDiff {
    /// 第幾個被比對的按鍵（從 1 起算）。
    pub key_index: usize,
    /// 這條 lane 的引擎 id。
    pub lane: String,
    /// 舊路徑這段 run 的候選字面（保持解碼順序）。
    pub expected: Vec<String>,
    /// 引擎 `candidates(range)` 的候選字面（保持解碼順序）。
    pub actual: Vec<String>,
    /// 舊路徑清單的長度。
    pub expected_len: usize,
    /// 引擎清單的長度。
    pub actual_len: usize,
    /// 舊路徑清單比引擎長（cap 不同），尾巴不是引擎輸出而是被 cap 截掉。
    pub cap_truncated: bool,
}

/// 一次候選比對的結論。
///
/// 只分三種：相同、只有 cap 截斷（不算差異）、真差異。[`CandidatesDiff`] 只在
/// `Diff` 時建立；`CapTruncated` 另外計數讓測試看得到「cap 真的發生過」。
enum CandidateVerdict {
    Match,
    CapTruncated,
    Diff { cap_truncated: bool },
}

/// 順序＋共同長度比對。
///
/// - 兩邊取共同長度 `n` 的前 `n` 項逐項比；任一項不同就是真差異。
/// - 共同前綴相同時，長度差距不算差異；但舊路徑比引擎長代表 cap 截斷，
///   回 [`CandidateVerdict::CapTruncated`]。
fn compare_candidates(expected: &[String], actual: &[String]) -> CandidateVerdict {
    let n = expected.len().min(actual.len());
    let prefix_equal = expected[..n] == actual[..n];
    if !prefix_equal {
        CandidateVerdict::Diff {
            cap_truncated: expected.len() > actual.len(),
        }
    } else if expected.len() > actual.len() {
        CandidateVerdict::CapTruncated
    } else {
        CandidateVerdict::Match
    }
}

/// 一次不一致；三類分開記，不混在一起。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShadowDiff {
    /// 顯示字面或讀音不同。
    Surface(SurfaceDiff),
    /// unit 串不同。
    Units(UnitsDiff),
    /// 候選字面集合不同。
    Candidates(CandidatesDiff),
    /// 畫面對不上引擎字面（混打注音 run 的分叉）。
    Mismatch(MismatchDiff),
}

impl ShadowDiff {
    /// 三類之一的名字；測試與除錯用。
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Surface(_) => "surface",
            Self::Units(_) => "units",
            Self::Candidates(_) => "candidates",
            Self::Mismatch(_) => "mismatch",
        }
    }

    /// 第幾個被比對的按鍵。
    pub fn key_index(&self) -> usize {
        match self {
            Self::Surface(diff) => diff.key_index,
            Self::Units(diff) => diff.key_index,
            Self::Candidates(diff) => diff.key_index,
            Self::Mismatch(diff) => diff.key_index,
        }
    }

    /// 這條 lane 的引擎 id。
    pub fn lane(&self) -> &str {
        match self {
            Self::Surface(diff) => &diff.lane,
            Self::Units(diff) => &diff.lane,
            Self::Candidates(diff) => &diff.lane,
            Self::Mismatch(diff) => &diff.lane,
        }
    }
}

/// 三類差異各自的筆數；[`Session::shadow_diff_counts`] 的回傳。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShadowDiffCounts {
    /// [`SurfaceDiff`] 筆數。
    pub surface: usize,
    /// [`UnitsDiff`] 筆數。
    pub units: usize,
    /// [`CandidatesDiff`] 筆數。
    pub candidates: usize,
    /// [`MismatchDiff`] 筆數；人工分叉時畫面對不上引擎字面。
    pub mismatch: usize,
}

impl ShadowDiffCounts {
    /// 三類合計。
    pub fn total(&self) -> usize {
        self.surface + self.units + self.candidates + self.mismatch
    }
}

/// [`Hypothesis`] 的公開摘要。
fn summarize(hypothesis: &Hypothesis) -> ShadowHypothesis {
    ShadowHypothesis {
        engine: hypothesis.state_token.engine.as_str().to_string(),
        surface: hypothesis.surface.clone(),
        reading: hypothesis.reading.clone(),
        score: hypothesis.score,
    }
}

/// 引擎 [`crate::engine::Unit`] 的比較形狀。
fn shadow_unit_of_engine(unit: &crate::engine::Unit) -> ShadowUnit {
    ShadowUnit {
        keys: unit.keys.to_string(),
        surface: unit.surface.to_string(),
        lang_script: match unit.lang_script {
            LangScript::ZhBopomofo => ShadowScript::ZhBopomofo,
            LangScript::ZhHan => ShadowScript::ZhHan,
            LangScript::JaKana => ShadowScript::JaKana,
            LangScript::JaHan => ShadowScript::JaHan,
            LangScript::EnLatin => ShadowScript::EnLatin,
            LangScript::Literal => ShadowScript::Literal,
        },
        provenance: match unit.provenance {
            Provenance::Auto => ShadowProvenance::Auto,
            Provenance::User => ShadowProvenance::User,
        },
    }
}

/// 顯示 unit 的比較形狀（不攤成符號）。
fn shadow_unit_of_display(unit: &DisplayUnit) -> ShadowUnit {
    ShadowUnit {
        keys: unit.keys.clone(),
        surface: unit.surface.clone(),
        lang_script: match (unit.lang, unit.meta) {
            (Lang::Zh, DisplayUnitMeta::Zhuyin) => ShadowScript::ZhBopomofo,
            (Lang::Zh, _) => ShadowScript::ZhHan,
            (Lang::Ja, DisplayUnitMeta::Kana) => ShadowScript::JaKana,
            (Lang::Ja, _) => ShadowScript::JaHan,
            (Lang::En, _) => ShadowScript::EnLatin,
            _ => ShadowScript::Literal,
        },
        provenance: match unit.owner {
            Owner::User => ShadowProvenance::User,
            Owner::Auto => ShadowProvenance::Auto,
        },
    }
}

/// 一個注音音節的顯示字面攤成逐符號 unit。
///
/// 與 `session/units.rs` 的 `zh_symbol_units` 同一條規則（同類別最後一顆
/// 按鍵是該符號的來源），差別只在鍵盤由 `Session` 傳入，非標準排列也與
/// 引擎一致。讀音不是注音符號（例如漢字）時回空，呼叫端保留原顯示 unit。
fn expand_zh_symbols(
    reading: &str,
    keys: &str,
    owner: Owner,
    keyboard: Keyboard,
) -> Vec<ShadowUnit> {
    let display: String = reading
        .chars()
        .filter(|ch| *ch != TONE1 && *ch != UNTONED_MARK)
        .collect();
    if display.is_empty() || display.chars().any(|ch| class_of(ch) == Class::None) {
        return Vec::new();
    }
    // 類別 → 最後一次按下的鍵；與引擎 `replay()` 的 slot 覆寫規則相同。
    let mut by_class: [Option<char>; 4] = [None; 4];
    for key in keys.chars() {
        let Some(symbol) = keyboard.symbol(key) else {
            continue;
        };
        let class = class_of(symbol);
        if class != Class::None {
            by_class[class as usize - 1] = Some(key);
        }
    }
    let provenance = match owner {
        Owner::User => ShadowProvenance::User,
        Owner::Auto => ShadowProvenance::Auto,
    };
    display
        .chars()
        .map(|symbol| {
            let class = class_of(symbol);
            let key = if class == Class::None {
                symbol.to_string()
            } else {
                by_class[class as usize - 1]
                    .map_or_else(|| symbol.to_string(), |key| key.to_string())
            };
            ShadowUnit {
                keys: key,
                surface: symbol.to_string(),
                lang_script: ShadowScript::ZhBopomofo,
                provenance,
            }
        })
        .collect()
}

/// 候選字面清單：保持解碼順序，去掉重複（保留第一次出現）。
///
/// 不比集合：順序要留著，4a-2 切權威路徑時排序會變。重複項去掉是為了避免
/// 「同一字面出現兩次」被誤判成順序不同；來源兩邊本來都不該有重複。
fn ordered_surfaces(surfaces: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for surface in surfaces {
        if !out.contains(&surface) {
            out.push(surface);
        }
    }
    out
}

impl Session {
    /// 這一段組字是不是「混打管線把注音鍵轉成漢字」的 ZH run。
    ///
    /// 這種 run 的 `zh_lane` 旗標是 false：按鍵走 `AsciiInput`／
    /// `press_char_ascii()`，聲調鍵才在 `AsciiInput` 裡把整串注音鍵收成
    /// `AsciiPiece::Zh` 音節。典型例子是「日文 commit 後打 su3」——grace 把
    /// 第一個小寫鍵交給混打，preedit 已經是 `你`，但 `in_zh_lane()` 仍是
    /// false。
    ///
    /// 判準只認「這一整段 run 的每一個 piece 都是注音音節、沒有待定按鍵、
    /// 也沒有 `zh_lane` 自己的音節」；不是「有漢字就算 zh」。混了字面（例如
    /// `hello` 再接注音）就不算——那是英數 lane 的範圍。
    fn mixed_zh_run(&self) -> bool {
        self.syllables.is_empty()
            && self.ascii.pending().is_empty()
            && !self.ascii.pieces().is_empty()
            && self
                .ascii
                .pieces()
                .iter()
                .all(|piece| matches!(piece, AsciiPiece::Zh(_)))
    }

    /// 目前 lane 的引擎 id；完全沒有組字時回 `None`。
    ///
    /// 日文 lane 優先（與 `Session::press_char_legacy()` 的決策順序相同），
    /// 其次注音 lane（含混打管線轉出來的注音 run），最後是英數／混打。
    pub(super) fn shadow_lane(&self) -> Option<LanguageId> {
        if self.in_ja_lane() {
            Some(LanguageId::JA)
        } else if self.in_zh_lane() || self.mixed_zh_run() {
            Some(LanguageId::ZH)
        } else if self.ascii.typed().is_empty() && self.syllables.is_empty() {
            None
        } else {
            Some(LanguageId::ASCII)
        }
    }

    /// 舊路徑的讀音；與各引擎 `Hypothesis::reading` 同一尺度。
    ///
    /// `run_surface` 只在混打注音 run（`mixed_zh`）用得上：那種 run 的讀音
    /// 不在 `self.syllables`，要從顯示 unit 的 `reading` 取回。
    fn shadow_reading(&self, mixed_zh: bool, run_surface: &str) -> String {
        if mixed_zh {
            match self.shadow_run_units(run_surface) {
                Some(run) => run
                    .iter()
                    .filter_map(|unit| unit.reading.clone())
                    .collect::<Vec<String>>()
                    .join(" "),
                None => String::new(),
            }
        } else if self.in_zh_lane() {
            let mut parts: Vec<String> = self
                .syllables
                .iter()
                .map(|s| s.as_str().to_string())
                .collect();
            let pending = self.zh.pending();
            if !pending.is_empty() {
                parts.push(pending);
            }
            parts.join(" ")
        } else if self.in_ja_lane() {
            self.romaji.units().iter().map(|u| u.as_str()).collect()
        } else {
            String::new()
        }
    }

    /// 畫面上屬於這次 lane run 的顯示 unit。
    ///
    /// run 的顯示就是引擎 hypothesis 的 `surface`；從畫面的尾端往前累積到
    /// 這個字串，前面（引擎沒看過的前綴）不屬於這次 run。對不上時回 `None`：
    /// 寧可比對少一點，也不要拿兩個不同範圍的 unit 串製造假差異。
    fn shadow_run_units(&self, surface: &str) -> Option<&[DisplayUnit]> {
        let units = self.units();
        let mut at = units.len();
        let mut text = String::new();
        while at > 0 && text != surface {
            at -= 1;
            let mut next = units[at].surface.clone();
            next.push_str(&text);
            text = next;
        }
        if text == surface {
            Some(&units[at..])
        } else {
            None
        }
    }

    /// 舊路徑的 unit 串，映射成引擎的粒度；範圍對不上時回 `None`。
    ///
    /// 注音音節在顯示上是一個 unit（漢字或注音字面），引擎則是一個符號一個
    /// unit；這裡把帶注音讀音的顯示 unit 攤成逐符號，其他 lane 原樣保留。
    fn shadow_expected_units(
        &self,
        lane: LanguageId,
        run_surface: &str,
    ) -> Option<Vec<ShadowUnit>> {
        let run = self.shadow_run_units(run_surface)?;
        let keyboard = self.zh.keyboard();
        let mut units = Vec::new();
        for unit in run {
            if lane == LanguageId::ZH && unit.lang == Lang::Zh {
                if let Some(reading) = unit.reading.as_deref() {
                    let symbols = expand_zh_symbols(reading, &unit.keys, unit.owner, keyboard);
                    if !symbols.is_empty() {
                        units.extend(symbols);
                        continue;
                    }
                }
            }
            units.push(shadow_unit_of_display(unit));
        }
        Some(units)
    }

    /// 舊路徑這段 run 的候選字面（保持解碼順序）；兩邊範圍對不上時回 `None`。
    ///
    /// 只有「引擎看到的 run 就是整段組字」時才比：否則舊路徑的清單涵蓋引擎
    /// 沒看過的前綴，兩邊清單本來就不同。注音取修剪前的完整解碼清單；日文
    /// 取目前清單並扣掉 core 插入的原始羅馬字候選（那不是引擎的輸出）。
    ///
    /// 混打注音 run（`mixed_zh`）用畫面上的候選清單：重建時它已由
    /// [`LanguageEngine::candidates_for`](crate::engine::LanguageEngine::candidates_for)
    /// 產生，shadow 拿同一段按鍵再問一次引擎，兩邊逐項比。
    fn shadow_expected_candidates(
        &self,
        lane: LanguageId,
        run_surface: &str,
        mixed_zh: bool,
    ) -> Option<Vec<String>> {
        if mixed_zh {
            return Some(ordered_surfaces(
                self.candidates
                    .iter()
                    .map(|candidate| candidate.surface.clone()),
            ));
        }
        let run = self.shadow_run_units(run_surface)?;
        if run.len() != self.units().len() {
            return None;
        }
        let surfaces: Vec<String> = match lane {
            LanguageId::ZH => {
                if self.syllables.is_empty() {
                    Vec::new()
                } else {
                    // `zh_window.full` 是 `trim_zh_candidate_range()` 之前的整段
                    // 解碼清單；清單被修剪到游標範圍，只有它與引擎的整段
                    // `candidates(range)` 同範圍。
                    self.zh_window
                        .as_ref()?
                        .full
                        .iter()
                        .map(|candidate| candidate.surface.clone())
                        .collect()
                }
            }
            _ => {
                let raw = self.ja_cursor_raw_candidate().map(|(raw, _)| raw);
                self.candidates
                    .iter()
                    .filter(|candidate| Some(&candidate.surface) != raw.as_ref())
                    .map(|candidate| candidate.surface.clone())
                    .collect()
            }
        };
        Some(ordered_surfaces(surfaces))
    }

    /// Phase 4 安全網：這一鍵的 shadow 比對。
    ///
    /// 關閉時第一行就回傳；開啟時只讀狀態、跑 hypothesis、比較結果，
    /// 不改任何組字狀態。
    pub(super) fn shadow_compare(&mut self, key: &Key) {
        if !self.config.shadow_hypotheses {
            return;
        }
        let KeyCode::Char(ch) = key.code else {
            // 具名鍵（方向鍵、Enter、Esc、Backspace）不在這包的比對範圍：
            // 舊路徑對它們的重建不是「一段按鍵流的組字結果」。
            self.shadow_reset();
            self.shadow_last_preedit = self.preedit();
            return;
        };
        if key.ctrl || key.alt {
            return;
        }
        let Some(lane) = self.shadow_lane() else {
            self.shadow_reset();
            self.shadow_last_preedit = self.preedit();
            return;
        };
        // ASCII／混打 lane 不在這包比對：[`AsciiEngine`](crate::engine::AsciiEngine)
        // 只建模「字面 run」，而 `Session` 的混打管線會重新切段並轉換
        // （`nih` → にㄘ、`he` → へ）。兩者的顯示本來就不同尺度，比出來的
        // 差異是模型差距，不是引擎 bug。見模組文件「比對範圍」。
        if lane == LanguageId::ASCII {
            self.shadow_reset();
            self.shadow_last_preedit = self.preedit();
            return;
        }
        // 這一鍵是否屬於「混打管線把注音鍵轉成漢字」的 ZH run。這種 run 的
        // 按鍵流在 `AsciiInput`（`ascii.typed()`），不在 `shadow_keys`；它
        // 也沒有 `zh_window`，所以只比 surface／units。
        let mixed_zh = lane == LanguageId::ZH && !self.in_zh_lane();
        // lane 換了：這是一段新的組字，重來。這一段之前的畫面是引擎沒看過的
        // 字面（例如 `我` 之後才開注音），記成前置字面，比對時從畫面扣掉。
        // 日文 lane 例外：`try_japanese_run()` 會把整段羅馬字重播進
        // `romaji`，`ja_run_keys` 就是這條 lane 的完整按鍵流，前面沒有
        // 引擎沒看過的字面。混打注音 run 例外：它從 `AsciiInput` 起算，用
        // `ascii.typed()` 當按鍵流，也不靠 `shadow_prefix`。
        if self.shadow_lane != Some(lane) {
            self.shadow_reset();
            self.shadow_lane = Some(lane);
            self.shadow_prefix = match lane {
                LanguageId::JA => String::new(),
                _ => std::mem::take(&mut self.shadow_last_preedit),
            };
            if let Some(engine) = self.engines.get_mut(lane) {
                engine.reset();
            }
        }
        // 日文 lane 有未完成羅馬字時不比對：[`JaEngine`](crate::engine::JaEngine)
        // 把停在 pending 的單獨 `n` 先當 `ん`（hypothesis 是前世代的提議），
        // `Session` 還原樣顯示按鍵。這是兩邊刻意的表示差距，不是引擎 bug。
        if lane == LanguageId::JA && !self.romaji.pending().is_empty() {
            self.shadow_last_preedit = self.preedit();
            return;
        }
        self.shadow_keys.push(ch);
        self.shadow_key_index += 1;

        // 每鍵重播整段：先清空引擎，餵進目前的按鍵流，狀態才等於「只看過
        // 這些按鍵」。不重的話引擎會把同一鍵吃很多次。注音 lane 的按鍵流
        // 自己累積；日文 lane 用 `ja_run_keys`；混打注音 run 用 `ascii.typed()`。
        let run_keys = match lane {
            LanguageId::JA => self.ja_run_keys.clone(),
            _ if mixed_zh => self.ascii.typed().to_string(),
            _ => self.shadow_keys.clone(),
        };
        if let Some(engine) = self.engines.get_mut(lane) {
            engine.reset();
        }
        let mut context = self.input_context();
        // 重播時這個引擎一定要參與：`active` 直接指向這條 lane。
        context.active = Some(lane);
        let hypotheses = self.engines.hypothesize(&run_keys, &context, context.epoch);
        let Some(actual) = hypotheses
            .iter()
            .filter(|h| h.state_token.engine == lane)
            .max_by_key(|h| (h.span.start, h.span.end))
            .cloned()
        else {
            // 這個引擎沒有對這段按鍵產生假設：沒有可比對的結果。
            self.shadow_last_preedit = self.preedit();
            return;
        };
        #[cfg(test)]
        let actual = {
            // 人工分叉：測試可以讓引擎的 surface 多一個字，驗 shadow 記得到。
            let mut actual = actual;
            if let Some(suffix) = self.shadow_surface_suffix.as_deref() {
                actual.surface.push_str(suffix);
            }
            actual
        };
        let key_index = self.shadow_key_index;
        let lane_name = lane.as_str().to_string();
        let preedit = self.preedit();
        let mut diffs: Vec<ShadowDiff> = Vec::new();
        // 舊路徑這一邊的 surface：普通 lane 是「畫面扣掉引擎沒看過的字面」；
        // 混打注音 run 改用畫面尾端對上引擎 surface 的那一段（同樣是引擎看過
        // 的範圍）。對不上時不再整鍵跳過，記一筆 [`MismatchDiff`]，其餘
        // units／候選照比。
        let mut surface_mismatch = false;
        let expected_surface = if mixed_zh {
            match self.shadow_run_units(&actual.surface) {
                Some(run) => run
                    .iter()
                    .map(|unit| unit.surface.as_str())
                    .collect::<String>(),
                None => {
                    surface_mismatch = true;
                    diffs.push(ShadowDiff::Mismatch(MismatchDiff {
                        key_index,
                        lane: lane_name.clone(),
                        surface: actual.surface.clone(),
                        preedit: preedit.clone(),
                    }));
                    preedit.clone()
                }
            }
        } else {
            preedit
                .strip_prefix(self.shadow_prefix.as_str())
                .unwrap_or(preedit.as_str())
                .to_string()
        };
        let expected = ShadowSide {
            surface: expected_surface,
            reading: self.shadow_reading(mixed_zh, &actual.surface),
        };
        let got = ShadowSide {
            surface: actual.surface.clone(),
            reading: actual.reading.clone(),
        };
        if !surface_mismatch && expected != got {
            diffs.push(ShadowDiff::Surface(SurfaceDiff {
                key_index,
                lane: lane_name.clone(),
                expected,
                actual: got,
                hypotheses: hypotheses.iter().map(summarize).collect(),
            }));
        }
        // 舊路徑這一邊的 units／候選先算好（只讀 Session），再借引擎取另一邊。
        // 兩邊的範圍都以引擎 hypothesis 的 `surface` 對齊：那是引擎實際看過
        // 的這段 run。
        let expected_units = self.shadow_expected_units(lane, &actual.surface);
        let expected_candidates = self.shadow_expected_candidates(lane, &actual.surface, mixed_zh);
        let mut units_checked = false;
        let mut candidates_checked = false;
        let mut cap_truncated = false;
        if expected_units.is_some() || expected_candidates.is_some() {
            if let Some(engine) = self.engines.get_mut(lane) {
                if let Some(expected_units) = expected_units {
                    let actual_units: Vec<ShadowUnit> =
                        engine.units().iter().map(shadow_unit_of_engine).collect();
                    units_checked = true;
                    if actual_units != expected_units {
                        diffs.push(ShadowDiff::Units(UnitsDiff {
                            key_index,
                            lane: lane_name.clone(),
                            expected: expected_units,
                            actual: actual_units,
                        }));
                    }
                }
                if let Some(expected_candidates) = expected_candidates {
                    let actual_candidates = if mixed_zh {
                        // 混打注音 run：用重建時記下的同一段按鍵再問一次
                        // 通用入口，兩邊都保留解碼順序。
                        match self.last_mixed_candidate.as_ref() {
                            Some((keys, raw)) => {
                                let parts = [SyllableKey {
                                    keys,
                                    reading: None,
                                }];
                                let query = CandidateContext {
                                    current: "",
                                    raw,
                                    units: &self.units,
                                    fuzzy_cache: &self.fuzzy_cache,
                                    config: &self.config,
                                    keyboard: self.zh.keyboard(),
                                    syllable_edit: None,
                                    left_context: &self.committed,
                                };
                                ordered_surfaces(
                                    engine
                                        .candidates_for(&parts, &query, &self.hint)
                                        .candidates
                                        .into_iter()
                                        .map(|candidate| candidate.surface),
                                )
                            }
                            None => Vec::new(),
                        }
                    } else {
                        let range_units = engine.units().len();
                        ordered_surfaces(
                            engine
                                .candidates(
                                    UnitRange::new(0, range_units),
                                    &context,
                                    &crate::candidate::LearningHint::none(),
                                )
                                .into_iter()
                                .map(|candidate| candidate.surface),
                        )
                    };
                    candidates_checked = true;
                    match compare_candidates(&expected_candidates, &actual_candidates) {
                        CandidateVerdict::Match => {}
                        CandidateVerdict::CapTruncated => {
                            cap_truncated = true;
                        }
                        CandidateVerdict::Diff {
                            cap_truncated: truncated,
                        } => {
                            cap_truncated = truncated;
                            diffs.push(ShadowDiff::Candidates(CandidatesDiff {
                                key_index,
                                lane: lane_name.clone(),
                                expected_len: expected_candidates.len(),
                                actual_len: actual_candidates.len(),
                                expected: expected_candidates,
                                actual: actual_candidates,
                                cap_truncated: truncated,
                            }));
                        }
                    }
                }
            }
        }
        #[cfg(test)]
        {
            if units_checked {
                self.shadow_units_checked += 1;
            }
            if candidates_checked {
                self.shadow_candidates_checked += 1;
            }
            if cap_truncated {
                self.shadow_cap_truncated += 1;
            }
        }
        #[cfg(not(test))]
        {
            let _ = (units_checked, candidates_checked, cap_truncated);
        }
        for diff in diffs {
            if self.shadow_diffs.len() == SHADOW_DIFF_LIMIT {
                self.shadow_diffs.remove(0);
            }
            self.shadow_diffs.push(diff);
        }
        self.shadow_last_preedit = self.preedit();
    }

    /// 清空 shadow 的按鍵流與 lane；組字結束或換 lane 時呼叫。
    pub(super) fn shadow_reset(&mut self) {
        self.shadow_lane = None;
        self.shadow_keys.clear();
    }

    /// 目前留著的 shadow 不一致；[`SHADOW_DIFF_LIMIT`] 筆環形緩衝。
    pub fn shadow_diffs(&self) -> &[ShadowDiff] {
        &self.shadow_diffs
    }

    /// 三類差異各自的筆數。
    pub fn shadow_diff_counts(&self) -> ShadowDiffCounts {
        let mut counts = ShadowDiffCounts::default();
        for diff in &self.shadow_diffs {
            match diff {
                ShadowDiff::Surface(_) => counts.surface += 1,
                ShadowDiff::Units(_) => counts.units += 1,
                ShadowDiff::Candidates(_) => counts.candidates += 1,
                ShadowDiff::Mismatch(_) => counts.mismatch += 1,
            }
        }
        counts
    }

    /// 比對過幾個按鍵；關閉 shadow 時永遠是 0。
    pub fn shadow_compared(&self) -> usize {
        self.shadow_key_index
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::probe;
    use crate::ja::decode::{JaDecoder, JaWordMatch, JaWordSource};
    use crate::ja::lexicon::JaEntry;
    use crate::key::{Key, KeyCode};
    use crate::lang::Mode;
    use crate::lattice::{InMemoryLexicon, LexEntry};
    use crate::output::Snapshot;
    use crate::session::SessionConfig;
    use std::sync::Arc;

    /// 語料：涵蓋純注音、混打、日文、跨 lane。
    ///
    /// 第三欄代表打完之後再補一個左方向鍵（具名鍵不比對，只驗不會記差異）。
    /// 第二欄的 `\n` 代表按 Enter 後 `commit()`（日文 commit 後接著打注音）。
    /// 語料用 production 預設 `max_candidates`（200），不再釘在 20。
    const CORPUS: [(&str, &str, bool); 11] = [
        ("ji3su3", "ji3su3", false),
        ("su3", "su3", false),
        (";528 ", ";528 ", false),
        ("ji3su3 <left>", "ji3su3", true),
        ("n", "n", false),
        ("hello", "hello", false),
        ("hello+su3", "hellosu3", false),
        ("我hello", "我hello", false),
        ("日文 commit 後 su3", "watashi\nsu3", false),
        ("watashi", "watashi", false),
        ("washi", "washi", false),
    ];

    fn lexicon() -> InMemoryLexicon {
        let mut lex = InMemoryLexicon::new();
        for (surface, reading, cost) in [
            ("我", "ㄨㄛˇ", 0),
            ("你", "ㄋㄧˇ", 0),
            ("蘇", "ㄙㄨ", 0),
            ("好", "ㄏㄠˇ", 0),
        ] {
            lex.push(LexEntry::new(surface, reading, cost, 0));
        }
        lex
    }

    /// 空詞源的日文解碼器：只做原樣輸出（かな），足夠讓日文 lane 成立。
    struct EmptyJaSource;

    impl JaWordSource for EmptyJaSource {
        fn longest_reading_units(&self) -> usize {
            0
        }

        fn matches<'a>(
            &'a self,
            _reading: &[char],
            _start: usize,
            _out: &mut dyn FnMut(JaWordMatch<'a>),
        ) {
        }

        fn exact<'a>(&'a self, _reading: &[char]) -> Vec<JaEntry<'a>> {
            Vec::new()
        }

        fn prefixed<'a>(&'a self, _reading: &[char]) -> Vec<JaEntry<'a>> {
            Vec::new()
        }
    }

    fn config(shadow: bool) -> SessionConfig {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(Arc::new(lexicon()));
        config.ja = Some(Arc::new(JaDecoder::new(Arc::new(EmptyJaSource))));
        config.shadow_hypotheses = shadow;
        config
    }

    fn session(shadow: bool) -> Session {
        Session::new(config(shadow))
    }

    /// 逐鍵送進 session；空白用 `KeyCode::Space`，與外殼的送法一致。
    /// `\n` 代表按 Enter 後 `commit()`（跨 lane 的提交邊界）。
    fn type_into(session: &mut Session, input: &str) -> Vec<Snapshot> {
        let mut snapshots = Vec::new();
        for ch in input.chars() {
            if ch == '\n' {
                snapshots.push(session.press(Key::new(KeyCode::Enter, None, false)));
                let _ = session.commit();
                continue;
            }
            let key = if ch == ' ' {
                Key::new(KeyCode::Space, None, false)
            } else {
                Key::char(ch, false)
            };
            snapshots.push(session.press(key));
        }
        snapshots
    }

    /// 送一整條語料；`left` 為真時最後補一個左方向鍵。
    fn run_case(session: &mut Session, input: &str, left: bool) -> Vec<Snapshot> {
        let mut snapshots = type_into(session, input);
        if left {
            snapshots.push(session.press(Key::new(KeyCode::ArrowLeft, None, false)));
        }
        snapshots
    }

    /// 驗收：語料逐條，開啟 shadow、production 預設 cap 下三類差異合計為 0。
    #[test]
    fn corpus_produces_no_shadow_diffs() {
        for (label, input, left) in CORPUS {
            let mut opened = session(true);
            run_case(&mut opened, input, left);
            let counts = opened.shadow_diff_counts();
            assert_eq!(
                counts.total(),
                0,
                "{label:?} 有 shadow 差異：{:#?}",
                opened.shadow_diffs()
            );
            assert!(opened.shadow_diffs().is_empty(), "{label:?} 的緩衝不是空的");
        }
    }

    /// 比對真的跑過：注音與日文 lane 都有比到，units 與候選也真的進過比對，
    /// 不是永遠跳過的空測試。
    #[test]
    fn corpus_actually_compares_units_and_candidates() {
        let mut keys = 0;
        let mut units = 0;
        let mut candidates = 0;
        for (_, input, left) in CORPUS {
            let mut opened = session(true);
            run_case(&mut opened, input, left);
            keys += opened.shadow_compared();
            units += opened.shadow_units_checked;
            candidates += opened.shadow_candidates_checked;
        }
        assert!(keys > 0, "語料一條都沒比到，測試是空的");
        assert!(units > 0, "units 比對沒跑過，測試是空的");
        assert!(candidates > 0, "候選比對沒跑過，測試是空的");

        // `ji3su3` 六鍵全部在注音 lane，每鍵都比對、也比過 units 與候選。
        let mut opened = session(true);
        type_into(&mut opened, "ji3su3");
        assert_eq!(opened.shadow_compared(), 6);
        assert_eq!(opened.shadow_units_checked, 6);
        assert_eq!(opened.shadow_candidates_checked, 6);

        // 混打注音 run 的候選也比：日文 commit 後打 `su3` 由通用入口產生，
        // shadow 用同一段按鍵重算，正常狀態 0 diff。
        let mut opened = session(true);
        type_into(&mut opened, "watashi\n");
        let before = opened.shadow_candidates_checked;
        type_into(&mut opened, "su3");
        assert!(
            opened.shadow_candidates_checked > before,
            "混打注音 run 要進候選比對，實際 {} → {}",
            before,
            opened.shadow_candidates_checked
        );
        assert!(
            opened.shadow_diffs().is_empty(),
            "日文 commit 後 su3 的正常狀態不得有差異：{:#?}",
            opened.shadow_diffs()
        );

        // 日文 lane 也進得了 units／候選比對。
        let mut opened = session(true);
        type_into(&mut opened, "watashi");
        assert!(opened.shadow_units_checked >= 1);
        assert!(opened.shadow_candidates_checked >= 1);

        // 日文 commit 後打 su3：混打管線把注音鍵轉成漢字，lane 判斷修正後
        // 要比到這些鍵（修正前因為被判成 ascii 而整段跳過）。
        let mut opened = session(true);
        type_into(&mut opened, "watashi\nsu3");
        let after_commit_compared = opened.shadow_compared();
        assert!(
            after_commit_compared > 3,
            "watashi 的日文鍵 + su3 的注音鍵都要比到，實際 {after_commit_compared}"
        );
        assert!(
            opened.shadow_units_checked > 1,
            "日文 commit 後 su3 要進 units 比對，實際 {}",
            opened.shadow_units_checked
        );
        // 這條路徑現在是 0 diff（上面 corpus 已驗）；這裡再確認真的沒記差異。
        assert!(
            opened.shadow_diffs().is_empty(),
            "日文 commit 後 su3 不得有差異：{:#?}",
            opened.shadow_diffs()
        );
    }

    /// 硬性要求 #5：關閉時零差異。同一組語料、同一組按鍵，開關兩邊的逐鍵
    /// `Snapshot` 必須完全相同。
    #[test]
    fn shadow_off_produces_identical_snapshots() {
        for (label, input, left) in CORPUS {
            let mut closed = session(false);
            let mut opened = session(true);
            let closed_snapshots = run_case(&mut closed, input, left);
            let opened_snapshots = run_case(&mut opened, input, left);
            assert_eq!(
                closed_snapshots, opened_snapshots,
                "{label:?} 開關 shadow 的逐鍵快照不同"
            );
            assert_eq!(closed.commit(), opened.commit(), "{label:?} 的 commit 不同");
        }
    }

    /// 硬性要求 #1：關閉時不跑 hypothesis、不比對 units／候選。用 probe 計數證明。
    #[test]
    fn shadow_off_never_hypothesizes_or_compares() {
        probe::reset();
        for (_, input, left) in CORPUS {
            let mut closed = session(false);
            run_case(&mut closed, input, left);
        }
        assert_eq!(
            probe::hypothesize_count(),
            0,
            "shadow 關閉時不得跑 hypothesize"
        );
        for (_, input, left) in CORPUS {
            let mut closed = session(false);
            run_case(&mut closed, input, left);
            assert_eq!(closed.shadow_compared(), 0);
            assert_eq!(closed.shadow_units_checked, 0);
            assert_eq!(closed.shadow_candidates_checked, 0);
            assert!(closed.shadow_diffs().is_empty());
        }

        probe::reset();
        let mut opened = session(true);
        type_into(&mut opened, "ji3su3");
        assert!(
            probe::hypothesize_count() > 0,
            "shadow 開啟時每鍵都要跑 hypothesize"
        );
        assert_eq!(probe::hypothesize_count(), 6, "ji3su3 六鍵，每鍵恰好一次");
    }

    /// shadow 開啟時不增加 `Session` 的重建與注音解碼：比對只跑引擎，
    /// 不碰 `rebuild()`。
    #[test]
    fn shadow_on_adds_no_rebuilds() {
        probe::reset();
        let mut closed = session(false);
        type_into(&mut closed, "ji3su3");
        let closed_rebuilds = probe::rebuild_count();
        let closed_decodes = probe::zh_decode_count();

        probe::reset();
        let mut opened = session(true);
        type_into(&mut opened, "ji3su3");
        assert_eq!(probe::rebuild_count(), closed_rebuilds);
        assert_eq!(probe::zh_decode_count(), closed_decodes);
    }

    /// 硬性要求 #2：不改 production 的預設值。
    #[test]
    fn production_default_is_off() {
        assert!(!SessionConfig::default().shadow_hypotheses);
        assert!(!SessionConfig::new(Mode::Mixed).shadow_hypotheses);
    }

    /// 依讀音逐音節送鍵；測試要用注音輸入而非直接送符號。
    fn type_reading(session: &mut Session, reading: &str) {
        let keyboard = crate::zh::keyboard::Keyboard::standard();
        for syllable in crate::zh::syllable::parse_reading(reading) {
            let keys = keyboard.keys(&syllable).expect("音節要有對應按鍵");
            for ch in keys.chars() {
                session.press(Key::char(ch, false));
            }
        }
    }

    /// 會製造差異的 session：舊路徑把長詞變貴、選單字，引擎用預設
    /// `ScoreContext` 選長詞。用來證明比對真的抓得到不一致。
    fn divergent_session() -> Session {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("台北", "ㄊㄞˊ ㄅㄟˇ", 0, 0));
        lex.push(LexEntry::new("臺", "ㄊㄞˊ", 0, 0));
        lex.push(LexEntry::new("北", "ㄅㄟˇ", 0, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(Arc::new(lex));
        config.max_candidates = 20;
        // 長度折扣反向：長詞變貴，舊路徑改選單字。
        config.zh_ctx = Some(crate::score::ScoreContext {
            length_bonus: -100,
            ..crate::score::ScoreContext::default()
        });
        config.shadow_hypotheses = true;
        Session::new(config)
    }

    /// 候選排序會分歧、但第一名相同的 session。
    ///
    /// 個人釘選把 `泥`（舊路徑專用）拉到 `尼` 前面；引擎不套個人排序，維持
    /// 成本順序。第一名 `你` 兩邊相同，所以只差候選順序、不差字面。
    fn candidate_divergent_session() -> Session {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("你", "ㄋㄧˇ", 0, 0));
        lex.push(LexEntry::new("尼", "ㄋㄧˇ", 10, 0));
        lex.push(LexEntry::new("泥", "ㄋㄧˇ", 20, 0));
        let mut personal = crate::personal::PersonalStore::new();
        personal.note_manual("你", "ㄋㄧˇ", 1);
        personal.note_manual("泥", "ㄋㄧˇ", 1);
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(Arc::new(lex));
        config.personal = personal;
        config.shadow_hypotheses = true;
        Session::new(config)
    }

    /// 混打注音 run 的人工分叉：引擎 surface 多一個字時要記一筆 mismatch。
    ///
    /// 以前 `shadow_run_units` 對不上就整鍵 `return`（人工分叉時 0 diff）；
    /// 現在畫面對不上引擎字面要留下 [`MismatchDiff`]。
    #[test]
    fn mixed_zh_artificial_fork_records_a_diff() {
        let mut session = session(true);
        type_into(&mut session, "watashi\n");
        assert_eq!(
            session.shadow_diff_counts().total(),
            0,
            "前置：日文 lane 正常狀態 0 diff"
        );
        // 人工分叉：讓引擎這一鍵的 surface 多一個字，畫面沒有。
        session.shadow_surface_suffix = Some("叉".to_string());
        type_into(&mut session, "su3");
        let counts = session.shadow_diff_counts();
        assert!(
            counts.mismatch >= 1,
            "人工分叉要記 mismatch，不能靜默跳過：{:#?}",
            session.shadow_diffs()
        );
        let last = session
            .shadow_diffs()
            .iter()
            .rev()
            .find(|diff| diff.kind() == "mismatch")
            .expect("剛才有 mismatch");
        let ShadowDiff::Mismatch(diff) = last else {
            unreachable!();
        };
        assert_eq!(diff.lane, "zh");
        assert!(
            diff.surface.ends_with('叉'),
            "mismatch 要留下引擎多出來的字：{diff:?}"
        );
        assert!(
            !diff.preedit.ends_with('叉'),
            "畫面這一邊不該有那個字：{diff:?}"
        );
    }

    /// 正向對照：真的不一致時要記一筆 surface 差異，不是永遠空。
    #[test]
    fn detects_a_real_divergence() {
        let mut session = divergent_session();
        type_reading(&mut session, "ㄊㄞˊ ㄅㄟˇ");
        assert_eq!(session.preedit(), "臺北", "前置：舊路徑要選單字");
        let diffs = session.shadow_diffs();
        assert!(
            !diffs.is_empty(),
            "引擎選長詞、舊路徑選單字，必須記一筆差異"
        );
        let last = diffs.last().expect("剛才有差異");
        assert_eq!(last.kind(), "surface");
        let ShadowDiff::Surface(diff) = last else {
            panic!("預期 surface 差異，實際 {last:?}");
        };
        assert_eq!(diff.lane, "zh");
        assert_eq!(diff.expected.surface, "臺北");
        assert_eq!(diff.actual.surface, "台北");
        assert!(
            diff.hypotheses.iter().any(|h| h.engine == "zh"),
            "差異要带上引擎自己的假設"
        );
    }

    /// 正向對照：候選**內容**真的不同時要記一筆候選差異（不是永遠跳過）。
    ///
    /// [`candidate_divergent_session`] 用個人釘選把舊路徑的第 2 名換掉，引擎
    /// （不套個人排序）維持成本順序；**第一名相同**所以 surface 不動，只有
    /// 共同長度前綴逐項不同 → 純候選差異。只差長度（cap 截斷）不算，另有測試。
    #[test]
    fn detects_a_real_candidate_divergence() {
        let mut session = candidate_divergent_session();
        type_into(&mut session, "su3");
        assert_eq!(
            session.preedit(),
            "你",
            "前置：兩邊第一名相同，surface 不動"
        );
        let diffs = session.shadow_diffs();
        let candidate = diffs
            .iter()
            .find(|diff| diff.kind() == "candidates")
            .unwrap_or_else(|| panic!("舊路徑與引擎排序不同，必須記候選差異：{diffs:#?}"));
        let ShadowDiff::Candidates(diff) = candidate else {
            unreachable!();
        };
        assert_eq!(diff.lane, "zh");
        assert_eq!(diff.expected_len, diff.expected.len());
        assert_eq!(diff.actual_len, diff.actual.len());
        // 只有候選差，字面不差。
        assert_eq!(
            session.shadow_diff_counts().surface,
            0,
            "第一名相同，不該有 surface 差異：{diffs:#?}"
        );
        // 兩邊第一名相同、第二名被換掉：共同前綴第 2 項不同。
        assert_eq!(diff.expected.first(), diff.actual.first(), "第一名要相同");
        assert_ne!(diff.expected[1], diff.actual[1], "第二名要被換掉");
        // 不是 cap 截斷（兩邊長度相同、內容不同）。
        assert_eq!(diff.expected_len, diff.actual_len);
        assert!(!diff.cap_truncated, "長度相同不會是 cap 截斷");
    }

    /// 候選比對是「順序＋共同長度」：刻意調換順序、或引擎在共同前綴裡少一項
    /// 都要記成差異；只差長度（cap 截斷）不算差異。
    #[test]
    fn compare_candidates_detects_order_and_missing_items() {
        let s = |items: &[&str]| {
            items
                .iter()
                .map(|item| item.to_string())
                .collect::<Vec<_>>()
        };

        // 相同清單：Match。
        assert!(matches!(
            compare_candidates(&s(&["你", "尼", "泥"]), &s(&["你", "尼", "泥"])),
            CandidateVerdict::Match
        ));
        // 刻意調換順序：Diff（共同長度前綴第 2 項就不同）。
        assert!(matches!(
            compare_candidates(&s(&["你", "尼", "泥"]), &s(&["你", "泥", "尼"])),
            CandidateVerdict::Diff { .. }
        ));
        // 引擎在共同前綴裡少一項（不是尾巴被 cap 截掉）：Diff。
        assert!(matches!(
            compare_candidates(&s(&["你", "尼", "泥"]), &s(&["你", "泥"])),
            CandidateVerdict::Diff { .. }
        ));
        // 只差長度、共同前綴相同（引擎比較短）：CapTruncated，不是差異。
        assert!(matches!(
            compare_candidates(&s(&["你", "尼", "泥"]), &s(&["你", "尼"])),
            CandidateVerdict::CapTruncated
        ));
        // 舊路徑比較短、共同前綴相同：Match（長度差不記差異）。
        assert!(matches!(
            compare_candidates(&s(&["你"]), &s(&["你", "尼", "泥"])),
            CandidateVerdict::Match
        ));
    }

    /// production 預設 `max_candidates = 200` 下，自訂 30 個同音字：
    ///
    /// - 正確輸入時 0 diff（舊路徑 cap 大、引擎 cap 20，尾巴只是被 cap 截掉，
    ///   要用 `cap_truncated` 標記，不能記成內容差異）。
    /// - 比對仍敏感：共同前綴被調換時記得出 `CandidatesDiff`（見
    ///   [`compare_candidates_detects_order_and_missing_items`]）。
    #[test]
    fn cap_truncation_is_not_a_candidate_diff() {
        let mut lex = InMemoryLexicon::new();
        // 30 個同音字，成本遞增；引擎 cap 20 只拿得到前 20 個。
        for i in 0..30 {
            lex.push(LexEntry::new(format!("字{i:02}"), "ㄋㄧˇ", i, 0));
        }
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(Arc::new(lex));
        // production 預設 cap（不覆寫，確認它就是 200）。
        assert_eq!(config.max_candidates, 200);
        config.shadow_hypotheses = true;
        let mut session = Session::new(config);
        type_into(&mut session, "su3");
        assert_eq!(session.preedit(), "字00");
        // 正確輸入 0 diff：cap 差異只標記，不記成內容差異。
        assert!(
            session.shadow_diffs().is_empty(),
            "cap 差異不得記成內容差異：{:#?}",
            session.shadow_diffs()
        );
        assert_eq!(session.shadow_diff_counts().total(), 0);
        // 而且 cap 截斷真的發生過（舊路徑 31 項 vs 引擎 20 項），不是空測試。
        assert!(
            session.shadow_cap_truncated > 0,
            "30 個同音字下 cap 截斷一定要被標記"
        );
        assert!(session.shadow_candidates_checked > 0, "候選要比對過");
    }

    /// 環形緩衝：超過 [`SHADOW_DIFF_LIMIT`] 筆時丟最舊的，長度不超過上限。
    #[test]
    fn diff_buffer_is_capped() {
        let mut session = divergent_session();
        for _ in 0..(SHADOW_DIFF_LIMIT * 2) {
            type_reading(&mut session, "ㄊㄞˊ ㄅㄟˇ");
            session.press(Key::new(KeyCode::Escape, None, false));
        }
        assert!(
            !session.shadow_diffs().is_empty(),
            "前置：這個設定應該持續製造差異"
        );
        assert_eq!(
            session.shadow_diffs().len(),
            SHADOW_DIFF_LIMIT,
            "環形緩衝上限 {SHADOW_DIFF_LIMIT} 筆"
        );
    }

    /// 三類差異分開記：不會把所有不一致混成同一筆。
    #[test]
    fn diff_kinds_are_classified() {
        // 純候選差異（第一名相同）：surface 保持 0、candidates 記一筆，
        // `total` 等於環形緩衝筆數（分類不重複、不漏記）。
        let mut session = candidate_divergent_session();
        type_into(&mut session, "su3");
        let counts = session.shadow_diff_counts();
        assert_eq!(counts.surface, 0, "第一名相同不該記 surface 差異");
        assert!(counts.candidates > 0, "候選排序不同要記到 candidates");
        assert_eq!(counts.total(), session.shadow_diffs().len());

        // 另一邊：字面差異確實記在 surface（不是全塞進 candidates）。
        let mut surface = divergent_session();
        type_reading(&mut surface, "ㄊㄞˊ ㄅㄟˇ");
        assert!(
            surface.shadow_diff_counts().surface > 0,
            "字面不同要記到 surface"
        );
    }
}
