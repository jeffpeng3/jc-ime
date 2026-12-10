//! 日文 reranker 的權重轉檔：fp32 safetensors → GGUF。
//!
//! 張量名稱沿用 safetensors 的名字，推論端（`ht_ja::candle::QuantReranker`）
//! 直接以同一組名稱讀 GGUF。只量化矩陣乘法的權重（詞嵌入與四條 linear）；
//! LayerNorm、bias、位置嵌入與 scalar head 保持 fp32，這些加起來不到 1 MB，
//! 量化只會白掉精度。
//!
//! 輸出慣例：`models/quant/candle/<model>/<dtype>/model.gguf`，原始
//! safetensors 只讀不動。
//!
//! metadata 只放與環境無關的資訊：`general.name` 是固定的 `ja-rerank`，
//! `ht.source` 只寫輸入檔名。寫絕對路徑或輸出目錄名會讓同一份輸入在不同
//! 機器、不同目錄算出不同 SHA-256，產物就不可重現（見 crate 文件）。

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use candle_core::quantized::{gguf_file, GgmlDType, QTensor};
use candle_core::Device;

use crate::source_label;
use ht_infer::candle::inference;
use ht_infer::candle::quant::{ExportEntry, ExportReport, QuantDtype, METADATA_QUANT};
use ht_infer::{ModelError, Result};
use ht_ja::candle::CandleConfig;
use ht_ja::manifest::ModelSpec;

/// GGUF metadata 的架構名稱。
const METADATA_ARCH: &str = "ht.encoder";

/// `general.name` 的固定值；不取輸出目錄名，否則同一個輸入換目錄就換一個檔。
const GENERAL_NAME: &str = "ja-rerank";

