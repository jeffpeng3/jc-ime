//! 引擎註冊表。
//!
//! 排序一律用 [`LanguageId`] 的字串，不用註冊順序。P1 只註冊 owned adapter：
//! `Box<dyn LanguageEngine + Send + 'static>`，不存 `&'session mut Session`。
//!
//! P1.5 的前導引擎是控制引擎，型別固定、只有一個，放在獨立欄位；路由時
//! 先問它，回 `Claim` 就直接獨佔這一鍵。
//!
//! Phase 3a 起語言引擎的儲存委派給 [`Router`]；註冊表只負責 id 索引與前導
//! 控制引擎。

use std::collections::BTreeMap;

use crate::key::Key;

use super::{Hypothesis, InputContext, LanguageEngine, LanguageId, PrefixEngine, Route, Router};

/// 已註冊的語言引擎集合。
pub struct EngineRegistry {
    router: Router,
    index: BTreeMap<LanguageId, usize>,
    prefix: PrefixEngine,
}

impl Default for EngineRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(dead_code)] // P1 的查詢／走訪 API；P2 的 FanOut 會用。
impl EngineRegistry {
    /// 建立空註冊表；前導控制引擎一定存在。
    pub fn new() -> Self {
        Self {
            router: Router::new(),
            index: BTreeMap::new(),
            prefix: PrefixEngine::new(),
        }
    }

    /// 註冊一個引擎；重複 id 直接 panic。
    ///
    /// 重複註冊是程式設定錯誤，不是使用者輸入；P1 不在執行期降級。
    pub fn register(&mut self, engine: Box<dyn LanguageEngine + Send + 'static>) {
        let id = engine.id();
        assert_ne!(id, LanguageId::PREFIX, "前導引擎由註冊表自己持有");
        assert!(
            !self.index.contains_key(&id),
            "duplicate language engine id: {id}"
        );
        self.index.insert(id, self.router.len());
        self.router.push(engine);
    }

    /// 取得引擎。
    pub fn get(&self, id: LanguageId) -> Option<&dyn LanguageEngine> {
        if id == LanguageId::PREFIX {
            return Some(&self.prefix);
        }
        let at = *self.index.get(&id)?;
        self.router.get(at)
    }

    /// 取得可變引擎；P2 的 `feed()` 會用到。
    pub fn get_mut(&mut self, id: LanguageId) -> Option<&mut (dyn LanguageEngine + 'static)> {
        if id == LanguageId::PREFIX {
            return Some(&mut self.prefix);
        }
        let at = *self.index.get(&id)?;
        self.router
            .get_mut(at)
            .map(|engine| -> &mut (dyn LanguageEngine + 'static) { engine })
    }

    /// 前導控制引擎。
    pub(crate) fn prefix(&self) -> &PrefixEngine {
        &self.prefix
    }

    /// 前導控制引擎（可變）。
    pub(crate) fn prefix_mut(&mut self) -> &mut PrefixEngine {
        &mut self.prefix
    }

    /// 已註冊的 id，依字串排序；含前導引擎。
    pub fn ids(&self) -> Vec<LanguageId> {
        let mut ids: Vec<LanguageId> = self.index.keys().copied().collect();
        ids.push(LanguageId::PREFIX);
        ids.sort();
        ids
    }

    /// 註冊數量；含前導引擎。
    pub fn len(&self) -> usize {
        self.router.len() + 1
    }

    /// 是否沒有任何引擎。
    pub fn is_empty(&self) -> bool {
        false
    }

    /// 對一鍵做 P1 快速路由。
    pub fn route(&mut self, key: &Key, ctx: &InputContext<'_>) -> Route {
        self.router.route(&mut self.prefix, key, ctx)
    }

    /// Phase 4 安全網：對一段按鍵流跑 [`Router::hypothesize`]。
    ///
    /// 只計算，不採用：[`EngineRegistry`] 與 [`Session`](crate::session::Session)
    /// 的組字狀態都不變。前導控制引擎不在這個 router 裡，不參與合併。
    pub(crate) fn hypothesize(
        &mut self,
        keys: &str,
        ctx: &InputContext<'_>,
        epoch: u64,
    ) -> Vec<Hypothesis> {
        #[cfg(test)]
        crate::engine::probe::note_hypothesize();
        self.router.hypothesize(keys, ctx, epoch)
    }
}
