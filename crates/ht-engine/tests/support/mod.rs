//! 引擎整合測試共用的真實資料 fixture。
//!
//! `EngineData` 建立後不再改寫；同一個 test binary 只載入一次日文 pack 與
//! 注音 lexicon／LM，案例之間只共用不可變的 `Arc`。`Session` 與 personal
//! store 仍由各案例自行建立。
//!
//! [`engine`] 是走真正 `ht-engine` 子行程的共用 spawn harness：同一個 config
//! 只啟動一次子行程，每個測試用 session 隔離。

#![allow(dead_code)]

pub mod engine;

use std::sync::OnceLock;

/// 共用的引擎資料；資料根目錄不存在時回傳 `None`。
pub fn data() -> Option<&'static ht_engine::loader::EngineData> {
    static CACHE: OnceLock<Option<ht_engine::loader::EngineData>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let root = ht_testdata::root()?;
            Some(ht_engine::loader::load_engine_data(&root).expect("載入資料"))
        })
        .as_ref()
}
