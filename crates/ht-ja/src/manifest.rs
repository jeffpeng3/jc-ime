//! 日文 reranker 的 manifest 設定與佈局預設值。
//!
//! 只有單一模型的 `ModelSpec`；模型集合（`Role`／`ModelSet`／
//! `Availability`）由 `ht-core::model_set` 管理。

use serde::Deserialize;

/// 預設模型檔名；推論只讀量化 GGUF。
pub const DEFAULT_MODEL_FILE: &str = "model.gguf";
/// 預設 tokenizer 檔名。
pub const DEFAULT_VOCAB_FILE: &str = "vocab.json";
/// 重排模型的預設序列長度。
pub const DEFAULT_SEQ_LEN: usize = 124;
/// 重排模型候選字起始位置。
pub const DEFAULT_CANDIDATE_SLOT: usize = 62;
/// 重排模型單側 context token 上限。
pub const DEFAULT_CONTEXT_TOKENS: usize = 60;
/// 預設 BOS id。
pub const DEFAULT_BOS_ID: i64 = 2;
/// 預設 EOS id。
pub const DEFAULT_EOS_ID: i64 = 3;
/// 預設 PAD id。
pub const DEFAULT_PAD_ID: i64 = 0;
/// 推論預設預算，毫秒。
pub const DEFAULT_TIMEOUT_MS: u64 = 100;
/// 預設 intra-op 執行緒上限，對齊前身 `neural.MaxThreads`。
pub const DEFAULT_MAX_THREADS: usize = 8;

/// manifest 內單一模型的設定。
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ModelSpec {
    /// 角色目錄，相對於集合根目錄；絕對路徑照用。
    #[serde(default)]
    pub dir: Option<String>,
    /// 模型檔名，相對於角色目錄。
    #[serde(default)]
    pub model: Option<String>,
    /// vocab.json 檔名，相對於角色目錄。
    #[serde(default)]
    pub vocab: Option<String>,
    /// 重排模型序列長度。
    #[serde(default)]
    pub seq_len: Option<usize>,
    /// 重排模型候選字起始 slot。
    #[serde(default)]
    pub candidate_slot: Option<usize>,
    /// 重排模型單側 context token 上限。
    #[serde(default)]
    pub context_tokens_per_side: Option<usize>,
    /// BOS token id。
    #[serde(default)]
    pub bos_id: Option<i64>,
    /// EOS token id。
    #[serde(default)]
    pub eos_id: Option<i64>,
    /// PAD token id。
    #[serde(default)]
    pub padding_id: Option<i64>,
    /// 推論執行緒上限；保留 manifest schema 相容，candle 實際使用 Rayon
    /// 全域執行緒池。
    #[serde(default)]
    pub threads: Option<usize>,

    /// 單次推論預算，毫秒。
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

impl ModelSpec {
    /// 以預設檔名建立指向 `dir` 的設定。
    pub fn for_dir(dir: impl Into<String>) -> Self {
        Self {
            dir: Some(dir.into()),
            ..Self::default()
        }
    }

    /// 模型檔名。
    pub fn model_file(&self) -> &str {
        self.model.as_deref().unwrap_or(DEFAULT_MODEL_FILE)
    }

    /// tokenizer 檔名。
    pub fn vocab_file(&self) -> &str {
        self.vocab.as_deref().unwrap_or(DEFAULT_VOCAB_FILE)
    }

    /// 序列長度。
    pub fn seq_len(&self) -> usize {
        self.seq_len.unwrap_or(DEFAULT_SEQ_LEN)
    }

    /// 候選字起始 slot。
    pub fn candidate_slot(&self) -> usize {
        self.candidate_slot.unwrap_or(DEFAULT_CANDIDATE_SLOT)
    }

    /// 單側 context token 上限。
    pub fn context_tokens(&self) -> usize {
        self.context_tokens_per_side
            .unwrap_or(DEFAULT_CONTEXT_TOKENS)
    }

    /// BOS id。
    pub fn bos_id(&self) -> i64 {
        self.bos_id.unwrap_or(DEFAULT_BOS_ID)
    }

    /// EOS id。
    pub fn eos_id(&self) -> i64 {
        self.eos_id.unwrap_or(DEFAULT_EOS_ID)
    }

    /// PAD id。
    pub fn padding_id(&self) -> i64 {
        self.padding_id.unwrap_or(DEFAULT_PAD_ID)
    }

    /// 執行緒數；未指定時用邏輯核心數，上限 [`DEFAULT_MAX_THREADS`]。
    ///
    /// 對齊前身 `neural.DefaultThreads()`：推論只在短時間內跑，預設吃滿
    /// CPU 比固定單執行緒快得多。
    pub fn threads(&self) -> usize {
        self.threads.unwrap_or_else(default_threads).max(1)
    }

    /// 推論預算。
    pub fn timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS))
    }
}

/// 預設執行緒數：邏輯核心數，上限 [`DEFAULT_MAX_THREADS`]。
fn default_threads() -> usize {
    std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .min(DEFAULT_MAX_THREADS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_defaults_match_deployment_layout() {
        let spec = ModelSpec::default();
        assert_eq!(spec.seq_len(), 124);
        assert_eq!(spec.candidate_slot(), 62);
        assert_eq!(spec.context_tokens(), 60);
        assert_eq!(spec.bos_id(), 2);
        assert_eq!(spec.eos_id(), 3);
        assert_eq!(spec.padding_id(), 0);
        assert_eq!(spec.timeout(), std::time::Duration::from_millis(100));
    }
}
