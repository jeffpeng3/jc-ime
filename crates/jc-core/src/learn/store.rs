//! 個人資料的查詢 façade。
//!
//! 學習引擎**不持有** [`PersonalStore`]（P2）：資料由呼叫端借進
//! [`super::LearningEngine::prepare`]／[`super::LearningEngine::observe`]。
//! 這個模組只剩兩件事：
//!
//! * [`LearnStore`]：查詢的包裝（測試與查詢用），本身不換格式，
//!   `personal.json` 仍是 [`PersonalStore`] 的 serde 形狀；**唯讀**——
//!   P3 起寫入一律走 [`super::writer`]，這裡沒有寫入入口；
//! * [`block`]／[`unblock`]：寫該語言自己的 tombstone 表的自由函式。

use crate::personal::{LanguageId, LanguageNamespace, PersonalStore};

/// 學習引擎看到的個人資料。
///
/// 內部就是一份 [`PersonalStore`]；[`LearnStore::as_store`] 拿到的就是原本
/// 那份資料，兩者沒有欄位差異。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LearnStore {
    store: PersonalStore,
}

impl LearnStore {
    /// 包住一份既有的個人資料。
    pub fn new(store: PersonalStore) -> Self {
        Self { store }
    }

    /// 取回原本的個人資料；學習引擎沒有另外的欄位要帶走。
    pub fn into_inner(self) -> PersonalStore {
        self.store
    }

    /// 唯讀的個人資料。
    pub fn as_store(&self) -> &PersonalStore {
        &self.store
    }

    /// 某個語言的命名空間；沒有學習資料時回 `None`。
    pub fn namespace(&self, id: LanguageId) -> Option<&LanguageNamespace> {
        self.store.languages.get(id.as_str())
    }

    /// 某語言選過這個詞面的次數。
    pub fn surface_count(&self, id: LanguageId, surface: &str) -> u32 {
        self.store.language_surface_count(id, surface)
    }

    /// 某語言在「讀音＋詞面」上被選過的次數。
    pub fn reading_count(&self, id: LanguageId, reading: &str, surface: &str) -> u32 {
        self.store.language_reading_count(id, reading, surface)
    }

    /// 某語言在「左文＋詞面」上被選過的次數。
    pub fn context_count(&self, id: LanguageId, left: &str, surface: &str) -> u32 {
        self.store.language_context_count(id, left, surface)
    }

    /// 某語言的選取總次數。
    pub fn selections(&self, id: LanguageId) -> u32 {
        self.store.language_selections(id)
    }

    /// 這個語言被當成主要語言選過的次數。
    pub fn primary(&self, id: LanguageId) -> u32 {
        self.store
            .cross_language
            .primary
            .get(id.as_str())
            .copied()
            .unwrap_or(0)
    }

    /// 從其他語言轉進這個語言的次數總和。
    pub fn transitions_into(&self, id: LanguageId) -> u32 {
        self.store
            .cross_language
            .transitions
            .iter()
            .filter(|(key, _)| {
                key.rsplit_once('\t')
                    .is_some_and(|(_, to)| to == id.as_str())
            })
            .fold(0u32, |sum, (_, count)| sum.saturating_add(*count))
    }

    /// 這個語言學過「不要」的詞面。
    ///
    /// 只回 [`crate::personal::Store::language_tombstones`] 裡這個語言的那一
    /// 份：中文的「不要」不會封鎖日文的同形詞（I-8：記憶不跨語言）。舊版的
    /// 全域 tombstone 另外由 [`LearnStore::legacy_blocked_surfaces`] 提供。
    pub fn blocked_surfaces(&self, id: LanguageId) -> impl Iterator<Item = &str> {
        self.store
            .language_tombstones
            .get(id.as_str())
            .into_iter()
            .flat_map(|words| words.iter().map(String::as_str))
    }

    /// 舊版不分語言的全域 tombstone。
    ///
    /// [`crate::personal::Store::tombstones`] 是舊格式留下的欄位；舊版忘記與
    /// 既有使用者資料仍會用到。學習引擎**只讀不寫**，讀取時對所有語言生效
    /// （保留既有使用者行為）。新寫入走 per-language 的
    /// [`LearnStore::blocked_surfaces`]。
    pub fn legacy_blocked_surfaces(&self) -> impl Iterator<Item = &str> {
        self.store.tombstones.iter().map(String::as_str)
    }

    /// 在某個語言標記「不要」這個詞面。
    ///
    /// 新寫入一律帶語言；舊版全域 `tombstones` 不動。
    pub fn block(&mut self, id: LanguageId, surface: &str) {
        block(&mut self.store, id, surface);
    }

    /// 解除某個語言的「不要」；回傳是否真的有這筆。
    pub fn unblock(&mut self, id: LanguageId, surface: &str) -> bool {
        unblock(&mut self.store, id, surface)
    }

    /// 資料自己的時間；測試與重播靠它得到固定結果。
    pub fn time(&self) -> i64 {
        self.store.time
    }
}

