//! 學習的單一寫入 API：一批有序操作，一次提交。
//!
//! `Session` 的每個事件（選字提交、跳過、英文修正、加入／刪除自訂詞、忘記、
//! 反悔）在 Session 內收集成 `Vec<LearnOp>`，再呼叫[`commit`]一次；
//! [`undo`]沿用 store 既有的 `language_notes` LIFO journal。
//! `PersonalStore` 的寫入方法（`note_*`、`forget_in`、`add_vocab`、…）是
//! `pub(crate)`，`src/learn/` 之外由 `tests/learn_writer_gate.rs` 機械式守門，
//! 不得直接呼叫。
//!
//! # 規則
//!
//! * 同一批裡的順序就是現行呼叫的順序，[`commit`]**不重排**：`note_manual`
//!   會清跳過計數，同批先 `Skip` 再 `Hierarchy{Manual}` 與反之結果不同；
//!   容量淘汰（`trim_skips`、`trim_language_tables`）的 tie-break 也依賴
//!   寫入順序。
//! * 每個 op 是**逐字轉呼叫**對應的 `Store` 方法，公式不重寫；`personal.json`
//!   遮罩時間戳後逐欄不變。
//! * 批次內每個 op 獨立 best-effort（與今天逐筆直接呼叫相同）：找不到東西
//!   可改的 op（例如 `ClearSkip` 沒有紀錄）不改資料，後面的 op 繼續。沒有
//!   「整批回滾」——還原視窗是 Session 的 `begin_rollback`，與本模組無關。
//! * 空批次不改任何東西（不 `touch`、不遞增 revision）。
//!
//! # undo 為什麼不是 seq
//!
//! store 層的反悔 journal 是 `language_notes` 的 LIFO（[`undo`]轉呼叫
//! `undo_language_note`）；引擎那套 seq-based 的 `events::Journal` 屬 P7/P4，
//! Session 的寫入路徑不接它，所以這裡沒有 `seq` 參數。

use crate::personal::{LanguageId, PersonalStore};

/// 注音 hierarchy 的寫入方式；語言固定 `Zh`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HierarchyKind {
    /// 明確手選：`note_manual`（解 tombstone、清跳過、單音節釘選）。
    Manual,
    /// 被動提交：`note_passive`。
    Passive,
    /// 被動提交但讀音短於門檻：`note_passive_evidence`（只留證據、不動排序）。
    Short,
}

/// 一次有序學習寫入操作。
///
/// 各 variant 與它轉呼叫的 `Store` 方法一一對應；欄位就是呼叫端今天傳給
/// 那個方法的資料，writer 不加工。
#[derive(Debug, Clone, PartialEq)]
pub enum LearnOp {
    /// 注音 hierarchy 寫入，依 hypothesis segment 一筆。
    Hierarchy {
        /// 詞面。
        surface: String,
        /// 空白分隔的讀音鍵。
        reading: String,
        /// 音節數（`note_manual` 釘選單音節用）。
        syllables: usize,
        /// 手選／被動／短讀音證據。
        kind: HierarchyKind,
    },
    /// 種子被動證據（`note_seed`）：以指定次數直接加 bi／ctx／uni。
    Seed {
        /// 詞面。
        word: String,
        /// 加入的權重。
        units: f64,
    },
    /// 分語言命名空間寫入：surfaces／readings／contexts／selections／updated。
    ///
    /// `short == false` 走 `note_language_weighted`（讀音與左文三張表一起，
    /// 並留一筆反悔紀錄）；`short == true` 走 `note_language_surface`（只記
    /// 詞面證據，不進反悔 journal）。`weight` 自帶（`note_language` 的權重 1
    /// 就是 `weight: 1`）。
    Namespace {
        /// 語言。
        language: LanguageId,
        /// 詞面。
        surface: String,
        /// 空白分隔的讀音鍵；空字串不寫讀音表。
        reading: String,
        /// 呼叫端已正規化的左文；空字串不寫左文表。
        left: String,
        /// 次數權重。
        weight: u32,
        /// 時間；0 表示沿用 store 目前時間。
        at: i64,
        /// 只記詞面證據（短讀音被動接受）。
        short: bool,
    },
    /// 記一次跳過（`note_skip`）。
    Skip {
        /// 被跳過的詞面。
        word: String,
    },
    /// 清掉跳過計數（`clear_skip`）。
    ClearSkip {
        /// 詞面。
        word: String,
    },
    /// 英文拼字修正（`note_english_correction`）。
    English {
        /// 打錯的拼法。
        wrong: String,
        /// 使用者選定的修正。
        chosen: String,
    },
    /// 自訂詞：`reading` 有值加入（`add_vocab`），無值刪除（`remove_vocab`）。
    Vocab {
        /// 詞面。
        word: String,
        /// 讀音；`None` 是刪除。
        reading: Option<String>,
    },
    /// 忘記一個詞，tombstone 寫該語言自己的表（`forget_in`）。
    Forget {
        /// 語言。
        language: LanguageId,
        /// 詞面。
        word: String,
    },
    /// 恢復學習：移除 legacy 與所有語言的 tombstone（`relearn`）。
    Relearn {
        /// 詞面。
        word: String,
    },
}

