//! `observe()`：暫時證據、正式紀錄與回滾。
//!
//! 事件語意照 `docs/core-invariants.md` 的 I-8：
//!
//! * [`crate::candidate::LearnEvent::Applied`]：候選被套用但還沒送出，只是
//!   暫時證據。它不寫個人資料，只在 hint 裡多一筆詞面 boost。
//! * [`crate::candidate::LearnEvent::Committed`]：確認，升級成正式紀錄。寫進
//!   個人資料的分語言表，namespace 是該詞面的語言。
//! * [`crate::candidate::LearnEvent::Undone`]：回滾「這個 seq 之後」的紀錄；
//!   反悔的是整段，不是只撤一筆。
//!
//! # 一個 selection 一個 seq
//!
//! 同一個選字事件的 `Applied` 與它的 `Committed` 共用同一個 `seq`；
//! `Undone { seq }` 回滾 `seq`（含）之後的所有紀錄。seq 由呼叫端給，引擎自己
//! 不另外編號。
//!
//! # 暫時證據最多一筆
//!
//! 同一時間只有一個「套用中、還沒送出」的候選，所以暫時證據最多一筆：
//!
//! * 任何事件進來時先丟掉 `seq` 比這次事件小的暫時證據（它們已經被放棄）；
//! * `Applied` 直接取代舊的那一筆；
//! * `Undone { seq }` 丟掉 `seq` 之後（含）的暫時證據——那個 seq 的套用已經
//!   被撤銷。
//!
//! # 深層回滾有上限，而且會說實話
//!
//! 個人資料只留 [`crate::personal::MAX_LANGUAGE_NOTE_UNDO`] 筆反悔紀錄，
//! 這裡的 journal 也用同一個上限 [`JOURNAL_CAPACITY`]，超過就丟最舊的。
//! [`super::ObserveOutcome`] 會回報這次實際回滾幾筆、以及有幾筆已經超出上限
//! 而回不到；呼叫端不會拿到「以為全退了」的假結果。

use std::collections::VecDeque;

use crate::candidate::LanguageId;

/// 可以回滾的正式紀錄筆數上限。
///
/// 直接對齊 [`crate::personal::MAX_LANGUAGE_NOTE_UNDO`]：個人資料的反悔紀錄
/// 只有這麼多筆，journal 留更多也沒有東西可以還原。
pub const JOURNAL_CAPACITY: usize = crate::personal::MAX_LANGUAGE_NOTE_UNDO;

/// 一次 [`crate::candidate::LearnEvent::Applied`] 留下的暫時證據。
///
/// 只在記憶體中存在；下一次 `Committed`／`Undone` 就清掉，不進個人資料。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingRecord {
    /// 事件序號。
    pub(crate) seq: u64,
    /// 語言 namespace。
    pub(crate) language: LanguageId,
    /// 詞面。
    pub(crate) surface: String,
    /// 讀音。
    pub(crate) reading: String,
    /// 左文。
    pub(crate) left: String,
    /// 覆蓋的 unit 數。
    pub(crate) span: usize,
}

/// 暫時證據在 hint 裡的權重（毫成本）。
///
/// 正式紀錄的一次命中是 [`super::hint::BOOST_UNIT`]（一千毫成本）；套用還沒
/// 送出只是半個訊號，所以取一半。送出後才升級成正式 boost。
pub(crate) const PENDING_BOOST: i32 = super::hint::BOOST_UNIT / 2;

/// 一筆正式紀錄。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct JournalEntry {
    /// 事件序號。
    pub(crate) seq: u64,
    /// 這個 seq 在個人資料裡留下幾筆分語言紀錄。
    pub(crate) notes: u32,
}

/// 正式紀錄的反悔紀錄。
///
/// 個人資料自己的反悔紀錄（`Store::language_notes`）是 LIFO；這裡只記
/// 「哪個 seq 留了幾筆」，回滾時照 LIFO 一筆一筆叫
/// [`super::store::LearnStore::undo_note`]，順序與寫入相反。
///
/// `entries` 最多 [`JOURNAL_CAPACITY`] 筆；被擠掉的放進 `evicted`（也最多
/// 這麼多筆，只用來算「回不到幾筆」），更早的只留一個計數 `forgotten`。
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Journal {
    entries: Vec<JournalEntry>,
    evicted: VecDeque<JournalEntry>,
    forgotten: u32,
}

