//! 注音選字模型的權重轉檔：ONNX → fp32 safetensors → GGUF。
//!
//! 權重來源只有 ONNX。上游 `Funmula/0c-sequence-d512` 沒有 safetensors，
//! 因此 [`convert_onnx`] 直接讀 ONNX initializer 轉成 fp32 safetensors；
//! [`export_gguf`] 再把它轉成 Q8_0 等量化等級。兩者都只做格式轉換，不動數值，
//! 張量順序與 ONNX 節點一一對應。
//!
//! 推論只讀 [`export_gguf`] 的輸出；safetensors 只是轉檔的中繼格式。
//!
//! metadata 只放與環境無關的資訊：`general.name` 是固定的 `zh-select`，
//! `jc.source` 只寫輸入檔名。寫絕對路徑或輸出目錄名會讓同一份輸入在不同
//! 機器、不同目錄算出不同 SHA-256，產物就不可重現（見 crate 文件）。

use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};

use candle_core::quantized::{gguf_file, GgmlDType, QTensor};
use candle_core::{Device, Tensor};

use crate::source_label;
use jc_infer::candle::quant::{ExportEntry, ExportReport, QuantDtype, METADATA_QUANT};
use jc_infer::{ModelError, Result};
use jc_zh::ZhConfig;

/// GGUF metadata 的架構名稱。
const METADATA_ARCH: &str = "jc.zh-select";

/// `general.name` 的固定值；不取輸出目錄名，否則同一個輸入換目錄就換一個檔。
const GENERAL_NAME: &str = "zh-select";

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
        ("jc.source", gguf_file::Value::String(source_label(input))),
    ]
}

/// 每層的 ONNX initializer 名稱，順序是 `q, k, v, out, gate+up, down`。
///
/// 名稱是 ONNX 匯出器產生的 `val_N`，沒有語意；形狀在轉檔時逐一驗證，錯了
/// 會在 [`convert_onnx`] 直接回錯，不會靜默錯位。
const LAYER_TENSORS: [[&str; 6]; 8] = [
    [
        "val_38", "val_45", "val_52", "val_118", "val_121", "val_130",
    ],
    [
        "val_133", "val_140", "val_147", "val_208", "val_211", "val_219",
    ],
    [
        "val_222", "val_229", "val_236", "val_297", "val_300", "val_308",
    ],
    [
        "val_311", "val_318", "val_325", "val_386", "val_389", "val_397",
    ],
    [
        "val_400", "val_407", "val_414", "val_475", "val_478", "val_486",
    ],
    [
        "val_489", "val_496", "val_503", "val_564", "val_567", "val_575",
    ],
    [
        "val_578", "val_585", "val_592", "val_653", "val_656", "val_664",
    ],
    [
        "val_667", "val_674", "val_681", "val_742", "val_745", "val_753",
    ],
];

/// 轉檔報告。
#[derive(Debug, Clone)]
pub struct ConvertReport {
    /// 輸出的 safetensors。
    pub path: PathBuf,
    /// 來源 ONNX。
    pub source: PathBuf,
    /// 張量數。
    pub tensors: usize,
    /// 參數量。
    pub params: usize,
    /// 檔案大小。
    pub bytes: u64,
}

/// 解析後的 ONNX 張量。
struct OnnxTensor<'a> {
    dims: Vec<usize>,
    data_type: i64,
    raw: &'a [u8],
    floats: Vec<f32>,
    ints: Vec<i64>,
}