/// 一次[`commit`]的結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitOutcome {
    /// 批次裡的 op 數（全部依序轉呼叫）。
    pub applied: usize,
    /// 批次裡最後一個 `Forget` 是否真的改變資料；沒有 `Forget` 時為 false。
    pub forget_changed: bool,
    /// 批次裡最後一個 `Relearn` 是否真的移掉 tombstone；沒有 `Relearn` 時為
    /// false。
    pub relearn_changed: bool,
    /// 提交後的 `PersonalStore::revision()`。
    pub revision: u64,
}

/// 提交一批有序操作；順序即呼叫順序，不重排。
///
/// 每個 op 逐字轉呼叫對應的 `Store` 方法（best-effort，見模組文件）；回傳
/// 批次結果與提交後的 revision。
pub fn commit(store: &mut PersonalStore, ops: &[LearnOp]) -> CommitOutcome {
    let mut forget_changed = false;
    let mut relearn_changed = false;
    for op in ops {
        match op {
            LearnOp::Hierarchy {
                surface,
                reading,
                syllables,
                kind,
            } => match kind {
                HierarchyKind::Manual => store.note_manual(surface, reading, *syllables),
                HierarchyKind::Passive => store.note_passive(surface, reading),
                HierarchyKind::Short => {
                    store.note_passive_evidence(surface, store.passive_weight())
                }
            },
            LearnOp::Seed { word, units } => store.note_seed(word, *units),
            LearnOp::Namespace {
                language,
                surface,
                reading,
                left,
                weight,
                at,
                short,
            } => {
                if *short {
                    store.note_language_surface(*language, surface, *weight, *at);
                } else {
                    store.note_language_weighted(*language, reading, surface, left, *weight, *at);
                }
            }
            LearnOp::Skip { word } => {
                store.note_skip(word);
            }
            LearnOp::ClearSkip { word } => {
                store.clear_skip(word);
            }
            LearnOp::English { wrong, chosen } => {
                store.note_english_correction(wrong, chosen);
            }
            LearnOp::Vocab { word, reading } => match reading {
                Some(reading) => store.add_vocab(word, reading),
                None => {
                    store.remove_vocab(word);
                }
            },
            LearnOp::Forget { language, word } => {
                forget_changed = store.forget_in(*language, word);
            }
            LearnOp::Relearn { word } => {
                relearn_changed = store.relearn(word);
            }
        }
    }
    CommitOutcome {
        applied: ops.len(),
        forget_changed,
        relearn_changed,
        revision: store.revision(),
    }
}

