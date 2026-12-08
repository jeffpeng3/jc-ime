//! 共用推論層的錯誤型別。
//!
//! 模型缺席不是錯誤，由呼叫端表示。這裡只涵蓋 I/O、格式解析與推論失敗。

/// 共用推論層的錯誤。
#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    /// 讀寫檔案失敗。
    #[error("I/O 失敗：{0}")]
    Io(#[from] std::io::Error),
    /// 設定或格式違反契約。
    #[error("格式錯誤：{0}")]
    Format(String),
    /// 內容解析失敗。
    #[error("解析錯誤：{0}")]
    Parse(String),
    /// 推論輸入或輸出違反契約
    /// （候選數過多、分數長度不符、分數不是有限值）。
    #[error("推論失敗：{0}")]
    Inference(String),
    /// candle 推論失敗。
    #[error("candle 推論失敗：{0}")]
    Candle(String),
    /// 呼叫端已作廢這次推論（合作的 epoch 檢查）；不是失敗，是提前結束。
    #[error("推論已取消")]
    Cancelled,
}

impl ModelError {
    /// 建立格式錯誤。
    pub fn format(msg: impl Into<String>) -> Self {
        Self::Format(msg.into())
    }

    /// 建立解析錯誤。
    pub fn parse(msg: impl Into<String>) -> Self {
        Self::Parse(msg.into())
    }
}

/// 共用推論層的結果別名。
pub type Result<T> = std::result::Result<T, ModelError>;
