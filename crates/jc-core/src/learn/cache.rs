//! revision-based LRU。
//!
//! 這個快取只放 `prepare()` 的結果，必須是純快取：命中與未命中拿到的
//! [`LearningHint`] 逐欄相同。做法是把「學習資料的 revision」放進 key，
//! 任何會改動學習資料的事件都遞增 revision，舊 entry 就自然不會再命中，
//! 不需要逐筆失效。
//!
//! key 的另外三個欄位是 `prepare()` 的輸入：語言、按鍵緩衝與左文尾端。
//! 容量固定 [`CACHE_CAPACITY`] 筆，滿了就丟最久沒用到的 entry。

use std::collections::HashMap;
use std::sync::Arc;

use crate::candidate::{LanguageId, LearningHint};

/// 快取容量。
pub const CACHE_CAPACITY: usize = 256;

/// 快取的鍵。
///
/// `revision` 是建立這筆 hint 時的學習資料修訂號；revision 一變，同一個
/// 語言／按鍵／左文也會被視為不同的鍵。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey {
    /// 語言 namespace。
    pub language: LanguageId,
    /// 按鍵緩衝。
    pub keys: String,
    /// 左文尾端。
    pub tail: String,
    /// 建立 hint 時的 revision。
    pub revision: u64,
}

impl CacheKey {
    /// 建立鍵。
    pub fn new(
        language: LanguageId,
        keys: impl Into<String>,
        tail: impl Into<String>,
        revision: u64,
    ) -> Self {
        Self {
            language,
            keys: keys.into(),
            tail: tail.into(),
            revision,
        }
    }
}

/// 一筆 entry：最近一次使用的時鐘與 hint。
#[derive(Debug, Clone)]
struct Entry {
    used: u64,
    hint: Arc<LearningHint>,
}

/// revision-based LRU。
#[derive(Debug, Clone)]
pub struct HintCache {
    entries: HashMap<CacheKey, Entry>,
    clock: u64,
    capacity: usize,
}

impl Default for HintCache {
    fn default() -> Self {
        Self::new()
    }
}

impl HintCache {
    /// 用預設容量建立快取。
    pub fn new() -> Self {
        Self::with_capacity(CACHE_CAPACITY)
    }

    /// 用指定容量建立快取。
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            clock: 0,
            capacity: capacity.max(1),
        }
    }

    /// 查一筆；命中時順便把這個鍵標成最近用過。
    pub fn get(&mut self, key: &CacheKey) -> Option<Arc<LearningHint>> {
        self.clock = self.clock.saturating_add(1);
        let clock = self.clock;
        let entry = self.entries.get_mut(key)?;
        entry.used = clock;
        Some(Arc::clone(&entry.hint))
    }

    /// 放一筆；容量滿了先淘汰最久沒用到的 entry。
    pub fn insert(&mut self, key: CacheKey, hint: Arc<LearningHint>) {
        self.clock = self.clock.saturating_add(1);
        if !self.entries.contains_key(&key) && self.entries.len() >= self.capacity {
            self.evict_one();
        }
        self.entries.insert(
            key,
            Entry {
                used: self.clock,
                hint,
            },
        );
    }

    /// 目前筆數。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否沒有任何 entry。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 容量。
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// 清空。
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// 丟掉最久沒用到的 entry。
    fn evict_one(&mut self) {
        let Some(oldest) = self
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.used)
            .map(|(key, _)| key.clone())
        else {
            return;
        };
        self.entries.remove(&oldest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hint(revision: u64) -> Arc<LearningHint> {
        let mut hint = LearningHint::none();
        hint.revision = revision;
        Arc::new(hint)
    }

    fn key(keys: &str, revision: u64) -> CacheKey {
        CacheKey::new(LanguageId::Zh, keys, "我", revision)
    }

    #[test]
    fn get_miss_then_hit() {
        let mut cache = HintCache::new();
        assert!(cache.get(&key("ji3", 0)).is_none());
        cache.insert(key("ji3", 0), hint(0));
        assert_eq!(cache.get(&key("ji3", 0)).expect("命中").revision, 0);
        assert_eq!(cache.len(), 1);
    }

    /// revision 是 key 的一部分：revision 一變，舊 entry 就不命中。
    #[test]
    fn revision_change_misses() {
        let mut cache = HintCache::new();
        cache.insert(key("ji3", 0), hint(0));
        assert!(cache.get(&key("ji3", 1)).is_none());
    }

    #[test]
    fn capacity_evicts_least_recently_used() {
        let mut cache = HintCache::with_capacity(2);
        cache.insert(key("a", 0), hint(0));
        cache.insert(key("b", 0), hint(0));
        // 摸一下 a，讓 b 變成最久沒用。
        assert!(cache.get(&key("a", 0)).is_some());
        cache.insert(key("c", 0), hint(0));
        assert_eq!(cache.len(), 2);
        assert!(cache.get(&key("a", 0)).is_some(), "剛用過的要留著");
        assert!(cache.get(&key("b", 0)).is_none(), "最久沒用的先淘汰");
        assert!(cache.get(&key("c", 0)).is_some());
    }

    #[test]
    fn default_capacity_is_256() {
        assert_eq!(HintCache::new().capacity(), CACHE_CAPACITY);
        assert_eq!(CACHE_CAPACITY, 256);
    }
}
