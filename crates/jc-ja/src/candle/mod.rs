//! candle 推論：日文 reranker、注音選字與 Jinen。
//!
//! 同一個 checkpoint、同一組 token id、同一份部署佈局，只把 forward 換成
//! candle。模型是 pre-LN transformer encoder：
//!
//! ```text
//! <bos> left(60) <eos> candidate <eos> right(60)
//!  0     1..60    61      62       63     64..123
//! ```
//!
//! 絕對位置照訓練 checkpoint 的 right-anchored 佈局：最近的左文 token 用
//! 位置 120，候選用 122，右文用 124..183。序列長度 124，池化 slot 62。
//! 這些數字都從 [`ModelSpec`] 推導，不是寫死的常數；換模型時只要
//! `seq_len = 2 * context_tokens + 4` 且 `candidate_slot = context_tokens + 2`
//! 就成立，否則載入時就報錯。
//!
//! 同一個 encoder 只服務 reranker 的部署佈局；位置改成 `arange(seq)` 的
//! 標點 forward 已於 2026-11-20 移除。
//!
//! 權重只有量化 GGUF：`model.gguf`，或 `JC_RERANK_WEIGHTS` 指定的檔案。
//! 模型檔不進 git；找不到時回 [`ModelError::Candle`]，呼叫端退回統計排序。
//!
//! 量化權重是唯一推論格式：[`QuantReranker`] 從 GGUF 讀 ggml 量化區塊，載入
//! 後不還原成 fp32。檔案放 `models/quant/candle/<model>/<dtype>/model.gguf`；
//! fp32 safetensors 只在建置期轉檔（`jc-modelgen`）使用。

use std::path::{Path, PathBuf};

use candle_core::{DType, Device, Module, Tensor, D};
use candle_nn::{ops::layer_norm, ops::softmax, Embedding, Linear};

use jc_infer::candle::{inference, LinearOp, Lookup};
use jc_infer::{ModelError, Result};

use crate::layout::PackedBatch;
use crate::manifest::ModelSpec;

pub mod jinen;
pub mod quant;

pub use quant::{is_gguf, QuantDtype, QuantReranker, DEFAULT_QUANT_FILE};
/// 覆寫 reranker 權重路徑的環境變數。
pub const WEIGHTS_ENV: &str = "JC_RERANK_WEIGHTS";
/// LayerNorm 的 epsilon，與 PyTorch `nn.LayerNorm` 預設值一致。
const LAYER_NORM_EPS: f32 = 1e-5;
/// 位置嵌入的列數；訓練設定 `max_positions = 512`。
const MAX_POSITIONS: usize = 512;
/// 被遮罩的 attention key 加上這個負值；`exp` 後為 0，避免 `-inf` 產生 NaN。
const MASK_PENALTY: f32 = -1e9;

/// 架構參數；與 `oc_training.model.reranker.RerankerConfig` 對應。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CandleConfig {
    /// 詞表大小。
    pub vocab_size: usize,
    /// 隱藏層寬度。
    pub d_model: usize,
    /// encoder 層數。
    pub num_layers: usize,
    /// attention head 數。
    pub num_heads: usize,
    /// FFN 寬度。
    pub ffn_dim: usize,
    /// 池化 slot，等於 `candidate_slot`。
    pub pool_slot: usize,
    /// 位置嵌入的列數；兩個模型都是 512。
    pub max_positions: usize,
}

impl CandleConfig {
    /// reranker-extra 的架構：D512、8 層、8 heads、FFN 1024。
    pub fn for_spec(spec: &ModelSpec) -> Self {
        Self {
            vocab_size: 32768,
            d_model: 512,
            num_layers: 8,
            num_heads: 8,
            ffn_dim: 1024,
            pool_slot: spec.candidate_slot(),
            max_positions: MAX_POSITIONS,
        }
    }

    fn head_dim(&self) -> std::result::Result<usize, String> {
        if !self.d_model.is_multiple_of(self.num_heads) {
            return Err(format!(
                "d_model {} 不能被 num_heads {} 整除",
                self.d_model, self.num_heads
            ));
        }
        Ok(self.d_model / self.num_heads)
    }
}

