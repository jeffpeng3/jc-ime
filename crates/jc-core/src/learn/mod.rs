//! 學習引擎：把散在 core 各處的學習收成一個元件。
//!
//! 這個模組產生 [`LearningHint`]，讓引擎把學習結果折進成本。P8a 起
//! [`crate::session::Session`] 在每次重建候選前用 hint 的 `rank` 排序；P8b 把
//! `prepare` 改成**借用**呼叫端自己的 `PersonalStore`（不再 clone），並把
//! `refresh_hint` 的 boost 填上真實 keys／left：
//!
//! * [`LearningEngine::prepare_borrowed`]：Session 走這條，直接讀 `&Store`；
//! * [`LearningEngine::observe`]：維持 P7 的暫時證據／正式紀錄語意，**Session
//!   這一包仍不呼叫它**（寫入仍直接走 `personal`）；
//! * 引擎只讀 hint 的 `rank`，不讀 boost，所以排序與 P8a 逐位元相同；
//! * `CrossLanguage` 暫時留在 [`crate::personal`]。
//!
//! 所以 production 行為零變化：`candidate_golden`、`bopomola` 與 shadow 的
//! 結果都與接線前相同。
//!
//! # 組成
//!
//! ```text
//! mod.rs     LearningEngine（對外介面）
//! store.rs   包住既有的 PersonalStore，不換格式
//! hint.rs    prepare()：產生 LearningHint
//! events.rs  observe()／rollback()
//! cache.rs   revision-based LRU
//! ```
//!
//! # 資料怎麼記
//!
//! 只記被選的 surface 與它自己的 reading；前文與其他音節只是 context。
//! namespace 用該 surface 的語言，所以記憶不會跨語言命中：`prepare(Zh, ..)`
//! 只看 `zh` 的命名空間。
//!
//! # 事件
//!
//! 一個選字事件只有一個 `seq`：`Applied` 與它的 `Committed` 共用同一個，
//! `Undone { seq }` 回滾 `seq`（含）之後的紀錄。暫時證據最多一筆（同一時間
//! 只有一個套用中的候選）；正式紀錄的反悔上限是
//! [`events::JOURNAL_CAPACITY`]＝[`crate::personal::MAX_LANGUAGE_NOTE_UNDO`]，
//! 超出上限時 [`ObserveOutcome`] 會回報「有幾筆回不到」，不會靜默殘留。
//!
//! # 單位
//!
//! hint 的 boost 是**毫成本**，與 [`crate::personal::Store::rank_key`] 的 lift
//! 同一個尺度（[`crate::personal::HIT_LIFT`]、上限
//! [`crate::personal::LIFT_CAP`]）。接線時 `cost - boost` 就是排序成本。
//!
//! # revision
//!
//! 每次 `observe()` 真的改到學習資料就讓 revision +1；hint 的 `revision`
//! 欄位與 [`cache::CacheKey`] 都帶著它，所以舊的 hint 自然不命中，不需要
//! 逐筆失效。

pub mod cache;
pub mod events;
pub mod hint;
pub mod store;

use std::sync::Arc;

use crate::candidate::{LanguageId, LearnEvent, LearningHint};
use crate::personal::PersonalStore;

use cache::{CacheKey, HintCache};
use events::{Journal, Pending, PendingRecord};
use store::LearnStore;

pub use crate::engine::{LangScript, Provenance, Unit};

/// 一次 commit 的學習權重。
///
/// 一次送出算一次選取，與 [`crate::personal::Store::note_language`] 的預設權重相同。
pub const COMMIT_WEIGHT: u32 = 1;

/// `observe()` 的結果。
///
/// `Applied`／`Committed` 沒有要回報的事，兩個數字都是 0；`Undone` 會說清楚
/// 這次回滾了幾筆、還有幾筆已經超出 journal 上限而回不到。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ObserveOutcome {
    /// 這次 `Undone` 實際還原的紀錄數。
    pub undone: u32,
    /// 這次 `Undone` 想回滾、但已經被 journal 上限擠掉的紀錄數。
    ///
    /// 大於 0 就是只回滾了一部分；呼叫端不能當成「全退了」。
    pub lost: u32,
}

impl ObserveOutcome {
    /// 這次回滾是否完整（沒有回不到的紀錄）。
    pub fn is_complete(self) -> bool {
        self.lost == 0
    }
}