/// 反悔最近一次分語言學習；沿用 store 的 `language_notes` LIFO journal
/// （轉呼叫 `undo_language_note`）。回傳是否真的還原。
pub fn undo(store: &mut PersonalStore) -> bool {
    store.undo_language_note()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manual(surface: &str, reading: &str, syllables: usize) -> LearnOp {
        LearnOp::Hierarchy {
            surface: surface.to_string(),
            reading: reading.to_string(),
            syllables,
            kind: HierarchyKind::Manual,
        }
    }

    fn namespace(
        language: LanguageId,
        reading: &str,
        surface: &str,
        left: &str,
        weight: u32,
        at: i64,
    ) -> LearnOp {
        LearnOp::Namespace {
            language,
            surface: surface.to_string(),
            reading: reading.to_string(),
            left: left.to_string(),
            weight,
            at,
            short: false,
        }
    }

    /// 空批次不碰資料：revision 不變、什麼都沒「套用」。
    #[test]
    fn empty_batch_does_not_touch_the_store() {
        let mut store = PersonalStore::new();
        let before = store.revision();
        let outcome = commit(&mut store, &[]);
        assert_eq!(outcome.applied, 0);
        assert!(!outcome.forget_changed);
        assert!(!outcome.relearn_changed);
        assert_eq!(outcome.revision, before);
        assert_eq!(store.revision(), before);
    }

    /// 同批不同順序產生不同資料：`note_manual` 清跳過計數，所以
    /// `Skip` 先、`Manual` 後與反之相反。writer 不得最佳化掉這個順序。
    #[test]
    fn order_within_a_batch_matters() {
        let mut store = PersonalStore::new();
        commit(
            &mut store,
            &[
                LearnOp::Skip {
                    word: "井".to_string(),
                },
                manual("井", "ㄐㄧㄥˇ", 1),
            ],
        );
        assert_eq!(
            store.skip_count("井"),
            0,
            "Manual 在 Skip 之後，把計數清掉（與今天的呼叫順序相同）"
        );

        let mut store = PersonalStore::new();
        commit(
            &mut store,
            &[
                manual("井", "ㄐㄧㄥˇ", 1),
                LearnOp::Skip {
                    word: "井".to_string(),
                },
            ],
        );
        assert_eq!(store.skip_count("井"), 1, "反過來的順序留下計數");
    }

    /// 手選釘選＋證據；短讀音只留證據、不動 `uni`。
    #[test]
    fn hierarchy_kinds_write_the_right_tables() {
        let mut store = PersonalStore::new();
        commit(&mut store, &[manual("你", "ㄋㄧˇ", 1)]);
        assert!(store.is_picked("ㄋㄧˇ", "你"), "單音節手選釘選");
        assert!(store.is_learned("你"));
        assert_eq!(
            store.uni.get("你").copied(),
            Some(crate::personal::CONFIRM_UNIT),
            "手選的證據量沿用 CONFIRM_UNIT"
        );

        let mut store = PersonalStore::new();
        commit(
            &mut store,
            &[LearnOp::Hierarchy {
                surface: "你".to_string(),
                reading: String::new(),
                syllables: 0,
                kind: HierarchyKind::Short,
            }],
        );
        assert!(!store.is_learned("你"), "短讀音被動只留證據，不進 uni");
        assert!(store.evidence_by_word.contains_key("你"));

        let mut store = PersonalStore::new();
        commit(
            &mut store,
            &[LearnOp::Hierarchy {
                surface: "你".to_string(),
                reading: "ㄋㄧˇ".to_string(),
                syllables: 1,
                kind: HierarchyKind::Passive,
            }],
        );
        assert!(store.is_learned("你"), "被動提交進 uni");
        assert_eq!(store.uni.get("你").copied(), Some(0.25));
    }

    /// 命名空間：weighted 寫三張表＋選取次數（count 累計的是權重）；
    /// short 只寫詞面表。
    #[test]
    fn namespace_weighted_and_short() {
        let mut store = PersonalStore::new();
        commit(
            &mut store,
            &[namespace(LanguageId::Zh, "ㄨㄛˇ", "我", "去", 2, 0)],
        );
        assert_eq!(store.language_surface_count(LanguageId::Zh, "我"), 2);
        assert_eq!(
            store.language_reading_count(LanguageId::Zh, "ㄨㄛˇ", "我"),
            2
        );
        assert_eq!(store.language_context_count(LanguageId::Zh, "去", "我"), 2);
        assert_eq!(store.language_selections(LanguageId::Zh), 2);

        commit(
            &mut store,
            &[LearnOp::Namespace {
                language: LanguageId::Ja,
                surface: "京".to_string(),
                reading: String::new(),
                left: String::new(),
                weight: 1,
                at: 10,
                short: true,
            }],
        );
        assert_eq!(store.language_surface_count(LanguageId::Ja, "京"), 1);
        assert_eq!(
            store.language_reading_count(LanguageId::Ja, "", "京"),
            0,
            "short 不寫讀音表"
        );
        assert_eq!(
            store.language_selections(LanguageId::Ja),
            1,
            "short 也推進選取次數"
        );
    }

    /// `undo` 反悔最近一筆命名空間寫入；沒有紀錄時回 false。
    #[test]
    fn undo_reverses_the_last_namespace_note() {
        let mut store = PersonalStore::new();
        commit(
            &mut store,
            &[namespace(LanguageId::Zh, "ㄨㄛˇ", "我", "去", 2, 0)],
        );
        assert_eq!(store.language_selections(LanguageId::Zh), 2);
        assert!(undo(&mut store));
        assert_eq!(store.language_selections(LanguageId::Zh), 0);
        assert!(!undo(&mut store), "沒有紀錄時反悔不了");
    }

    /// `Forget`／`Relearn` 回報是否真的改變資料；重複忘記沒有改變。
    #[test]
    fn forget_and_relearn_report_changes() {
        let mut store = PersonalStore::new();
        commit(&mut store, &[manual("井", "ㄐㄧㄥˇ", 1)]);
        let outcome = commit(
            &mut store,
            &[LearnOp::Forget {
                language: LanguageId::Zh,
                word: "井".to_string(),
            }],
        );
        assert!(outcome.forget_changed);
        assert!(store.forgotten(LanguageId::Zh, "井"));
        assert!(!store.is_learned("井"));

        let outcome = commit(
            &mut store,
            &[LearnOp::Forget {
                language: LanguageId::Zh,
                word: "井".to_string(),
            }],
        );
        assert!(!outcome.forget_changed, "已經忘過的詞再忘沒有改變");

        let outcome = commit(
            &mut store,
            &[LearnOp::Relearn {
                word: "井".to_string(),
            }],
        );
        assert!(outcome.relearn_changed);
        assert!(!store.forgotten(LanguageId::Zh, "井"));
        // 恢復學習後墓碑不再擋，這個詞可以再學回來。
        commit(&mut store, &[manual("井", "ㄐㄧㄥˇ", 1)]);
        assert!(store.is_learned("井"));
    }

    /// 自訂詞加入與刪除；英文修正進修正表。
    #[test]
    fn vocab_and_english_ops() {
        let mut store = PersonalStore::new();
        commit(
            &mut store,
            &[LearnOp::Vocab {
                word: "窩".to_string(),
                reading: Some("ㄨㄛˇ".to_string()),
            }],
        );
        assert!(store.is_vocab("窩"));
        assert!(store.vocab_has_reading("窩", "ㄨㄛˇ"));
        commit(
            &mut store,
            &[LearnOp::Vocab {
                word: "窩".to_string(),
                reading: None,
            }],
        );
        assert!(!store.is_vocab("窩"));

        commit(
            &mut store,
            &[LearnOp::English {
                wrong: "recieve".to_string(),
                chosen: "receive".to_string(),
            }],
        );
        assert_eq!(store.english_correction("recieve"), Some("receive"));
    }

    /// 種子證據與 revision：每個寫入各遞增一次，與逐筆直接呼叫相同。
    #[test]
    fn seed_op_and_revision_per_write() {
        let mut store = PersonalStore::new();
        let before = store.revision();
        let outcome = commit(
            &mut store,
            &[
                LearnOp::Seed {
                    word: "井".to_string(),
                    units: 2.0,
                },
                LearnOp::Skip {
                    word: "甲".to_string(),
                },
                LearnOp::ClearSkip {
                    word: "甲".to_string(),
                },
            ],
        );
        assert_eq!(outcome.applied, 3);
        assert_eq!(store.uni.get("井").copied(), Some(2.0));
        assert!(store.is_learned("井"));
        assert_eq!(outcome.revision, store.revision());
        assert_eq!(
            store.revision(),
            before + 3,
            "三個寫入各遞增 revision 一次，與逐筆呼叫相同"
        );
    }
}