/// 部署佈局的絕對位置表。
///
/// `[0, 61..=120, 121, 122, 123, 124..=183]`，長度
/// `2 * context_tokens + 4`。與 `oc_training.eval.deploy.DeploymentLayout`
/// 的 `position_ids()` 相同。
pub fn position_ids(spec: &ModelSpec) -> std::result::Result<Vec<u32>, String> {
    let seq = spec.seq_len();
    let slot = spec.candidate_slot();
    let context = spec.context_tokens();
    if seq != 2 * context + 4 || slot != context + 2 {
        return Err(format!(
            "candle 只支援 right-anchored 佈局：seq_len 應為 {}、candidate_slot 應為 {}，\
             實際為 {seq}／{slot}",
            2 * context + 4,
            context + 2
        ));
    }
    // 訓練 checkpoint 的候選位置；部署時縮短序列但不移動絕對位置。
    let candidate = slot + context;
    let mut positions = Vec::with_capacity(seq);
    positions.push(0u32);
    for position in (candidate - context - 1)..(candidate - 1) {
        positions.push(position as u32);
    }
    for position in (candidate - 1)..=(candidate + 1) {
        positions.push(position as u32);
    }
    for position in (candidate + 2)..(candidate + 2 + context) {
        positions.push(position as u32);
    }
    debug_assert_eq!(positions.len(), seq);
    Ok(positions)
}

/// model 目錄裡實際要載入的量化權重路徑。
///
/// 依序看 [`WEIGHTS_ENV`]、`model.gguf`；都不存在時回 `None`。推論只讀
/// 量化權重，safetensors 只在建置期轉檔（`jc-modelgen`）使用。
pub fn weights_path(dir: &Path) -> Option<PathBuf> {
    weights_path_with_env(dir, WEIGHTS_ENV)
}

fn weights_path_with_env(dir: &Path, env: &str) -> Option<PathBuf> {
    if let Some(value) = std::env::var_os(env) {
        let path = PathBuf::from(value);
        if path.is_file() {
            return Some(path);
        }
    }
    let default = dir.join(DEFAULT_QUANT_FILE);
    default.is_file().then_some(default)
}

struct Layer<L> {
    attn_in: L,
    attn_out: L,
    linear1: L,
    linear2: L,
    norm1_weight: Tensor,
    norm1_bias: Tensor,
    norm2_weight: Tensor,
    norm2_bias: Tensor,
}

impl<L: LinearOp> Layer<L> {
    fn new(
        attn_in: L,
        attn_out: L,
        linear1: L,
        linear2: L,
        norm1: (Tensor, Tensor),
        norm2: (Tensor, Tensor),
    ) -> Self {
        Self {
            attn_in,
            attn_out,
            linear1,
            linear2,
            norm1_weight: norm1.0,
            norm1_bias: norm1.1,
            norm2_weight: norm2.0,
            norm2_bias: norm2.1,
        }
    }

    fn forward(
        &self,
        hidden: &Tensor,
        mask: Option<&Tensor>,
        config: &CandleConfig,
    ) -> Result<Tensor> {
        let attended = self.attention(hidden, mask, config)?;
        let hidden = (hidden + attended).map_err(inference)?;
        let normed = self.norm2(&hidden)?;
        let ffn = self.linear1.apply(&normed)?;
        let ffn = ffn.gelu_erf().map_err(inference)?;
        let ffn = self.linear2.apply(&ffn)?;
        (hidden + ffn).map_err(inference)
    }

    fn norm2(&self, hidden: &Tensor) -> Result<Tensor> {
        layer_norm(hidden, &self.norm2_weight, &self.norm2_bias, LAYER_NORM_EPS).map_err(inference)
    }

