//! 建置期模型轉檔工具：ONNX → fp32 safetensors → GGUF 量化。
//!
//! 這些函式只在產生出貨權重時使用：`candle-zh-check --convert`、
//! `candle-quant export` 與 `scripts/prepare-zh-select.sh`。推論 runtime 只讀
//! GGUF，這個 crate 不在 `ht-engine` 的依賴樹裡，安裝包也不帶它的執行檔。
//!
//! 轉檔本身不改任何數值：ONNX 的 initializer 只做名稱與形狀轉換，GGUF 只做
//! 量化。safetensors 是轉檔的中繼格式，不是推論輸入。
//!
//! # 產物必須可重現
//!
//! 同一份輸入不論放在哪個目錄、輸出到哪個路徑，產生的 GGUF 都要逐位元組相同，
//! 這樣才有可核對的 SHA-256。因此 GGUF metadata 不得寫入環境資訊：不放絕對
//! 路徑、不放輸出目錄名。寫進去會讓同一份權重在不同機器、不同目錄算出不同
//! 雜湊，資料包的雜湊表與 HF 上的檔案就對不起來。
//!
//! 現行規則：`ht.source` 只寫輸入檔名（例如 `model.onnx`），`general.name`
//! 是固定的模型名稱（`zh-select`、`ja-rerank`），與輸入或輸出放在哪裡無關。

use std::path::Path;

pub mod ja;
pub mod zh;

/// metadata 裡的來源欄位：只寫輸入檔名，不寫目錄。
///
/// 絕對路徑會讓產物隨機器與目錄改變，換掉就不可重現；檔名足以追溯來源。
pub(crate) fn source_label(input: &Path) -> String {
    input
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "model".to_owned())
}
