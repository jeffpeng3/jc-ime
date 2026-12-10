# 模型來源與雜湊

本表列出模型來源、固定 revision、授權、實際檔案雜湊與散布方式。2026-11-20
起標點模型已從程式移除，`zh-punct` 與 `ja-punct` 只保留歷史紀錄，模型檔仍在
資料目錄，不再被載入，也不隨安裝包出貨。2026-11-21 起兩者也不再列於集合
manifest，解析器明確過濾舊資料目錄的殘留鍵。資料來源：

- 注音：`hachitype-data/models/zh-select/manifest.json`；`zh-punct/manifest.json` 是
  歷史來源，2026-11-21 從 catalog 移除，仍保留供回溯（下載時追加的 `download` 區塊）。
- 日文 reranker：`hachitype-data/models/manifest.json` 的角色對應，以及前身固定的
  `ref/0c-ime/models/pairing.lock.json`。
- 日文神經轉換：`hachitype-data/models/external/jinen-v2-small/manifest.json`。
- 集合 manifest：`hachitype-data/models/manifest.json`（schema `ht.model-set/1`）。

授權帳本與完整聲明見 [`legal/README.md`](../legal/README.md) 與
[`legal/THIRD-PARTY-NOTICES.md`](../legal/THIRD-PARTY-NOTICES.md)。

## 角色與來源

| 角色 | 目錄 | repo | revision | 授權 | 隨安裝包出貨 | 狀態 |
|---|---|---|---|---|---|---|
| `zh-select` | `models/zh-select` | `Funmula/0c-sequence-d512` | `3533e34ef25896afeacc928d136ba7f35783bba7`（`3533e34e`） | MIT | 是，Q8_0 GGUF 與 vocab.json | 使用中，candle Q8_0 |
| `zh-punct` | `models/zh-punct` | `Funmula/0c-punct-d512` | `105c2770e0b7cf4ce44a792b3b186000dd1727d9`（`105c2770`） | MIT | 否 | 已移除（2026-11-20） |
| `ja-rerank` | `models/reranker-extra` | `jeffpeng3/0c-ja-reranker` | `7450e10fe8b673560044c5db08ad3006a06d7a6e`（`7450e10f`） | CC-BY-SA-4.0 | 否 | 棄用，僅保留模型與訓練碼 |
| `ja-punct` | `models/punctuation-public-core` | `jeffpeng3/0c-ja-punct` | `ff9166abc620b6716ac7de73cfa67335e6b985d2`（`ff9166ab`） | MIT | 否 | 已移除（2026-11-20） |
| `ja-neural` | `models/external/jinen-v2-small` | `togatogah/jinen-v2-small.gguf`（訓練：`jeffpeng3/0c-training`） | `3461d0573ab447985badde3174165b967d06076c` | CC-BY-SA-4.0 | 是，隨附；資料 manifest 標 `shipped: true` | 使用中，預設 |

### 散布：shipped 與 dev_only

| 檔案 | 散布 | 進資料包 | 進安裝包 | 說明 |
|---|---|---|---|---|
| `models/zh-select/model.q8_0.gguf` | shipped | 是 | 是 | 唯一的注音選字權重 |
| `models/zh-select/vocab.json` | shipped | 是 | 是 | tokenizer |
| `models/zh-select/manifest.json`、`models/manifest.json` | shipped | 是 | 是 | 模型集合與載入解析 |
| `models/zh-select/model.onnx` | dev_only | 否 | 否 | `candle-zh-check --convert` 的轉檔來源；`prepare-zh-select.sh` 轉完就刪 |
| `models/zh-select/model.safetensors` | dev_only | 否 | 否 | 轉檔的中間產物 |
| `models/external/jinen-v2-small/jinen-v2-small-Q4_K_M.gguf` | shipped | 是 | 是 | 日文神經轉換 |
| `models/quant/jinen-v2-xsmall/tokenizer.json` | shipped | 是 | 是 | Jinen 的 tokenizer |
| `models/reranker-extra/*`、`models/zh-punct/*`、`models/punctuation-public-core/*` | dev_only | 否 | 否 | 已移除或棄用的角色，只留回溯 |

