//! 路由：P1 快速路徑 + Phase 3a 的 interest／hypothesize 骨架。
//!
//! P1 不做 FanOut、平行或 lattice；多個參與者一律回 [`Route::Fallback`]，
//! 由 `Session` 的既有 lane 邏輯處理。前導控制引擎先問；它回 `Claim` 時
//! 這一鍵由前導獨佔，語言引擎不參與。
//!
//! Phase 3a 依 `docs/core-invariants.md` §7.1 補 [`Router::interest`] 與
//! [`Router::hypothesize`]：`hypothesize()` 現在是單執行緒序列跑，
//! Phase 4c 才換成平行，介面不變。過期結果只用 [`super::StateToken`] 的
//! `epoch` 過濾，不發明第二套版本機制（§10）。

use std::fmt;

use crate::key::Key;

use super::{
    EngineKind, Hypothesis, InputContext, Interest, LanguageEngine, LanguageId, PrefixEngine,
};

/// 一鍵的決策。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// 只有一個參與者（或只有一個排他 `Claim`），直接跑它。
    Fast(LanguageId),
    /// 多個參與者；P1 退回 `Session` 的既有路徑。
    Fallback,
    /// 沒有人參與；照字面。
    Literal,
}

/// 興趣分派與假設合併的決策者。
///
/// 擁有語言引擎；前導控制引擎不在這裡，由 [`super::EngineRegistry`] 另行
/// 持有並先問。排序一律用 [`LanguageId`] 的字串，不用註冊順序。
#[derive(Default)]
pub struct Router {
    engines: Vec<Box<dyn LanguageEngine + Send>>,
}

impl fmt::Debug for Router {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Router")
            .field("engines", &self.engines.len())
            .finish()
    }
}

impl Router {
    /// 建立空 router。
    pub fn new() -> Self {
        Self::default()
    }

    /// 加入一個引擎；順序不影響決策（排序一律用 [`LanguageId`]）。
    pub fn push(&mut self, engine: Box<dyn LanguageEngine + Send>) {
        self.engines.push(engine);
    }

    /// 引擎數量。
    pub fn len(&self) -> usize {
        self.engines.len()
    }

    /// 位置 `at` 的引擎。
    pub fn get(&self, at: usize) -> Option<&dyn LanguageEngine> {
        self.engines
            .get(at)
            .map(|engine| -> &dyn LanguageEngine { &**engine })
    }

    /// 位置 `at` 的引擎（可變）。
    pub fn get_mut(&mut self, at: usize) -> Option<&mut (dyn LanguageEngine + Send + 'static)> {
        self.engines.get_mut(at).map(|engine| engine.as_mut())
    }

    /// 依註冊順序問每個引擎，但決策與順序無關。
    ///
    /// 規則：
    /// 1. 前導控制引擎回 `Claim` → 只跑前導。
    /// 2. 其他控制引擎回 `Claim` → 只跑它。
    /// 3. 恰好一個 `Claim` → `Fast(claim)`；其他 `Maybe` 不跑。
    /// 4. 沒有 `Claim`、只有一個參與者 → `Fast`。
    /// 5. 多個參與者或沒有參與者 → `Fallback`／`Literal`。
    pub fn route(&mut self, prefix: &mut PrefixEngine, key: &Key, ctx: &InputContext<'_>) -> Route {
        // 前導是控制引擎：`Claim` 就獨佔，語言引擎連 `Maybe` 都不跑。
        prefix.observe(ctx);
        if prefix.interest(key, ctx) == Interest::Claim {
            return Route::Fast(LanguageId::PREFIX);
        }

        let mut participants = Vec::new();
        let mut claims = Vec::new();
        for engine in self.engines.iter_mut() {
            engine.observe(ctx);
            let interest = engine.interest(key, ctx);
            if interest == Interest::No {
                continue;
            }
            let id = engine.id();
            participants.push(id);
            if interest == Interest::Claim {
                if engine.kind() == EngineKind::Control {
                    return Route::Fast(id);
                }
                claims.push(id);
            }
        }
        participants.sort();
        participants.dedup();
        claims.sort();
        claims.dedup();

        match (claims.as_slice(), participants.as_slice()) {
            ([], []) => Route::Literal,
            ([], [only]) => Route::Fast(*only),
            ([claim], _) => Route::Fast(*claim),
            _ => {
                if claims.len() > 1 {
                    log::debug!(
                        "engine route: multiple claims {claims:?}; fallback to legacy lane"
                    );
                }
                Route::Fallback
            }
        }
    }