/// 學習引擎。
///
/// 持有個人資料、目前的 revision、暫時證據與反悔紀錄；`prepare()` 的結果
/// 另外放進 revision-based LRU。
#[derive(Debug, Clone)]
pub struct LearningEngine {
    store: LearnStore,
    revision: u64,
    pending: Pending,
    journal: Journal,
    cache: HintCache,
    /// `prepare()` 被呼叫的次數；只給測試證明「紀錄沒變就不 prepare」。
    #[cfg(test)]
    prepare_calls: usize,
}

impl LearningEngine {
    /// 用一份既有的個人資料建立引擎。
    ///
    /// 資料是 [`PersonalStore`] 本身，格式不變；引擎沒有額外的存檔欄位。
    pub fn new(store: PersonalStore) -> Self {
        Self {
            store: LearnStore::new(store),
            revision: 0,
            pending: Pending::default(),
            journal: Journal::default(),
            cache: HintCache::new(),
            #[cfg(test)]
            prepare_calls: 0,
        }
    }

    /// 每鍵一次：給語言、按鍵緩衝、左文尾端，回這次要用的 hint。
    ///
    /// 結果是純快取：同一個 key 連跑兩次、或關掉快取走
    /// [`LearningEngine::prepare_uncached`]，逐欄相同。
    pub fn prepare(
        &mut self,
        language: LanguageId,
        keys: &str,
        left: &[Unit],
    ) -> Arc<LearningHint> {
        #[cfg(test)]
        {
            self.prepare_calls += 1;
        }
        let tail = hint::left_tail(language, left);
        let key = CacheKey::new(language, keys, tail, self.revision);
        if let Some(hit) = self.cache.get(&key) {
            return hit;
        }
        let hint = Arc::new(hint::prepare(
            self.store.as_store(),
            self.pending.records(),
            language,
            keys,
            left,
            self.revision,
        ));
        self.cache.insert(key, Arc::clone(&hint));
        hint
    }

    /// 不經過快取的 `prepare()`；測試用來證明快取是純快取。
    pub fn prepare_uncached(
        &mut self,
        language: LanguageId,
        keys: &str,
        left: &[Unit],
    ) -> Arc<LearningHint> {
        Arc::new(hint::prepare(
            self.store.as_store(),
            self.pending.records(),
            language,
            keys,
            left,
            self.revision,
        ))
    }

    /// 借用呼叫端自己的個人資料產生 hint（P8b：`Session` 走這條）。
    ///
    /// 和 [`LearningEngine::prepare`] 的差別只有資料來源：這裡不持有、也不
    /// clone 一份 `PersonalStore`，直接用呼叫端傳進來的 `&PersonalStore` 讀
    /// rank 與 boost。快取 key 的 revision 用資料自己的 [`PersonalStore::revision`]
    /// （所有學習寫入都會遞增它），所以資料一變舊 entry 自然不命中；`pending`
    /// 是引擎自己的暫時證據，`Session` 這一包不呼叫 `observe`，所以是空的。
    pub fn prepare_borrowed(
        &mut self,
        store: &PersonalStore,
        language: LanguageId,
        keys: &str,
        left: &[Unit],
    ) -> Arc<LearningHint> {
        #[cfg(test)]
        {
            self.prepare_calls += 1;
        }
        let tail = hint::left_tail(language, left);
        let revision = store.revision();
        let key = CacheKey::new(language, keys, tail, revision);
        if let Some(hit) = self.cache.get(&key) {
            return hit;
        }
        let hint = Arc::new(hint::prepare(
            store,
            self.pending.records(),
            language,
            keys,
            left,
            revision,
        ));
        self.cache.insert(key, Arc::clone(&hint));
        hint
    }