`dev_only` 的檔案不在 `ht-data` 的 `CATALOG` 裡，資料根目錄的 `manifest.json`
也就不會列出它們，因此 `scripts/data-bundle.sh`（只收 `shipped: true`）與
`installer/build.ps1`（只收 manifest 的 `shipped: true`）都不帶它們；安裝包的
`data/` 與 tar.gz 的 `data/` 也不會有。`crates/ht-data/src/manifest.rs` 的
`dev_only_onnx_is_not_shipped` 與 `generated_manifest_omits_dev_only_onnx`
鎖住這條界線。執行檔的界線見 [`docs/release.md`](release.md) 的〈出貨檔案與
開發工具〉：開發工具是 Cargo 的 `dev` feature，不進任何出貨產物。


`Funmula` 的 `zh-select` 是第三方模型，MIT 全文允許散布，安裝包帶本地從 ONNX 轉出的
`model.q8_0.gguf`（35,515,136 bytes）、`vocab.json` 與兩份 manifest，並保留
`legal/licenses/MIT-Funmula.txt` 的 copyright 與授權全文。`model.onnx` 只是轉檔來源，
不進安裝包。`zh-punct` 已移除，不散布。日文 reranker 不再是預設路徑：`SessionConfig::ja_rerank`
預設 `false`，由 Jinen small 的門檻混合取代。`ja-neural` 沒有 `Role` 列舉，
`ht-engine` 直接依 `models/external/jinen-v2-small/jinen-v2-small-Q4_K_M.gguf`
載入；tokenizer 沿用 `models/quant/jinen-v2-xsmall/tokenizer.json`。資料根目錄
`manifest.json` 以 `ja_neural` 收錄 Jinen GGUF、以 `ja_tokenizer` 收錄 tokenizer，
兩筆都標 `shipped: true`、授權 `L-21`；引擎優先用 manifest 解析這兩條路徑，
manifest 沒有對應項目時才退回寫死的候選路徑。

標點模型的資料檔案保留在原目錄，方便回溯；程式與集合 manifest 都不再引用它們。
舊資料目錄的 `models/manifest.json` 若仍列著 `zh-punct`、`ja-punct`，可用
`scripts/clean-model-set-manifest.sh` 清除；解析器會靜默忽略這兩個鍵。

## 推論 runtime

2026-11-20 起只有 candle 一個推論後端；2026-12-10 起推論只讀量化 GGUF，
fp32 safetensors 的推論路徑已全部移除：

```text
ht-core / ht-cli / ht-engine
        │
        ├── ht-ja（日文 reranker、Jinen）
        ├── ht-zh（注音選字）
        └── ht-infer（共用 GGUF／量化 primitive）
                 └── candle-core（CPU，Rayon）── GGUF
```

- `models/<角色>/model.gguf` 與 `models/zh-select/model.q8_0.gguf` 是唯一的推論權重。
- `HT_RERANK_WEIGHTS`、`HT_ZH_SELECT_WEIGHTS` 可覆寫權重路徑。
- 轉檔（ONNX → fp32 safetensors → GGUF）在 `ht-modelgen`，只在建置期使用。
- ONNX Runtime 與 `--backend ort` 已移除；資料目錄的 `*.onnx` 保留，只當
  `candle-zh-check --convert` 的轉檔來源。
- 轉檔產物必須可重現：同一份輸入不論放在哪個目錄、輸出到哪裡，GGUF 都逐位元組
  相同。因此 metadata 不含絕對路徑或輸出目錄名——`ht.source` 只寫輸入檔名
  （`model.onnx`／`model.safetensors`），`general.name` 是固定的 `zh-select`／
  `ja-rerank`。換掉規則會讓同一份權重算出不同 SHA-256，本表與資料包雜湊就對不上。

## 檔案雜湊

以下雜湊是實際檔案紀錄。標點的檔案仍留在資料目錄，但程式不再使用。

### 注音模型