/// GGUF metadata；只放與環境無關的資訊（見 crate 文件的「產物必須可重現」）。
fn gguf_metadata(input: &Path, quant: QuantDtype) -> [(&'static str, gguf_file::Value); 4] {
    [
        (
            "general.architecture",
            gguf_file::Value::String(METADATA_ARCH.into()),
        ),
        (
            "general.name",
            gguf_file::Value::String(GENERAL_NAME.into()),
        ),
        (
            METADATA_QUANT,
            gguf_file::Value::String(quant.as_str().into()),
        ),
        ("ht.source", gguf_file::Value::String(source_label(input))),
    ]
}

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
    let metadata = gguf_metadata(input, quant);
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

#[cfg(test)]
mod tests {
    use super::*;
    use ht_ja::candle::{position_ids, QuantReranker};
    use ht_ja::layout::PackedBatch;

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

    /// 小型合成權重：只驗證 metadata 與位元組，不參與數值測試。
    fn write_tiny_safetensors(path: &Path, config: &CandleConfig) {
        let mut tensors = std::collections::HashMap::new();
        for (index, name) in tensor_names(config).into_iter().enumerate() {
            let values: Vec<f32> = (0..32).map(|i| (index * 32 + i) as f32 * 0.01).collect();
            let tensor = candle_core::Tensor::from_vec(values, 32, &Device::Cpu).unwrap();
            tensors.insert(name, tensor);
        }
        candle_core::safetensors::save(&tensors, path).unwrap();
    }

    fn metadata_string(content: &gguf_file::Content, key: &str) -> String {
        match content.metadata.get(key) {
            Some(gguf_file::Value::String(value)) => value.clone(),
            other => panic!("metadata {key} 不是字串：{other:?}"),
        }
    }

    /// 同一個輸入不論輸出到哪個目錄，產物都要逐位元組相同。
    ///
    /// metadata 寫進絕對路徑或輸出目錄名時，這裡會紅：位元組不同，而且
    /// `ht.source` 會是暫存目錄裡的路徑、`general.name` 會是輸出目錄名。
    #[test]
    fn output_is_identical_across_output_directories() {
        let config = CandleConfig {
            vocab_size: 32,
            d_model: 32,
            num_layers: 1,
            num_heads: 2,
            ffn_dim: 32,
            pool_slot: 1,
            max_positions: 4,
        };
        let root = std::env::temp_dir().join(format!("ht-ja-repro-{}", std::process::id()));
        let input_dir = root.join("src/nested");
        std::fs::create_dir_all(&input_dir).unwrap();
        let input = input_dir.join("model.safetensors");
        write_tiny_safetensors(&input, &config);

        let mut bytes = Vec::new();
        for target in ["a/q8_0", "b/other-name", "c"] {
            let output = root.join(target).join("model.gguf");
            export_with_embedding(&input, &output, QuantDtype::Q8_0, None, &config).unwrap();
            bytes.push(std::fs::read(&output).unwrap());
        }
        assert_eq!(bytes[0], bytes[1], "輸出目錄不同，產物就不同");
        assert_eq!(bytes[0], bytes[2], "第三個輸出目錄的產物不同");

        let mut reader = std::io::BufReader::new(File::open(root.join("c/model.gguf")).unwrap());
        let content = gguf_file::Content::read(&mut reader).unwrap();
        assert_eq!(metadata_string(&content, "general.name"), "ja-rerank");
        let source = metadata_string(&content, "ht.source");
        assert_eq!(source, "model.safetensors");
        assert!(!source.contains(['/', '\\']), "來源含路徑：{source}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn only_matmul_weights_are_quantized() {
        assert!(is_quantized("token_embedding.weight"));
        assert!(is_quantized("encoder.layers.3.linear1.weight"));
        assert!(!is_quantized("encoder.layers.3.linear1.bias"));
        assert!(!is_quantized("encoder.layers.3.norm1.weight"));
        assert!(!is_quantized("score_head.weight"));
    }

    /// 固定輸入的 logits 必須與 ONNX fp32 一致；期望值由
    /// `reranker-extra/model.onnx` 在相同 id／mask 上跑出來。
    #[test]
    fn quantized_matches_the_onnx_fp32_reference() {
        // reranker-extra 的 fp32 權重是轉檔來源，不隨資料包散布；缺席時跳過。
        let Some(weights) = ht_testdata::path("models/reranker-extra/model.safetensors") else {
            return;
        };
        let spec = ModelSpec::default();
        let dir = std::env::temp_dir().join(format!("ht-ja-ref-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("model.gguf");
        export_gguf(&weights, &path, QuantDtype::Q8_0, &spec).unwrap();
        let model = QuantReranker::load(&path, &spec).unwrap();
        assert_eq!(model.config().vocab_size, 32768);
        assert_eq!(model.config().d_model, 512);
        assert_eq!(model.config().num_layers, 8);
        let scores = model.score_packed(&reference_batch()).unwrap();
        assert_eq!(scores.len(), 1);
        // ORT fp32 的期望值；Q8_0 的實測差 0.0127。
        let want = -0.802_918_6_f32;
        let diff = (scores[0] - want).abs();
        assert!(
            diff < 2e-2,
            "candle {} vs ONNX {want}，誤差 {diff}",
            scores[0]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 三種量化等級都要能載入並跑 forward，且 logits 與 fp32 差距有限。
    #[test]
    fn quantized_levels_stay_close_to_fp32() {
        // reranker-extra 的 fp32 權重是轉檔來源，不隨資料包散布；缺席時跳過。
        let Some(weights) = ht_testdata::path("models/reranker-extra/model.safetensors") else {
            return;
        };
        let spec = ModelSpec::default();
        // fp32 runtime 已退役；這裡凍結退役前 candle fp32 forward 的輸出
        // （candle fp32 與 ONNX 的差 < 1e-3）。
        let want = -0.802_918_4_f32;
        assert_eq!(position_ids(&spec).unwrap().len(), 124);
        let dir = std::env::temp_dir().join(format!("ht-quant-{}", std::process::id()));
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