    fn attention(
        &self,
        hidden: &Tensor,
        mask: Option<&Tensor>,
        config: &CandleConfig,
    ) -> Result<Tensor> {
        let (batch, seq, _) = hidden.dims3().map_err(inference)?;
        let head_dim = config.head_dim().map_err(ModelError::Format)?;
        let normed = layer_norm(hidden, &self.norm1_weight, &self.norm1_bias, LAYER_NORM_EPS)
            .map_err(inference)?;
        let projected = self.attn_in.apply(&normed)?;
        let parts = projected.chunk(3, D::Minus1).map_err(inference)?;
        let shape = (batch, seq, config.num_heads, head_dim);
        let query = parts[0]
            .reshape(shape)
            .and_then(|t| t.transpose(1, 2))
            .and_then(|t| t.contiguous())
            .map_err(inference)?;
        let key = parts[1]
            .reshape(shape)
            .and_then(|t| t.transpose(1, 2))
            .and_then(|t| t.contiguous())
            .map_err(inference)?;
        let value = parts[2]
            .reshape(shape)
            .and_then(|t| t.transpose(1, 2))
            .and_then(|t| t.contiguous())
            .map_err(inference)?;
        let scale = 1.0 / (head_dim as f64).sqrt();
        let scores = query
            .matmul(&key.transpose(2, 3).map_err(inference)?)
            .and_then(|t| t.affine(scale, 0.0))
            .map_err(inference)?;
        let scores = match mask {
            Some(mask) => scores.broadcast_add(mask).map_err(inference)?,
            None => scores,
        };
        let scores = softmax(&scores, D::Minus1).map_err(inference)?;
        let context = scores
            .matmul(&value)
            .and_then(|t| t.transpose(1, 2))
            .and_then(|t| t.contiguous())
            .and_then(|t| t.reshape((batch, seq, config.d_model)))
            .map_err(inference)?;
        self.attn_out.apply(&context)
    }
}

/// 不含量化細節的 encoder；權重來源由 `L` 決定。
struct Encoder<L> {
    config: CandleConfig,
    token_embedding: Box<dyn Lookup>,
    position_embedding: Embedding,
    embedding_norm_weight: Tensor,
    embedding_norm_bias: Tensor,
    layers: Vec<Layer<L>>,
    final_norm_weight: Tensor,
    final_norm_bias: Tensor,
    score_head: Option<Linear>,
}

impl<L: LinearOp> Encoder<L> {
    fn new(
        config: CandleConfig,
        token_embedding: Box<dyn Lookup>,
        position_embedding: Embedding,
        embedding_norm: (Tensor, Tensor),
        layers: Vec<Layer<L>>,
        final_norm: (Tensor, Tensor),
        score_head: Option<Linear>,
    ) -> Self {
        Self {
            config,
            token_embedding,
            position_embedding,
            embedding_norm_weight: embedding_norm.0,
            embedding_norm_bias: embedding_norm.1,
            layers,
            final_norm_weight: final_norm.0,
            final_norm_bias: final_norm.1,
            score_head,
        }
    }

    /// encoder forward；`ids` 與 `positions` 同形，`mask` 是
    /// `(rows, 1, 1, width)` 的加成遮罩，`None` 代表全部可 attend。
    fn forward(&self, ids: &Tensor, positions: &Tensor, mask: Option<&Tensor>) -> Result<Tensor> {
        let tokens = self.token_embedding.lookup(ids)?;
        let (rows, width) = positions.dims2().map_err(inference)?;
        let positions = self
            .position_embedding
            .forward(&positions.reshape(rows * width).map_err(inference)?)
            .and_then(|t| t.reshape((rows, width, self.config.d_model)))
            .map_err(inference)?;
        let mut hidden = tokens.broadcast_add(&positions).map_err(inference)?;
        hidden = layer_norm(
            &hidden,
            &self.embedding_norm_weight,
            &self.embedding_norm_bias,
            LAYER_NORM_EPS,
        )
        .map_err(inference)?;
        for layer in &self.layers {
            hidden = layer.forward(&hidden, mask, &self.config)?;
        }
        let hidden = layer_norm(
            &hidden,
            &self.final_norm_weight,
            &self.final_norm_bias,
            LAYER_NORM_EPS,
        )
        .map_err(inference)?;
        Ok(hidden)
    }

    /// 候選分數；`pooled` 是 `(rows, d_model)`。
    fn score_head(&self, pooled: &Tensor) -> Result<Vec<f32>> {
        let head = self
            .score_head
            .as_ref()
            .ok_or_else(|| ModelError::Candle("encoder 沒有 scalar head".into()))?;
        Linear::forward(head, pooled)
            .and_then(|t| t.to_dtype(DType::F32))
            .and_then(|t| t.flatten_all())
            .and_then(|t| t.to_vec1::<f32>())
            .map_err(inference)
    }
}