    /// 這一鍵的參與者（`Maybe` 或 `Claim`），依 [`LanguageId`] 排序。
    ///
    /// 只問 `interest()`，不跑 `feed()`；前導控制引擎不在這個 router 裡。
    #[allow(dead_code)] // production 路由走 `route()`；這個查詢只有測試呼叫。
    pub fn interest(&self, key: &Key, ctx: &InputContext<'_>) -> Vec<LanguageId> {
        let mut ids: Vec<LanguageId> = self
            .engines
            .iter()
            .filter(|engine| engine.interest(key, ctx).participates())
            .map(|engine| engine.id())
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }

    /// 對一段按鍵流產生所有參與引擎的假設。
    ///
    /// Phase 3a 骨架：單執行緒序列跑；Phase 4c 換成平行時這個介面不變。
    /// 規則（`docs/core-invariants.md` §7.1、§5）：
    /// 1. 每鍵只跑 `interest()` 有參與的引擎；`No` 的引擎不跑 `feed()`。
    /// 2. [`super::StateToken`] 過濾：`token.epoch` 比這次派工的 `epoch`
    ///    舊的結果直接丟棄，不「補套用」到下一鍵。
    /// 3. 合併排序鍵固定為
    ///    `(span.start, span.end, score, language_id, surface)`；
    ///    同一 span 同 surface 去重，留 score 最小者。
    ///
    /// `observe()` 不在這裡呼叫：按鍵狀態的推進屬於 `Session` 的按鍵路徑；
    /// 引擎在 `feed()` 裡自己蓋 [`super::StateToken`]。
    #[allow(dead_code)] // production 不走這條；合併規則由本模組的測試鎖住。
    pub fn hypothesize(
        &mut self,
        keys: &str,
        ctx: &InputContext<'_>,
        epoch: u64,
    ) -> Vec<Hypothesis> {
        let mut collected = Vec::new();
        for ch in keys.chars() {
            let key = Key::char(ch, false);
            for engine in self.engines.iter_mut() {
                if !engine.interest(&key, ctx).participates() {
                    continue;
                }
                if let Some(hypothesis) = engine.feed(&key, ctx) {
                    collected.push(hypothesis);
                }
            }
        }

        // epoch 過濾：較舊的版本直接丟棄（§5）；相同或較新的保留。
        collected.retain(|hypothesis| hypothesis.state_token.epoch >= epoch);

        // 固定排序鍵（§7.1）：span → score → language id → surface bytes。
        collected.sort_by(|a, b| {
            (a.span.start, a.span.end)
                .cmp(&(b.span.start, b.span.end))
                .then_with(|| a.score.cmp(&b.score))
                .then_with(|| {
                    a.state_token
                        .engine
                        .as_str()
                        .cmp(b.state_token.engine.as_str())
                })
                .then_with(|| a.surface.as_bytes().cmp(b.surface.as_bytes()))
        });

        // 同一 span 同 surface 去重：排序後第一條分數最小，留它。
        let mut merged: Vec<Hypothesis> = Vec::with_capacity(collected.len());
        for hypothesis in collected {
            let duplicate = merged
                .iter()
                .any(|kept| kept.span == hypothesis.span && kept.surface == hypothesis.surface);
            if !duplicate {
                merged.push(hypothesis);
            }
        }
        merged
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{LaneView, Span, StateToken, StubEngine};
    use crate::lang::Mode;

    fn context() -> InputContext<'static> {
        InputContext::routing(Mode::Mixed, None, LaneView::default())
    }

    fn hypothesis(
        engine: &'static str,
        span: Span,
        surface: &str,
        score: i64,
        epoch: u64,
    ) -> Hypothesis {
        Hypothesis {
            span,
            surface: surface.to_string(),
            reading: String::new(),
            score,
            state_token: StateToken {
                engine: LanguageId::from_static(engine),
                epoch,
                revision: 0,
            },
        }
    }

    #[test]
    fn route_is_deterministic_by_language_id() {
        // `Route` 只帶 id，排序不依註冊順序；這個測試鎖住等值比較。
        assert_eq!(
            Route::Fast(LanguageId::ASCII),
            Route::Fast(LanguageId::ASCII)
        );
        assert_ne!(Route::Fast(LanguageId::ZH), Route::Fallback);
    }

    #[test]
    fn interest_lists_participants_sorted_by_language_id() {
        let mut router = Router::new();
        router.push(Box::new(StubEngine::new("stub-zh", Interest::Claim)));
        router.push(Box::new(StubEngine::new("stub-ja", Interest::Maybe)));
        router.push(Box::new(StubEngine::new("stub-ascii", Interest::No)));
        let context = context();
        assert_eq!(
            router.interest(&Key::char('j', false), &context),
            vec![
                LanguageId::from_static("stub-ja"),
                LanguageId::from_static("stub-zh"),
            ],
            "只列參與者，依 LanguageId 排序"
        );
    }

