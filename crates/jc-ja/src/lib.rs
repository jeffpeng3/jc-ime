//! 日文模型：候選重排、SentencePiece tokenizer 與 Jinen。
//!
//! 只放日文的模型程式；共用推論 primitive 在 `jc-infer`，模型集合與角色在
//! `jc-core::model_set`。模型檔格式、載入順序與 fallback 跟原本的
//! `jc-model` 相同。

pub mod candle;
pub mod layout;
pub mod manifest;
pub mod rerank;
pub mod spm;
pub mod tokenizer;

pub use candle::jinen::{Generation, Jinen};
pub use candle::CandleReranker;
pub use manifest::{
    ModelSpec, DEFAULT_BOS_ID, DEFAULT_CANDIDATE_SLOT, DEFAULT_CONTEXT_TOKENS, DEFAULT_EOS_ID,
    DEFAULT_MODEL_FILE, DEFAULT_PAD_ID, DEFAULT_SEQ_LEN, DEFAULT_TIMEOUT_MS, DEFAULT_VOCAB_FILE,
};
pub use rerank::Reranker;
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
