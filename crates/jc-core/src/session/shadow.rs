//! Phase 4 安全網：逐鍵 shadow 比對。
//!
//! [`SessionConfig::shadow_hypotheses`](crate::session::SessionConfig::shadow_hypotheses)
//! 開啟時，[`Session::press`] 在既有 rebuild **之後**對目前 lane 的引擎跑一次
//! [`Router::hypothesize`](crate::engine::Router::hypothesize)，把合併結果的
//! `surface`／`reading` 與舊路徑的組字結果對照；不一致記入環形緩衝
//! （[`SHADOW_DIFF_LIMIT`] 筆），供測試與開發者檢查。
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
//!
//! 每鍵的比對方式：先 `reset()` lane 引擎，再把這條 lane 吃過的整段按鍵流
//! 餵給 [`Router::hypothesize`](crate::engine::Router::hypothesize)（注音用
//! 累積的按鍵、日文用 `ja_run_keys`），取 span 最大的一條當這條 lane 的
//! 新結果。舊路徑那一邊是 rebuild 後的畫面扣掉這段 lane 之前、引擎沒看過
//! 的字面。

use crate::engine::{Hypothesis, LanguageId};
use crate::key::{Key, KeyCode};
use crate::session::Session;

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

/// 著地假設的摘要；[`ShadowDiff::hypotheses`] 的元素。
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

/// 一次不一致。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShadowDiff {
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

/// [`Hypothesis`] 的公開摘要。
fn summarize(hypothesis: &Hypothesis) -> ShadowHypothesis {
    ShadowHypothesis {
        engine: hypothesis.state_token.engine.as_str().to_string(),
        surface: hypothesis.surface.clone(),
        reading: hypothesis.reading.clone(),
        score: hypothesis.score,
    }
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

    /// Phase 4 安全網：這一鍵的 shadow 比對。
    ///
    /// 關閉時第一行就回傳；開啟時只讀狀態、跑 hypothesis、比較字串，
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
        if expected != got {
            let diff = ShadowDiff {
                key_index: self.shadow_key_index,
                lane: lane.as_str().to_string(),
                expected,
                actual: got,
                hypotheses: hypotheses.iter().map(summarize).collect(),
            };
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

    /// 語料：任務簡報「要做的事」#4 的七條。
    const CORPUS: [&str; 7] = [
        "ji3su3", "su3", ";528 ", "nihon", "washi", "hello", "我hello",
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

    /// 驗收：語料七條，開啟 shadow 時 `shadow_diffs()` 為空。
    #[test]
    fn corpus_produces_no_shadow_diffs() {
        for input in CORPUS {
            let mut opened = session(true);
            type_into(&mut opened, input);
            let diffs = opened.shadow_diffs();
            assert!(
                diffs.is_empty(),
                "{input:?} 有 {} 筆 shadow 差異：{diffs:#?}",
                diffs.len()
            );
        }
    }

    /// 比對真的跑過：注音與日文 lane 的語料有累到按鍵，不是空測試。
    #[test]
    fn corpus_actually_compares_keys() {
        let mut totals = 0;
        for input in CORPUS {
            let mut opened = session(true);
            type_into(&mut opened, input);
            totals += opened.shadow_compared();
        }
        assert!(totals > 0, "語料一條都沒比到，測試是空的");

        // `ji3su3` 六鍵全部在注音 lane，每鍵都比對。
        let mut opened = session(true);
        type_into(&mut opened, "ji3su3");
        assert_eq!(opened.shadow_compared(), 6);
        // `nihon` 的前兩鍵在注音 lane，後面交回混打／日文。
        let mut opened = session(true);
        type_into(&mut opened, "nihon");
        assert!(opened.shadow_compared() >= 1);
    }

    /// 硬性要求 #5：關閉時零差異。同一組語料、同一組按鍵，開關兩邊的逐鍵
    /// `Snapshot` 必須完全相同。
    #[test]
    fn shadow_off_produces_identical_snapshots() {
        for input in CORPUS {
            let mut closed = session(false);
            let mut opened = session(true);
            let closed_snapshots = type_into(&mut closed, input);
            let opened_snapshots = type_into(&mut opened, input);
            assert_eq!(
                closed_snapshots, opened_snapshots,
                "{input:?} 開關 shadow 的逐鍵快照不同"
            );
            assert_eq!(closed.commit(), opened.commit(), "{input:?} 的 commit 不同");
        }
    }

    /// 硬性要求 #1：關閉時不跑 hypothesis。用 probe 計數證明。
    #[test]
    fn shadow_off_never_hypothesizes() {
        probe::reset();
        for input in CORPUS {
            let mut closed = session(false);
            type_into(&mut closed, input);
        }
        assert_eq!(
            probe::hypothesize_count(),
            0,
            "shadow 關閉時不得跑 hypothesize"
        );
        for input in CORPUS {
            let mut closed = session(false);
            type_into(&mut closed, input);
            assert_eq!(closed.shadow_compared(), 0);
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

    /// 正向對照：真的不一致時要記一筆，不是永遠空。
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
        assert_eq!(last.lane, "zh");
        assert_eq!(last.expected.surface, "臺北");
        assert_eq!(last.actual.surface, "台北");
        assert!(
            last.hypotheses.iter().any(|h| h.engine == "zh"),
            "差異要带上引擎自己的假設"
        );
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
}
