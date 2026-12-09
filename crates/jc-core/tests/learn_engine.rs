//! 學習引擎的公開介面。
//!
//! 這支只走 crate 外看得到的 API（`jc_core::learn`），證明 P2 接線時外殼與
//! 引擎拿得到同一組型別：`LearningEngine`、`prepare`、`observe`、
//! `ObserveOutcome`、`Unit`／`LangScript`／`Provenance`。引擎**不持有**
//! `PersonalStore`：資料一律由呼叫端借進去（`&PersonalStore`／`&mut`）。
//!
//! 這一包不接線，所以這裡不碰 `Session`，也不比較候選排序。

use std::sync::Arc;

use jc_core::candidate::{BoostKey, BoostKind, LanguageId, LearnEvent, LearningHint};
use jc_core::learn::writer::{self, LearnOp};
use jc_core::learn::{hint, LangScript, LearningEngine, Provenance, Unit};
use jc_core::personal::PersonalStore;

fn unit(surface: &str) -> Unit {
    Unit {
        keys: Arc::from(""),
        surface: Arc::from(surface),
        lang_script: LangScript::ZhHan,
        provenance: Provenance::Auto,
    }
}

fn committed(seq: u64, reading: &str, left: &str, surface: &str) -> LearnEvent {
    LearnEvent::Committed {
        seq,
        language: LanguageId::Zh,
        reading: reading.to_string(),
        left: left.to_string(),
        span: 1,
        surface: surface.to_string(),
    }
}

/// 同一份 store、同一個 key：快取命中與關掉快取逐欄相同。
#[test]
fn public_prepare_is_pure_cache() {
    let mut store = PersonalStore::new();
    let mut engine = LearningEngine::new();
    engine.observe(&mut store, committed(1, "ㄨㄛˇ", "去", "我"));
    let left = [unit("去")];
    let first: Arc<LearningHint> = engine.prepare(&store, LanguageId::Zh, "ji3", &left);
    let hit = engine.prepare(&store, LanguageId::Zh, "ji3", &left);
    let uncached = engine.prepare_uncached(&store, LanguageId::Zh, "ji3", &left);
    assert_eq!(*first, *hit);
    assert_eq!(*hit, *uncached);
    assert_eq!(first.revision, store.revision());
    assert_eq!(first.surface("我"), hint::BOOST_UNIT);
    assert_eq!(first.context("去"), hint::BOOST_UNIT);
    assert_eq!(first.depth, 10);
}

/// revision 對得上 hint；commit 之後拿到新 hint。
#[test]
fn public_commit_bumps_revision() {
    let mut store = PersonalStore::new();
    let mut engine = LearningEngine::new();
    let left = [unit("去")];
    let before = engine.prepare(&store, LanguageId::Zh, "ji3", &left);
    assert_eq!(before.revision, 0);
    engine.observe(&mut store, committed(1, "ㄨㄛˇ", "去", "我"));
    assert_eq!(store.revision(), 1);
    let after = engine.prepare(&store, LanguageId::Zh, "ji3", &left);
    assert_eq!(after.revision, 1);
    assert_ne!(*after, *before);
}

/// `Undone` 的回報：完整回滾時 `lost == 0`，回不到的筆數會說出來。
#[test]
fn public_undo_reports_completeness() {
    let mut store = PersonalStore::new();
    let mut engine = LearningEngine::new();
    for seq in 1..=40u64 {
        engine.observe(
            &mut store,
            committed(seq, "ㄨㄛˇ", "去", &format!("詞{seq}")),
        );
    }
    let outcome = engine.observe(&mut store, LearnEvent::Undone { seq: 1 });
    assert_eq!(outcome.undone, 32);
    assert_eq!(outcome.lost, 8);
    assert!(!outcome.is_complete());
    assert_eq!(jc_core::learn::events::JOURNAL_CAPACITY, 32);
}

/// 個人資料可以原樣借進去、拿回來；tombstone 分語言，legacy 全域只讀。
#[test]
fn public_store_roundtrip_and_language_tombstones() {
    let mut store = PersonalStore::new();
    writer::commit(
        &mut store,
        &[LearnOp::Namespace {
            language: LanguageId::Zh,
            surface: "我".to_string(),
            reading: "ㄨㄛˇ".to_string(),
            left: "去".to_string(),
            weight: 2,
            at: 0,
            short: false,
        }],
    );
    let mut engine = LearningEngine::new();
    let hint = engine.prepare(&store, LanguageId::Zh, "ji3", &[unit("去")]);
    assert_eq!(hint.surface("我"), hint::BOOST_LIFT_CAP);

    engine.block(&mut store, LanguageId::Zh, "不要我");
    let key = BoostKey::new(BoostKind::Surface, "不要我");
    assert!(engine
        .prepare(&store, LanguageId::Zh, "ji3", &[unit("去")])
        .is_blocked(LanguageId::Zh, &key));
    assert!(!engine
        .prepare(&store, LanguageId::Ja, "watasi", &[unit("去")])
        .is_blocked(LanguageId::Ja, &key));
    assert_eq!(store.languages["zh"].surfaces["我"].count, 2);
    assert!(store.language_tombstones.contains_key("zh"));
    assert!(store.tombstones.is_empty(), "新寫入不碰 legacy 欄位");
}
