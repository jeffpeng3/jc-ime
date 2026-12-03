//! Jinen 神經轉換的檔案探測。
//!
//! UI 與引擎共用同一份環境變數、隨附候選與 fallback 順序，避免兩邊各留
//! 一份常數後慢慢漂移。這裡只做路徑解析，不載入模型。

use std::path::{Path, PathBuf};

use crate::manifest::{DataManifest, DataRole, MANIFEST_FILE};

/// 覆寫 Jinen tokenizer 路徑的環境變數。
pub const JA_NEURAL_TOKENIZER_ENV: &str = "JC_JINEN_TOKENIZER";

/// Jinen tokenizer 的隨附候選路徑，依序嘗試。
pub const JA_NEURAL_TOKENIZERS: [&str; 3] = [
    "models/external/jinen-v2-small/tokenizer.json",
    "models/external/jinen-v2-xsmall/tokenizer.json",
    "models/quant/jinen-v2-xsmall/tokenizer.json",
];

/// 依序回傳 Jinen tokenizer 的候選路徑。
///
/// 順序是資料 manifest 的 `ja_tokenizer`、GGUF 同目錄的 `tokenizer.json`、
/// 隨附候選。環境變數覆寫由呼叫端處理，因為 UI 與引擎對「覆寫路徑不存在」
/// 的處理不同：UI 視為缺少，引擎回報錯誤。
pub fn jinen_tokenizer_candidates(root: &Path, gguf: Option<&Path>) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(file) = manifest_file(root, DataRole::JaTokenizer) {
        candidates.push(file);
    }
    if let Some(dir) = gguf.and_then(Path::parent) {
        candidates.push(dir.join("tokenizer.json"));
    }
    candidates.extend(JA_NEURAL_TOKENIZERS.iter().map(|path| root.join(path)));
    candidates
}

/// 從資料根目錄 manifest 找某個角色的第一個檔案。
fn manifest_file(root: &Path, role: DataRole) -> Option<PathBuf> {
    let manifest = DataManifest::load(root.join(MANIFEST_FILE)).ok()?;
    manifest
        .files
        .iter()
        .find(|file| file.role == role)
        .map(|file| root.join(&file.path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_follow_manifest_then_gguf_then_bundled() {
        let root = Path::new("/data");
        let gguf = Path::new("/models/jinen.gguf");
        let candidates = jinen_tokenizer_candidates(root, Some(gguf));
        assert_eq!(candidates.len(), 1 + JA_NEURAL_TOKENIZERS.len());
        assert_eq!(candidates[0], Path::new("/models/tokenizer.json"));
        assert_eq!(
            candidates[1],
            root.join(JA_NEURAL_TOKENIZERS[0]),
            "沒有 manifest 時，GGUF 同目錄優先於隨附候選"
        );
    }

    #[test]
    fn candidates_work_without_gguf() {
        let root = Path::new("/data");
        let candidates = jinen_tokenizer_candidates(root, None);
        assert_eq!(candidates.len(), JA_NEURAL_TOKENIZERS.len());
        assert_eq!(candidates[0], root.join(JA_NEURAL_TOKENIZERS[0]));
    }
}