    /// apply 後的暫時證據；commit 才升級；undo 回滾。
    ///
    /// 回傳 [`ObserveOutcome`]：`Undone` 只回滾了一部分時（journal 上限）會帶
    /// 著 `lost`，呼叫端要讓使用者知道，不能當成全部還原。
    pub fn observe(&mut self, event: LearnEvent) -> ObserveOutcome {
        match event {
            LearnEvent::Applied {
                seq,
                language,
                reading,
                left,
                span,
                surface,
            } => {
                self.pending.drop_before(seq);
                self.pending.put(PendingRecord {
                    seq,
                    language,
                    surface,
                    reading,
                    left,
                    span,
                });
                self.revision = self.revision.saturating_add(1);
                ObserveOutcome::default()
            }
            LearnEvent::Committed {
                seq,
                language,
                reading,
                left,
                span: _,
                surface,
            } => {
                self.pending.drop_before(seq);
                let mut changed = self.pending.take(seq);
                if language != LanguageId::Und && !surface.is_empty() {
                    // 只記這個 surface 與它自己的 reading；left 只是 context，
                    // 用與 prepare 相同的尾端正規化。
                    let tail = hint::text_tail(language, &left);
                    self.store
                        .note(language, &reading, &surface, &tail, COMMIT_WEIGHT, 0);
                    self.journal.record(seq, 1);
                    changed = true;
                }
                if changed {
                    self.revision = self.revision.saturating_add(1);
                }
                ObserveOutcome::default()
            }
            LearnEvent::Undone { seq } => {
                // `seq` 之後（含自己）的套用都撤銷；暫時證據最多一筆，直接清。
                let dropped = self.pending.clear();
                let (undone, lost) = self.journal.rollback_from(seq, &mut self.store);
                if dropped || undone > 0 {
                    self.revision = self.revision.saturating_add(1);
                }
                ObserveOutcome { undone, lost }
            }
        }
    }

    /// 目前的 revision（hint 的 revision 欄位要對得上）。
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// 個人資料。
    pub fn store(&self) -> &PersonalStore {
        self.store.as_store()
    }

    /// 可寫的個人資料。
    ///
    /// 直接改資料會讓既有 hint 過期，所以這裡順便遞增 revision：舊的
    /// cache entry 的 key 就對不上，不需要另外清快取。
    pub fn store_mut(&mut self) -> &mut PersonalStore {
        self.revision = self.revision.saturating_add(1);
        self.store.as_store_mut()
    }

    /// 在某個語言標記「不要」這個詞面。
    ///
    /// 寫進該語言自己的 tombstone 表；舊版全域 `tombstones` 不動（它仍然只
    /// 在 production 的忘記路徑寫入）。
    pub fn block(&mut self, language: LanguageId, surface: &str) {
        self.store.block(language, surface);
        self.revision = self.revision.saturating_add(1);
    }

    /// 解除某個語言的「不要」；回傳是否真的有這筆。
    pub fn unblock(&mut self, language: LanguageId, surface: &str) -> bool {
        let removed = self.store.unblock(language, surface);
        if removed {
            self.revision = self.revision.saturating_add(1);
        }
        removed
    }

    /// 目前的暫時證據筆數（0 或 1）。
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// 目前有幾筆正式紀錄可以回滾。
    pub fn journal_len(&self) -> usize {
        self.journal.len()
    }

    /// 快取目前幾筆。
    pub fn cache_len(&self) -> usize {
        self.cache.len()
    }

    /// 目前的暫時證據（測試用；同一時間最多一筆）。
    #[cfg(test)]
    pub(crate) fn pending_records(&self) -> &[PendingRecord] {
        self.pending.records()
    }