impl OnnxTensor<'_> {
    fn is_float(&self) -> bool {
        self.data_type == 1
    }

    fn is_int64(&self) -> bool {
        self.data_type == 7
    }

    fn f32s(&self) -> Result<Vec<f32>> {
        if !self.is_float() {
            return Err(ModelError::Candle(format!(
                "張量不是 float32（data_type {}）",
                self.data_type
            )));
        }
        if !self.floats.is_empty() {
            return Ok(self.floats.clone());
        }
        let (chunks, rest) = self.raw.as_chunks::<4>();
        if !rest.is_empty() {
            return Err(ModelError::Candle("raw_data 長度不是 4 的倍數".into()));
        }
        Ok(chunks
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect())
    }

    fn i64s(&self) -> Result<Vec<i64>> {
        if !self.is_int64() {
            return Err(ModelError::Candle(format!(
                "張量不是 int64（data_type {}）",
                self.data_type
            )));
        }
        if !self.ints.is_empty() {
            return Ok(self.ints.clone());
        }
        let (chunks, rest) = self.raw.as_chunks::<8>();
        if !rest.is_empty() {
            return Err(ModelError::Candle("raw_data 長度不是 8 的倍數".into()));
        }
        Ok(chunks
            .iter()
            .map(|chunk| i64::from_le_bytes(*chunk))
            .collect())
    }
}

/// 最小 protobuf 讀取器；只解 ONNX 的 `ModelProto -> GraphProto ->
/// TensorProto` 三層。
struct ProtoReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ProtoReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn varint(&mut self) -> Result<u64> {
        let mut value = 0u64;
        let mut shift = 0u32;
        loop {
            let byte = *self
                .data
                .get(self.pos)
                .ok_or_else(|| ModelError::Candle("protobuf 提前結束".into()))?;
            self.pos += 1;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
            shift += 7;
            if shift >= 64 {
                return Err(ModelError::Candle("protobuf varint 過長".into()));
            }
        }
    }

    fn bytes(&mut self) -> Result<&'a [u8]> {
        let len = usize::try_from(self.varint()?)
            .map_err(|_| ModelError::Candle("protobuf 長度超出範圍".into()))?;
        let end = self
            .pos
            .checked_add(len)
            .filter(|end| *end <= self.data.len())
            .ok_or_else(|| ModelError::Candle("protobuf 長度越界".into()))?;
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn skip(&mut self, wire: u64) -> Result<()> {
        match wire {
            0 => {
                self.varint()?;
            }
            1 => self.pos += 8,
            2 => {
                self.bytes()?;
            }
            5 => self.pos += 4,
            other => {
                return Err(ModelError::Candle(format!(
                    "不支援的 protobuf wire type {other}"
                )));
            }
        }
        if self.pos > self.data.len() {
            return Err(ModelError::Candle("protobuf 越界".into()));
        }
        Ok(())
    }
}

/// 從 ONNX 位元組讀出所有 initializer。
fn read_initializers(data: &[u8]) -> Result<HashMap<String, OnnxTensor<'_>>> {
    let mut reader = ProtoReader::new(data);
    let mut graph = None;
    while reader.pos < reader.data.len() {
        let key = reader.varint()?;
        let (field, wire) = ((key >> 3) as u32, key & 7);
        if field == 7 && wire == 2 {
            graph = Some(reader.bytes()?);
        } else {
            reader.skip(wire)?;
        }
    }
    let graph = graph.ok_or_else(|| ModelError::Candle("ONNX 沒有 graph".into()))?;
    let mut reader = ProtoReader::new(graph);
    let mut tensors = HashMap::new();
    while reader.pos < reader.data.len() {
        let key = reader.varint()?;
        let (field, wire) = ((key >> 3) as u32, key & 7);
        if field == 5 && wire == 2 {
            let (name, tensor) = read_tensor(reader.bytes()?)?;
            tensors.insert(name, tensor);
        } else {
            reader.skip(wire)?;
        }
    }
    Ok(tensors)
}

