//! GGUF 量化：匯出與推論。
//!
//! 這裡只處理權重格式，不動 forward：矩陣乘法的權重存成 ggml 的量化區塊
//! （`Q8_0`／`Q5K`／`Q4K`），載入後直接以量化形式算，不還原成 fp32。張量
//! 名稱沿用 safetensors 的名字，所以同一個 encoder 可以吃兩種權重。
//!
//! 量化等級與每個權重的實際位元數：
//!
//! | 等級 | ggml 型別 | 每 32 個權重 | 位元／權重 |
//! |---|---|---:|---:|
//! | `q8_0` | `Q8_0` | 34 B | 8.5 |
//! | `q5k` | `Q5K` | 176 B／256 個 | 5.5 |
//! | `q4k` | `Q4K` | 144 B／256 個 | 4.5 |
//!
//! 只量化矩陣乘法的權重（詞嵌入與四條 linear）；LayerNorm、bias、位置嵌入
//! 與 scalar head 保持 fp32，這些加起來不到 1 MB，量化只會白掉精度。
//!
//! 檔案放 `models/quant/candle/<model>/<dtype>/model.gguf`，原始
//! safetensors 不動。

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use candle_core::quantized::{gguf_file, GgmlDType, QTensor};
use candle_core::Device;
use candle_nn::{Embedding, Linear};

use jc_infer::candle::quant::{read_quant, GgufReader, QuantEmbedding, QuantLinear};
use jc_infer::candle::inference;
use jc_infer::{ModelError, Result};

use super::{position_ids, score_packed_with, CandleConfig, Encoder, Layer};
use crate::layout::PackedBatch;
use crate::manifest::ModelSpec;

pub use jc_infer::candle::quant::{
    is_gguf, ExportEntry, ExportReport, QuantDtype, DEFAULT_QUANT_FILE,
};
/// ggml 量化區塊的張量命名空間；寫進 GGUF metadata 供事後辨識。
const METADATA_QUANT: &str = "jc.quant";
/// GGUF metadata 的架構名稱。
const METADATA_ARCH: &str = "jc.encoder";

/// 詞嵌入要不要用不同的等級；`None` 代表跟其他權重一樣。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddingDtype {
    /// 不量化，留 fp32。
    F32,
    /// 用指定等級。
    Quant(QuantDtype),
}

/// 要量化的張量：四條 linear 與詞嵌入。
fn is_quantized(name: &str) -> bool {
    matches!(
        name,
        "token_embedding.weight"
            | "encoder.layers.0.self_attn.in_proj_weight"
            | "encoder.layers.0.self_attn.out_proj.weight"
            | "encoder.layers.0.linear1.weight"
            | "encoder.layers.0.linear2.weight"
    ) || (name.starts_with("encoder.layers.")
        && (name.ends_with(".self_attn.in_proj_weight")
            || name.ends_with(".self_attn.out_proj.weight")
            || name.ends_with(".linear1.weight")
            || name.ends_with(".linear2.weight")))
}

/// 模型裡所有張量名稱，順序固定。
fn tensor_names(config: &CandleConfig) -> Vec<String> {
    let mut names = vec![
        "token_embedding.weight".to_string(),
        "position_embedding.weight".to_string(),
        "embedding_norm.weight".to_string(),
        "embedding_norm.bias".to_string(),
        "encoder.norm.weight".to_string(),
        "encoder.norm.bias".to_string(),
        "score_head.weight".to_string(),
        "score_head.bias".to_string(),
    ];
    for index in 0..config.num_layers {
        let prefix = format!("encoder.layers.{index}");
        for suffix in [
            "self_attn.in_proj_weight",
            "self_attn.in_proj_bias",
            "self_attn.out_proj.weight",
            "self_attn.out_proj.bias",
            "linear1.weight",
            "linear1.bias",
            "linear2.weight",
            "linear2.bias",
            "norm1.weight",
            "norm1.bias",
            "norm2.weight",
            "norm2.bias",
        ] {
            names.push(format!("{prefix}.{suffix}"));
        }
    }
    names
}

/// 把 fp32 safetensors 轉成指定等級的 GGUF。
///
/// 原始檔只讀；輸出的父目錄不存在時自動建立。回傳每個張量實際使用的格式
/// 與位元組數，方便報告直接引用，不必再猜。
pub fn export_gguf(
    input: &Path,
    output: &Path,
    quant: QuantDtype,
    spec: &ModelSpec,
) -> Result<ExportReport> {
    export_with_embedding(input, output, quant, None, &CandleConfig::for_spec(spec))
}

