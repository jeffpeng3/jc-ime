//! 日文候選組裝（ja-lane：組裝在引擎、引擎擁有解碼器）。
//!
//! 這裡集中日文候選產生：統計解碼（`decode_with_gate`）、神經門檻與 Jinen
//! 判定、個人學習排序、候選清單組裝，以及逐字変換路徑的同一組組裝。
//! [`JaEngine`](super::JaEngine) 擁有 [`JaDecoder`]（production 由
//! `Session::new` 注入與 `SessionConfig::ja` 同一份 `Arc`），`Session` 的
//! 日文顯示狀態（`base`／`segments`／`candidates`／`composition`／`romaji`…）
//! 仍由 `Session` 持有——它們同時被混打、游標、提交與逐字変換路徑讀寫——
//! 引擎透過 [`JaAssembly`]（可寫欄位）借用，不整體借用 `Session`。
//!
//! 非同步邊界原樣保留（任務簡報重點）：
//!
//! - **Jinen（neural）**：統計結果永遠先算好；`neural::maybe_convert` 的
//!   epoch 檢查與五條驗證在函式內部，引擎只照既有參數呼叫，不改同步／
//!   非同步語意。
//! - **ja_live（逐字変換）**：[`LiveController`](crate::ja::live::Controller)
//!   持有 `Rc` 鉤子與 debounce／idle 狀態，留在 `Session`；引擎只接手它的
//!   plan 結果送來時的候選組裝
//!   （[`JaEngine::assemble_live_candidates`]）。
//!
//! 游標所在的原始輸入候選（`insert_ja_raw_candidate`）讀顯示游標鏈與
//! `compute_units()`，是 `Session` 的顯示狀態；它由 `Session` 在引擎組裝
//! 完成後縫進清單（縫合，不是組裝）。

use crate::candidate::{Candidate, CandidateSource};
use crate::ja::decode::{decode_with_gate, JaContext, JaResult};
use crate::ja::personal as ja_personal;
use crate::lang::Lang;
use crate::personal::PersonalStore;
use crate::segment::{Script, Segment};
use crate::session::candidate_set::{AssemblyOptions, CandidateSet, SurfaceMatch};
use crate::session::neural::{self, NeuralInput};
use crate::session::units::DisplayUnit;
use crate::session::{SessionConfig, DEFAULT_MAX_CANDIDATES};

use super::ja::JaEngine;
use super::UnitRange;

/// 日文組裝需要的 `Session` 狀態借用。
///
/// 可寫欄位是組裝的輸出（`base`／`segments`／`candidates`／`last_ja_results`）；
/// 唯讀欄位是組裝的輸入。全部由 `Session::rebuild_ja()` 從互相獨位的欄位
/// 建出，引擎不接觸 `Session` 整體。
pub(crate) struct JaAssembly<'a> {
    // ── 唯讀：設定與學習 ──
    /// 設定（`ja_neural`、`learning`、`max_candidates`）。
    pub config: &'a SessionConfig,
    /// 個人學習資料（候選排序與跳過計數）。
    pub personal: &'a PersonalStore,
    /// 已送出的文字尾巴；解碼的左文。
    pub committed: &'a str,
    /// §5 世代號；神經判定的 epoch 檢查用。
    pub epoch: u64,
    // ── 唯讀：本次重建的讀音 ──
    /// 整段讀音（かな字串）；解碼與候選的 `reading`。
    pub reading: &'a str,
    /// 讀音單位數；候選的 `span`。
    pub run_units: usize,
    // ── 可寫：組裝輸出 ──
    /// 已轉換的顯示字串。
    pub base: &'a mut String,
    /// 輸出片段（文節位元組範圍）。
    pub segments: &'a mut Vec<Segment>,
    /// 候選清單（尚未縫進原始輸入候選）。
    pub candidates: &'a mut Vec<Candidate>,
    /// 日文待選結果的快照；提交時用來依文節學習。
    pub last_ja_results: &'a mut Vec<JaResult>,
}

