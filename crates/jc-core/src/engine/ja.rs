//! 日文羅馬字引擎 adapter。
//!
//! Phase 3c（shadow）：`feed()` 吃羅馬字按鍵、輸出 [`Hypothesis`]；
//! `candidates()`／`snapshot()`／`boundary()`／`units()` 表達組字狀態。
//!
//! ja-lane（Phase 4）：production 的日文**候選組裝**搬進引擎——
//! `Session::rebuild_ja()` 把統計解碼、門檻、神經判定、學習排序與候選清單
//! 交給 [`JaEngine::assemble_candidates`]（實作在
//! [`crate::engine::ja_candidates`]），逐字変換路徑的同一組組裝交給
//! [`JaEngine::assemble_live_candidates`]。按鍵、顯示狀態（`base`／`segments`／
//! `composition`／`romaji`…）與非同步控制器（[`LiveController`]、Jinen）
//! 仍由 `Session` 持有；`Session` 只分派與縫合（原始輸入候選、composition
//! 同步）。註冊在 registry 的日文引擎只做路由的 `interest()` 判斷。
//!
//! `Send` 的處理：`LiveController`（`ja::live::Controller`）的即時狀態
//! （`Rc` 的神經鉤子與時鐘、`Box<dyn Converter>`）留在 core（`Session::live`），
//! 引擎不持有它；引擎只持有 `Arc<JaDecoder>` 與 [`RomajiInput`]，兩者都是
//! owned 資料，因此 [`JaEngine`] 是 `Send`，可以放進
//! [`super::Router`] 的 `Box<dyn LanguageEngine + Send>`。live 對引擎而言是
//! 輸入而不是狀態：引擎只接手 plan 結果送來時的候選組裝。
//!
//! reading 不進 [`Unit`]（`docs/core-invariants.md` §3）：讀音每次由
//! [`RomajiInput`] 即時算出；引擎內部的 `unit_readings` 只是給
//! `candidates()`／`boundary()` 用的中間值快取，不寫回 unit。
//!
//! 候選排序沿用 ja 既有 rerank：`candidates()` 直接呼叫共用
//! [`JaDecoder`]（詞層重排、統計排序都在解碼器內），引擎不另寫一套排序。

use std::sync::Arc;
use std::time::Instant;

use crate::candidate::{Candidate, CandidateSource};
use crate::ja::decode::{JaCandidateSource, JaClause, JaContext, JaDecoder, JaResult, JaSpan};
use crate::ja::input::{RomajiEvent, RomajiInput};
use crate::key::{Key, KeyCode};
use crate::reading;
use crate::session::DEFAULT_MAX_CANDIDATES;
use crate::zh::han::is_han;

use super::{
    CandidateContext, CandidateOffer, CommitUnit, Cursor, Dir, Hypothesis, InputContext, Interest,
    LaneView, LangScript, LanguageEngine, LanguageId, LanguageSnapshot, Span, StateToken,
    StyleHint, SyllableKey, Unit, UnitRange,
};

/// owned 日文 adapter。
#[derive(Debug)]
#[allow(dead_code)] // production 路由只讀 `lanes`；`feed()`／run 欄位只有測試路徑餵。
pub struct JaEngine {
    id: LanguageId,
    lanes: LaneView,
    revision: u64,
    /// 已吃掉的按鍵流；`Hypothesis::span` 的座標真相（I-3）。
    run_keys: String,
    /// 共用的日文解碼器；`None` 時只做原樣輸出（與 `SessionConfig::ja` 同語意）。
    ///
    /// ja-lane：production 引擎由 `Session::new` 注入，組裝
    /// （`engine::ja_candidates`）用這一份；測試引擎由測試注入。
    pub(crate) decoder: Option<Arc<JaDecoder>>,
    /// 羅馬字組字器：按鍵 → かな讀音單位。reading 的真相，不寫回 unit。
    romaji: RomajiInput,
    /// 目前顯示 unit（每次 `feed()` 重算）。
    units: Vec<Unit>,
    /// 每個 unit 的讀音；引擎內部中間值，不是 [`Unit`] 的欄位。
    unit_readings: Vec<String>,
    /// 文節邊界（unit 座標，半開區間）；`boundary()` 的依據。
    clause_ranges: Vec<UnitRange>,
    /// 最近一次統計轉換的最佳結果；`feed()` 的 hypothesis 從這裡取。
    best: Option<JaResult>,
    /// 最近一次上下文的左文；`JaContext::left` 的來源。
    left_context: Arc<str>,
    /// 最近一次上下文的軟／硬預算；[`LanguageSnapshot`] 帶出去。
    deadline: Option<Instant>,
    /// 最近一次 production 重建的最終候選清單（ja-lane）。
    ///
    /// `Session` 縫完原始輸入候選後用
    /// [`JaEngine::stamp_production_candidates`] 蓋章；
    /// [`LanguageEngine::candidates`] 對整段 run 就回這份，單元測試的引擎
    /// 沒有重建過時仍走原本的即時解碼。
    pub(crate) last_candidates: Vec<Candidate>,
    /// 最近一次 production 重建蓋章的 unit 數。
    ///
    /// [`LanguageEngine::candidates`] 的整段守衛用這個數字，不用 `feed()` 的
    /// `units.len()`：production 引擎從不被 `feed()`，守衛會退化成「`start == 0`
    /// 就回整份」。0 表示還沒重建過。
    pub(crate) last_units: usize,
    /// 最近一次 production 重建的文節群組
    /// （[`ja_clause_groups`](super::ja_candidates::ja_clause_groups)）。
    ///
    /// 一個文節一個 group，不是每個假名一個；區域送出的正確性靠它。
    pub(crate) groups: Vec<UnitRange>,
}

impl Default for JaEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl JaEngine {
    /// 建立日文引擎；沒有解碼器時只做原樣輸出。
    pub fn new() -> Self {
        Self::with_decoder(None)
    }

    /// 建立日文引擎並接上解碼器；`None` 與 [`JaEngine::new`] 相同。
    ///
    /// production 的 ja_engine 由 `Session::new` 經 [`JaEngine::with_production`]
    /// 接線；registry 註冊的引擎用無解碼器的 [`JaEngine::new`]，production
    /// 路由行為不變。
    pub fn with_decoder(decoder: Option<Arc<JaDecoder>>) -> Self {
        Self {
            id: LanguageId::JA,
            lanes: LaneView::default(),
            revision: 0,
            run_keys: String::new(),
            decoder,
            romaji: RomajiInput::new(),
            units: Vec::new(),
            unit_readings: Vec::new(),
            clause_ranges: Vec::new(),
            best: None,
            left_context: Arc::from(""),
            deadline: None,
            last_candidates: Vec::new(),
            last_units: 0,
            groups: Vec::new(),
        }
    }

