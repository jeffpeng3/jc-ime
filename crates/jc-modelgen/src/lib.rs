//! 建置期模型轉檔工具：ONNX → fp32 safetensors → GGUF 量化。
//!
//! 這些函式只在產生出貨權重時使用：`candle-zh-check --convert`、
//! `candle-quant export` 與 `scripts/prepare-zh-select.sh`。推論 runtime 只讀
//! GGUF，這個 crate 不在 `jc-engine` 的依賴樹裡，安裝包也不帶它的執行檔。
//!
//! 轉檔本身不改任何數值：ONNX 的 initializer 只做名稱與形狀轉換，GGUF 只做
//! 量化。safetensors 是轉檔的中繼格式，不是推論輸入。

pub mod ja;
pub mod zh;