impl Journal {
    /// 目前有幾筆可以回滾的正式紀錄。
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// 記下一個 seq 留下的紀錄數。
    pub(crate) fn record(&mut self, seq: u64, notes: u32) {
        if notes == 0 {
            return;
        }
        self.entries.push(JournalEntry { seq, notes });
        while self.entries.len() > JOURNAL_CAPACITY {
            let dropped = self.entries.remove(0);
            self.evicted.push_back(dropped);
            while self.evicted.len() > JOURNAL_CAPACITY {
                if let Some(old) = self.evicted.pop_front() {
                    self.forgotten = self.forgotten.saturating_add(old.notes);
                }
            }
        }
    }

    /// 回滾這個 seq 之後（含）的紀錄，並回報實際還原與回不到的筆數。
    ///
    /// 回傳 `(undone, lost)`：`lost` 是已經被 journal 上限擠掉、落在這次回滾
    /// 範圍裡的紀錄數。`lost > 0` 代表這次只回滾了一部分，呼叫端要讓使用者
    /// 知道。
    pub(crate) fn rollback_from(
        &mut self,
        seq: u64,
        store: &mut super::store::LearnStore,
    ) -> (u32, u32) {
        let mut undone = 0u32;
        while self.entries.last().is_some_and(|entry| entry.seq >= seq) {
            let Some(entry) = self.entries.pop() else {
                break;
            };
            for _ in 0..entry.notes {
                if store.undo_note() {
                    undone = undone.saturating_add(1);
                }
            }
        }
        let mut lost = self
            .evicted
            .iter()
            .filter(|entry| entry.seq >= seq)
            .fold(0u32, |sum, entry| sum.saturating_add(entry.notes));
        if self.forgotten > 0 {
            // 更早的紀錄已經沒有 seq 可比；seq 不比最舊的 evicted 新時，至少
            // 那些都落在回滾範圍裡，算成回不到（上界），不要靜默吞掉。
            let oldest = self.evicted.front().map_or(u64::MAX, |entry| entry.seq);
            if seq <= oldest {
                lost = lost.saturating_add(self.forgotten);
            }
        }
        (undone, lost)
    }
}

/// 暫時證據清單；永遠最多一筆。
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Pending {
    records: Vec<PendingRecord>,
}

impl Pending {
    /// 目前有幾筆暫時證據（0 或 1）。
    pub(crate) fn len(&self) -> usize {
        self.records.len()
    }

    /// 目前的暫時證據。
    pub(crate) fn records(&self) -> &[PendingRecord] {
        &self.records
    }

    /// 丟掉 seq 比 `seq` 小的暫時證據；回傳是否真的丟了。
    ///
    /// 任何事件進來時先呼叫：比這次事件舊的套用已經被放棄。
    pub(crate) fn drop_before(&mut self, seq: u64) -> bool {
        let before = self.records.len();
        self.records.retain(|record| record.seq >= seq);
        before != self.records.len()
    }

    /// 換上新的暫時證據；同一時間只有一個套用中的候選，舊的一律丟掉。
    pub(crate) fn put(&mut self, record: PendingRecord) {
        self.records.clear();
        self.records.push(record);
    }

    /// 拿掉某個 seq 的暫時證據；回傳是否真的有。
    pub(crate) fn take(&mut self, seq: u64) -> bool {
        let before = self.records.len();
        self.records.retain(|record| record.seq != seq);
        before != self.records.len()
    }

