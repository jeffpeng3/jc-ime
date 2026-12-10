//! GGUF 量化權重的推論。
//!
//! 矩陣乘法的權重存成 ggml 的量化區塊（`Q8_0`／`Q5K`／`Q4K`），載入後直接
//! 以量化形式算，不還原成 fp32。LayerNorm、bias、位置嵌入與 scalar head 的
//! 張量本來就是 fp32，加起來不到 1 MB。
//!
//! 匯出在 `ht-modelgen`（`candle-quant export`）；這裡只讀 GGUF。

use std::fs::File;
use std::path::Path;

use candle_core::quantized::gguf_file;
use candle_core::Device;
use candle_nn::{Embedding, Linear};

use ht_infer::candle::inference;
use ht_infer::candle::quant::{read_quant, GgufReader, QuantEmbedding, QuantLinear};
use ht_infer::{ModelError, Result};

use super::{position_ids, score_packed_with, CandleConfig, Encoder, Layer};
use crate::layout::PackedBatch;
use crate::manifest::ModelSpec;

pub use ht_infer::candle::quant::{is_gguf, QuantDtype, DEFAULT_QUANT_FILE};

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
        let positions = position_ids(spec).map_err(ModelError::Format)?;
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
    let token_embedding = QuantEmbedding::new(reader.quantized("token_embedding.weight")?, d);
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
