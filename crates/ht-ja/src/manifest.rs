//! 模型集合 manifest 的單一模型設定。
//!
//! 只有 `ModelSpec`；模型集合（`Role`／`ModelSet`／`Availability`）由
//! `ht-core::model_set` 管理。

use serde::Deserialize;

/// 預設模型檔名；推論只讀量化 GGUF。
pub const DEFAULT_MODEL_FILE: &str = "model.gguf";
/// 預設 tokenizer 檔名。
pub const DEFAULT_VOCAB_FILE: &str = "vocab.json";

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
}

impl ModelSpec {
    /// 模型檔名。
    pub fn model_file(&self) -> &str {
        self.model.as_deref().unwrap_or(DEFAULT_MODEL_FILE)
    }

    /// tokenizer 檔名。
    pub fn vocab_file(&self) -> &str {
        self.vocab.as_deref().unwrap_or(DEFAULT_VOCAB_FILE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_default_when_absent() {
        let spec = ModelSpec::default();
        assert_eq!(spec.model_file(), "model.gguf");
        assert_eq!(spec.vocab_file(), "vocab.json");
        let spec = ModelSpec {
            dir: Some("zh-select".into()),
            model: Some("model.q8_0.gguf".into()),
            vocab: Some("vocab.json".into()),
        };
        assert_eq!(spec.dir.as_deref(), Some("zh-select"));
        assert_eq!(spec.model_file(), "model.q8_0.gguf");
        assert_eq!(spec.vocab_file(), "vocab.json");
    }
}