    /// 全部清掉；`Undone` 用（`seq` 之後含自己的套用都撤銷）。
    pub(crate) fn clear(&mut self) -> bool {
        let had = !self.records.is_empty();
        self.records.clear();
        had
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::personal::{LanguageId, PersonalStore};

    fn record(seq: u64) -> PendingRecord {
        PendingRecord {
            seq,
            language: LanguageId::Zh,
            surface: format!("詞{seq}"),
            reading: "ㄘˊ".to_string(),
            left: String::new(),
            span: 1,
        }
    }

    /// 驗收 1：連續 Applied 之後 pending 只有一筆（最新的）。
    #[test]
    fn pending_never_holds_more_than_one() {
        let mut pending = Pending::default();
        pending.put(record(1));
        pending.put(record(2));
        assert_eq!(pending.len(), 1);
        assert_eq!(pending.records()[0].seq, 2);

        for seq in 3..=102 {
            pending.drop_before(seq);
            pending.put(record(seq));
            assert_eq!(pending.len(), 1);
            assert_eq!(pending.records()[0].seq, seq);
        }
    }

    #[test]
    fn pending_drops_older_and_takes_same_seq() {
        let mut pending = Pending::default();
        pending.put(record(5));
        assert!(!pending.drop_before(5), "同一個 seq 還留著");
        assert!(pending.drop_before(6), "更舊的要丟掉");
        assert_eq!(pending.len(), 0);

        pending.put(record(7));
        assert!(pending.take(7));
        assert!(!pending.take(7));
        pending.put(record(8));
        assert!(pending.clear());
        assert_eq!(pending.len(), 0);
    }

    #[test]
    fn journal_rolls_back_from_seq_in_lifo_order() {
        let mut store = super::super::store::LearnStore::new(PersonalStore::new());
        let mut journal = Journal::default();
        for (seq, surface) in [(1u64, "甲"), (2, "乙"), (3, "丙")] {
            store.note(LanguageId::Zh, "ㄐㄧㄚˇ", surface, "", 1, 0);
            journal.record(seq, 1);
        }
        assert_eq!(journal.rollback_from(2, &mut store), (2, 0));
        assert_eq!(journal.len(), 1);
        assert_eq!(store.surface_count(LanguageId::Zh, "甲"), 1);
        assert_eq!(store.surface_count(LanguageId::Zh, "乙"), 0);
        assert_eq!(store.surface_count(LanguageId::Zh, "丙"), 0);
        assert_eq!(journal.rollback_from(1, &mut store), (1, 0));
        assert_eq!(store.surface_count(LanguageId::Zh, "甲"), 0);
        assert_eq!(journal.len(), 0);
        assert_eq!(journal.rollback_from(1, &mut store), (0, 0));
    }

    /// 驗收 3：40 筆之後只剩 32 筆可回滾，另外 8 筆要回報成 lost。
    #[test]
    fn journal_caps_at_store_undo_limit_and_reports_lost() {
        assert_eq!(JOURNAL_CAPACITY, crate::personal::MAX_LANGUAGE_NOTE_UNDO);
        let mut store = super::super::store::LearnStore::new(PersonalStore::new());
        let mut journal = Journal::default();
        for seq in 1..=40u64 {
            store.note(LanguageId::Zh, "ㄐㄧㄚˇ", &format!("詞{seq}"), "", 1, 0);
            journal.record(seq, 1);
        }
        assert_eq!(journal.len(), JOURNAL_CAPACITY, "journal 只留 32 筆");
        assert_eq!(
            store.as_store().language_notes.len(),
            JOURNAL_CAPACITY,
            "個人資料的反悔紀錄也只有 32 筆"
        );
        let (undone, lost) = journal.rollback_from(1, &mut store);
        assert_eq!(undone, 32, "只能回滾 32 筆");
        assert_eq!(lost, 8, "前 8 筆已經超出上限");
        assert_eq!(journal.len(), 0);
        assert_eq!(store.as_store().language_notes.len(), 0);
        assert_eq!(
            store.surface_count(LanguageId::Zh, "詞9"),
            0,
            "留在 journal 的那 32 筆要真的還原"
        );
        assert_eq!(
            store.surface_count(LanguageId::Zh, "詞1"),
            1,
            "超出上限的紀錄還在，只是回不到"
        );
    }

    #[test]
    fn journal_lost_is_zero_for_recent_seq() {
        let mut store = super::super::store::LearnStore::new(PersonalStore::new());
        let mut journal = Journal::default();
        for seq in 1..=40u64 {
            store.note(LanguageId::Zh, "ㄐㄧㄚˇ", &format!("詞{seq}"), "", 1, 0);
            journal.record(seq, 1);
        }
        let (undone, lost) = journal.rollback_from(39, &mut store);
        assert_eq!((undone, lost), (2, 0), "只回滾 39、40，沒有碰到被擠掉的");
    }
}