/// [`JaEngine::assemble_candidates`] 的結果。
///
/// `Fallback` 代表統計解碼沒有結果：`base` 已設成讀音原樣，`Session` 只同步
/// composition、不縫原始輸入候選（與搬進引擎前的控制流相同）。
pub(crate) enum JaAssemble {
    /// 完整組裝完成；候選清單已蓋章。
    Assembled,
    /// 沒有轉換結果；`base` 是讀音原樣。
    Fallback,
}

/// 逐字変換路徑的組裝輸入。
pub(crate) struct JaLiveView<'a> {
    /// 設定（`learning`、`max_candidates`）。
    pub config: &'a SessionConfig,
    /// 個人學習資料（候選排序）。
    pub personal: &'a PersonalStore,
    /// 已送出的文字尾巴；解碼的左文。與 `Live::convert_context()` 補的鎖定
    /// 前綴不重疊，這裡不能重複加。
    pub committed: &'a str,
}

/// [`JaEngine::assemble_live_candidates`] 的輸出。
pub(crate) struct JaLiveCandidates {
    /// 統計候選清單（尚未縫進顯示字面與原始輸入候選）。
    pub candidates: Vec<Candidate>,
    /// 日文待選結果的快照。
    pub results: Vec<JaResult>,
    /// 學習真的翻掉第一名時的顯示字面；`None` 表示保留逐字／神經轉換的
    /// 結果，不被統計順序蓋掉。
    pub display_override: Option<String>,
}

/// 依共用的日文學習資料重排 N-best；學習關閉時維持統計順序。
///
/// 排序之後套用弱負向訊號：被反覆跳過的整句不再自動排第一，但仍在候選
/// 清單裡。加上 [`crate::personal::SKIP_LIMIT`] 的判定在個人資料層，這裡
/// 只負責把統計排序的第一名往後移一格。
///
/// 與 `Session` 原 `rank_ja_learning()` 同一份規則；`Session` 與引擎的兩條
/// 路徑（整段重建、逐字変換）都呼叫這裡，不各自重寫。
pub(crate) fn rank_ja_learning(
    results: &mut [JaResult],
    personal: &PersonalStore,
    learning: bool,
    left: &str,
) {
    if !learning {
        return;
    }
    let learning = ja_personal::UnifiedLearning::new(personal);
    learning.rank_results(results, left);
    if results.len() > 1 {
        let top = results[0].surface().to_string();
        if personal.skip_count(&top) >= crate::personal::SKIP_LIMIT {
            results.swap(0, 1);
        }
    }
}

/// 文節群組：每個 [`Segment`]（一個文節在 `base` 上的位元組範圍）映射成
/// 顯示 unit 索引範圍，依序覆蓋全部 unit。
///
/// 一個文節一個 group（不是每個假名一個）：漢字詞段是一個 unit，かな段依
/// 音節切，但同屬一個文節的 unit 不拆。文節邊界對不上 unit 邊界（片段壞了、
/// 或游標插在文節中間）時回 `None`，呼叫端留空不猜。
///
/// 沒有文節蓋到的尾巴（未轉換的讀音）自成一個 group：局部選字只送出整個
/// group，不切在音節中間。
pub(crate) fn ja_clause_groups(
    units: &[DisplayUnit],
    segments: &[Segment],
) -> Option<Vec<UnitRange>> {
    if segments.is_empty() {
        return None;
    }
    let mut groups = Vec::with_capacity(segments.len());
    let mut unit = 0usize;
    let mut byte = 0usize;
    for segment in segments {
        if segment.end <= segment.start || segment.start != byte {
            return None;
        }
        let start = unit;
        while unit < units.len() && byte < segment.end {
            byte += units[unit].surface.len();
            unit += 1;
        }
        if byte != segment.end {
            // 文節邊界落在 unit 中間：不猜。
            return None;
        }
        groups.push(UnitRange::new(start, unit));
    }
    if unit < units.len() {
        groups.push(UnitRange::new(unit, units.len()));
    }
    Some(groups)
}

