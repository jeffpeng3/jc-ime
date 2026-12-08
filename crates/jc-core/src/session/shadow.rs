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
//! - [`CandidatesDiff`]：候選字面集合（順序不比，只比集合）。引擎這一邊是
//!   `candidates(range)` 對整段 run 的結果；舊路徑這一邊是同一段 run 的完整
//!   候選清單（注音取修剪前的 [`Session::zh_window`] 清單，日文取目前清單並扣掉
//!   core 自己插入的原始羅馬字候選）。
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
//! - **英數／混打 lane**：[`AsciiEngine`](crate::engine::AsciiEngine) 只建模
//!   字面 run，`Session` 的混打管線會重新切段並轉換（`nih` → にㄘ、
//!   `he` → へ）。這條 lane 直接跳過。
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

use std::collections::BTreeSet;

use crate::composition::Owner;
use crate::engine::{Hypothesis, LangScript, LanguageId, Provenance, UnitRange};
use crate::key::{Key, KeyCode};
use crate::lang::Lang;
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

/// 候選字面集合不一致（只比集合，不比順序）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidatesDiff {
    /// 第幾個被比對的按鍵（從 1 起算）。
    pub key_index: usize,
    /// 這條 lane 的引擎 id。
    pub lane: String,
    /// 舊路徑這段 run 的候選字面集合（已排序）。
    pub expected: Vec<String>,
    /// 引擎 `candidates(range)` 的候選字面集合（已排序）。
    pub actual: Vec<String>,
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
}

