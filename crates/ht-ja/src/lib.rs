//! 日文模型：Jinen 轉換與 SentencePiece tokenizer。
//!
//! 只放日文的模型程式；共用推論 primitive 在 `ht-infer`，模型集合與角色在
//! `ht-core::model_set`。SentencePiece tokenizer 供 `ht-cli tokenize ja`
//! 檢視資料根目錄的 `models/ja-tokenizer/`。

pub mod candle;
pub mod manifest;
pub mod spm;
pub mod tokenizer;

pub use candle::jinen::{Generation, Jinen};
pub use manifest::ModelSpec;
pub use tokenizer::{Strategy, Tokenizer};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizer_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<Tokenizer>();
    }
}
