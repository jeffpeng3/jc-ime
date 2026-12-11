# 資料包：佈局、manifest 與驗證

資料根目錄（`--data` 或 `HT_DATA`）是一份由 `manifest.json` 索引的檔案樹。安裝版
的資料由安裝器依 manifest 複製；開發時可以指向任何相容的資料根目錄。

## 佈局

```text
<data root>/
  manifest.json                       # 整個資料根目錄的索引
  packs/ja-lexicon-mozc-v2.pack       # 日文 Mozc pack v2
  packs/ja-lexicon-mozc-v2.manifest.json
  build-zh/lexicon.bin                # 注音詞典
  build-zh/manifest.json              # 詞典的 size／SHA-256 驗證中繼檔
  build-zh-bigram/lm.bin              # bigram 語言模型；出貨的必要資料
  build-zh-bigram/manifest.json       # bigram 索引；測試用，不列根 manifest
  lexicon/chars.tsv                   # 注音字來源（origin 見來源帳本）
  lexicon/words.tsv                   # 注音詞來源（origin 見來源帳本）
  lexicon/base/                       # 合并前的基底 pack（lexicon.bin、lm.bin、manifest.json）
  lexicon/sources/ledger.tsv          # 來源帳本：origin、pin、授權、預設 tier
  english/words.bin
  english/manifest.json
  english/NOTICE.txt
  models/zh-select/model.q8_0.gguf    # 注音選字，Q8_0
  models/zh-select/vocab.json
  models/zh-select/manifest.json
  models/external/jinen-v2-small/jinen-v2-small-Q4_K_M.gguf
  models/quant/jinen-v2-xsmall/tokenizer.json
  opencc/*.txt                        # 簡繁轉換
  ht-testdata/                        # 測試題庫；隨資料包出貨，不列根 manifest
  ja-src/                             # 日文 curated 來源；測試用，不列根 manifest
```

`settings.json`、`personal.json` 是使用者資料，不列入 manifest。模型來源、雜湊與
授權見 [`docs/models.md`](../models.md)。

注音詞條在 `lexicon.bin` 的 `flags` bit 2–3 帶來源層級（tier）；建置時的來源
帳本檢查、tier 規則與 manifest 欄位見 [`data-ledger.md`](../data-ledger.md)。

## manifest 格式

`schema` 固定 `0c.data-pack/1`，由 `ht-cli data manifest` 掃描實際檔案產生。
欄位定義同步寫在 `crates/ht-data/src/manifest.rs`。

| 欄位 | 型別 | 說明 |
|---|---|---|
| `schema` | string | 必須是 `0c.data-pack/1` |
| `version` | string | 資料內容標籤，預設產生當天 UTC 日期 |
| `generated_at` | string | RFC 3339 UTC |
| `files[].path` | string | 相對資料根目錄，用 `/`；不可絕對路徑或含 `..` |
| `files[].bytes` | integer | 檔案大小 |
| `files[].sha256` | string | 64 個小寫十六進位字元 |
| `files[].role` | string | `ja_lexicon`、`zh_lexicon`、`zh_lm`、`english`、`ja_neural`、`ja_tokenizer`、`zh_select` |
| `files[].license` | string[] | `legal/README.md` 的 `L-xx` 條目 |
| `files[].shipped` | bool | `true` 隨產品散布；`false` 由使用者下載 |
| `files[].url` | string? | 下載項的固定 revision URL；隨附檔沒有這個欄位 |

目前 catalog 的檔案都標 `shipped: true`，`zh_select` 的 GGUF、vocab 與 manifest
也隨安裝包散布。`zh_punct` 與 `ja_punct` 已移除，舊資料目錄的殘留檔不再收錄。

`build-zh-bigram/lm.bin` 是出貨資料：安裝包與離線資料包都帶這一份，舊的
unigram-only `build-zh/lm.bin` 已退役，不再出貨。引擎啟動時若 bigram 檔不存在，
會記一次 info 並以詞典-only 啟動；檔案存在但格式壞掉則載入失敗。

## 產生與驗證

```sh
# 掃描資料根目錄並算出大小與 SHA-256
ht-cli data manifest <root> --out <root>/manifest.json

# 逐檔檢查存在、大小與雜湊
ht-cli data verify <root> --manifest <root>/manifest.json
```

- `data manifest` 不信任既有 manifest；下載項不存在就略過，`shipped: true` 的
  檔案不存在直接失敗並列出找過的路徑。`--version` 可覆寫資料版本。
- `data verify` 省略 `--manifest` 時讀 `<root>/manifest.json`；`--json` 輸出完整
  report。
- `shipped: true` 缺少、任何已存在檔案大小或 SHA-256 不符都是錯誤，exit 1。
  下載項缺少只記警告，人讀輸出預設不列。
- `ja_tokenizer` 是例外：缺少時引擎只警告並停用 Jinen，日文維持統計轉換。

## 引擎啟動檢查

`ht-engine` 在載入詞典前執行 `check_data_manifest`：

1. 沒有 `<root>/manifest.json`：記一次警告後繼續，供尚未產生 manifest 的開發
   資料根目錄使用。
2. manifest 解析失敗或 `schema` 不符：拒絕啟動。
3. 逐檔比對存在與大小；`shipped: true` 缺少或大小不符拒絕啟動，`shipped: false`
   缺少只警告。
4. 不算 SHA-256；完整雜湊留給 `data verify`。

`schema` 是硬界線；`version` 只記錄與顯示，不參與比對。`settings.json` 的
`schema`（目前 3）另由 `ht-settings` 判定，較新或損毀時唯讀，不擋引擎啟動。

## 下載項狀態

`data status` 處理 manifest 中 `shipped: false` 的項目：

```sh
ht-cli data status <root> --manifest <root>/manifest.json
```

- `status` 實際計算 SHA-256，狀態為已存在／缺少／大小不符／雜湊不符；缺少下載項
  不算錯誤。
- 目前 catalog 的 13 個檔案全部 `shipped: true` 且沒有 `url`，所以沒有下載流程；
  不再有 `.part` 或 HTTP 續傳路徑。