/// 與 [`export_gguf`] 相同，但詞嵌入可以另外指定精度。
pub fn export_gguf_with_embedding(
    input: &Path,
    output: &Path,
    quant: QuantDtype,
    embedding: EmbeddingDtype,
    spec: &ModelSpec,
) -> Result<ExportReport> {
    export_with_embedding(
        input,
        output,
        quant,
        Some(embedding),
        &CandleConfig::for_spec(spec),
    )
}

fn export_with_embedding(
    input: &Path,
    output: &Path,
    quant: QuantDtype,
    embedding: Option<EmbeddingDtype>,
    config: &CandleConfig,
) -> Result<ExportReport> {
    let device = Device::Cpu;
    let tensors = candle_core::safetensors::load(input, &device).map_err(inference)?;
    let mut entries = Vec::new();
    let mut quantized = Vec::new();
    for name in tensor_names(config) {
        let tensor = tensors
            .get(&name)
            .ok_or_else(|| ModelError::Candle(format!("{} 缺少張量 {name}", input.display())))?;
        let target = if name == "token_embedding.weight" {
            match embedding {
                None => quant.ggml(),
                Some(EmbeddingDtype::F32) => GgmlDType::F32,
                Some(EmbeddingDtype::Quant(dtype)) => dtype.ggml(),
            }
        } else if is_quantized(&name) {
            quant.ggml()
        } else {
            GgmlDType::F32
        };
        let qtensor = QTensor::quantize(tensor, target).map_err(inference)?;
        entries.push(ExportEntry {
            name: name.clone(),
            dtype: format!("{:?}", qtensor.dtype()),
            params: tensor.elem_count(),
            bytes: qtensor.storage_size_in_bytes(),
        });
        quantized.push((name, qtensor));
    }
    let metadata = [
        (
            "general.architecture",
            gguf_file::Value::String(METADATA_ARCH.into()),
        ),
        (
            "general.name",
            gguf_file::Value::String(
                output
                    .parent()
                    .and_then(Path::file_name)
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "jc-encoder".into()),
            ),
        ),
        (
            METADATA_QUANT,
            gguf_file::Value::String(quant.as_str().into()),
        ),
        (
            "jc.source",
            gguf_file::Value::String(input.display().to_string()),
        ),
    ];
    let metadata: Vec<(&str, &gguf_file::Value)> =
        metadata.iter().map(|(key, value)| (*key, value)).collect();
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = File::create(output)?;
    let mut writer = BufWriter::new(file);
    let borrowed: Vec<(&str, &QTensor)> = quantized
        .iter()
        .map(|(name, tensor)| (name.as_str(), tensor))
        .collect();
    gguf_file::write(&mut writer, &metadata, &borrowed).map_err(inference)?;
    let file_bytes = std::fs::metadata(output)?.len();
    Ok(ExportReport {
        path: output.to_path_buf(),
        quant,
        file_bytes,
        entries,
    })
}

/// 載入 GGUF 量化權重的 candle reranker。
pub struct QuantReranker {
    config: CandleConfig,
    device: Device,
    encoder: Encoder<QuantLinear>,
    positions: Vec<u32>,
    quant: QuantDtype,
}

impl QuantReranker {
    /// 從 GGUF 載入權重。
    ///
    /// 每條 linear 沿輸出維度切成目前執行緒數那麼多塊，平行算；切點在列
    /// 邊界，量化區塊以列為單位，切開不影響數值。
    pub fn load(weights: &Path, spec: &ModelSpec) -> Result<Self> {
        let config = CandleConfig::for_spec(spec);
        let positions = position_ids(spec).map_err(ModelError::Manifest)?;
        let device = Device::Cpu;
        let mut file = File::open(weights)?;
        let content = gguf_file::Content::read(&mut file).map_err(inference)?;
        let quant = read_quant(&content, weights)?;
        let mut reader = GgufReader::new(&content, file);
        let encoder = load_encoder(&mut reader, &config)?;
        let score_head = Linear::new(
            reader.f32("score_head.weight")?,
            Some(reader.f32("score_head.bias")?),
        );
        Ok(Self {
            config,
            device,
            encoder: with_head(encoder, score_head),
            positions,
            quant,
        })
    }

    /// 架構參數。
    pub fn config(&self) -> &CandleConfig {
        &self.config
    }

    /// 量化等級。
    pub fn quant(&self) -> QuantDtype {
        self.quant
    }

    /// 與 fp32 版相同的打分路徑。
    pub fn score_packed(&self, batch: &PackedBatch) -> Result<Vec<f32>> {
        score_packed_with(&self.encoder, &self.positions, &self.device, batch)
    }
}