    /// 注入 production 的日文解碼器（ja-lane：引擎擁有組裝資源）。
    ///
    /// `Session::new` 呼叫；與 `SessionConfig::ja` 是同一份 `Arc`（rerank
    /// 開關已在 `Session::new` 內套好），引擎的候選組裝
    /// （[`JaEngine::assemble_candidates`]）用引擎自己的解碼器，不再借用
    /// `Session`。`new()` 簽名不變，單元測試引擎不受影響。
    pub(crate) fn with_production(decoder: Option<Arc<JaDecoder>>) -> Self {
        Self::with_decoder(decoder)
    }

    /// 最近一次 production 重建的文節群組（一個文節一個 group）。
    ///
    /// 局部送出（一個文節整組送出、不切在中間）的依據；目前的候選窗與
    /// 提交路徑尚未讀它，先由 production 重建蓋章保留。
    #[allow(dead_code)]
    pub(crate) fn groups(&self) -> &[UnitRange] {
        &self.groups
    }

    /// §5：epoch 由 `Session` 在 `press()` 入口遞增；引擎只從 ctx 蓋章。
    #[allow(dead_code)] // 只有 `feed()`（測試路徑）會蓋章。
    fn token(&self, ctx: &InputContext<'_>) -> StateToken {
        StateToken {
            engine: self.id,
            epoch: ctx.epoch,
            revision: self.revision,
        }
    }

    /// 目前已完成按鍵的讀音（かな字串）；由 `RomajiInput` 即時算（§3）。
    ///
    /// 停在 pending 的單獨 `n` 暫時視為 `ん`：hypothesis 是當前世代的提議
    /// （§5），下一鍵若改寫（`na` → な）就由新 hypothesis 覆蓋；其他 pending
    /// 前綴（如 `k`）沒有讀音，不納入。`RomajiInput` 的狀態不變。
    fn effective_units(&self) -> (Vec<reading::Unit>, Vec<String>) {
        let mut units: Vec<reading::Unit> = self.romaji.units().to_vec();
        let mut raw: Vec<String> = self.romaji.raw_units().to_vec();
        if self.romaji.pending() == "n" {
            units.push(reading::Unit::new("ん"));
            raw.push("n".to_string());
        }
        (units, raw)
    }

    /// 重算衍生狀態：units、每個 unit 的讀音與文節邊界。
    ///
    /// 只在 `feed()` 接受按鍵後呼叫；這是引擎唯一的狀態推進點，
    /// 因此快取永遠與 `RomajiInput` 一致。
    fn refresh(&mut self) {
        self.units.clear();
        self.unit_readings.clear();
        self.clause_ranges.clear();
        self.best = None;
        let (reading_units, raw) = self.effective_units();
        if reading_units.is_empty() {
            return;
        }
        let clauses = match self.decoder.clone() {
            Some(decoder) => {
                let ctx = JaContext {
                    left: self.left_context.to_string(),
                    right: String::new(),
                };
                let chars: Vec<char> = reading_units
                    .iter()
                    .map(|unit| unit.as_str())
                    .collect::<String>()
                    .chars()
                    .collect();
                let results = decoder.results(&chars, &ctx, DEFAULT_MAX_CANDIDATES);
                match results.first() {
                    Some(best) => {
                        self.best = Some(best.clone());
                        best.clauses.clone()
                    }
                    None => Vec::new(),
                }
            }
            None => Vec::new(),
        };
        build_units(
            &reading_units,
            &raw,
            &clauses,
            &mut self.units,
            &mut self.unit_readings,
            &mut self.clause_ranges,
        );
    }

    /// 目前整段的假設；沒有讀音時回 [`None`]（§4：`None` 就是放手）。
    fn hypothesis(&self, ctx: &InputContext<'_>) -> Option<Hypothesis> {
        let (reading_units, _) = self.effective_units();
        let reading: String = reading_units.iter().map(|unit| unit.as_str()).collect();
        if reading.is_empty() {
            return None;
        }
        let (surface, score) = match self.best.as_ref() {
            Some(best) => (best.surface(), i64::from(best.conversion().cost)),
            None => (reading.clone(), 0),
        };
        Some(Hypothesis {
            span: Span::new(0, self.run_keys.len()),
            surface,
            reading,
            score,
            state_token: self.token(ctx),
        })
    }
}

impl LanguageEngine for JaEngine {
    fn id(&self) -> LanguageId {
        self.id
    }

    fn observe(&mut self, ctx: &InputContext<'_>) {
        self.lanes = ctx.lanes;
    }

    fn interest(&self, key: &Key, ctx: &InputContext<'_>) -> Interest {
        if ctx.lanes.prefix_active {
            return Interest::No;
        }
        let KeyCode::Char(ch) = key.code else {
            return Interest::No;
        };
        // 已擁有這段輸入，或手動 ja_only：這一鍵一定是日文。
        if ctx.active == Some(self.id) || ctx.lanes.ja_only {
            return Interest::Claim;
        }
        // 注音 lane 優先；既有 `press_char()` 也是先看日文，再看注音。
        if ctx.active == Some(LanguageId::ZH) || ctx.lanes.zh_lane {
            return Interest::No;
        }
        // 沒有解碼器時日文不參與，按鍵照既有混打路徑處理。
        if !ctx.lanes.ja_available {
            return Interest::No;
        }
        // 羅馬字前綴至少要兩個小寫 ASCII：目前待定按鍵至少一鍵，這一鍵
        // 再補一鍵。真正的 `kana_for()`／英文詞前綴判斷留到 P2 的 `feed()`。
        if ch.is_ascii_lowercase() && ctx.lanes.ascii_len >= 1 && ctx.lanes.ascii_pieces_empty {
            return Interest::Maybe;
        }
        Interest::No
    }

    fn feed(&mut self, key: &Key, ctx: &InputContext<'_>) -> Option<Hypothesis> {
        if ctx.expired() {
            return None;
        }
        let KeyCode::Char(ch) = key.code else {
            return None;
        };
        self.left_context = Arc::from(ctx.left_context);
        self.deadline = ctx.deadline;
        match self.romaji.press(Key::char(ch, false)) {
            // 羅馬字接不上的按鍵不是日文（§4：`feed()` 回 `None` 就是放手）；
            // 按鍵不進 `run_keys`，與 `Session` 交回混打重算的語意相同。
            RomajiEvent::Rejected => None,
            RomajiEvent::Accepted { .. } => {
                self.run_keys.push(ch);
                self.revision = self.revision.wrapping_add(1);
                self.refresh();
                self.hypothesis(ctx)
            }
        }
    }