fn read_tensor(data: &[u8]) -> Result<(String, OnnxTensor<'_>)> {
    let mut reader = ProtoReader::new(data);
    let mut name = String::new();
    let mut dims = Vec::new();
    let mut data_type = 0i64;
    let mut raw = &[][..];
    let mut floats = Vec::new();
    let mut ints = Vec::new();
    while reader.pos < reader.data.len() {
        let key = reader.varint()?;
        let (field, wire) = ((key >> 3) as u32, key & 7);
        match field {
            1 => {
                if wire == 2 {
                    let mut packed = ProtoReader::new(reader.bytes()?);
                    while packed.pos < packed.data.len() {
                        dims.push(packed.varint()? as usize);
                    }
                } else {
                    dims.push(reader.varint()? as usize);
                }
            }
            2 => data_type = reader.varint()? as i64,
            4 => {
                let bytes = reader.bytes()?;
                let (chunks, rest) = bytes.as_chunks::<4>();
                if !rest.is_empty() {
                    return Err(ModelError::Candle("float_data 長度不是 4 的倍數".into()));
                }
                floats.extend(chunks.iter().map(|c| f32::from_le_bytes(*c)));
            }
            7 => {
                if wire == 2 {
                    let mut packed = ProtoReader::new(reader.bytes()?);
                    while packed.pos < packed.data.len() {
                        ints.push(packed.varint()? as i64);
                    }
                } else {
                    ints.push(reader.varint()? as i64);
                }
            }
            8 => {
                name = String::from_utf8(reader.bytes()?.to_vec())
                    .map_err(|_| ModelError::Candle("張量名稱不是 UTF-8".into()))?;
            }
            9 => raw = reader.bytes()?,
            _ => reader.skip(wire)?,
        }
    }
    Ok((
        name,
        OnnxTensor {
            dims,
            data_type,
            raw,
            floats,
            ints,
        },
    ))
}

/// 轉置 `[rows, cols]` 的 fp32 張量。
fn transpose(data: &[f32], rows: usize, cols: usize) -> Result<Vec<f32>> {
    if data.len() != rows * cols {
        return Err(ModelError::Candle(format!(
            "轉置長度 {} 與 {}x{} 不符",
            data.len(),
            rows,
            cols
        )));
    }
    let mut out = vec![0.0f32; data.len()];
    for row in 0..rows {
        for col in 0..cols {
            out[col * rows + row] = data[row * cols + col];
        }
    }
    Ok(out)
}

fn expect_dims(text: &OnnxTensor<'_>, name: &str, want: &[usize]) -> Result<()> {
    if text.dims != want {
        return Err(ModelError::Candle(format!(
            "{name} 的形狀 {:?} 與預期的 {want:?} 不符",
            text.dims
        )));
    }
    Ok(())
}

