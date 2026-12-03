//! GGUF 量化格式與共用載入 primitive。
//!
//! 這裡只處理權重格式與量化矩陣乘法，不動 forward；語言 crate 決定要載入
//! 哪些張量、怎麼組成模型。

use std::fs::File;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use candle_core::quantized::{gguf_file, GgmlDType, QMatMul, QTensor};
use candle_core::{Device, Module, Tensor};

use super::{inference, LinearOp, Lookup};
use crate::error::{ModelError, Result};

/// 量化權重檔的預設檔名。
pub const DEFAULT_QUANT_FILE: &str = "model.gguf";
/// ggml 量化區塊的張量命名空間；寫進 GGUF metadata 供事後辨識。
pub const METADATA_QUANT: &str = "jc.quant";

/// 要產出的量化等級。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuantDtype {
    /// 8.5 位元／權重，誤差最小。
    Q8_0,
    /// 5.5 位元／權重，k-quant。
    Q5K,
    /// 4.5 位元／權重，k-quant。
    Q4K,
}

impl QuantDtype {
    /// 全部等級，依檔案大小由大到小。
    pub fn all() -> [Self; 3] {
        [Self::Q8_0, Self::Q5K, Self::Q4K]
    }

    /// 目錄與 `--dtype` 用的名稱。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Q8_0 => "q8_0",
            Self::Q5K => "q5k",
            Self::Q4K => "q4k",
        }
    }

    /// 對應的 ggml 型別。
    pub fn ggml(self) -> GgmlDType {
        match self {
            Self::Q8_0 => GgmlDType::Q8_0,
            Self::Q5K => GgmlDType::Q5K,
            Self::Q4K => GgmlDType::Q4K,
        }
    }

    /// 每個權重的實際位元數（含區塊的 scale／min）。
    pub fn bits_per_weight(self) -> f64 {
        let dtype = self.ggml();
        (dtype.type_size() * 8) as f64 / dtype.block_size() as f64
    }
}

impl FromStr for QuantDtype {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value {
            "q8_0" | "Q8_0" => Ok(Self::Q8_0),
            "q5k" | "Q5K" | "q5_k" => Ok(Self::Q5K),
            "q4k" | "Q4K" | "q4_k" => Ok(Self::Q4K),
            other => Err(format!("量化等級只接受 q8_0、q5k、q4k，實際為 {other}")),
        }
    }
}