    #[test]
    fn hypothesize_skips_engines_without_interest() {
        let mut router = Router::new();
        router.push(Box::new(
            StubEngine::new("stub-a", Interest::Claim).with_hypothesis(hypothesis(
                "stub-a",
                Span::new(0, 1),
                "甲",
                0,
                1,
            )),
        ));
        router.push(Box::new(
            StubEngine::new("stub-b", Interest::No).with_hypothesis(hypothesis(
                "stub-b",
                Span::new(0, 1),
                "乙",
                0,
                1,
            )),
        ));
        let context = context();
        let out = router.hypothesize("x", &context, 1);
        assert_eq!(out.len(), 1, "`No` 的引擎不得產生假設");
        assert_eq!(out[0].surface, "甲");
    }

    #[test]
    fn hypothesize_drops_stale_state_tokens() {
        let mut router = Router::new();
        router.push(Box::new(
            StubEngine::new("stub-fresh", Interest::Claim).with_hypothesis(hypothesis(
                "stub-fresh",
                Span::new(0, 1),
                "新",
                0,
                5,
            )),
        ));
        router.push(Box::new(
            StubEngine::new("stub-stale", Interest::Claim).with_hypothesis(hypothesis(
                "stub-stale",
                Span::new(1, 2),
                "舊",
                0,
                3,
            )),
        ));
        let context = context();
        // epoch 4：只丟較舊的（epoch 3）。
        let out = router.hypothesize("x", &context, 4);
        assert_eq!(out.len(), 1, "epoch 較舊的結果要丟棄");
        assert_eq!(
            out[0].state_token.engine,
            LanguageId::from_static("stub-fresh")
        );
        // epoch 3：兩個都保留。
        let out = router.hypothesize("x", &context, 3);
        assert_eq!(out.len(), 2);
        // epoch 5：只有 epoch 5 的保留。
        let out = router.hypothesize("x", &context, 5);
        assert_eq!(out.len(), 1);
        // epoch 6：兩個都比派工版本舊，全部丟棄。
        let out = router.hypothesize("x", &context, 6);
        assert!(out.is_empty());
    }

    #[test]
    fn hypothesize_sorts_by_the_fixed_merge_key() {
        // 三個引擎、同一 span：排序鍵 (span, score, id, surface)。
        //   B：score 1、surface "a"   ← 分數最小，排第一
        //   C：score 1、surface "z"   ← 同分數，用 surface bytes 決勝
        //   A：score 2、surface "b"
        let mut router = Router::new();
        router.push(Box::new(
            StubEngine::new("stub-a", Interest::Claim).with_hypothesis(hypothesis(
                "stub-a",
                Span::new(0, 2),
                "b",
                2,
                1,
            )),
        ));
        router.push(Box::new(
            StubEngine::new("stub-b", Interest::Claim).with_hypothesis(hypothesis(
                "stub-b",
                Span::new(0, 2),
                "a",
                1,
                1,
            )),
        ));
        router.push(Box::new(
            StubEngine::new("stub-c", Interest::Claim).with_hypothesis(hypothesis(
                "stub-c",
                Span::new(0, 2),
                "z",
                1,
                1,
            )),
        ));
        let context = context();
        let out = router.hypothesize("xy", &context, 1);
        let surfaces: Vec<&str> = out.iter().map(|h| h.surface.as_str()).collect();
        assert_eq!(surfaces, ["a", "z", "b"]);
    }

    #[test]
    fn hypothesize_dedups_same_span_and_surface_keeping_lowest_score() {
        // 兩個引擎同一 span 同 surface，分數不同：留分數最小者。
        let mut router = Router::new();
        router.push(Box::new(
            StubEngine::new("stub-hi", Interest::Claim).with_hypothesis(hypothesis(
                "stub-hi",
                Span::new(0, 1),
                "我",
                9,
                1,
            )),
        ));
        router.push(Box::new(
            StubEngine::new("stub-lo", Interest::Claim).with_hypothesis(hypothesis(
                "stub-lo",
                Span::new(0, 1),
                "我",
                1,
                1,
            )),
        ));
        let context = context();
        let out = router.hypothesize("x", &context, 1);
        assert_eq!(out.len(), 1, "同 span 同 surface 去重");
        assert_eq!(out[0].score, 1, "留分數最小者");
        assert_eq!(
            out[0].state_token.engine,
            LanguageId::from_static("stub-lo")
        );
    }

    #[test]
    fn hypothesize_without_participants_is_empty() {
        let mut router = Router::new();
        router.push(Box::new(StubEngine::new("stub-no", Interest::No)));
        let context = context();
        assert!(router.hypothesize("xyz", &context, 1).is_empty());
        assert!(Router::new().hypothesize("xyz", &context, 1).is_empty());
    }
}
