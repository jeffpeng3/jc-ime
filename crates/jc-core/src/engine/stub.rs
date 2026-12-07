//! 測試用 stub 引擎；只在 `cfg(test)` 存在。
//!
//! 回固定 [`Hypothesis`]，讓 [`super::Router`] 的 interest 過濾、epoch 過濾
//! 與多引擎排序能用確定性的輸入驗證。production 不得引用。

use crate::key::Key;

use super::{
    CommitUnit, Hypothesis, InputContext, Interest, LanguageEngine, LanguageId, StyleHint,
};

/// 固定行為的測試引擎。
pub(crate) struct StubEngine {
    id: LanguageId,
    interest: Interest,
    hypothesis: Option<Hypothesis>,
}

impl StubEngine {
    /// 建立一個固定興趣的 stub。
    pub(crate) fn new(id: &'static str, interest: Interest) -> Self {
        Self {
            id: LanguageId::from_static(id),
            interest,
            hypothesis: None,
        }
    }

    /// 讓 `feed()` 回固定假設；不給就回 `None`。
    pub(crate) fn with_hypothesis(mut self, hypothesis: Hypothesis) -> Self {
        self.hypothesis = Some(hypothesis);
        self
    }
}

impl LanguageEngine for StubEngine {
    fn id(&self) -> LanguageId {
        self.id
    }

    fn interest(&self, _key: &Key, _ctx: &InputContext<'_>) -> Interest {
        self.interest
    }

    fn feed(&mut self, _key: &Key, _ctx: &InputContext<'_>) -> Option<Hypothesis> {
        self.hypothesis.clone()
    }

    fn commit_unit(&self) -> CommitUnit {
        CommitUnit::Run
    }

    fn style(&self) -> StyleHint {
        StyleHint::Literal
    }
}