impl ShadowDiff {
    /// 三類之一的名字；測試與除錯用。
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Surface(_) => "surface",
            Self::Units(_) => "units",
            Self::Candidates(_) => "candidates",
        }
    }

    /// 第幾個被比對的按鍵。
    pub fn key_index(&self) -> usize {
        match self {
            Self::Surface(diff) => diff.key_index,
            Self::Units(diff) => diff.key_index,
            Self::Candidates(diff) => diff.key_index,
        }
    }

    /// 這條 lane 的引擎 id。
    pub fn lane(&self) -> &str {
        match self {
            Self::Surface(diff) => &diff.lane,
            Self::Units(diff) => &diff.lane,
            Self::Candidates(diff) => &diff.lane,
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
}

impl ShadowDiffCounts {
    /// 三類合計。
    pub fn total(&self) -> usize {
        self.surface + self.units + self.candidates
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

/// 候選字面集合：去重、排序，讓順序不影響比對。
fn surface_set(surfaces: impl IntoIterator<Item = String>) -> Vec<String> {
    surfaces
        .into_iter()
        .collect::<BTreeSet<String>>()
        .into_iter()
        .collect()
}

impl Session {
    /// 目前 lane 的引擎 id；完全沒有組字時回 `None`。
    ///
    /// 日文 lane 優先（與 `Session::press_char_legacy()` 的決策順序相同），
    /// 其次注音 lane，最後是英數／混打。
    pub(super) fn shadow_lane(&self) -> Option<LanguageId> {
        if self.in_ja_lane() {
            Some(LanguageId::JA)
        } else if self.in_zh_lane() {
            Some(LanguageId::ZH)
        } else if self.ascii.typed().is_empty() && self.syllables.is_empty() {
            None
        } else {
            Some(LanguageId::ASCII)
        }
    }

    /// 舊路徑的讀音；與各引擎 `Hypothesis::reading` 同一尺度。
    fn shadow_reading(&self) -> String {
        if self.in_zh_lane() {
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

    /// 舊路徑這段 run 的候選字面集合；兩邊範圍對不上時回 `None`。
    ///
    /// 只有「引擎看到的 run 就是整段組字」時才比：否則舊路徑的清單涵蓋引擎
    /// 沒看過的前綴，兩邊集合本來就不同。注音取修剪前的完整解碼清單；日文
    /// 取目前清單並扣掉 core 插入的原始羅馬字候選（那不是引擎的輸出）。
    fn shadow_expected_candidates(
        &self,
        lane: LanguageId,
        run_surface: &str,
    ) -> Option<Vec<String>> {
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
        Some(surface_set(surfaces))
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
        // lane 換了：這是一段新的組字，重來。這一段之前的畫面是引擎沒看過的
        // 字面（例如 `我` 之後才開注音），記成前置字面，比對時從畫面扣掉。
        // 日文 lane 例外：`try_japanese_run()` 會把整段羅馬字重播進
        // `romaji`，`ja_run_keys` 就是這條 lane 的完整按鍵流，前面沒有
        // 引擎沒看過的字面。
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
        // 把停在 pending 的單獨 `n` 先當 `ん`（hypothesis 是當前世代的提議），
        // `Session` 還原樣顯示按鍵。這是兩邊刻意的表示差距，不是引擎 bug。
        if lane == LanguageId::JA && !self.romaji.pending().is_empty() {
            self.shadow_last_preedit = self.preedit();
            return;
        }
        self.shadow_keys.push(ch);
        self.shadow_key_index += 1;

        // 每鍵重播整段：先清空引擎，餵進目前的按鍵流，狀態才等於「只看過
        // 這些按鍵」。不重的話引擎會把同一鍵吃很多次。注音 lane 的按鍵流
        // 自己累積；日文 lane 用 `ja_run_keys`。
        let run_keys = match lane {
            LanguageId::JA => self.ja_run_keys.clone(),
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
        let key_index = self.shadow_key_index;
        let lane_name = lane.as_str().to_string();
        let preedit = self.preedit();
        // 畫面扣掉引擎沒看過的字面，才是這條 lane 這段按鍵的顯示。
        let expected_surface = preedit
            .strip_prefix(self.shadow_prefix.as_str())
            .unwrap_or(preedit.as_str())
            .to_string();
        let expected = ShadowSide {
            surface: expected_surface,
            reading: self.shadow_reading(),
        };
        let got = ShadowSide {
            surface: actual.surface.clone(),
            reading: actual.reading.clone(),
        };
        let mut diffs: Vec<ShadowDiff> = Vec::new();
        if expected != got {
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
        let expected_candidates = self.shadow_expected_candidates(lane, &actual.surface);
        let mut units_checked = false;
        let mut candidates_checked = false;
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
                    let range_units = engine.units().len();
                    let actual_candidates = surface_set(
                        engine
                            .candidates(UnitRange::new(0, range_units), &context)
                            .into_iter()
                            .map(|candidate| candidate.surface),
                    );
                    candidates_checked = true;
                    if actual_candidates != expected_candidates {
                        diffs.push(ShadowDiff::Candidates(CandidatesDiff {
                            key_index,
                            lane: lane_name.clone(),
                            expected: expected_candidates,
                            actual: actual_candidates,
                        }));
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
        }
        #[cfg(not(test))]
        {
            let _ = (units_checked, candidates_checked);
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

    /// 語料：任務簡報「要做的事」#4 的九條。
    ///
    /// 第三欄代表打完之後再補一個左方向鍵（具名鍵不比對，只驗不會記差異）。
    const CORPUS: [(&str, &str, bool); 9] = [
        ("ji3su3", "ji3su3", false),
        ("su3", "su3", false),
        (";528 ", ";528 ", false),
        ("ji3su3 <left>", "ji3su3", true),
        ("n", "n", false),
        ("hello", "hello", false),
        ("hello+su3", "hellosu3", false),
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
        config.max_candidates = 20;
        config.ja = Some(Arc::new(JaDecoder::new(Arc::new(EmptyJaSource))));
        config.shadow_hypotheses = shadow;
        config
    }

    fn session(shadow: bool) -> Session {
        Session::new(config(shadow))
    }

    /// 逐鍵送進 session；空白用 `KeyCode::Space`，與外殼的送法一致。
    fn type_into(session: &mut Session, input: &str) -> Vec<Snapshot> {
        let mut snapshots = Vec::new();
        for ch in input.chars() {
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

    /// 驗收：語料九條，開啟 shadow 時三類差異合計為 0。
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

        // 日文 lane 也進得了 units／候選比對。
        let mut opened = session(true);
        type_into(&mut opened, "watashi");
        assert!(opened.shadow_units_checked >= 1);
        assert!(opened.shadow_candidates_checked >= 1);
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

    /// 正向對照：候選集合真的不同時要記一筆候選差異（不是永遠跳過）。
    ///
    /// `max_candidates = 1` 讓舊路徑只留第一名，引擎仍回整份解碼清單。
    #[test]
    fn detects_a_real_candidate_divergence() {
        let mut config = config(true);
        config.max_candidates = 1;
        let mut session = Session::new(config);
        type_into(&mut session, "su3");
        assert_eq!(session.preedit(), "你");
        let diffs = session.shadow_diffs();
        assert!(!diffs.is_empty(), "舊路徑只剩一項，必須記一筆候選差異");
        let last = diffs.last().expect("剛才有差異");
        assert_eq!(last.kind(), "candidates");
        let ShadowDiff::Candidates(diff) = last else {
            panic!("預期 candidates 差異，實際 {last:?}");
        };
        assert_eq!(diff.lane, "zh");
        assert_eq!(diff.expected, vec!["你".to_string()]);
        assert!(
            diff.actual.contains(&"ㄋㄧˇ".to_string()),
            "引擎清單要含字面候選：{:?}",
            diff.actual
        );
        assert!(diff.actual.len() > diff.expected.len());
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
        let mut config = config(true);
        config.max_candidates = 1;
        let mut session = Session::new(config);
        type_into(&mut session, "su3");
        let counts = session.shadow_diff_counts();
        assert_eq!(counts.surface, 0, "這個設定只差候選，不差字面");
        assert!(counts.candidates > 0, "候選差異要記到 candidates");
        assert_eq!(counts.total(), session.shadow_diffs().len());
    }
}