    /// 目前的顯示 unit（§3）：漢字詞段是 [`LangScript::JaHan`]，
    /// かな依音節是 [`LangScript::JaKana`]。
    fn units(&self) -> &[Unit] {
        &self.units
    }

    /// 對 core 給的 `range` 產生候選，順序即建議順序（§4、I-7）。
    ///
    /// production 引擎重建過（[`Self::last_units`] > 0）時只認整段快取：
    /// 整段 range 回 [`Self::last_candidates`]（`Session` 縫完原始輸入候選
    /// 後蓋章的最終清單），**局部 range 回空**——快取是整段清單，沒有逐段
    /// 版本，回整份就是放大 range（違反本文件的承諾）。沒有重建過
    /// （單元測試引擎）時走原本的即時解碼。
    ///
    /// 即時解碼的排序沿用 ja 既有 rerank：整段範圍走與
    /// `Session::rebuild_ja()` 同一個 [`JaDecoder::results`]（N-best，解碼器
    /// 內含詞層重排與統計排序）；局部範圍走 [`JaDecoder::candidates`]。
    /// 引擎不重寫排序，也不做顯示組裝（原始羅馬字插入、截斷是 core 的候選
    /// 窗工作，§7.3）。
    fn candidates(
        &mut self,
        range: UnitRange,
        ctx: &InputContext<'_>,
        _hint: &crate::candidate::LearningHint,
    ) -> Vec<Candidate> {
        if self.last_units > 0 {
            // production 重建過的引擎：整段 run 就是使用者看到的那份清單；
            // 局部 range 不放大，回空。
            if range.start == 0 && range.end >= self.last_units {
                return self.last_candidates.clone();
            }
            return Vec::new();
        }
        if ctx.expired() {
            return Vec::new();
        }
        self.left_context = Arc::from(ctx.left_context);
        let Some(decoder) = self.decoder.clone() else {
            return Vec::new();
        };
        // range 是 unit 索引；讀音區間由內部快取 `unit_readings` 換算。
        let start = range.start.min(self.unit_readings.len());
        let end = range.end.clamp(start, self.unit_readings.len());
        if start >= end {
            return Vec::new();
        }
        let reading: String = self.unit_readings[start..end].concat();
        let chars: Vec<char> = reading.chars().collect();
        let ja_ctx = JaContext {
            left: self.left_context.to_string(),
            right: String::new(),
        };
        let pos_table = decoder.pos_table();
        let span = end - start;
        if start == 0 && end == self.unit_readings.len() {
            decoder
                .results(&chars, &ja_ctx, DEFAULT_MAX_CANDIDATES)
                .into_iter()
                .map(|result| {
                    let conversion = result.conversion();
                    let mut candidate = Candidate::new(
                        conversion.surface,
                        reading.clone(),
                        conversion.cost,
                        CandidateSource::Lexicon,
                    )
                    .with_span(span)
                    .with_start(start)
                    .with_language(crate::candidate::LanguageId::Ja);
                    if let (Some(id), Some(table)) = (result.pos_id(), pos_table.clone()) {
                        candidate = candidate.with_pos(id, table);
                    }
                    candidate
                })
                .collect()
        } else {
            decoder
                .candidates(&chars, JaSpan::new(0, chars.len()), &ja_ctx)
                .into_iter()
                .map(|candidate| {
                    Candidate::new(
                        candidate.surface,
                        candidate.reading,
                        candidate.cost,
                        match candidate.source {
                            JaCandidateSource::Predict => CandidateSource::Predicted,
                            JaCandidateSource::Convert => CandidateSource::Lexicon,
                            JaCandidateSource::Hiragana
                            | JaCandidateSource::Katakana
                            | JaCandidateSource::HalfwidthKana => CandidateSource::Literal,
                        },
                    )
                    .with_span(span)
                    .with_start(start)
                    .with_language(crate::candidate::LanguageId::Ja)
                })
                .collect()
        }
    }

