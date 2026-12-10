//! 共用 candle primitive：linear／lookup 介面與張量 helper。
//!
//! 這裡不知道任何語言或模型角色；forward 與權重格式由各語言 crate 決定。

use crate::error::ModelError;

pub mod quant;

pub use quant::QuantDtype;

/// candle 後端的名稱。
pub const BACKEND_NAME: &str = "candle";

/// linear 層的最小介面。
///
/// 量化版的 [`quant::QuantLinear`] 接到 encoder；forward 輸出 fp32，差異只
/// 來自權重本身。
pub trait LinearOp: Send + Sync {
    fn apply(&self, x: &candle_core::Tensor) -> crate::Result<candle_core::Tensor>;
}

/// 詞嵌入查表；量化版直接把 quantized 權重當查表用。
pub trait Lookup: Send + Sync {
    fn lookup(&self, ids: &candle_core::Tensor) -> crate::Result<candle_core::Tensor>;
}

/// 把 candle 錯誤轉成 [`ModelError::Candle`]。
pub fn inference(err: candle_core::Error) -> ModelError {
    ModelError::Candle(err.to_string())
}