    /// `prepare()` 被呼叫的次數（測試用）。
    #[cfg(test)]
    pub(crate) fn prepare_calls(&self) -> usize {
        self.prepare_calls
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::candidate::{BoostKey, BoostKind};
    use crate::engine::{LangScript, Provenance, Unit};

    fn unit(surface: &str) -> Unit {
        Unit {
            keys: Arc::from(""),
            surface: Arc::from(surface),
            lang_script: LangScript::ZhHan,
            provenance: Provenance::Auto,
        }
    }

    fn new_engine() -> LearningEngine {
        LearningEngine::new(PersonalStore::new())
    }

    fn committed(
        seq: u64,
        language: LanguageId,
        reading: &str,
        left: &str,
        surface: &str,
    ) -> LearnEvent {
        LearnEvent::Committed {
            seq,
            language,
            reading: reading.to_string(),
            left: left.to_string(),
            span: 1,
            surface: surface.to_string(),
        }
    }

    fn applied(
        seq: u64,
        language: LanguageId,
        reading: &str,
        left: &str,
        surface: &str,
    ) -> LearnEvent {
        LearnEvent::Applied {
            seq,
            language,
            reading: reading.to_string(),
            left: left.to_string(),
            span: 1,
            surface: surface.to_string(),
        }
    }

    /// 驗收 1：固定 store → 同一 key 連跑兩次，逐欄相同。
    #[test]
    fn prepare_is_deterministic_for_the_same_key() {
        let mut engine = new_engine();
        engine.observe(committed(1, LanguageId::Zh, "ㄨㄛˇ", "去", "我"));
        let left = [unit("去")];
        let first = engine.prepare(LanguageId::Zh, "wo3", &left);
        let second = engine.prepare(LanguageId::Zh, "wo3", &left);
        assert_eq!(*first, *second);
        assert_eq!(
            *first,
            *engine.prepare_uncached(LanguageId::Zh, "wo3", &left)
        );
        assert_eq!(first.revision, engine.revision());
        assert_eq!(first.surface("我"), hint::BOOST_UNIT);
        assert_eq!(first.context("去"), hint::BOOST_UNIT);
    }

    /// 驗收 2：LRU 命中與關掉快取結果相同，淘汰之後也一樣。
    #[test]
    fn cache_hit_matches_uncached_path() {
        let mut engine = new_engine();
        engine.observe(committed(1, LanguageId::Zh, "ㄨㄛˇ", "去", "我"));
        let left = [unit("去")];
        let miss = engine.prepare(LanguageId::Zh, "wo3", &left);
        let hit = engine.prepare(LanguageId::Zh, "wo3", &left);
        assert_eq!(engine.cache_len(), 1);
        assert_eq!(*hit, *engine.prepare_uncached(LanguageId::Zh, "wo3", &left));
        assert_eq!(*miss, *hit);

        // 塞滿快取、逼掉這一筆，再算一次仍然相同。
        for index in 0..(cache::CACHE_CAPACITY + 8) {
            engine.prepare(LanguageId::Zh, &format!("su{index}"), &left);
        }
        assert_eq!(engine.cache_len(), cache::CACHE_CAPACITY);
        let evicted = engine.prepare(LanguageId::Zh, "wo3", &left);
        assert_eq!(*evicted, *hit, "淘汰後重算的結果必須與命中時相同");
    }

    /// 驗收 3：Committed 之後 revision +1，同一 key 拿到新 hint。
    #[test]
    fn commit_bumps_revision_and_changes_the_hint() {
        let mut engine = new_engine();
        let left = [unit("去")];
        let before = engine.prepare(LanguageId::Zh, "wo3", &left);
        assert_eq!(before.context("去"), 0);
        assert_eq!(engine.revision(), 0);

        let outcome = engine.observe(committed(1, LanguageId::Zh, "ㄨㄛˇ", "去", "我"));
        assert_eq!(outcome, ObserveOutcome::default());
        assert_eq!(engine.revision(), 1, "commit 讓 revision +1");

        let after = engine.prepare(LanguageId::Zh, "wo3", &left);
        assert_eq!(after.revision, 1);
        assert_ne!(*after, *before, "同一個 key 要拿到新 hint");
        assert_eq!(after.surface("我"), hint::BOOST_UNIT);
        assert_eq!(after.context("去"), hint::BOOST_UNIT);
    }

    /// 驗收 4：Undone 回滾該 seq 之後的紀錄。
    #[test]
    fn undone_rolls_back_records_from_seq() {
        let mut engine = new_engine();
        engine.observe(committed(1, LanguageId::Zh, "ㄨㄛˇ", "去", "我"));
        engine.observe(committed(2, LanguageId::Zh, "ㄋㄧˇ", "去", "你"));
        let left = [unit("去")];
        let both = engine.prepare(LanguageId::Zh, "su3", &left);
        assert_eq!(both.surface("你"), hint::BOOST_UNIT);
        assert_eq!(both.surface("我"), hint::BOOST_UNIT);
        assert_eq!(engine.journal_len(), 2);

        let outcome = engine.observe(LearnEvent::Undone { seq: 2 });
        assert_eq!(outcome, ObserveOutcome { undone: 1, lost: 0 });
        assert!(outcome.is_complete());
        assert_eq!(engine.journal_len(), 1);
        let one = engine.prepare(LanguageId::Zh, "su3", &left);
        assert_eq!(one.surface("你"), 0, "seq 2 之後的紀錄要回滾");
        assert_eq!(one.surface("我"), hint::BOOST_UNIT, "seq 1 要留著");
        assert_eq!(
            engine.store().language_surface_count(LanguageId::Zh, "你"),
            0
        );
        assert_eq!(
            engine.store().language_surface_count(LanguageId::Zh, "我"),
            1
        );

        engine.observe(LearnEvent::Undone { seq: 1 });
        assert_eq!(engine.journal_len(), 0);
        assert_eq!(
            engine.store().language_surface_count(LanguageId::Zh, "我"),
            0
        );
        assert!(engine.store().languages.is_empty(), "回滾後不留空命名空間");
    }

    /// 回滾是「該 seq 之後」：一次 undo 蓋掉兩筆。
    #[test]
    fn undone_from_earlier_seq_rolls_back_everything_after_it() {
        let mut engine = new_engine();
        engine.observe(committed(1, LanguageId::Zh, "ㄨㄛˇ", "去", "我"));
        engine.observe(committed(2, LanguageId::Zh, "ㄋㄧˇ", "去", "你"));
        let outcome = engine.observe(LearnEvent::Undone { seq: 1 });
        assert_eq!(outcome, ObserveOutcome { undone: 2, lost: 0 });
        assert_eq!(engine.journal_len(), 0);
        assert_eq!(
            engine.store().language_surface_count(LanguageId::Zh, "我"),
            0
        );
        assert_eq!(
            engine.store().language_surface_count(LanguageId::Zh, "你"),
            0
        );
        // 沒有東西可回滾時 revision 不動。
        let revision = engine.revision();
        let outcome = engine.observe(LearnEvent::Undone { seq: 1 });
        assert_eq!(outcome, ObserveOutcome::default());
        assert_eq!(engine.revision(), revision);
    }

    /// 驗收 3（fix）：40 次 Committed 之後 Undone{1} 只能回滾 32 筆，要說實話。
    #[test]
    fn deep_undo_reports_what_it_could_not_roll_back() {
        let mut engine = new_engine();
        for seq in 1..=40u64 {
            engine.observe(committed(
                seq,
                LanguageId::Zh,
                "ㄨㄛˇ",
                "去",
                &format!("詞{seq}"),
            ));
        }
        assert_eq!(engine.journal_len(), events::JOURNAL_CAPACITY);
        let outcome = engine.observe(LearnEvent::Undone { seq: 1 });
        assert_eq!(outcome.undone, 32, "只能回滾 32 筆");
        assert_eq!(outcome.lost, 8, "前 8 筆已經超出上限");
        assert!(!outcome.is_complete(), "不能假裝全退了");
        assert_eq!(engine.journal_len(), 0, "journal 已經清空");
        assert_eq!(
            engine.store().language_surface_count(LanguageId::Zh, "詞9"),
            0,
            "留在 journal 的 32 筆要真的還原"
        );
        assert_eq!(
            engine.store().language_surface_count(LanguageId::Zh, "詞1"),
            1,
            "超出上限的那 8 筆還在個人資料裡"
        );
    }

    /// 驗收 5：跨語言不命中。
    #[test]
    fn memory_does_not_cross_languages() {
        let mut zh = new_engine();
        zh.observe(committed(1, LanguageId::Zh, "ㄨㄛˇ", "去", "我"));
        let mut empty = new_engine();

        let left = [unit("去")];
        let zh_hint = zh.prepare(LanguageId::Ja, "watasi", &left);
        let empty_hint = empty.prepare(LanguageId::Ja, "watasi", &left);
        assert_eq!(zh_hint.surface("我"), 0, "zh 的紀錄不得進 ja 的 hint");
        assert_eq!(zh_hint.context("去"), 0);
        assert_eq!(zh_hint.reading("ㄨㄛˇ"), 0);
        assert_eq!(zh_hint.surface("我"), empty_hint.surface("我"));
        assert_eq!(
            zh_hint.lane_bias, empty_hint.lane_bias,
            "ja 的 lane_bias 不變"
        );
        assert_eq!(zh_hint.depth, empty_hint.depth);

        // 反過來：ja 的紀錄也不影響 zh。
        zh.observe(committed(2, LanguageId::Ja, "わたし", "去", "私"));
        let zh_hint = zh.prepare(LanguageId::Zh, "wo3", &left);
        assert_eq!(zh_hint.surface("私"), 0);
        assert_eq!(zh_hint.surface("我"), hint::BOOST_UNIT);
    }

    /// Applied 只是暫時證據：不寫個人資料，commit 才升級。
    #[test]
    fn applied_is_provisional_until_committed() {
        let mut engine = new_engine();
        let left = [unit("去")];
        engine.observe(applied(7, LanguageId::Zh, "ㄨㄛˇ", "去", "我"));
        assert_eq!(engine.pending_len(), 1);
        assert!(engine.store().languages.is_empty(), "Applied 不寫個人資料");
        let hint = engine.prepare(LanguageId::Zh, "wo3", &left);
        assert_eq!(hint.surface("我"), events::PENDING_BOOST);
        assert_eq!(engine.revision(), 1);

        engine.observe(committed(7, LanguageId::Zh, "ㄨㄛˇ", "去", "我"));
        assert_eq!(engine.pending_len(), 0, "commit 之後沒有暫時證據");
        let hint = engine.prepare(LanguageId::Zh, "wo3", &left);
        assert_eq!(hint.surface("我"), hint::BOOST_UNIT, "升級成正式 boost");
        assert_eq!(
            engine.store().language_surface_count(LanguageId::Zh, "我"),
            1
        );
    }

    /// 驗收 2（fix）：Applied 與它的 Committed 共用 seq，只留一筆正式紀錄。
    #[test]
    fn applied_and_committed_share_one_seq() {
        let mut engine = new_engine();
        engine.observe(applied(5, LanguageId::Zh, "ㄨㄛˇ", "去", "我"));
        engine.observe(committed(5, LanguageId::Zh, "ㄨㄛˇ", "去", "我"));
        assert_eq!(engine.pending_len(), 0);
        assert_eq!(engine.journal_len(), 1, "一個 selection 只有一筆紀錄");
        assert_eq!(
            engine.store().language_surface_count(LanguageId::Zh, "我"),
            1
        );
        assert_eq!(
            engine.store().languages["zh"].surfaces.len(),
            1,
            "同一個 seq 不會記成兩筆"
        );
    }

    /// 驗收 1（fix）：pending 最多一筆，任何事件都先丟掉更舊的。
    #[test]
    fn pending_keeps_only_the_newest_selection() {
        let mut engine = new_engine();
        engine.observe(applied(1, LanguageId::Zh, "ㄨㄛˇ", "去", "我"));
        engine.observe(applied(2, LanguageId::Zh, "ㄋㄧˇ", "去", "你"));
        assert_eq!(engine.pending_len(), 1);
        assert_eq!(engine.pending_records()[0].surface, "你");

        // Applied{1} 之後兩個 Committed，再 Undone{2}：pending 不會殘留。
        let mut engine = new_engine();
        engine.observe(applied(1, LanguageId::Zh, "ㄨㄛˇ", "去", "我"));
        engine.observe(committed(2, LanguageId::Zh, "ㄋㄧˇ", "去", "你"));
        engine.observe(committed(3, LanguageId::Zh, "ㄊㄚ", "去", "他"));
        engine.observe(LearnEvent::Undone { seq: 2 });
        assert_eq!(engine.pending_len(), 0);

        // 100 個不同 seq 的 Applied：pending 永遠一筆。
        let mut engine = new_engine();
        for seq in 1..=100u64 {
            engine.observe(applied(seq, LanguageId::Zh, "ㄨㄛˇ", "去", "我"));
            assert_eq!(engine.pending_len(), 1);
        }
        assert_eq!(engine.pending_records()[0].seq, 100);
    }

    /// Undone 也清掉還沒 commit 的暫時證據。
    #[test]
    fn undone_drops_pending_evidence() {
        let mut engine = new_engine();
        engine.observe(applied(1, LanguageId::Zh, "ㄨㄛˇ", "去", "我"));
        engine.observe(applied(2, LanguageId::Zh, "ㄋㄧˇ", "去", "你"));
        engine.observe(LearnEvent::Undone { seq: 2 });
        assert_eq!(engine.pending_len(), 0);
        engine.observe(applied(3, LanguageId::Zh, "ㄊㄚ", "去", "他"));
        engine.observe(LearnEvent::Undone { seq: 1 });
        assert_eq!(engine.pending_len(), 0);
        let hint = engine.prepare(LanguageId::Zh, "wo3", &[unit("去")]);
        assert_eq!(hint.surface("我"), 0);
        assert_eq!(hint.surface("他"), 0);
    }

    /// 驗收 4（fix）：tombstone 分語言，legacy 全域只讀。
    #[test]
    fn tombstones_are_per_language_with_legacy_global() {
        let mut engine = new_engine();
        engine.block(LanguageId::Zh, "不要我");
        let zh = engine.prepare(LanguageId::Zh, "ji3", &[]);
        let ja = engine.prepare(LanguageId::Ja, "watasi", &[]);
        let key = BoostKey::new(BoostKind::Surface, "不要我");
        assert!(zh.is_blocked(LanguageId::Zh, &key), "zh 標記擋 zh");
        assert!(!ja.is_blocked(LanguageId::Ja, &key), "zh 標記不擋 ja");
        assert!(engine.unblock(LanguageId::Zh, "不要我"));
        assert!(!engine.unblock(LanguageId::Zh, "不要我"));

        // legacy 全域 tombstone：直接塞進舊欄位，讀取時兩個語言都擋。
        engine.store_mut().tombstones.insert("壞".to_string());
        let legacy = BoostKey::new(BoostKind::Surface, "壞");
        assert!(engine
            .prepare(LanguageId::Zh, "ji3", &[])
            .is_blocked(LanguageId::Zh, &legacy));
        assert!(engine
            .prepare(LanguageId::Ja, "watasi", &[])
            .is_blocked(LanguageId::Ja, &legacy));
        assert!(
            engine.store().language_tombstones.is_empty(),
            "新寫入不碰舊欄位"
        );
    }

    /// `store_mut()` 之後快取不會回舊答案。
    #[test]
    fn store_mut_invalidates_the_cache() {
        let mut engine = new_engine();
        engine.observe(committed(1, LanguageId::Zh, "ㄨㄛˇ", "去", "我"));
        let before = engine.prepare(LanguageId::Zh, "wo3", &[unit("去")]);
        assert_eq!(before.surface("我"), hint::BOOST_UNIT);
        engine
            .store_mut()
            .note_language_weighted(LanguageId::Zh, "ㄨㄛˇ", "我", "去", 3, 0);
        let after = engine.prepare(LanguageId::Zh, "wo3", &[unit("去")]);
        assert_eq!(
            after.surface("我"),
            hint::BOOST_LIFT_CAP,
            "四次命中頂到 ranker 的上限"
        );
        assert_eq!(
            *after,
            *engine.prepare_uncached(LanguageId::Zh, "wo3", &[unit("去")])
        );
    }

    /// P8b：借用 store 的 `prepare_borrowed` 與用引擎自己 store 的 `prepare`
    /// 對同一份資料逐欄相同（拿掉 clone 不能改變 hint）。
    #[test]
    fn prepare_borrowed_matches_prepare_on_same_store() {
        let mut store = PersonalStore::new();
        store.note_language_weighted(LanguageId::Zh, "ㄨㄛˇ", "我", "去", 2, 0);
        store.note_manual("你", "ㄋㄧˇ", 1);
        let left = [unit("去")];

        let mut owned = LearningEngine::new(store.clone());
        let expected = owned.prepare(LanguageId::Zh, "ji3", &left);

        let mut borrowed = LearningEngine::new(PersonalStore::new());
        let got = borrowed.prepare_borrowed(&store, LanguageId::Zh, "ji3", &left);

        // `prepare` 的 revision 是引擎自己的計數，`prepare_borrowed` 用 store 的
        // revision；比較內容時忽略這個簿記欄位，其餘必須逐欄相同。
        let mut expected = (*expected).clone();
        expected.revision = got.revision;
        assert_eq!(*got, expected, "借用與自有 store 的 hint 必須逐欄相同");
        assert_eq!(got.revision, store.revision());
        assert_eq!(
            *got,
            *borrowed.prepare_borrowed(&store, LanguageId::Zh, "ji3", &left)
        );
    }

    /// P8b：`prepare_borrowed` 拿真實 keys／left 會填 boost，但 `rank` 與
    /// 空緩衝完全相同（引擎只讀 rank，排序不變）。
    #[test]
    fn borrowed_prepare_fills_boost_without_changing_rank() {
        let mut store = PersonalStore::new();
        store.note_language_weighted(LanguageId::Zh, "ㄨㄛˇ", "我", "去", 2, 0);

        let mut empty = LearningEngine::new(PersonalStore::new());
        let no_keys = empty.prepare_borrowed(&store, LanguageId::Zh, "", &[]);
        let mut real = LearningEngine::new(PersonalStore::new());
        let with_keys = real.prepare_borrowed(&store, LanguageId::Zh, "ji3", &[unit("去")]);

        assert_eq!(no_keys.surface("我"), 0, "空緩衝不填 boost");
        assert!(with_keys.surface("我") > 0, "真實按鍵緩衝命中詞面 boost");
        assert!(with_keys.context("去") > 0, "真實左文命中 context boost");
        assert_eq!(
            with_keys.rank("我", "ㄨㄛˇ"),
            no_keys.rank("我", "ㄨㄛˇ"),
            "rank 與 keys／left 無關，排序不變"
        );
    }

    /// P8b：`Store::forget_in` 只寫該語言的 tombstone；zh forget 之後 ja 的
    /// hint 不受影響，legacy 全域 tombstone 仍讀得到（擋所有語言）。
    #[test]
    fn forget_in_is_per_language_and_legacy_still_read() {
        let mut store = PersonalStore::new();
        store.note_language(LanguageId::Ja, "い", "井", "", 0);
        store.note_language(LanguageId::Zh, "ㄐㄧㄥˇ", "井", "", 0);
        assert!(store.forget_in(LanguageId::Zh, "井"));
        assert!(
            store.tombstones.is_empty(),
            "新 forget 不寫 legacy 全域 tombstone"
        );
        assert!(store
            .language_tombstones
            .get("zh")
            .is_some_and(|words| words.contains("井")));

        let key = BoostKey::new(BoostKind::Surface, "井");
        let mut engine = LearningEngine::new(PersonalStore::new());
        let zh = engine.prepare_borrowed(&store, LanguageId::Zh, "", &[]);
        let ja = engine.prepare_borrowed(&store, LanguageId::Ja, "", &[]);
        assert!(zh.is_blocked(LanguageId::Zh, &key), "zh forget 擋 zh");
        assert!(!ja.is_blocked(LanguageId::Ja, &key), "zh forget 不擋 ja");

        // legacy 全域 tombstone 仍是既有資料：讀取時擋所有語言。
        store.tombstones.insert("壞".to_string());
        store.touch();
        let legacy = engine.prepare_borrowed(&store, LanguageId::Ja, "", &[]);
        assert!(
            legacy.is_blocked(LanguageId::Ja, &BoostKey::new(BoostKind::Surface, "壞")),
            "legacy 全域 tombstone 照舊擋 ja"
        );
    }

    /// 不改個人資料格式：能讀既有 `personal.json`，存回去也不多欄位。
    #[test]
    fn personal_store_format_is_untouched() {
        let mut store = PersonalStore::new();
        store.note_language_weighted(LanguageId::Zh, "ㄨㄛˇ", "我", "去", 2, 0);
        let path = std::env::temp_dir()
            .join(format!("jc-learn-engine-{}-format", std::process::id()))
            .join("personal.json");
        store.save(&path).expect("存檔");
        let loaded = PersonalStore::load(&path).expect("讀回");
        std::fs::remove_dir_all(path.parent().unwrap()).ok();

        let mut engine = LearningEngine::new(loaded.clone());
        assert_eq!(engine.store(), &loaded);
        let hint = engine.prepare(LanguageId::Zh, "wo3", &[unit("去")]);
        assert_eq!(hint.surface("我"), hint::BOOST_LIFT_CAP);
        // 引擎沒有另外的存檔欄位；`revision` 是 personal 自己的欄位（hint
        // 守衛用），不是學習引擎額外寫進去的格式。
        let raw = serde_json::to_value(engine.store()).expect("序列化");
        assert_eq!(raw, serde_json::to_value(&loaded).expect("序列化"));
        assert!(raw.get("learn").is_none());
        assert!(
            raw.get("revision")
                .and_then(|value| value.as_u64())
                .is_some(),
            "revision 是 personal 欄位，round-trip 要保留"
        );
        let mut raw_fields = raw.clone();
        raw_fields.as_object_mut().expect("物件").remove("revision");
        let mut loaded_fields = serde_json::to_value(&loaded).expect("序列化");
        loaded_fields
            .as_object_mut()
            .expect("物件")
            .remove("revision");
        assert_eq!(
            raw_fields, loaded_fields,
            "除了新增的 revision 外不得改動任何既有欄位"
        );
    }
}