/// 「左文\t詞面」與「讀音\t詞面」的鍵。
///
/// 個人資料的分語言表用 tab 拼「左文\t詞面」與「讀音\t詞面」；學習引擎讀
/// 同一份鍵，所以格式與 [`PersonalStore`] 完全一致。
pub(crate) fn cut(key: &str) -> (&str, &str) {
    key.split_once('\t').unwrap_or(("", key))
}

/// 在某個語言標記「不要」這個詞面（寫進 `Store` 自己的 language_tombstones）。
///
/// 新寫入一律帶語言；舊版全域 `tombstones` 不動。`id == Und` 或空詞面不寫。
pub(crate) fn block(store: &mut PersonalStore, id: LanguageId, surface: &str) {
    if id == LanguageId::Und || surface.is_empty() {
        return;
    }
    store
        .language_tombstones
        .entry(id.as_str().to_string())
        .or_default()
        .insert(surface.to_string());
    store.touch();
}

/// 解除某個語言的「不要」；回傳是否真的有這筆。
pub(crate) fn unblock(store: &mut PersonalStore, id: LanguageId, surface: &str) -> bool {
    let Some(words) = store.language_tombstones.get_mut(id.as_str()) else {
        return false;
    };
    let removed = words.remove(surface);
    if words.is_empty() {
        store.language_tombstones.remove(id.as_str());
    }
    if removed {
        store.touch();
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::learn::writer;

    /// 包裝不得改變存檔格式：包裝前後存出來的 JSON 必須逐位元相同。
    ///
    /// P3 起 [`LearnStore`] 唯讀：寫入走 [`writer`]，包裝只包資料。
    #[test]
    fn wrapper_does_not_change_saved_bytes() {
        let mut store = PersonalStore::new();
        writer::commit(
            &mut store,
            &[
                writer::LearnOp::Namespace {
                    language: LanguageId::Zh,
                    surface: "我".to_string(),
                    reading: "ㄨㄛˇ".to_string(),
                    left: String::new(),
                    weight: 1,
                    at: 0,
                    short: false,
                },
                writer::LearnOp::Namespace {
                    language: LanguageId::Zh,
                    surface: "你".to_string(),
                    reading: "ㄋㄧˇ".to_string(),
                    left: "我".to_string(),
                    weight: 1,
                    at: 0,
                    short: false,
                },
            ],
        );
        let wrapped = LearnStore::new(store.clone());

        // 同一份學習資料直接存與經包裝存，結果必須逐位元相同。
        let direct = serde_json::to_vec_pretty(&store).expect("序列化");
        let inner = serde_json::to_vec_pretty(wrapped.as_store()).expect("序列化");
        assert_eq!(direct, inner, "包裝只能包資料，不能另外寫欄位或換格式");
        // 學習寫入落在原本的欄位上，包裝看得到同一份資料。
        assert_eq!(wrapped.as_store().languages["zh"].surfaces["你"].count, 1);
        assert_eq!(wrapped.into_inner().languages.len(), 1);
    }

    #[test]
    fn transitions_into_counts_only_arrivals() {
        let mut store = PersonalStore::new();
        store
            .cross_language
            .transitions
            .insert("zh\tja".to_string(), 3);
        store
            .cross_language
            .transitions
            .insert("ja\tzh".to_string(), 5);
        store
            .cross_language
            .transitions
            .insert("ja\ten".to_string(), 7);
        let wrapped = LearnStore::new(store);
        assert_eq!(wrapped.transitions_into(LanguageId::Ja), 3);
        assert_eq!(wrapped.transitions_into(LanguageId::Zh), 5);
        assert_eq!(wrapped.transitions_into(LanguageId::En), 7);
        assert_eq!(wrapped.transitions_into(LanguageId::Und), 0);
    }

    #[test]
    fn block_is_per_language_and_legacy_is_read_only() {
        let mut store = PersonalStore::new();
        block(&mut store, LanguageId::Zh, "不要我");
        let wrapped = LearnStore::new(store.clone());
        assert_eq!(
            wrapped.blocked_surfaces(LanguageId::Zh).collect::<Vec<_>>(),
            ["不要我"]
        );
        assert!(wrapped.blocked_surfaces(LanguageId::Ja).next().is_none());
        assert!(
            wrapped.legacy_blocked_surfaces().next().is_none(),
            "新寫入不碰舊的全域欄位"
        );

        // legacy 全域 tombstone 照舊讀得到，但不在分語言表裡。
        store.tombstones.insert("壞".to_string());
        store.touch();
        let wrapped = LearnStore::new(store.clone());
        assert_eq!(
            wrapped.legacy_blocked_surfaces().collect::<Vec<_>>(),
            ["壞"]
        );
        assert!(wrapped
            .blocked_surfaces(LanguageId::Zh)
            .all(|word| word != "壞"));

        assert!(unblock(&mut store, LanguageId::Zh, "不要我"));
        assert!(!unblock(&mut store, LanguageId::Zh, "不要我"));
        assert!(store.language_tombstones.is_empty(), "空的語言表要清掉");
    }

    #[test]
    fn cut_pair_uses_tab() {
        assert_eq!(cut("我\t窩"), ("我", "窩"));
        assert_eq!(cut("沒有分隔"), ("", "沒有分隔"));
        assert_eq!(cut(""), ("", ""));
    }
}