impl JaEngine {
    /// production 日文重建：統計解碼 → 門檻 → 神經判定 → 學習排序 → 候選。
    ///
    /// 與搬進引擎前的 `Session::rebuild_ja()` 控制流相同：解碼與排序在引擎，
    /// `base`／`segments`／`candidates`／`last_ja_results` 經 [`JaAssembly`]
    /// 寫回 `Session`；composition 同步與原始輸入候選由 `Session` 縫合。
    ///
    /// 神經（Jinen）的非同步邊界不變：統計結果先算好，`neural::maybe_convert`
    /// 的 epoch 檢查與驗證照舊；引擎不改任何一條路徑的同步語意。
    pub(crate) fn assemble_candidates(&mut self, asm: &mut JaAssembly) -> JaAssemble {
        let Some(decoder) = self.decoder.clone() else {
            // 沒有解碼器：原樣輸出。`Session::rebuild_ja()` 自己處理這個
            // 分支（dispatch），這裡只是防御。
            return JaAssemble::Fallback;
        };
        let ctx = JaContext {
            left: asm.committed.to_string(),
            right: String::new(),
        };
        let chars: Vec<char> = asm.reading.chars().collect();
        let max_candidates = asm.config.max_candidates.clamp(1, DEFAULT_MAX_CANDIDATES);
        // 門檻訊號取學習排序前的統計結果，與 gating 實驗一致；學習排序在
        // 下面才套用，不影響這裡的成本與平均候選數。
        let (mut results, gate) = decode_with_gate(&decoder, &chars, &ctx, max_candidates);
        rank_ja_learning(&mut results, asm.personal, asm.config.learning, &ctx.left);
        let Some(best) = results.first() else {
            *asm.base = asm.reading.to_string();
            return JaAssemble::Fallback;
        };
        let baseline = best.surface();
        // 門檻沿用 gating 實驗的訊號：只看最前面兩條原始路徑，詞面相同就
        // 視為沒有備案、一定觸發。這與候選清單的 N-best 分開算。
        let needs_neural = asm.config.ja_neural.enabled && asm.config.ja_neural.runtime.is_some();
        let (statistical_cost, runner_up_cost, mean_candidates) = if needs_neural {
            (
                gate.statistical_cost,
                gate.runner_up_cost,
                gate.mean_candidates,
            )
        } else {
            (
                best.conversion().cost,
                results.get(1).map(|result| result.conversion().cost),
                1.0,
            )
        };
        // 統計結果先算好；只有門檻命中且通過驗證才換成神經輸出。
        //
        // 組字中的未知詞 fallback 會讓半截讀音（例如「きょ」）也產生一條
        // 路徑；那不是完整轉換，送模型只會每鍵呼叫一次。半截讀音的判定
        // 在 `neural::maybe_convert` 內，與逐字変換共用同一條規則。
        let decision = neural::maybe_convert(
            &asm.config.ja_neural,
            &NeuralInput {
                reading: asm.reading,
                left: &ctx.left,
                right: &ctx.right,
                statistical: &baseline,
                statistical_cost,
                runner_up_cost,
                mean_candidates,
                epoch: asm.epoch,
            },
        );
        let replaced = decision.accepted_surface().map(str::to_string);
        *asm.base = replaced.clone().unwrap_or(baseline);
        *asm.segments = if replaced.is_some() {
            // 神經輸出沒有詞邊界；整段當一個文節，避免片段範圍對不上。
            vec![Segment::new(0, asm.base.len(), Lang::Ja, Script::Kana)]
        } else {
            best.conversion().segments
        };
        let pos_table = decoder.pos_table();
        let run_units = asm.run_units;
        let mut hypotheses: Vec<Candidate> = results
            .iter()
            .map(|result| {
                let conversion = result.conversion();
                let mut candidate = Candidate::new(
                    conversion.surface,
                    asm.reading.to_string(),
                    conversion.cost,
                    CandidateSource::Lexicon,
                )
                // 整段日文轉換的候選覆蓋整個 run。
                .with_span(run_units)
                .with_start(0)
                .with_language(crate::candidate::LanguageId::Ja);
                if let (Some(id), Some(table)) = (result.pos_id(), pos_table.clone()) {
                    candidate = candidate.with_pos(id, table);
                }
                candidate
            })
            .collect();
        if let (Some(surface), Some(candidate)) = (replaced, hypotheses.first_mut()) {
            // 顯示與提交都走候選清單，第一名必須跟著換；字面已不是原本的
            // 詞條，詞性一併清掉，避免顯示上一筆的詞性。
            candidate.surface = surface;
            candidate.clear_pos();
        }
        *asm.candidates = CandidateSet::from_hypotheses(
            asm.base.clone(),
            max_candidates,
            SurfaceMatch::Exact,
            hypotheses,
        )
        .assemble(AssemblyOptions::default())
        .into_candidates();
        *asm.last_ja_results = results;
        JaAssemble::Assembled
    }

