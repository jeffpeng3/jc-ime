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
//! 紀錄內容（使用者定案）：**只記被選的 surface 與它自己的 reading**；前文
//! 與其他音節只是 context。因此一筆 commit 只寫一次
//! [`crate::personal::Store::note_language_weighted`]，讀音與左文是那筆詞面
//! 自己的欄位，不是新的紀錄。

use crate::candidate::LanguageId;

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

/// 暫時證據在 hint 裡的權重。
///
/// 比正式紀錄的一次選取低：套用還沒送出，只能小幅提前，送出後才升級成
/// [`super::hint::BOOST_UNIT`] 起跳的正式 boost。
pub(crate) const PENDING_BOOST: f32 = 20.0;

/// 一筆正式紀錄。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct JournalEntry {
    /// 事件序號。
    pub(crate) seq: u64,
    /// 這個 seq 在個人資料裡留下幾筆分語言紀錄。
    ///
    /// 目前一次 commit 只記一筆；留成計數是因為回滾是「這個 seq 之後」，
    /// 未來同一個 seq 若要記多筆（例如文節與詞面各一筆）不必改介面。
    pub(crate) notes: u32,
}

/// 正式紀錄的反悔紀錄。
///
/// 個人資料自己的反悔紀錄（`Store::language_notes`）是 LIFO；這裡只記
/// 「哪個 seq 留了幾筆」，回滾時照 LIFO 一筆一筆叫
/// [`super::store::LearnStore::undo_note`]，順序與寫入相反。
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Journal {
    entries: Vec<JournalEntry>,
}

impl Journal {
    /// 目前有幾筆正式紀錄。
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// 記下一個 seq 留下的紀錄數。
    pub(crate) fn record(&mut self, seq: u64, notes: u32) {
        if notes == 0 {
            return;
        }
        self.entries.push(JournalEntry { seq, notes });
    }

    /// 這個 seq 之後（含）的紀錄有幾筆。
    #[cfg(test)]
    pub(crate) fn notes_from(&self, seq: u64) -> u32 {
        self.entries
            .iter()
            .filter(|entry| entry.seq >= seq)
            .fold(0u32, |sum, entry| sum.saturating_add(entry.notes))
    }

    /// 回滾這個 seq 之後（含）的紀錄。
    ///
    /// 回傳實際還原的筆數；個人資料自己的反悔紀錄是 LIFO，所以只要從尾端
    /// 依序 pop，還原的一定是這幾個 seq 留下的那幾筆。
    pub(crate) fn rollback_from(&mut self, seq: u64, store: &mut super::store::LearnStore) -> u32 {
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
        undone
    }
}

/// 暫時證據清單。
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Pending {
    records: Vec<PendingRecord>,
}

impl Pending {
    /// 目前有幾筆暫時證據。
    pub(crate) fn len(&self) -> usize {
        self.records.len()
    }

    /// 目前的暫時證據。
    pub(crate) fn records(&self) -> &[PendingRecord] {
        &self.records
    }

    /// 換掉同一個 seq 的暫時證據；同一格重複套用只留最新一筆。
    pub(crate) fn put(&mut self, record: PendingRecord) {
        self.records.retain(|existing| existing.seq != record.seq);
        self.records.push(record);
    }

    /// 拿掉某個 seq 的暫時證據；回傳是否真的有。
    pub(crate) fn take(&mut self, seq: u64) -> bool {
        let before = self.records.len();
        self.records.retain(|record| record.seq != seq);
        before != self.records.len()
    }

    /// 拿掉這個 seq 之後（含）的暫時證據；回傳是否真的有。
    pub(crate) fn drop_from(&mut self, seq: u64) -> bool {
        let before = self.records.len();
        self.records.retain(|record| record.seq < seq);
        before != self.records.len()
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

    #[test]
    fn pending_keeps_one_record_per_seq() {
        let mut pending = Pending::default();
        pending.put(record(1));
        pending.put(record(1));
        assert_eq!(pending.len(), 1, "同一格重複套用只留一筆");
        pending.put(record(2));
        assert_eq!(pending.len(), 2);
        assert!(pending.take(1));
        assert!(!pending.take(1));
        assert_eq!(pending.len(), 1);
    }

    #[test]
    fn pending_drops_from_seq() {
        let mut pending = Pending::default();
        for seq in 1..=3 {
            pending.put(record(seq));
        }
        assert!(pending.drop_from(2));
        assert_eq!(pending.len(), 1);
        assert_eq!(pending.records()[0].seq, 1);
        assert!(!pending.drop_from(9));
    }

    #[test]
    fn journal_rolls_back_from_seq_in_lifo_order() {
        let mut store = super::super::store::LearnStore::new(PersonalStore::new());
        let mut journal = Journal::default();
        for (seq, surface) in [(1u64, "甲"), (2, "乙"), (3, "丙")] {
            store.note(LanguageId::Zh, "ㄐㄧㄚˇ", surface, "", 1, 0);
            journal.record(seq, 1);
        }
        assert_eq!(journal.notes_from(2), 2);
        assert_eq!(journal.rollback_from(2, &mut store), 2);
        assert_eq!(journal.len(), 1);
        assert_eq!(store.surface_count(LanguageId::Zh, "甲"), 1);
        assert_eq!(store.surface_count(LanguageId::Zh, "乙"), 0);
        assert_eq!(store.surface_count(LanguageId::Zh, "丙"), 0);
        assert_eq!(journal.rollback_from(1, &mut store), 1);
        assert_eq!(store.surface_count(LanguageId::Zh, "甲"), 0);
        assert_eq!(journal.len(), 0);
        assert_eq!(journal.rollback_from(1, &mut store), 0);
    }
}