    /// 不綁 lane：給一段羅馬字按鍵，日文引擎自己還原かな再解碼。
    ///
    /// 與 [`LanguageEngine::candidates`] 共用 [`JaDecoder`]：候選順序、詞層
    /// 重排與統計排序都在解碼器內，混打不必另外維護一套日文解讀。
    fn candidates_for(
        &mut self,
        keys: &[SyllableKey<'_>],
        ctx: &CandidateContext<'_>,
        _hint: &crate::candidate::LearningHint,
    ) -> CandidateOffer {
        let raw: String = keys.iter().map(|part| part.keys).collect();
        if raw.is_empty() || !raw.chars().all(|ch| ch.is_ascii_alphabetic()) {
            return CandidateOffer::default();
        }
        let mut input = RomajiInput::new();
        for ch in raw.chars() {
            input.press(Key::char(ch, false));
        }
        if !input.pending().is_empty() {
            return CandidateOffer::default();
        }
        let kana: String = input.units().iter().map(|unit| unit.as_str()).collect();
        if kana.is_empty() {
            return CandidateOffer::default();
        }
        let Some(decoder) = self.decoder.clone() else {
            return CandidateOffer::default();
        };
        let chars: Vec<char> = kana.chars().collect();
        let ja_ctx = JaContext {
            left: ctx.left_context.to_string(),
            right: String::new(),
        };
        let span = chars.len();
        let pos_table = decoder.pos_table();
        let candidates: Vec<Candidate> = decoder
            .results(&chars, &ja_ctx, DEFAULT_MAX_CANDIDATES)
            .into_iter()
            .map(|result| {
                let conversion = result.conversion();
                let mut candidate = Candidate::new(
                    conversion.surface,
                    kana.clone(),
                    conversion.cost,
                    CandidateSource::Lexicon,
                )
                .with_span(span)
                .with_start(0)
                .with_language(crate::candidate::LanguageId::Ja);
                if let (Some(id), Some(table)) = (result.pos_id(), pos_table.clone()) {
                    candidate = candidate.with_pos(id, table);
                }
                candidate
            })
            .collect();
        let choices = vec![None; candidates.len()];
        CandidateOffer {
            candidates,
            choices,
        }
    }

    /// owned、便宜的狀態快照（§4）。
    ///
    /// `units` 的 [`LangScript`] 表達哪些是 kana（[`LangScript::JaKana`]）、
    /// 哪些是已轉換漢字（[`LangScript::JaHan`]）。停在 pending 的單獨 `n`
    /// 已經暫時成為 `ん` unit（見 [`JaEngine::effective_units`]）；其他未完成
    /// 羅馬字照 `Session::composed_text()` 的慣例原樣接在 `preedit` 尾巴，
    /// 完成後才成為 unit。游標提議在結尾（插入點）；游標本身由 core 改（I-1）。
    fn snapshot(&self) -> LanguageSnapshot {
        let mut preedit = String::new();
        for unit in &self.units {
            preedit.push_str(&unit.surface);
        }
        let pending = self.romaji.pending();
        if !pending.is_empty() && pending != "n" {
            preedit.push_str(pending);
        }
        LanguageSnapshot {
            keys: Arc::from(self.run_keys.as_str()),
            preedit: Arc::from(preedit.as_str()),
            cursor: Cursor::new(self.units.len(), 0),
            units: self.units.clone().into(),
            left_context: Arc::clone(&self.left_context),
            deadline: self.deadline,
        }
    }

    /// 純函式：給 `at` 與方向，回下一個**文節邊界**提議（§4）。
    ///
    /// 文節邊界點是各文節起點與結尾；游標在文節內部時，往左提議目前文節
    /// 起點（或前一個文節起點），往右提議下一個文節起點。拗音 unit 內部的
    /// かな邊界是 Phase 4 刪除／游標流程的事，這裡不提議。
    fn boundary(&self, at: Cursor, dir: Dir) -> Cursor {
        if self.units.is_empty() {
            return Cursor::new(0, 0);
        }
        let end = self.units.len();
        let unit = at.unit.min(end);
        let mut points: Vec<usize> = self.clause_ranges.iter().map(|range| range.start).collect();
        points.push(end);
        points.sort_unstable();
        points.dedup();
        match dir {
            Dir::Left => points
                .iter()
                .rev()
                .find(|&&point| point < unit || (point == unit && at.offset > 0))
                .map(|&point| Cursor::new(point, 0))
                .unwrap_or(Cursor::new(0, 0)),
            Dir::Right => points
                .iter()
                .find(|&&point| point > unit)
                .map(|&point| Cursor::new(point, 0))
                .unwrap_or(Cursor::new(end, 0)),
        }
    }

    fn commit_unit(&self) -> CommitUnit {
        CommitUnit::Clause
    }

    fn style(&self) -> StyleHint {
        StyleHint::JaKana
    }

    fn reset(&mut self) {
        self.run_keys.clear();
        self.revision = 0;
        self.romaji.reset();
        self.units.clear();
        self.unit_readings.clear();
        self.clause_ranges.clear();
        self.best = None;
        self.last_candidates.clear();
        self.last_units = 0;
        self.groups.clear();
    }
}

/// 從讀音單位、原始按鍵與轉換文節建立顯示 unit。
///
/// 對齊 `session/units.rs` 的 unit 慣例：漢字字連是整個詞典詞一個
/// [`LangScript::JaHan`] unit；かな依音節切（拗音、促音組併成一個
/// [`LangScript::JaKana`] unit）。文節邊界記進 `clause_ranges`。
/// 沒有文節（沒有解碼器或沒有結果）時整段是かな音節，整段一個文節。
fn build_units(
    reading_units: &[reading::Unit],
    raw: &[String],
    clauses: &[JaClause],
    units: &mut Vec<Unit>,
    readings: &mut Vec<String>,
    clause_ranges: &mut Vec<UnitRange>,
) {
    if clauses.is_empty() {
        push_syllable_units(reading_units, raw, units, readings);
        if !units.is_empty() {
            clause_ranges.push(UnitRange::new(0, units.len()));
        }
        return;
    }
    let mut cursor = 0usize;
    for clause in clauses {
        let clause_reading: Vec<char> = clause.reading.chars().collect();
        if clause_reading.is_empty() {
            continue;
        }
        let start = units.len();
        push_clause_units(clause, &clause_reading, raw, cursor, units, readings);
        cursor += clause_reading.len();
        let end = units.len();
        if end > start {
            clause_ranges.push(UnitRange::new(start, end));
        }
    }
    if cursor < reading_units.len() {
        // 文節沒有蓋完讀音（不該發生）：剩下的用音節 unit 補齊，自成一個文節。
        let start = units.len();
        push_syllable_units(&reading_units[cursor..], &raw[cursor..], units, readings);
        if units.len() > start {
            clause_ranges.push(UnitRange::new(start, units.len()));
        }
    }
}

/// 一個文節的顯示 unit：漢字段一個詞、かな段依音節切、其他字元逐字。
///
/// 讀音位置對應鏡像 `session/units.rs` 的 `split_ja_units()`：畫面字元與
/// 文節讀音逐字比對，漢字段吃掉前後かな之間的讀音。
fn push_clause_units(
    clause: &JaClause,
    clause_reading: &[char],
    raw: &[String],
    base: usize,
    units: &mut Vec<Unit>,
    readings: &mut Vec<String>,
) {
    let chars: Vec<char> = clause.surface.chars().collect();
    let mut at = 0usize;
    while at < chars.len() {
        let kind = char_kind(chars[at]);
        let mut end = at + 1;
        while end < chars.len() && char_kind(chars[end]) == kind {
            end += 1;
        }
        match kind {
            CharKind::Han => {
                let read_start = read_pos_before(&chars, clause_reading, at);
                let read_end = read_pos_after(&chars, clause_reading, end)
                    .min(clause_reading.len())
                    .max(read_start);
                let surface: String = chars[at..end].iter().collect();
                let keys = raw_keys(raw, base + read_start..base + read_end)
                    .unwrap_or_else(|| surface.clone());
                let reading: String = clause_reading[read_start..read_end].iter().collect();
                push_unit(units, readings, surface, keys, reading, LangScript::JaHan);
            }
            CharKind::Kana => {
                let read_start = read_pos(&chars, clause_reading, at).unwrap_or(0);
                for (start, stop) in kana_token_groups(&chars[at..end]) {
                    let surface: String = chars[at + start..at + stop].iter().collect();
                    let keys = raw_keys(raw, base + read_start + start..base + read_start + stop)
                        .unwrap_or_else(|| surface.clone());
                    let reading: String = clause_reading
                        .get(read_start + start..read_start + stop)
                        .map(|part| part.iter().collect())
                        .unwrap_or_else(|| surface.clone());
                    push_unit(units, readings, surface, keys, reading, LangScript::JaKana);
                }
            }
            CharKind::Other => {
                for ch in &chars[at..end] {
                    let surface = ch.to_string();
                    push_unit(
                        units,
                        readings,
                        surface.clone(),
                        surface,
                        String::new(),
                        LangScript::Literal,
                    );
                }
            }
        }
        at = end;
    }
}

/// 沒有轉換文節時：讀音依音節切 unit，一個かな一個 unit（促音、小書き
/// 另併）。`RomajiInput` 保證一個讀音單位一個字元；有組合記號時不猜音節
/// 邊界，逐 unit 直接輸出。
fn push_syllable_units(
    reading_units: &[reading::Unit],
    raw: &[String],
    units: &mut Vec<Unit>,
    readings: &mut Vec<String>,
) {
    let chars: Vec<char> = reading_units
        .iter()
        .flat_map(|unit| unit.as_str().chars())
        .collect();
    if chars.len() != reading_units.len() {
        for (index, unit) in reading_units.iter().enumerate() {
            let surface = unit.as_str().to_string();
            let keys = raw
                .get(index)
                .filter(|keys| !keys.is_empty())
                .cloned()
                .unwrap_or_else(|| surface.clone());
            push_unit(
                units,
                readings,
                surface,
                keys,
                String::new(),
                LangScript::JaKana,
            );
        }
        return;
    }
    for (start, stop) in kana_token_groups(&chars) {
        let surface: String = chars[start..stop].iter().collect();
        let keys = raw[start..stop]
            .iter()
            .filter(|keys| !keys.is_empty())
            .cloned()
            .collect::<String>();
        let keys = if keys.is_empty() {
            surface.clone()
        } else {
            keys
        };
        push_unit(
            units,
            readings,
            surface.clone(),
            keys,
            surface,
            LangScript::JaKana,
        );
    }
}

fn push_unit(
    units: &mut Vec<Unit>,
    readings: &mut Vec<String>,
    surface: String,
    keys: String,
    reading: String,
    lang_script: LangScript,
) {
    units.push(Unit {
        keys: keys.into(),
        surface: surface.into(),
        lang_script,
        provenance: super::Provenance::Auto,
    });
    readings.push(reading);
}

/// 讀音單位的原始按鍵；範圍越界時先收斂，全部為空（對不上按鍵）時回
/// [`None`]，呼叫端退回字面當 keys（與 `session/units.rs` 的 fallback 相同）。
fn raw_keys(raw: &[String], span: std::ops::Range<usize>) -> Option<String> {
    let start = span.start.min(raw.len());
    let end = span.end.clamp(start, raw.len());
    if start >= end {
        return None;
    }
    let keys: String = raw[start..end]
        .iter()
        .filter(|keys| !keys.is_empty())
        .cloned()
        .collect();
    (!keys.is_empty()).then_some(keys)
}

/// 日文片段內的三種字元種類；只有漢字會整段合成一個詞典 unit。
/// 鏡像 `session/units.rs` 的 `JaCharKind`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharKind {
    Han,
    Kana,
    Other,
}