    /// 逐字変換路徑的候選組裝：統計候選（`decoder.results`）、學習排序與
    /// 顯示覆蓋判定。
    ///
    /// 與搬進引擎前的 `Session::apply_live_plan()` 內嵌區塊相同：左文與
    /// `Live::convert_context()` 補的鎖定前綴不重疊；學習真的翻掉第一名時
    /// 回 `display_override`，否則保留這次逐字／神經轉換的結果，不被統計
    /// 順序蓋掉。`convert` 為 `false` 時不解碼（與原本相同，結果留空）。
    pub(crate) fn assemble_live_candidates(
        &mut self,
        view: &JaLiveView<'_>,
        reading: &str,
        run_units: usize,
        convert: bool,
    ) -> JaLiveCandidates {
        if !convert {
            return JaLiveCandidates {
                candidates: Vec::new(),
                results: Vec::new(),
                display_override: None,
            };
        }
        let Some(decoder) = self.decoder.clone() else {
            return JaLiveCandidates {
                candidates: Vec::new(),
                results: Vec::new(),
                display_override: None,
            };
        };
        let max_candidates = view.config.max_candidates.clamp(1, DEFAULT_MAX_CANDIDATES);
        let chars: Vec<char> = reading.chars().collect();
        let ctx = JaContext {
            left: view.committed.to_string(),
            right: String::new(),
        };
        let mut results = decoder.results(&chars, &ctx, max_candidates);
        let left = view.committed.to_string();
        let before = results.first().map(|result| result.surface());
        rank_ja_learning(&mut results, view.personal, view.config.learning, &left);
        // 學習真的翻掉第一名時，改用學習後的首選；否則保留這次
        // 逐字／神經轉換的結果，不要被統計順序蓋掉。
        let display_override = if results.first().map(|result| result.surface()) != before {
            results.first().map(|result| result.surface())
        } else {
            None
        };
        let pos_table = decoder.pos_table();
        let candidates = results
            .iter()
            .map(|result| {
                let conversion = result.conversion();
                let mut candidate = Candidate::new(
                    conversion.surface,
                    reading.to_string(),
                    conversion.cost,
                    CandidateSource::Lexicon,
                )
                // 逐字変換結果覆蓋整個 run。
                .with_span(run_units)
                .with_start(0)
                .with_language(crate::candidate::LanguageId::Ja);
                if let (Some(id), Some(table)) = (result.pos_id(), pos_table.clone()) {
                    candidate = candidate.with_pos(id, table);
                }
                candidate
            })
            .collect();
        JaLiveCandidates {
            candidates,
            results,
            display_override,
        }
    }

    /// production 重建完成後，用最終的 units 與文節片段同步快取。
    ///
    /// `Session::rebuild()` 在 `sync_units()` 之後呼叫：`assemble_candidates`
    /// 執行時 `Session.units` 還是這一次重建前的舊快照，unit 數與 groups
    /// 必須用 `sync_units()` 後的結果蓋章，守衛才不會拿到上一鍵的數字。
    /// groups 是文節（[`ja_clause_groups`]），不是每個假名。
    pub(crate) fn sync_production_units(&mut self, units: &[DisplayUnit], segments: &[Segment]) {
        self.last_units = units.len();
        self.groups = ja_clause_groups(units, segments).unwrap_or_default();
    }

    /// `Session` 縫完原始輸入候選後，把最終清單蓋進引擎快取。
    ///
    /// [`LanguageEngine::candidates`](super::LanguageEngine::candidates) 對
    /// 整段 run 回這份快取：原始輸入候選（游標所在讀音單位的羅馬字）讀
    /// 顯示游標鏈，由 `Session` 縫進清單後蓋章，引擎不重寫游標邏輯。
    pub(crate) fn stamp_production_candidates(&mut self, candidates: &[Candidate]) {
        self.last_candidates = candidates.to_vec();
    }
}
