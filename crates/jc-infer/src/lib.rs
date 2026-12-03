//! 共用推論 primitive：不含語言專屬的模型或 forward。
//!
//! 提供 candle 的 linear／lookup 介面、張量 helper、GGUF 量化格式與匯出
//! 報告型別。各語言 crate 在自己的 forward 組裝模型。

pub mod candle;
pub mod error;

pub use candle::quant::{
    is_gguf, read_quant, ExportEntry, ExportReport, GgufReader, QuantDtype, QuantEmbedding,
    QuantLinear, DEFAULT_QUANT_FILE,
};
pub use candle::{inference, load_weights, LinearOp, Lookup, BACKEND_NAME};
pub use error::{ModelError, Result};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_name_is_candle() {
        assert_eq!(BACKEND_NAME, "candle");
    }

    #[test]
    fn public_types_are_send() {
        fn assert_send<T: Send>() {}
        assert_send::<candle::quant::QuantLinear>();
        assert_send::<candle::quant::QuantEmbedding>();
    }
}