| 角色 | 檔案 | 大小 | SHA-256 |
|---|---|---:|---|
| `zh-select` | `model.q8_0.gguf`（隨安裝包散布） | 35,515,136 | `fbbafa210ad640ae4cba79b21ce7a28ca993d3f2f0528385e3be3d4ea5bbaed4` |
| `zh-select` | `model.onnx`（dev_only，不進資料包與安裝包） | 130,723,137 | `4a80caf18acbaddde10c908dcbf35919908d616e94618cdde71fc3409c969261` |
| `zh-select` | `vocab.json`（隨安裝包散布） | 312,708 | `556dffaffbf4c05211a846dcee55ef735cea68c5754f9bffcc6f9588124172b3` |
| `zh-select` | `manifest.json`（下載時追加 `download` 區塊） | 2,901 | `8a7ee717f17c8449666f4c128c96a64a2b2e595f314f303f59822b0e51a67847` |
| `zh-select` | `LICENSE` | 1,077 | `ab1525e5aba48f95223228d1fcd045820783e6b3846972fbec67970314177e4f` |
| `zh-select` | `README.md` | 8,365 | `c1cda3b9ab51321317bfafc12a634b404ca393611cdbc97ac0c98b229648a027` |
| `zh-punct` | `model.onnx` | 130,584,075 | `4db3ed40df777347d9c455da01285b01de192d4c210c5f7cd9f0646c727880d8` |
| `zh-punct` | `vocab.json` | 312,708 | `556dffaffbf4c05211a846dcee55ef735cea68c5754f9bffcc6f9588124172b3` |
| `zh-punct` | `manifest.json`（下載時追加 `download` 區塊） | 2,270 | `e82313a3ff80656295fff06575219ed2432d6a043260f382adc7848e95ddc0c7` |
| `zh-punct` | `LICENSE` | 1,077 | `ab1525e5aba48f95223228d1fcd045820783e6b3846972fbec67970314177e4f` |
| `zh-punct` | `README.md` | 5,596 | `0402fdc8c81618f6f9d51284ec0b0bef1a5444ff8f74e25280e2436c73a12f77` |

上游 `manifest.json` 的原始雜湊：`zh-select` 為 1,165 bytes／
`6545fed2d7092aec70f929c2fce8360e1456778e99f6eeadc9d8299e5ad91763`；
`zh-punct` 為 556 bytes／`70909d272d81fe8556efb5a0e2301c872f3c6fbdb9932a6651fedd214e39527c`。
本機檔案是下載腳本追加 `download` 區塊後的版本，因此雜湊不同。

Q8_0 是唯一散布的注音選字權重：35.5 MB（35,515,136 bytes）、推論 p50 9.36 ms；golden 由
`ht-cli eval zh-golden` 驗收，CI 有 gate。fp32 safetensors 已退役；ORT 的 `model.onnx`
是 dev_only，留在資料目錄只當 `candle-zh-check --convert` 的轉檔來源，不進資料包。

### 日文模型

| 角色 | 檔案 | 大小 | SHA-256 |
|---|---|---:|---|
| `ja-rerank` | `model.int8.onnx` | 34,268,510 | `edf1afeacb89fa5da3d10462b5d9afd85392a91056634dd9ac60d41e37faeeb3` |
| `ja-rerank` | `vocab.json` | 515,605 | `4528ac15d2c17da1246d85dd6bac9fb09ec987f699c38933ae8b7d38b905e18a` |
| `ja-punct` | `model.int8.onnx` | 34,240,656 | `2860267deb3da1816b3f53decf786c5f5f478a1b9d327c8c80f2428c643f051b` |
| `ja-punct` | `vocab.json` | 515,605 | `4528ac15d2c17da1246d85dd6bac9fb09ec987f699c38933ae8b7d38b905e18a` |
| 共用 | `ja-tokenizer/public_core_ja.model` | 614,451 | `b25260c9c3d90a754c719e62eea6b8125f08448d48dd4d1755c18edbd00e2078` |

`ja-rerank` 已棄用，仍保留權重、manifest 與訓練碼供回溯；`SessionConfig::ja_rerank`
預設 `false`，`ht-engine` 只在明確開啟時使用。`ja-punct` 已不再載入。

### 日文神經轉換（Jinen）

| 檔案 | 大小 | SHA-256 |
|---|---:|---|
| `jinen-v2-small-Q4_K_M.gguf` | 72,123,008 | `26a6a71020a8d12908615d6ed2541ad6d6d9b73fc179d8d5472eb1c709bb1300` |
| `tokenizer.json`（`models/quant/jinen-v2-xsmall/`，manifest 角色 `ja_tokenizer`） | 2,047,498 | `477c91a788bf97e7ed993a4441cfb2c4d60033e505ade17d6c367bc09ed6e6ba` |

來源 `togatogah/jinen-v2-small.gguf`，revision
`3461d0573ab447985badde3174165b967d06076c`，授權 CC-BY-SA-4.0。Qwen3
109.5M 級，Q4_K_M 量化，檔案 68.8 MiB（約 69 MB）。Q4_K_M 是上游 HF repo 同
revision 的官方重量化檔，本專案沒有自行重新量化。用途是日文轉換的
第二階段：統計結果先算好，`top2 - top1 < 460` 時才送 Jinen，通過五條
驗證才替換；互動路徑等待上限 60 ms，CLI 評測／批次 180 ms，逾時回退統計結果。`ht-engine` 預設載入，`HT_JINEN=off`
關閉。詳細門檻與量測見 [`docs/port/neural.md`](port/neural.md)。

