# legacy：只為 ONNX Runtime 存在的腳本

2026-11-20 移除 ONNX Runtime 後，這裡的腳本不再參與建置或驗證。保留是為了
回溯 git 歷史中 2026-11-20 之前的量化流程與數字。

| 檔案 | 用途 | 為什麼不再用 |
|---|---|---|
| `quantize_models.py` | 用 `onnxruntime.quantization` 產生 int8／int4 ONNX | 推論已改 candle；GGUF 量化工具（`candle-quant`）已隨日文 reranker 於 2026-12-11 移除 |
| `measure_onnx.py` | 量 ONNX 檔案大小、ORT 延遲、RSS 與 fp32 一致性 | 沒有 ORT 可量；candle 的對應量測在 `candle-zh-check` |
| `e2e_punct.py` | 日文標點端到端比較 | 標點模型已於 2026-11-20 移除，`ht-cli convert --punct` 也不存在 |

現行替代路徑：

- 注音選字權重：`cargo run -p ht-cli --release --bin candle-zh-check -- --convert --quant q8_0`。
- GGUF 模型（Jinen）的評測與延遲：`scripts/quant/eval_jinen_quant.py`、
  `scripts/quant/latency_jinen.py`，仍在使用。

日文 reranker 於 2026-12-11 整條移除：`quantize_models.py` 與 `measure_onnx.py`
裡的 `ja-rerank` 分支是 2026-11-20 之前的歷史流程，不再有對應的程式或權重；
`dump-inputs/`（只服務 `measure_onnx.py` 的固定輸入小 crate）已一起刪除。

這些腳本依賴 `onnxruntime` Python 套件與舊版 `ht-cli` 參數，直接執行會失敗；
要重跑請先 checkout 2026-11-20 之前的 commit。