/// 從 GGUF 讀出 encoder 的全部權重；分類頭由呼叫端接上。
fn load_encoder(reader: &mut GgufReader, config: &CandleConfig) -> Result<Encoder<QuantLinear>> {
    let d = config.d_model;
    let token_embedding =
        QuantEmbedding::new(reader.quantized("token_embedding.weight")?, d);
    let position_embedding = Embedding::new(reader.f32("position_embedding.weight")?, d);
    let mut layers = Vec::with_capacity(config.num_layers);
    for index in 0..config.num_layers {
        let prefix = format!("encoder.layers.{index}");
        layers.push(Layer::new(
            reader.linear(
                &format!("{prefix}.self_attn.in_proj_weight"),
                &format!("{prefix}.self_attn.in_proj_bias"),
            )?,
            reader.linear(
                &format!("{prefix}.self_attn.out_proj.weight"),
                &format!("{prefix}.self_attn.out_proj.bias"),
            )?,
            reader.linear(
                &format!("{prefix}.linear1.weight"),
                &format!("{prefix}.linear1.bias"),
            )?,
            reader.linear(
                &format!("{prefix}.linear2.weight"),
                &format!("{prefix}.linear2.bias"),
            )?,
            (
                reader.f32(&format!("{prefix}.norm1.weight"))?,
                reader.f32(&format!("{prefix}.norm1.bias"))?,
            ),
            (
                reader.f32(&format!("{prefix}.norm2.weight"))?,
                reader.f32(&format!("{prefix}.norm2.bias"))?,
            ),
        ));
    }
    Ok(Encoder::new(
        *config,
        Box::new(token_embedding),
        position_embedding,
        (
            reader.f32("embedding_norm.weight")?,
            reader.f32("embedding_norm.bias")?,
        ),
        layers,
        (
            reader.f32("encoder.norm.weight")?,
            reader.f32("encoder.norm.bias")?,
        ),
        None,
    ))
}

/// 把 scalar head 接到 encoder 上；reranker 的 forward 會用到。
fn with_head(mut encoder: Encoder<QuantLinear>, head: Linear) -> Encoder<QuantLinear> {
    encoder.score_head = Some(head);
    encoder
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::candle::{position_ids, CandleReranker};
    use crate::layout::PackedBatch;

    fn reference_batch() -> PackedBatch {
        let seq = 124;
        let mut ids = vec![0i64; seq];
        let mut mask = vec![0i64; seq];
        ids[0] = 2;
        mask[0] = 1;
        for (offset, id) in (100..130).enumerate() {
            ids[31 + offset] = id;
            mask[31 + offset] = 1;
        }
        ids[61] = 3;
        mask[61] = 1;
        ids[62] = 500;
        mask[62] = 1;
        ids[63] = 3;
        mask[63] = 1;
        for (offset, id) in (200..230).enumerate() {
            ids[64 + offset] = id;
            mask[64 + offset] = 1;
        }
        PackedBatch {
            ids,
            mask,
            seq,
            rows: 1,
        }
    }

    #[test]
    fn only_matmul_weights_are_quantized() {
        assert!(is_quantized("token_embedding.weight"));
        assert!(is_quantized("encoder.layers.3.linear1.weight"));
        assert!(!is_quantized("encoder.layers.3.linear1.bias"));
        assert!(!is_quantized("encoder.layers.3.norm1.weight"));
        assert!(!is_quantized("score_head.weight"));
    }

    /// 三種量化等級都要能載入並跑 forward，且 logits 與 fp32 差距有限。
    #[test]
    fn quantized_levels_stay_close_to_fp32() {
        // reranker-extra 的 fp32 權重不是出貨資料；CI 的資料包沒有它，直接跳過。
        let Some(weights) = jc_testdata::path("models/reranker-extra/model.safetensors") else {
            return;
        };
        let spec = ModelSpec::default();
        let fp32 = CandleReranker::load(&weights, &spec).unwrap();
        let want = fp32.score_packed(&reference_batch()).unwrap()[0];
        assert_eq!(position_ids(&spec).unwrap().len(), 124);
        let dir = std::env::temp_dir().join(format!("jc-quant-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // 門檻依實測差距訂：Q8_0 0.0127、Q5K 0.0228、Q4K 0.1036。
        let tolerance = [
            (QuantDtype::Q8_0, 2e-2),
            (QuantDtype::Q5K, 5e-2),
            (QuantDtype::Q4K, 1.5e-1),
        ];
        for (quant, limit) in tolerance {
            let path = dir.join(format!("{quant}.gguf"));
            let report = export_gguf(&weights, &path, quant, &spec).unwrap();
            assert!(report.file_bytes > 0);
            let model = QuantReranker::load(&path, &spec).unwrap();
            assert_eq!(model.quant(), quant);
            let got = model.score_packed(&reference_batch()).unwrap()[0];
            assert!(
                (got - want).abs() < limit,
                "{quant}: {got} vs fp32 {want}，差 {}",
                (got - want).abs()
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