## 集合 manifest

`models/manifest.json` 只做角色到目錄的對應，不含權重：

```json
{
  "schema": "ht.model-set/1",
  "models": {
    "zh-select": { "dir": "zh-select", "model": "model.q8_0.gguf", "vocab": "vocab.json" },
    "ja-rerank": { "dir": "reranker-extra" }
  }
}
```

`model` 欄位只決定模型集合的可用性判定；實際載入的權重由 candle 的 `weights_path`
找 `model.gguf` 或 `model.q8_0.gguf`。未填 `model` 時預設 `model.gguf`。引擎在集合 manifest 仍指向 ONNX 或 manifest 缺席時退回
`models/zh-select`，因此舊資料根目錄也能載入隨安裝包安裝的 GGUF。

`zh-punct` 與 `ja-punct` 已於 2026-11-20 從程式移除，2026-11-21 也從集合
manifest 移除。`crates/ht-core/src/model_set.rs` 把兩者列為已知舊角色，
`ModelSet::load` 遇到時直接跳過且不印警告；其他不認得角色仍照舊警告。
舊資料目錄可用 `scripts/clean-model-set-manifest.sh` 清除兩鍵，
`scripts/prepare-zh-select.sh` 重新產生集合 manifest 時也會一併移除。
Jinen 不在這個集合 manifest 內，路徑由 `ht-engine` 的 `resolve_ja_neural` 解析，
可用 `HT_JINEN_GGUF` 覆寫；資料根目錄的 `manifest.json` 另有 `ja_neural` 一筆，
`shipped` 為 `true`。

清理前資料目錄的 SHA-256：`c069d44ff0aaa68fcec47f8030fe5075468dba0ef0c63ebc27a02a7acce0f56c`
（387 bytes，仍含兩個標點鍵）。移除兩鍵後大小與雜湊都會變，orchestrator 重新
打包時要更新此值。

Jinen 的 GGUF 與 tokenizer 另由資料根目錄的 `manifest.json` 記錄：
`ja_neural` 與 `ja_tokenizer` 各一筆、`shipped: true`、授權 `L-21`。
`ht-engine` 先讀 manifest 解析路徑，缺 `ja_tokenizer` 只記一次警告並維持統計
轉換，不擋啟動；`data verify` 仍把缺席的隨附檔算成錯誤，出貨前會擋下。
`models/ja-tokenizer/public_core_ja.model` 是 reranker 與標點時代的共用分詞器，
引擎啟動已不再探測它；檔案只供 `ht-cli tokenize ja` 與回溯使用，因此不需要
進 catalog 的隨附清單。

## 首次啟動

GGUF 隨安裝包安裝，引擎第一次啟動就直接由 `install_select_model()` 載入，沒有背景下載、
沒有轉檔、也不會重啟子行程。`vocab.json` 與兩份 manifest 是 `SelectModel::load` 的必要檔，
一起隨安裝包安裝。清除 `models/zh-select` 後會退回統計選字，需重新安裝或手動補回檔案。

## 散布檢查

1. `models/zh-select/model.q8_0.gguf`、`vocab.json` 與兩份 manifest 隨安裝包散布，
   catalog 全標 `shipped: true`、授權 `L-11`，並附 `MIT-Funmula.txt` 全文。
   `model.onnx` 與 `models/zh-punct/` 不得出現在 release、安裝包或 git
   （`zh-punct` 已於 2026-11-21 從 catalog 移除）。
2. Jinen v2 small 隨安裝包出貨，資料 manifest 標 `shipped: true`。散布時附
   `legal/licenses/CC-BY-SA-4.0.txt` 與 `legal/THIRD-PARTY-NOTICES.md` 第 15 節，
   保留作者 Hitoshi Togasaki 與國立國會圖書館的署名；衍生權重同樣採 CC-BY-SA-4.0。
3. 日文 reranker 與日文標點模型不隨安裝包出貨，權重留在資料目錄供回溯；若重新
   納入散布，附 `legal/THIRD-PARTY-NOTICES.md` 第 9、10 節的署名與授權。
4. Jinen 的 tokenizer 在 `models/quant/jinen-v2-xsmall/`，以 `ja_tokenizer` 角色列進
   資料 manifest，`shipped: true`；安裝器依 manifest 複製，缺少時 `data verify`
   會擋下。
5. 換 revision 時同步更新本表、下載腳本與帳本；不得只改 manifest 而留下舊雜湊。
