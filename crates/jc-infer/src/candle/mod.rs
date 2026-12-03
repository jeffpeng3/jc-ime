//! 共用 candle primitive：linear／lookup 介面、張量 helper 與權重載入。
//!
//! 這裡不知道任何語言或模型角色；forward 與權重格式由各語言 crate 決定。

use std::path::Path;

use candle_core::{DType, Device, Module, Tensor};
use candle_nn::{Embedding, Linear, VarBuilder};
use rayon::prelude::*;

use crate::error::{ModelError, Result};

pub mod quant;

pub use quant::QuantDtype;

/// candle 後端的名稱。
pub const BACKEND_NAME: &str = "candle";

/// linear 層的最小介面。
///
/// fp32 的 [`Linear`] 與 [`quant::QuantLinear`] 都接到同一個 encoder；量化版
/// 的 forward 一樣輸出 fp32，差異只來自權重本身。
pub trait LinearOp: Send + Sync {
    fn apply(&self, x: &Tensor) -> Result<Tensor>;
}

impl LinearOp for Linear {
    fn apply(&self, x: &Tensor) -> Result<Tensor> {
        linear_chunked(x, self)
    }
}

/// 詞嵌入查表；量化版直接把 quantized 權重當查表用。
pub trait Lookup: Send + Sync {
    fn lookup(&self, ids: &Tensor) -> Result<Tensor>;
}

impl Lookup for Embedding {
    fn lookup(&self, ids: &Tensor) -> Result<Tensor> {
        Embedding::forward(self, ids).map_err(inference)
    }
}

/// 依輸出維度把 linear 切給 rayon 平行算。
///
/// candle 的 CPU gemm 是單執行緒，一次 forward 只有 batch 維度可平行，遠遠
/// 用不滿 20 個核心。把權重沿輸出維度切開後，每個 chunk 仍是同一個 gemm、
/// 每個元素仍是同一條 k 軸的和，所以數值與 [`Linear::forward`] 相同。
fn linear_chunked(x: &Tensor, layer: &Linear) -> Result<Tensor> {
    let Some(bias) = layer.bias() else {
        return Linear::forward(layer, x).map_err(inference);
    };
    let (out, _) = layer.weight().dims2().map_err(inference)?;
    let dims = x.dims().to_vec();
    let Some(&k) = dims.last() else {
        return Linear::forward(layer, x).map_err(inference);
    };
    let rows = x.elem_count() / k;
    // 每個 chunk 至少 64 個輸出，避免 gemm 太碎。
    let chunks = rayon::current_num_threads().min(out / 64).max(1);
    if chunks <= 1 {
        return Linear::forward(layer, x).map_err(inference);
    }
    let flat = x.reshape((rows, k)).map_err(inference)?;
    let weight = layer.weight();
    let parts: std::result::Result<Vec<Tensor>, candle_core::Error> = (0..chunks)
        .into_par_iter()
        .map(|index| {
            let start = index * out / chunks;
            let len = (index + 1) * out / chunks - start;
            let w = weight.narrow(0, start, len)?;
            let b = bias.narrow(0, start, len)?;
            flat.matmul(&w.t()?)?.broadcast_add(&b)
        })
        .collect();
    let parts = parts.map_err(inference)?;
    let mut out_dims = dims;
    if let Some(last) = out_dims.last_mut() {
        *last = out;
    }
    Tensor::cat(&parts, 1)
        .and_then(|t| t.reshape(out_dims))
        .map_err(inference)
}

/// 把 candle 錯誤轉成 [`ModelError::Candle`]。
pub fn inference(err: candle_core::Error) -> ModelError {
    ModelError::Candle(err.to_string())
}

/// 載入 safetensors 權重，回傳裝置與 [`VarBuilder`]。
///
/// 供注音選字模型使用：它與 encoder 共用同一份權重檔載入邏輯，但分類頭與
/// embedding 的綁定方式不同，所以只共用這一步。
pub fn load_weights(weights: &Path) -> Result<(Device, VarBuilder<'static>)> {
    // VarBuilder 內含 mmap 的 tensor 資料，與 `weights` 的 lifetime 無關；
    // 這裡延長成 'static 讓呼叫端能把 encoder 與分類頭一起載入。
    let device = Device::Cpu;
    // SAFETY: 權重檔在行程生命週期內不會被改寫；mmap 只讀取。
    let builder: VarBuilder<'static> = unsafe {
        VarBuilder::from_mmaped_safetensors(&[weights.to_path_buf()], DType::F32, &device)
    }
    .map_err(inference)?;
    Ok((device, builder))
}