/// 把 ONNX 的 initializer 轉成 candle 的 fp32 safetensors。
///
/// 名稱換成 forward 用的語意名稱，MatMul 的 `[in, out]` 權重轉成 PyTorch
/// 慣例的 `[out, in]`；q／k／v 與 gate／up 在轉檔時各自沿輸出維度合併，
/// 少兩次 matmul。轉完不改任何數值。
pub fn convert_onnx(input: &Path, output: &Path) -> Result<ConvertReport> {
    let config = ZhConfig::default();
    // ONNX 檔在 125 MB 左右，整檔讀進來比手刻 mmap 簡單；只做一次。
    let raw = std::fs::read(input)?;
    let tensors = read_initializers(&raw)?;
    let mut out: HashMap<String, Tensor> = HashMap::new();
    let device = Device::Cpu;

    let get = |name: &str| -> Result<&OnnxTensor<'_>> {
        tensors
            .get(name)
            .ok_or_else(|| ModelError::Candle(format!("ONNX 缺少張量 {name}")))
    };
    let tensor = |name: &str, dims: &[usize], data: Vec<f32>| -> Result<(String, Tensor)> {
        Ok((
            name.to_string(),
            Tensor::from_vec(data, dims.to_vec(), &device).map_err(jc_infer::candle::inference)?,
        ))
    };

    // 字元表同時當輸入查表與輸出投影，形狀 [vocab, hidden]。
    let char_table = get("m.network.decoder.weight")?;
    expect_dims(
        char_table,
        "char_embedding",
        &[config.vocab_size, config.hidden],
    )?;
    let (name, value) = tensor(
        "char_embedding.weight",
        &[config.vocab_size, config.hidden],
        char_table.f32s()?,
    )?;
    out.insert(name, value);

    let base = get("m.base_embedding.weight")?;
    expect_dims(base, "base_embedding", &[config.base_count, config.hidden])?;
    let (name, value) = tensor(
        "base_embedding.weight",
        &[config.base_count, config.hidden],
        base.f32s()?,
    )?;
    out.insert(name, value);

    let tone = get("m.tone_embedding.weight")?;
    expect_dims(tone, "tone_embedding", &[config.tone_count, config.hidden])?;
    let (name, value) = tensor(
        "tone_embedding.weight",
        &[config.tone_count, config.hidden],
        tone.f32s()?,
    )?;
    out.insert(name, value);

    let types = get("m.type_embedding.weight")?;
    expect_dims(types, "type_embedding", &[config.type_count, config.hidden])?;
    let (name, value) = tensor(
        "type_embedding.weight",
        &[config.type_count, config.hidden],
        types.f32s()?,
    )?;
    out.insert(name, value);

    let norm = get("m.network.model.embeddings.norm.weight")?;
    expect_dims(norm, "embedding_norm", &[config.hidden])?;
    let (name, value) = tensor("embedding_norm.weight", &[config.hidden], norm.f32s()?)?;
    out.insert(name, value);

    let d = config.hidden;
    let ffn = config.ffn;
    for (index, names) in LAYER_TENSORS.iter().enumerate() {
        // 第 0 層的 attention norm 就是 `embeddings.norm`，已經寫成
        // `embedding_norm.weight`，forward 在進第一層前就套用過了。
        if index > 0 {
            let attn_norm = get(&format!("m.network.model.layers.{index}.attn_norm.weight"))?;
            expect_dims(attn_norm, "attn_norm", &[d])?;
            let (name, value) = tensor(
                &format!("layers.{index}.attn_norm.weight"),
                &[d],
                attn_norm.f32s()?,
            )?;
            out.insert(name, value);
        }

        let mlp_norm = get(&format!("m.network.model.layers.{index}.mlp_norm.weight"))?;
        expect_dims(mlp_norm, "mlp_norm", &[d])?;
        let (name, value) = tensor(
            &format!("layers.{index}.mlp_norm.weight"),
            &[d],
            mlp_norm.f32s()?,
        )?;
        out.insert(name, value);

        // q、k、v 各自是 [d, d] 的 MatMul 權重，合併成 [3d, d]。
        let mut in_proj = Vec::with_capacity(3 * d * d);
        for weight in &names[..3] {
            let tensor = get(weight)?;
            expect_dims(tensor, weight, &[d, d])?;
            in_proj.extend(transpose(&tensor.f32s()?, d, d)?);
        }
        let (name, value) = tensor(
            &format!("layers.{index}.in_proj.weight"),
            &[3 * d, d],
            in_proj,
        )?;
        out.insert(name, value);

        let attn_out = get(names[3])?;
        expect_dims(attn_out, names[3], &[d, d])?;
        let (name, value) = tensor(
            &format!("layers.{index}.out_proj.weight"),
            &[d, d],
            transpose(&attn_out.f32s()?, d, d)?,
        )?;
        out.insert(name, value);

        // gate 與 up 在 ONNX 已經是同一條 [d, 2*ffn] 的 MatMul。
        let up = get(names[4])?;
        expect_dims(up, names[4], &[d, 2 * ffn])?;
        let (name, value) = tensor(
            &format!("layers.{index}.mlp_up.weight"),
            &[2 * ffn, d],
            transpose(&up.f32s()?, d, 2 * ffn)?,
        )?;
        out.insert(name, value);

        // down 是 MatMul 的 `[in=ffn, out=d]`，轉成 `[out, in]`。
        let down = get(names[5])?;
        expect_dims(down, names[5], &[ffn, d])?;
        let (name, value) = tensor(
            &format!("layers.{index}.mlp_down.weight"),
            &[d, ffn],
            transpose(&down.f32s()?, ffn, d)?,
        )?;
        out.insert(name, value);
    }

    let final_norm = get("m.network.model.final_norm.weight")?;
    expect_dims(final_norm, "final_norm", &[d])?;
    let (name, value) = tensor("final_norm.weight", &[d], final_norm.f32s()?)?;
    out.insert(name, value);

    let dense = get("m.network.lm_head.dense.weight")?;
    expect_dims(dense, "head.dense", &[d, d])?;
    let (name, value) = tensor("head.dense.weight", &[d, d], dense.f32s()?)?;
    out.insert(name, value);

    let head_norm = get("m.network.lm_head.norm.weight")?;
    expect_dims(head_norm, "head.norm", &[d])?;
    let (name, value) = tensor("head.norm.weight", &[d], head_norm.f32s()?)?;
    out.insert(name, value);

    let bias = get("val_779")?;
    expect_dims(bias, "head.bias", &[config.vocab_size])?;
    let (name, value) = tensor("head.bias", &[config.vocab_size], bias.f32s()?)?;
    out.insert(name, value);

    // out_ids 是輸出投影用的 token 清單；存成 f32 只為了沿用同一種張量格式，
    // 值都是整數，27,865 以內沒有精度問題。
    let out_ids = get("out_ids")?;
    expect_dims(out_ids, "char_out_ids", &[config.out_len])?;
    let ids: Vec<f32> = out_ids.i64s()?.into_iter().map(|id| id as f32).collect();
    let (name, value) = tensor("char_out_ids", &[config.out_len, 1], ids)?;
    out.insert(name, value);

    let inv_freq = get("expand")?;
    expect_dims(inv_freq, "rope_inv_freq", &[1, config.head_dim() / 2, 1])?;
    let (name, value) = tensor(
        "rope_inv_freq",
        &[1, config.head_dim() / 2],
        inv_freq.f32s()?,
    )?;
    out.insert(name, value);

    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    candle_core::safetensors::save(&out, output).map_err(jc_infer::candle::inference)?;

    let params = out.values().map(|tensor| tensor.elem_count()).sum();
    Ok(ConvertReport {
        path: output.to_path_buf(),
        source: input.to_path_buf(),
        tensors: out.len(),
        params,
        bytes: std::fs::metadata(output)?.len(),
    })
}

