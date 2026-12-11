//! candle 推論：Jinen。
//!
//! Jinen v2 是 Qwen3 架構的 GGUF，推論直接沿用 candle 的
//! `quantized_qwen3`（見 [`jinen`]）。日文詞層級重排模型與它的固定部署
//! 佈局已隨模型移除；共用推論 primitive 在 `ht-infer`。

pub mod jinen;
