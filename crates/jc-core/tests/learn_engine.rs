//! 學習引擎的公開介面。
//!
//! 這支只走 crate 外看得到的 API（`jc_core::learn`），證明 P8 接線時外殼與
//! 引擎拿得到同一組型別：`LearningEngine`、`prepare`、`observe`、`revision`、
//! `store` 與 `Unit`／`LangScript`／`Provenance`。
//!
//! 這一包不接線，所以這裡不碰 `Session`，也不比較候選排序。

use std::sync::Arc;

use jc_core::candidate::{BoostKey, BoostKind, LanguageId, LearnEvent, LearningHint};
use jc_core::learn::{LangScript, LearningEngine, Provenance, Unit};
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
    let mut engine = LearningEngine::new(PersonalStore::new());
    engine.observe(committed(1, "ㄨㄛˇ", "去", "我"));
    let left = [unit("去")];
    let first: Arc<LearningHint> = engine.prepare(LanguageId::Zh, "ji3", &left);
    let hit = engine.prepare(LanguageId::Zh, "ji3", &left);
    let uncached = engine.prepare_uncached(LanguageId::Zh, "ji3", &left);
    assert_eq!(*first, *hit);
    assert_eq!(*hit, *uncached);
    assert_eq!(first.revision, engine.revision());
    assert_eq!(first.surface("我"), 40.0);
    assert_eq!(first.context("去"), 40.0);
    assert_eq!(first.depth, 10);
}

/// revision 對得上 hint；commit 之後拿到新 hint。
#[test]
fn public_commit_bumps_revision() {
    let mut engine = LearningEngine::new(PersonalStore::new());
    let left = [unit("去")];
    let before = engine.prepare(LanguageId::Zh, "ji3", &left);
    assert_eq!(before.revision, 0);
    engine.observe(committed(1, "ㄨㄛˇ", "去", "我"));
    assert_eq!(engine.revision(), 1);
    let after = engine.prepare(LanguageId::Zh, "ji3", &left);
    assert_eq!(after.revision, 1);
    assert_ne!(*after, *before);
}

/// 個人資料可以原樣交進去、拿回來；引擎沒有額外欄位。
#[test]
fn public_store_roundtrip() {
    let mut store = PersonalStore::new();
    store.note_language_weighted(LanguageId::Zh, "ㄨㄛˇ", "我", "去", 2, 0);
    let mut engine = LearningEngine::new(store.clone());
    assert_eq!(engine.store(), &store);
    let hint = engine.prepare(LanguageId::Zh, "ji3", &[unit("去")]);
    assert_eq!(hint.surface("我"), 80.0);
    engine.store_mut().tombstones.insert("壞".to_string());
    let hint = engine.prepare(LanguageId::Zh, "ji3", &[unit("去")]);
    assert!(hint.is_blocked(&BoostKey::new(BoostKind::Surface, "壞")));
    assert_eq!(engine.store().languages["zh"].surfaces["我"].count, 2);
}