fn char_kind(ch: char) -> CharKind {
    if is_han(ch) {
        CharKind::Han
    } else if is_kana_surface(ch) {
        CharKind::Kana
    } else {
        CharKind::Other
    }
}

/// 可以直接視為日文讀音的顯示字元：かな與長音符。
/// 鏡像 `session/units.rs::is_kana_surface`；Phase 4 統一時再共用。
fn is_kana_surface(ch: char) -> bool {
    is_kana(ch) || ch == 'ー' || ch == 'ｰ'
}

fn is_kana(ch: char) -> bool {
    matches!(ch,
        '\u{3041}'..='\u{3096}'
        | '\u{309d}'..='\u{309f}'
        | '\u{30a1}'..='\u{30fa}'
        | '\u{30fd}'..='\u{30ff}'
        | '\u{ff66}'..='\u{ff9d}'
    )
}

/// 小書きかな（`ゃ`、`ょ`、`っ` 等）；不能當顯示字元讀音的起點。
/// 鏡像 `session/units.rs::is_small_kana`；Phase 4 統一時再共用。
fn is_small_kana(ch: char) -> bool {
    matches!(
        ch,
        'ぁ' | 'ぃ'
            | 'ぅ'
            | 'ぇ'
            | 'ぉ'
            | 'っ'
            | 'ゃ'
            | 'ゅ'
            | 'ょ'
            | 'ゎ'
            | 'ァ'
            | 'ィ'
            | 'ゥ'
            | 'ェ'
            | 'ォ'
            | 'ッ'
            | 'ャ'
            | 'ュ'
            | 'ョ'
            | 'ヮ'
            | 'ｧ'
            | 'ｨ'
            | 'ｩ'
            | 'ｪ'
            | 'ｫ'
            | 'ｯ'
            | 'ｬ'
            | 'ｭ'
            | 'ｮ'
            | 'ヵ'
            | 'ヶ'
    )
}

fn is_sokuon(ch: char) -> bool {
    matches!(ch, 'っ' | 'ッ' | 'ｯ')
}

fn kana_eq(left: char, right: char) -> bool {
    left == right || hiragana(left) == hiragana(right)
}

/// 片假名轉平假名，用來比對畫面與讀音；其他字元原樣回傳。
fn hiragana(ch: char) -> char {
    if ('\u{30a1}'..='\u{30f6}').contains(&ch) {
        char::from_u32(ch as u32 - 0x60).unwrap_or(ch)
    } else {
        ch
    }
}

/// 一個日文片段內的音節邊界（字元索引，半開區間）。
///
/// 只有三種合併：拗音的小書きかな併回前一個音節、促音併到下一個音節、
/// 其餘一個假名一個 unit。鏡像 `session/units.rs::kana_token_groups`；
/// Phase 4 統一時再共用。
fn kana_token_groups(chars: &[char]) -> Vec<(usize, usize)> {
    let mut groups = Vec::new();
    let mut at = 0usize;
    while at < chars.len() {
        let start = at;
        if is_sokuon(chars[at]) && at + 1 < chars.len() {
            // 促音＋後面的假名（含拗音）是一個音節：っか、っきょ。
            at += 2;
            while at < chars.len() && is_small_kana(chars[at]) && !is_sokuon(chars[at]) {
                at += 1;
            }
        } else {
            at += 1;
            while at < chars.len() && is_small_kana(chars[at]) && !is_sokuon(chars[at]) {
                at += 1;
            }
        }
        groups.push((start, at));
    }
    groups
}

/// 畫面第 `index` 個かな字元對應的讀音位置。
/// 鏡像 `session/units.rs::ja_read_pos`。
fn read_pos(chars: &[char], reading: &[char], index: usize) -> Option<usize> {
    let mut cursor = 0usize;
    for (at, ch) in chars.iter().enumerate() {
        if !is_kana_surface(*ch) {
            continue;
        }
        let pos = cursor
            + reading[cursor..]
                .iter()
                .position(|symbol| kana_eq(*symbol, *ch))?;
        if at == index {
            return Some(pos);
        }
        cursor = pos + 1;
    }
    None
}