impl std::fmt::Display for QuantDtype {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 單一 GGUF 張量的匯出結果。
#[derive(Debug, Clone)]
pub struct ExportEntry {
    /// 張量名稱。
    pub name: String,
    /// 存進檔案的 ggml 型別名稱。
    pub dtype: String,
    /// 參數量。
    pub params: usize,
    /// 佔用的位元組數。
    pub bytes: usize,
}

/// 匯出報告。
#[derive(Debug, Clone)]
pub struct ExportReport {
    /// 輸出的 GGUF。
    pub path: PathBuf,
    /// 量化等級。
    pub quant: QuantDtype,
    /// 檔案大小（位元組）。
    pub file_bytes: u64,
    /// 每個張量的實際格式。
    pub entries: Vec<ExportEntry>,
}

impl ExportReport {
    /// 量化張量的位元數／權重，用實際位元組數回推。
    pub fn quantized_bits_per_weight(&self) -> f64 {
        let mut bytes = 0usize;
        let mut params = 0usize;
        for entry in &self.entries {
            if entry.dtype != "F32" {
                bytes += entry.bytes;
                params += entry.params;
            }
        }
        if params == 0 {
            return 0.0;
        }
        (bytes * 8) as f64 / params as f64
    }
}

/// 量化後的 linear 層。
///
/// 直接交給 candle 的 [`QMatMul`]：權重留在量化格式，輸入是 fp32。量化
/// matmul 的算術量與 fp32 相近，但 candle 的 CPU 實作沒有切給 rayon；在共用
/// 機器上分塊反而會被執行緒争用拖慢（實測 8 塊比單塊慢一個數量級），所以
/// 這裡不分塊。
pub struct QuantLinear {
    weight: QMatMul,
    bias: Tensor,
    out: usize,
}

impl QuantLinear {
    fn from_weight(weight: QTensor, bias: Tensor) -> Result<Self> {
        let (out, _) = weight.shape().dims2().map_err(inference)?;
        Ok(Self {
            weight: QMatMul::from_arc(Arc::new(weight)).map_err(inference)?,
            bias,
            out,
        })
    }
}

impl LinearOp for QuantLinear {
    fn apply(&self, x: &Tensor) -> Result<Tensor> {
        let dims = x.dims().to_vec();
        let k = *dims
            .last()
            .ok_or_else(|| ModelError::Candle("linear 的輸入沒有維度".into()))?;
        let rows = x.elem_count() / k.max(1);
        let flat = x.reshape((rows, k)).map_err(inference)?;
        let out = self.weight.forward(&flat).map_err(inference)?;
        let mut out_dims = dims;
        if let Some(last) = out_dims.last_mut() {
            *last = self.out;
        }
        out.broadcast_add(&self.bias)
            .and_then(|t| t.reshape(out_dims))
            .map_err(inference)
    }
}

/// 量化權重的查表；詞嵌入直接用 ggml 的 get_rows。
pub struct QuantEmbedding {
    weight: QTensor,
    hidden: usize,
}

impl QuantEmbedding {
    /// 以量化張量與隱藏層寬度建立查表。
    pub fn new(weight: QTensor, hidden: usize) -> Self {
        Self { weight, hidden }
    }
}

impl Lookup for QuantEmbedding {
    fn lookup(&self, ids: &Tensor) -> Result<Tensor> {
        let dims = ids.dims().to_vec();
        let tensor = self.weight.embedding(ids).map_err(inference)?;
        let mut out = dims;
        out.push(self.hidden);
        tensor.reshape(out).map_err(inference)
    }
}

/// GGUF 的張量索引與檔案 handle。
///
/// 量化張量留在量化格式，只有 LayerNorm／bias 這種小張量才還原成 fp32。
pub struct GgufReader<'a> {
    content: &'a gguf_file::Content,
    file: File,
}

impl<'a> GgufReader<'a> {
    /// 以已讀取的 GGUF content 與檔案 handle 建立讀取器。
    pub fn new(content: &'a gguf_file::Content, file: File) -> Self {
        Self { content, file }
    }

    /// 讀出量化張量。
    pub fn quantized(&mut self, name: &str) -> Result<QTensor> {
        self.content
            .tensor(&mut self.file, name, &Device::Cpu)
            .map_err(inference)
    }

    /// 讀出量化張量並包成 [`QMatMul`]。
    pub fn qmatmul(&mut self, name: &str) -> Result<QMatMul> {
        QMatMul::from_qtensor(self.quantized(name)?).map_err(inference)
    }

    /// 讀出並還原成 fp32。
    pub fn f32(&mut self, name: &str) -> Result<Tensor> {
        let device = Device::Cpu;
        self.quantized(name)?.dequantize(&device).map_err(inference)
    }

    /// 讀出一條量化 linear。
    pub fn linear(&mut self, weight: &str, bias: &str) -> Result<QuantLinear> {
        let weight = self.quantized(weight)?;
        let bias = self.f32(bias)?;
        QuantLinear::from_weight(weight, bias)
    }
}

/// 讀 GGUF metadata 裡的量化等級。
pub fn read_quant(content: &gguf_file::Content, path: &Path) -> Result<QuantDtype> {
    content
        .metadata
        .get(METADATA_QUANT)
        .and_then(|value| match value {
            gguf_file::Value::String(value) => value.parse().ok(),
            _ => None,
        })
        .ok_or_else(|| {
            ModelError::Candle(format!(
                "{} 的 metadata 沒有 {METADATA_QUANT}",
                path.display()
            ))
        })
}

/// 檔案是不是 GGUF。
pub fn is_gguf(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quant_names_roundtrip() {
        for quant in QuantDtype::all() {
            assert_eq!(quant.as_str().parse::<QuantDtype>(), Ok(quant));
            assert!(quant.bits_per_weight() > 4.0);
        }
        assert!(QuantDtype::Q8_0.bits_per_weight() > QuantDtype::Q4K.bits_per_weight());
        assert!("q3k".parse::<QuantDtype>().is_err());
    }
}