/// reranker 的量化和式評分路徑；`positions` 是部署佈局的絕對位置表。
fn score_packed_with<L: LinearOp>(
    encoder: &Encoder<L>,
    positions_table: &[u32],
    device: &Device,
    batch: &PackedBatch,
) -> Result<Vec<f32>> {
    let config = &encoder.config;
    if batch.rows == 0 {
        return Ok(Vec::new());
    }
    if batch.seq != positions_table.len() {
        return Err(ModelError::Candle(format!(
            "序列長度 {} 與位置的 {} 不符",
            batch.seq,
            positions_table.len()
        )));
    }
    let rows = batch.rows;
    let mut kept: Vec<Vec<usize>> = Vec::with_capacity(rows);
    let mut pools = Vec::with_capacity(rows);
    for row in 0..rows {
        let base = row * batch.seq;
        let slots: Vec<usize> = (0..batch.seq)
            .filter(|&slot| batch.mask[base + slot] != 0)
            .collect();
        let pool = slots
            .iter()
            .position(|&slot| slot == config.pool_slot)
            .ok_or_else(|| {
                ModelError::Candle(format!(
                    "第 {row} 列的候選 slot {} 被遮罩",
                    config.pool_slot
                ))
            })?;
        pools.push(pool);
        kept.push(slots);
    }
    let width = kept.iter().map(Vec::len).max().unwrap_or(1);
    let mut ids = vec![0u32; rows * width];
    let mut positions = vec![0u32; rows * width];
    let mut mask = vec![MASK_PENALTY; rows * width];
    for (row, slots) in kept.iter().enumerate() {
        let base = row * width;
        for (index, &slot) in slots.iter().enumerate() {
            let id = batch.ids[row * batch.seq + slot];
            ids[base + index] = u32::try_from(id)
                .map_err(|_| ModelError::Candle(format!("token id {id} 不是合法的 u32")))?;
            positions[base + index] = positions_table[slot];
            mask[base + index] = 0.0;
        }
    }
    let ids = Tensor::from_vec(ids, (rows, width), device).map_err(inference)?;
    let positions = Tensor::from_vec(positions, (rows, width), device).map_err(inference)?;
    let mask = Tensor::from_vec(mask, (rows, 1, 1, width), device).map_err(inference)?;
    let hidden = encoder.forward(&ids, &positions, Some(&mask))?;
    let mut pooled = Vec::with_capacity(rows);
    for (row, &pool) in pools.iter().enumerate() {
        pooled.push(
            hidden
                .narrow(0, row, 1)
                .and_then(|t| t.narrow(1, pool, 1))
                .map_err(inference)?,
        );
    }
    let pooled = Tensor::cat(&pooled, 0).map_err(inference)?;
    encoder.score_head(&pooled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_layout_positions_are_right_anchored() {
        let positions = position_ids(&ModelSpec::default()).unwrap();
        assert_eq!(positions.len(), 124);
        assert_eq!(positions[0], 0);
        // 左文 60 格：61..=120，最後一格緊鄰分隔符。
        assert_eq!(positions[1], 61);
        assert_eq!(positions[60], 120);
        // 分隔、候選、分隔。
        assert_eq!(&positions[61..64], &[121, 122, 123]);
        // 右文 124..=183。
        assert_eq!(positions[64], 124);
        assert_eq!(positions[123], 183);
    }

    #[test]
    fn non_deployment_layout_is_rejected() {
        let spec = ModelSpec {
            seq_len: Some(120),
            ..Default::default()
        };
        let err = position_ids(&spec).unwrap_err();
        assert!(err.contains("124"), "{err}");
    }

    #[test]
    fn weights_path_only_accepts_quantized_files() {
        let dir = std::env::temp_dir().join(format!("jc-candle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(weights_path(&dir), None);
        // safetensors 不再被接受：推論只讀量化權重。
        std::fs::write(dir.join("model.safetensors"), b"x").unwrap();
        assert_eq!(weights_path(&dir), None);
        std::fs::write(dir.join(DEFAULT_QUANT_FILE), b"x").unwrap();
        assert_eq!(weights_path(&dir), Some(dir.join(DEFAULT_QUANT_FILE)));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
