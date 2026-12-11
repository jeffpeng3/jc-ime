//! 開發工具：資料載入、題庫評測、單句轉換與 bench。
//!
//! 這個 crate 只是 `ht-core` 與 `ht-eval` 的膠水：不實作轉換演算法，也不
//! 讀寫個人化資料。所有子命令都走同一組資料載入與轉換器，讓評測與互動
//! 模式看到完全一樣的排序。

pub mod bench;
pub mod bopomola_cmd;
pub mod cli;
pub mod converter;
pub mod corpus_cmd;
pub mod data;
pub mod diff_cmd;
pub mod download_cmd;
pub mod eval_cmd;
pub mod manifest_cmd;
pub mod replay_cmd;
pub mod segment_diff;
pub mod split_cmd;
pub mod tokenize;
pub mod zh_manifest;

pub use cli::{run, CliError, Command};