/// 把 fp32 safetensors 轉成指定等級的 GGUF。
///
/// 只量化會做矩陣乘法的權重；LayerNorm、bias、位置頻率與 `out_ids` 留 fp32。
/// metadata 只放與環境無關的資訊：`general.name` 是固定的 `zh-select`，
/// `jc.source` 只寫輸入檔名；寫絕對路徑或輸出目錄名會讓產物不可重現。
pub fn export_gguf(input: &Path, output: &Path, quant: QuantDtype) -> Result<ExportReport> {
    export_with_embedding(input, output, quant, true)
}

/// 與 [`export_gguf`] 相同，但可以選擇不量化字元表（供精度實驗用）。
pub fn export_with_embedding(
    input: &Path,
    output: &Path,
    quant: QuantDtype,
    quantize_embedding: bool,
) -> Result<ExportReport> {
    let config = ZhConfig::default();
    let device = Device::Cpu;
    let tensors =
        candle_core::safetensors::load(input, &device).map_err(jc_infer::candle::inference)?;
    let mut entries = Vec::new();
    let mut quantized = Vec::new();
    for name in tensor_names(&config) {
        let tensor = tensors
            .get(&name)
            .ok_or_else(|| ModelError::Candle(format!("{} 缺少張量 {name}", input.display())))?;
        let target =
            if is_quantized(&name) && (quantize_embedding || name != "char_embedding.weight") {
                quant.ggml()
            } else {
                GgmlDType::F32
            };
        let qtensor = QTensor::quantize(tensor, target).map_err(jc_infer::candle::inference)?;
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
    let mut writer = std::io::BufWriter::new(file);
    let borrowed: Vec<(&str, &QTensor)> = quantized
        .iter()
        .map(|(name, tensor)| (name.as_str(), tensor))
        .collect();
    gguf_file::write(&mut writer, &metadata, &borrowed).map_err(jc_infer::candle::inference)?;
    Ok(ExportReport {
        path: output.to_path_buf(),
        quant,
        file_bytes: std::fs::metadata(output)?.len(),
        entries,
    })
}

/// 會做矩陣乘法的權重。
fn is_quantized(name: &str) -> bool {
    name == "char_embedding.weight"
        || name == "head.dense.weight"
        || (name.starts_with("layers.")
            && (name.ends_with(".in_proj.weight")
                || name.ends_with(".out_proj.weight")
                || name.ends_with(".mlp_up.weight")
                || name.ends_with(".mlp_down.weight")))
}

/// 模型裡所有張量名稱，順序固定。
fn tensor_names(config: &ZhConfig) -> Vec<String> {
    let mut names = vec![
        "char_embedding.weight".to_string(),
        "base_embedding.weight".to_string(),
        "tone_embedding.weight".to_string(),
        "type_embedding.weight".to_string(),
        "embedding_norm.weight".to_string(),
        "final_norm.weight".to_string(),
        "head.dense.weight".to_string(),
        "head.norm.weight".to_string(),
        "head.bias".to_string(),
        "char_out_ids".to_string(),
        "rope_inv_freq".to_string(),
    ];
    for index in 0..config.layers {
        let prefix = format!("layers.{index}");
        let mut suffixes = vec![
            "mlp_norm.weight",
            "in_proj.weight",
            "out_proj.weight",
            "mlp_up.weight",
            "mlp_down.weight",
        ];
        if index > 0 {
            suffixes.insert(0, "attn_norm.weight");
        }
        for suffix in suffixes {
            names.push(format!("{prefix}.{suffix}"));
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use jc_zh::{QuantZhSelect, ZhInput};

    fn metadata_string(content: &gguf_file::Content, key: &str) -> String {
        match content.metadata.get(key) {
            Some(gguf_file::Value::String(value)) => value.clone(),
            other => panic!("metadata {key} 不是字串：{other:?}"),
        }
    }

    fn reference_input() -> ZhInput<'static> {
        // `prepare()` 的 basic 案例：
        // 前文「一二」、讀音 a b、候選「三四」「五あ」。
        static IDS: [i64; 9] = [1, 8, 9, 2, 0, 0, 3, 10, 12];
        static BASES: [i64; 9] = [0, 0, 0, 0, 2, 3, 0, 0, 0];
        static TONES: [i64; 9] = [0, 0, 0, 0, 1, 1, 0, 0, 0];
        static TYPES: [i64; 9] = [0, 0, 0, 0, 1, 1, 0, 2, 2];
        static POSITIONS: [i64; 9] = [0, 1, 2, 3, 4, 5, 6, 7, 7];
        static MASK: [bool; 81] = {
            let mut mask = [false; 81];
            let mut q = 0;
            while q < 5 {
                let mut a = 0;
                while a <= q {
                    mask[q * 9 + a] = true;
                    a += 1;
                }
                q += 1;
            }
            while q < 9 {
                let mut a = 0;
                while a < 5 {
                    mask[q * 9 + a] = true;
                    a += 1;
                }
                q += 1;
            }
            mask[5 * 9 + 5] = true;
            mask[6 * 9 + 5] = true;
            mask[6 * 9 + 6] = true;
            mask[7 * 9 + 5] = true;
            mask[7 * 9 + 6] = true;
            mask[7 * 9 + 7] = true;
            mask[8 * 9 + 5] = true;
            mask[8 * 9 + 6] = true;
            mask[8 * 9 + 8] = true;
            mask
        };
        ZhInput {
            seq: 9,
            ids: &IDS,
            bases: &BASES,
            tones: &TONES,
            types: &TYPES,
            positions: &POSITIONS,
            mask: &MASK,
            proj_pos: &[6, 7, 8],
            target_node: &[0, 1, 0, 2],
            target_ids: &[4, 5, 6, 12],
            rows: 2,
            cols: 2,
        }
    }

    #[test]
    fn convert_and_quant_match_onnx() {
        // zh-select 的原始 ONNX 不是出貨資料；CI 的資料包沒有它，直接跳過。
        let Some(onnx) = jc_testdata::path("models/zh-select/model.onnx") else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("jc-zh-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let weights = dir.join("model.safetensors");
        let report = convert_onnx(&onnx, &weights).unwrap();
        assert_eq!(report.tensors, 58);
        assert!(report.bytes > 100 * 1024 * 1024);

        let gguf = dir.join("model.gguf");
        let report = export_gguf(&weights, &gguf, QuantDtype::Q8_0).unwrap();
        assert!(report.file_bytes < 40 * 1024 * 1024);
        // metadata 不得帶環境資訊：路徑換了、輸出目錄換了，檔還是同一個。
        let mut reader = std::io::BufReader::new(File::open(&gguf).unwrap());
        let content = gguf_file::Content::read(&mut reader).unwrap();
        let name = metadata_string(&content, "general.name");
        assert_eq!(name, "zh-select");
        let source = metadata_string(&content, "jc.source");
        assert_eq!(source, "model.safetensors");
        assert!(!source.contains(['/', '\\']), "來源含路徑：{source}");
        let model = QuantZhSelect::load(&gguf).unwrap();
        assert_eq!(model.quant(), QuantDtype::Q8_0);
        let scores = model.scores(&reference_input()).unwrap();
        // 期望值由 ORT 在同一組輸入上跑 fp32 得到；推論只剩量化權重，
        // 比較的是出貨的 Q8_0 與 ORT fp32 的差距（這一組實測 0.099）。
        let want = [-29.702_269_f32, -35.048_065];
        assert_eq!(scores.len(), want.len());
        for (got, want) in scores.iter().zip(want) {
            assert!(
                (got - want).abs() < 0.2,
                "Q8_0 {got} vs ORT fp32 {want}，誤差 {}",
                (got - want).abs()
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn q8_0_stays_close_to_fp32() {
        // zh-select 的原始 ONNX 不是出貨資料；CI 的資料包沒有它，直接跳過。
        let Some(onnx) = jc_testdata::path("models/zh-select/model.onnx") else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("jc-zh-q-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let weights = dir.join("model.safetensors");
        convert_onnx(&onnx, &weights).unwrap();
        let gguf = dir.join("model.gguf");
        let report = export_gguf(&weights, &gguf, QuantDtype::Q8_0).unwrap();
        assert!(report.file_bytes < 40 * 1024 * 1024);
        let model = QuantZhSelect::load(&gguf).unwrap();
        assert_eq!(model.quant(), QuantDtype::Q8_0);
        // fp32 runtime 已退役；這裡凍結退役前 candle fp32 forward 的輸出
        // （candle fp32 與 ORT 的差 < 1e-3）。同一個 ONNX 的轉檔＋量化是
        // 確定的，值可以固定。
        let want = [-29.702_27_f32, -35.048_073];
        let got = model.scores(&reference_input()).unwrap();
        // 這一組的實測差是 0.099；732 個候選的最大差是 0.313。
        for (got, want) in got.iter().zip(&want) {
            assert!(
                (got - want).abs() < 0.2,
                "Q8_0 {got} vs fp32 {want}，誤差 {}",
                (got - want).abs()
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_matmul_weights_are_quantized() {
        assert!(is_quantized("char_embedding.weight"));
        assert!(is_quantized("layers.3.in_proj.weight"));
        assert!(!is_quantized("layers.3.attn_norm.weight"));
        assert!(!is_quantized("base_embedding.weight"));
        assert!(!is_quantized("head.bias"));
    }

    #[test]
    fn tensor_names_match_the_manifest() {
        let config = ZhConfig::default();
        assert_eq!(tensor_names(&config).len(), 58);
    }
}