/// 第 `index` 個字元之前最後一個かな之後的讀音位置；沒有かな時是 0。
/// 鏡像 `session/units.rs::ja_read_start_before`。
fn read_pos_before(chars: &[char], reading: &[char], index: usize) -> usize {
    let mut cursor = 0usize;
    for ch in chars.iter().take(index) {
        if !is_kana_surface(*ch) {
            continue;
        }
        if let Some(pos) = reading[cursor..]
            .iter()
            .position(|symbol| kana_eq(*symbol, *ch))
        {
            cursor += pos + 1;
        }
    }
    cursor.min(reading.len())
}

/// 第 `index` 個字元之後第一個かな的讀音位置；沒有時是讀音長度。
/// 鏡像 `session/units.rs::ja_read_end_after`。
fn read_pos_after(chars: &[char], reading: &[char], index: usize) -> usize {
    let mut cursor = 0usize;
    for (at, ch) in chars.iter().enumerate() {
        if !is_kana_surface(*ch) {
            continue;
        }
        let Some(pos) = reading[cursor..]
            .iter()
            .position(|symbol| kana_eq(*symbol, *ch))
        else {
            break;
        };
        let pos = cursor + pos;
        if at >= index {
            return pos;
        }
        cursor = pos + 1;
    }
    reading.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Router;
    use crate::lang::Mode;

    fn ctx(active: Option<LanguageId>, lanes: LaneView) -> InputContext<'static> {
        InputContext::routing(Mode::Mixed, active, lanes)
    }

    fn ja_lanes() -> LaneView {
        LaneView {
            ascii_empty: false,
            ascii_len: 1,
            ascii_pieces_empty: true,
            syllables_empty: true,
            ja_available: true,
            ..LaneView::default()
        }
    }

    #[test]
    fn romaji_prefix_is_maybe_not_a_claim() {
        let engine = JaEngine::new();
        assert_eq!(
            engine.interest(&Key::char('a', false), &ctx(None, ja_lanes())),
            Interest::Maybe
        );
    }

    #[test]
    fn active_ja_lane_is_a_claim() {
        let engine = JaEngine::new();
        assert_eq!(
            engine.interest(
                &Key::char('a', false),
                &ctx(Some(LanguageId::JA), LaneView::default())
            ),
            Interest::Claim
        );
    }

    #[test]
    fn no_decoder_means_no_participation() {
        let engine = JaEngine::new();
        let lanes = LaneView {
            ascii_empty: false,
            ascii_len: 1,
            ascii_pieces_empty: true,
            ja_available: false,
            ..LaneView::default()
        };
        assert_eq!(
            engine.interest(&Key::char('a', false), &ctx(None, lanes)),
            Interest::No
        );
    }

    #[test]
    fn ja_only_is_a_claim_even_without_a_decoder() {
        let engine = JaEngine::new();
        let lanes = LaneView {
            ja_only: true,
            ..LaneView::default()
        };
        assert_eq!(
            engine.interest(&Key::char('a', false), &ctx(None, lanes)),
            Interest::Claim
        );
    }

    #[test]
    fn zh_lane_excludes_japanese() {
        let engine = JaEngine::new();
        let lanes = LaneView {
            zh_lane: true,
            ..ja_lanes()
        };
        assert_eq!(
            engine.interest(&Key::char('a', false), &ctx(None, lanes)),
            Interest::No
        );
    }

    // ---- Phase 3c shadow：feed / candidates / snapshot / boundary / Send ----

    /// 吃一整串按鍵；回傳最後一個 hypothesis（可能為 `None`）。
    fn feed_all(
        engine: &mut JaEngine,
        keys: &str,
        context: &InputContext<'_>,
    ) -> Option<Hypothesis> {
        let mut last = None;
        for ch in keys.chars() {
            last = engine.feed(&Key::char(ch, false), context);
        }
        last
    }

    fn surfaces(units: &[Unit]) -> Vec<String> {
        units.iter().map(|unit| unit.surface.to_string()).collect()
    }

    fn keys_of(units: &[Unit]) -> Vec<String> {
        units.iter().map(|unit| unit.keys.to_string()).collect()
    }

    #[test]
    fn feed_without_decoder_returns_kana_hypothesis() {
        let mut engine = JaEngine::new();
        let context = ctx(None, ja_lanes());
        let hypothesis = feed_all(&mut engine, "nihon", &context).expect("にほん hypothesis");
        assert_eq!(hypothesis.surface, "にほん");
        assert_eq!(hypothesis.reading, "にほん");
        assert_eq!(hypothesis.score, 0, "沒有解碼器時成本固定 0");
        assert_eq!(hypothesis.span, Span::new(0, "nihon".len()));
        assert_eq!(surfaces(engine.units()), ["に", "ほ", "ん"]);
        assert_eq!(keys_of(engine.units()), ["ni", "ho", "n"]);
    }

    /// 與 `Session::new()` 同語意的解碼器：`ja_rerank` 預設關閉，複製一份
    /// 停用重排（`Session::new()` 對 `config.ja` 做同一件事）。
    fn engine_decoder() -> Option<Arc<JaDecoder>> {
        crate::test_support::ja_decoder()
            .map(|decoder| Arc::new((*decoder).clone().with_rerank_enabled(false)))
    }

    #[test]
    fn rejected_key_is_released_and_not_consumed() {
        let mut engine = JaEngine::new();
        let context = ctx(None, ja_lanes());
        assert_eq!(
            feed_all(&mut engine, "wa", &context).map(|h| h.surface),
            Some("わ".to_string())
        );
        // 具名鍵不是日文按鍵；羅馬字接不上的按鍵也放手（§4：`None` 就是放手）。
        assert_eq!(
            engine.feed(&Key::new(KeyCode::Enter, None, false), &context),
            None
        );
        assert_eq!(engine.feed(&Key::char('1', false), &context), None);
        // 放手的按鍵不進 `run_keys`（I-3：keys 是實際被吃掉的按鍵）。
        assert_eq!(engine.snapshot().keys.as_ref(), "wa");
        assert_eq!(engine.snapshot().preedit.as_ref(), "わ");
    }

    #[test]
    fn pending_romaji_has_no_hypothesis_until_completed() {
        let mut engine = JaEngine::new();
        let context = ctx(None, ja_lanes());
        assert_eq!(
            engine.feed(&Key::char('w', false), &context),
            None,
            "未完成的 `w` 沒有讀音，不產生假設"
        );
        assert!(engine.units().is_empty());
        let hypothesis = engine.feed(&Key::char('a', false), &context).expect("wa");
        assert_eq!(hypothesis.surface, "わ");
    }

    #[test]
    fn nihon_feed_produces_kanji_hypothesis() {
        let Some(decoder) = engine_decoder() else {
            jc_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        let mut engine = JaEngine::with_decoder(Some(decoder));
        let context = ctx(None, ja_lanes());
        let hypothesis = feed_all(&mut engine, "nihon", &context).expect("nihon hypothesis");
        // 尾端的單獨 `n` 暫時視為 `ん`：reading 是にほん、轉換是日本。
        assert_eq!(hypothesis.surface, "日本");
        assert_eq!(hypothesis.reading, "にほん");
        assert!(hypothesis.score > 0, "成本沿用 Candidate::cost 方向");
        assert_eq!(hypothesis.span, Span::new(0, "nihon".len()));
        assert_eq!(surfaces(engine.units()), ["日本"]);
        assert_eq!(keys_of(engine.units()), ["nihon"]);
        assert_eq!(engine.units()[0].lang_script, LangScript::JaHan);
    }

    #[test]
    fn kyou_is_one_han_unit_with_romaji_keys() {
        let Some(decoder) = engine_decoder() else {
            jc_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        let mut engine = JaEngine::with_decoder(Some(decoder));
        let context = ctx(None, ja_lanes());
        let hypothesis = feed_all(&mut engine, "kyou", &context).expect("kyou hypothesis");
        assert_eq!(hypothesis.surface, "今日");
        assert_eq!(hypothesis.reading, "きょう");
        // 詞典詞整段是一個 unit；keys 是產生整個詞的羅馬字（對齊 production）。
        assert_eq!(surfaces(engine.units()), ["今日"]);
        assert_eq!(keys_of(engine.units()), ["kyou"]);
        assert_eq!(engine.units()[0].lang_script, LangScript::JaHan);
        assert_eq!(engine.unit_readings, ["きょう"]);
    }

    #[test]
    fn kka_is_one_syllable_unit() {
        let mut engine = JaEngine::new();
        let context = ctx(None, ja_lanes());
        let hypothesis = feed_all(&mut engine, "kka", &context).expect("kka hypothesis");
        // 促音＋後面的假名是一個音節 unit（對齊 production 的 merge 規則）。
        assert_eq!(surfaces(engine.units()), ["っか"]);
        assert_eq!(keys_of(engine.units()), ["kka"]);
        assert_eq!(engine.units()[0].lang_script, LangScript::JaKana);
        assert_eq!(hypothesis.surface, "っか");
    }

    /// 無解碼器時的音節分組鏡像 `session/units.rs` 的 production 案例：
    /// `kyou` → `きょ`＋`う`（長音不合併）、`watashi` → わ／た／し（一般假名不合併）。
    #[test]
    fn syllable_units_mirror_production_grouping() {
        let mut engine = JaEngine::new();
        let context = ctx(None, ja_lanes());
        feed_all(&mut engine, "kyou", &context);
        assert_eq!(surfaces(engine.units()), ["きょ", "う"]);
        assert_eq!(keys_of(engine.units()), ["kyo", "u"]);
        assert!(engine
            .units()
            .iter()
            .all(|unit| unit.lang_script == LangScript::JaKana));

        let mut engine = JaEngine::new();
        feed_all(&mut engine, "watashi", &context);
        assert_eq!(surfaces(engine.units()), ["わ", "た", "し"]);
        assert_eq!(keys_of(engine.units()), ["wa", "ta", "shi"]);
    }

    /// `watashi` 的 boundary 切在文節邊界：單文節只提議段首段尾；
    /// 多文節時提議落在文節起點，不落在文節內部。
    #[test]
    fn watashi_boundary_at_clause_edges() {
        let Some(decoder) = engine_decoder() else {
            jc_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        let context = ctx(None, ja_lanes());

        // 單文節：私（1 個 unit）。
        let mut engine = JaEngine::with_decoder(Some(Arc::clone(&decoder)));
        feed_all(&mut engine, "watashi", &context);
        assert_eq!(engine.clause_ranges, [UnitRange::new(0, 1)]);
        assert_eq!(
            engine.boundary(Cursor::new(0, 0), Dir::Left),
            Cursor::new(0, 0)
        );
        assert_eq!(
            engine.boundary(Cursor::new(0, 0), Dir::Right),
            Cursor::new(1, 0)
        );
        assert_eq!(
            engine.boundary(Cursor::new(1, 0), Dir::Left),
            Cursor::new(0, 0)
        );
        assert_eq!(
            engine.boundary(Cursor::new(1, 0), Dir::Right),
            Cursor::new(1, 0)
        );

        // 多文節：私|は|ご|オン|に 切成 [0,2) 與 [2,6) 兩個文節。
        let mut engine = JaEngine::with_decoder(Some(decoder));
        feed_all(&mut engine, "watashihagoonni", &context);
        assert_eq!(
            engine.clause_ranges,
            [UnitRange::new(0, 2), UnitRange::new(2, 6)]
        );
        assert_eq!(
            engine.boundary(Cursor::new(1, 0), Dir::Right),
            Cursor::new(2, 0),
            "第一文節內部往右 → 文節邊界"
        );
        assert_eq!(
            engine.boundary(Cursor::new(3, 0), Dir::Left),
            Cursor::new(2, 0),
            "第二文節內部往左 → 文節起點"
        );
        assert_eq!(
            engine.boundary(Cursor::new(2, 0), Dir::Left),
            Cursor::new(0, 0),
            "文節起點再往左 → 前一個邊界"
        );
        assert_eq!(
            engine.boundary(Cursor::new(5, 0), Dir::Right),
            Cursor::new(6, 0),
            "尾端往右 → 段尾"
        );
        assert_eq!(
            engine.boundary(Cursor::new(3, 2), Dir::Left),
            Cursor::new(2, 0),
            "unit 中間的游標先回到文節邊界"
        );
    }

    /// 與既有 `Session::rebuild_ja()` 對同一輸入的候選一致（不比它差）：
    /// 同一解碼器、同一左文、同一排序；引擎只回轉換候選，原始羅馬字插入與
    /// 截斷是 core 的顯示組裝（§7.3），不在引擎裡重寫。
    #[test]
    fn candidates_match_rebuild_ja_top() {
        use crate::session::{Session, SessionConfig};

        let Some(decoder) = engine_decoder() else {
            jc_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja_only = true;
        config.ja = Some(Arc::clone(&decoder));
        config.ja_live.enabled = false;
        let mut session = Session::new(config);
        let mut engine = JaEngine::with_decoder(Some(decoder));
        let context = ctx(None, ja_lanes());
        for ch in "watashi".chars() {
            session.press(Key::char(ch, false));
            engine.feed(&Key::char(ch, false), &context);
        }

        let engine_candidates = engine.candidates(
            UnitRange::new(0, engine.units().len()),
            &context,
            &crate::candidate::LearningHint::none(),
        );
        let mut expected: Vec<Candidate> = session.candidates().to_vec();
        // Session 的顯示組裝把 [1] 固定成游標讀音單位的原始羅馬字
        // （insert_ja_raw_candidate）；引擎不做這一步，比對時扣掉它。
        if expected.len() > 1
            && expected[1].source == CandidateSource::Literal
            && expected[1].surface == "watashi"
        {
            expected.remove(1);
        }
        assert!(!engine_candidates.is_empty(), "引擎候選不得為空");
        assert_eq!(
            engine_candidates.first().map(|c| c.surface.as_str()),
            expected.first().map(|c| c.surface.as_str()),
            "top-1 必須一致"
        );
        assert!(
            engine_candidates.len() >= expected.len(),
            "引擎不做顯示截斷，清單長度只會多不會少：{} >= {}",
            engine_candidates.len(),
            expected.len()
        );
        let shared = engine_candidates.len().min(expected.len()).min(5);
        for (got, want) in engine_candidates.iter().zip(&expected).take(shared) {
            assert_eq!(got.surface, want.surface, "前 {shared} 個候選字面一致");
            assert_eq!(got.cost, want.cost);
            assert_eq!(got.reading, want.reading);
            assert_eq!(got.pos, want.pos);
        }
    }

    #[test]
    fn snapshot_expresses_kana_and_han() {
        let Some(decoder) = engine_decoder() else {
            jc_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        let mut engine = JaEngine::with_decoder(Some(decoder));
        let context = ctx(None, ja_lanes());
        feed_all(&mut engine, "kyouha", &context);
        let snapshot = engine.snapshot();
        // units 的 LangScript 表達已轉換漢字與還沒轉換的かな。
        assert_eq!(
            snapshot
                .units
                .iter()
                .map(|unit| unit.lang_script)
                .collect::<Vec<_>>(),
            [LangScript::JaHan, LangScript::JaKana]
        );
        assert_eq!(snapshot.keys.as_ref(), "kyouha");
        assert_eq!(snapshot.preedit.as_ref(), "今日は");
        assert_eq!(snapshot.cursor, Cursor::new(2, 0), "游標提議在結尾插入點");
        assert_eq!(snapshot.left_context.as_ref(), "");
        assert_eq!(snapshot.deadline, None);
    }

    #[test]
    fn snapshot_keeps_unfinished_romaji_as_tail() {
        let mut engine = JaEngine::new();
        let context = ctx(None, ja_lanes());
        // `n` 已經暫時成為 `ん`；後面的 `k` 沒有讀音，原樣接在尾巴。
        feed_all(&mut engine, "nihonk", &context);
        let snapshot = engine.snapshot();
        assert_eq!(snapshot.keys.as_ref(), "nihonk");
        assert_eq!(snapshot.preedit.as_ref(), "にほんk");
        assert_eq!(surfaces(engine.units()), ["に", "ほ", "ん"]);
        assert_eq!(snapshot.cursor, Cursor::new(3, 0));
    }

    #[test]
    fn reset_clears_composition() {
        let mut engine = JaEngine::new();
        let context = ctx(None, ja_lanes());
        feed_all(&mut engine, "wa", &context);
        assert!(!engine.units().is_empty());
        engine.reset();
        assert!(engine.units().is_empty());
        assert!(engine.clause_ranges.is_empty());
        let snapshot = engine.snapshot();
        assert_eq!(snapshot.keys.as_ref(), "");
        assert_eq!(snapshot.preedit.as_ref(), "");
        // reset 後重新輸入，按鍵與讀音從頭開始。
        let hypothesis = feed_all(&mut engine, "wa", &context).expect("wa");
        assert_eq!(hypothesis.span, Span::new(0, 2));
        assert_eq!(hypothesis.surface, "わ");
    }

    fn assert_send<T: Send>() {}

    /// 通用候選入口（不綁 lane）：`watashi` 按鍵片段走同一個解碼器。
    #[test]
    fn candidates_for_decodes_a_key_fragment() {
        use crate::session::{DisplayUnit, SessionConfig};
        use crate::zh::keyboard::Keyboard;

        let Some(decoder) = engine_decoder() else {
            jc_testdata::report_missing("缺少測試資料：packs/ja-lexicon-mozc-v2.pack");
            return;
        };
        let mut engine = JaEngine::with_decoder(Some(decoder));
        let config = SessionConfig::new(Mode::Mixed);
        let units: Vec<DisplayUnit> = Vec::new();
        let cache = std::cell::RefCell::new(None);
        let ctx = CandidateContext {
            current: "",
            raw: "",
            units: &units,
            fuzzy_cache: &cache,
            config: &config,
            keyboard: Keyboard::standard(),
            syllable_edit: None,
            left_context: "",
        };
        let offer = engine.candidates_for(
            &[SyllableKey {
                keys: "watashi",
                reading: None,
            }],
            &ctx,
            &crate::candidate::LearningHint::none(),
        );
        assert!(
            offer.candidates.iter().any(|c| c.surface == "私"),
            "按鍵片段要解出日文候選：{:?}",
            offer.candidates
        );
        // 未完成羅馬字（`k`）不產生候選。
        let partial = engine.candidates_for(
            &[SyllableKey {
                keys: "k",
                reading: None,
            }],
            &ctx,
            &crate::candidate::LearningHint::none(),
        );
        assert!(partial.candidates.is_empty(), "{:?}", partial.candidates);
    }

    /// `Send` 的驗收：`JaEngine` 是 `Send`，可以放進 `Router` 的
    /// `Box<dyn LanguageEngine + Send>`，而且能跨執行緒餵按鍵。
    #[test]
    fn ja_engine_is_send_and_router_accepts_it() {
        assert_send::<JaEngine>();
        let mut router = Router::new();
        router.push(Box::new(JaEngine::with_decoder(None)));
        assert_eq!(router.len(), 1);

        let engine = JaEngine::with_decoder(None);
        let (surface, snapshot) = std::thread::spawn(move || {
            let mut engine = engine;
            let context = InputContext::routing(Mode::Mixed, None, ja_lanes());
            let mut last = None;
            for ch in "nihon".chars() {
                last = engine.feed(&Key::char(ch, false), &context);
            }
            (last.map(|h| h.surface), engine.snapshot())
        })
        .join()
        .expect("引擎執行緒");
        assert_eq!(surface.as_deref(), Some("にほん"));
        assert_eq!(snapshot.preedit.as_ref(), "にほん");
    }
}
