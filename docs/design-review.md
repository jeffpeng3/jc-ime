# 設計複雜度 review 總表（0.2.0）

基線：`d427c03`。來源三份 review 皆為唯讀分析，未改程式：

- `review-core.md`（CORE）：`ht-core/src/session`，16 個檔案、約 29,535 行。
- `review-tsf.md`（T1／T2）：`ht-tsf`、`ht-engine`。
- `review-rest.md`（REST）：`ht-core/src/mixed*`、`ht-core/src/ja/`、`ht-settings*`、`ht-proto`、`ht-cli`、`installer/`、`.github/workflows/`。

## 為什麼有這份文件

三份 review 是在同一個基線上、針對不同區域各寫一份，同一個問題常常橫跨兩份（例如注音空白／聲調的切點同時出現在 CORE 4.1 與 REST M1），而且每一份都用自己的一套編號與排序。如果照原樣保存，讀者要開三個檔案才知道「這項修了沒」、「這項跟那項是不是同一件事」。

這份文件把它們收成單一清單：一項一列、統一編號、統一分類與狀態，並保留每一項的原始出處。它只做整理與編號，不重新做技術判斷，也不加入原 review 沒有的建議；技術理由一律以來源 review 的原文為準。

三份來源合計 **91 個編號項目**，合併後 **88 列**（3 組合併：1 組跨 review、2 組為同一份 review 內的重複）。分類結果：**必修 21、建議 52、保留 15**。

21 項必修已於 2026-12-05 全部併入 main。

## 怎麼更新

1. 動工前先把該項狀態改成 `進行中`，並在備註寫上分支或 PR。
2. 修完後改狀態為 `已修`，在同一列補上 commit 短 hash（只改這一格，不要重寫說明）。
3. 判斷要改（例如原來說「保留」後來決定要動）時，只改類別與狀態，並在「更新記錄」補一行理由；不要直接改寫原本的技術判斷。
4. 新的 review 出來時，沿用同一套前綴新增編號，舊編號不重用、不重排；若與既有項目重複，合併成一列並在來源欄並列兩個編號。
5. 這份文件只記錄設計層面的整理；實作細節與討論留在各 review 與 commit。

## 編號與分類

| 前綴 | 範圍 | 原編號 |
|---|---|---|
| `C-xx` | `ht-core/src/session` | CORE §1–§6 |
| `T-xx` | `ht-tsf`／`ht-engine` | T1 A1–E7（檔內 `C1` 等原編號仍保留在來源欄） |
| `R-xx` | 其餘（`ht-core/src/mixed*`、`ht-core/src/ja/`、`ht-settings*`、`ht-proto`、`ht-cli`、`installer/`、workflows） | REST M／J／S／C／P／I |

- 類別：`必修`（0.2.0 前要處理）、`建議`（0.2.x）、`保留`（看起來複雜但必要，附理由）。
- 狀態：`待處理`、`進行中`、`已修`、`保留`。`保留` 類別的狀態固定是 `保留`；`必修`／`建議` 修完後才是 `已修`。
- 來源欄的 `CORE 6.1-1` 指 review-core §6.1 第 1 列；`T1 A1`、`REST M1` 指該 review 的原始編號。

`K-xx` 是 crate 佈局項目，來源是 `port/crate-layout.md` 的 A–H，不屬於原本 91 個來源編號，也不計入 88 列。`K-xx` 的 P1／P2／P3 是重構優先序，與 0.2.0 必修範圍分開看；狀態另外追蹤，不影響 88 列的完成條件。K-04 在本階段只寫決策，不在這裡切斷 `ht-proto -> ht-core`。

### 合併對照

| 合併後 | 來源 | 為什麼合併 |
|---|---|---|
| `C-01` | CORE 6.1-1、REST M1 | 同一組函式（`mixed.rs` 的 `space`／`tone`／`boundary`／`planned_boundary`／`long_run_zh_boundary`）與同一個後果：切點有多個真相。 |
| `T-11` | T1 C2、T1 E3 | 同一件事：`UiMessage` 的選單／標題欄位重複且多數沒有讀者。 |
| `R-13` | REST J8、REST C2 | 同一件事：日文門檻準備在 session／live／CLI 各寫一次；CLI 的 `statistical_nbest_inner` 就是第三份，`live_display`／`clause_units` 是附帶的重複。 |

其餘 88 列與 91 個來源編號一一對應（`C-06`、`C-14` 另外吸收了 CORE §1.1 的群組分析，該分析沒有獨立編號，不計入項目數）。

## 總表

| ID | 區域 | 位置 | 一句話說明 | 類別 | 狀態 | commit | 來源 |
|---|---|---|---|---|---|---|---|
| C-01 | ht-core/src/session | `mixed.rs:693/764/816/863/899/356`、`core.rs:441` | `tone_completes()` 只試 `mixed_reading` 與 `boundary`，`tone()` 另走 `long_run_zh_boundary` 與 `planned_boundary`；`space`／`tone` 共 5–6 條切點規則，舊 `boundary` 仍在 commit 路徑 | 必修 | 已修 | c8fbde4 | CORE 6.1-1、REST M1 |
| C-02 | ht-core/src/session | `core.rs:1108/1316`、`mixed.rs:2524/2713` | `CandidateAction` 已帶 target 與 lane，`apply()` 又從 `live`／`literal_tail`／`in_ja_lane()` 重推一次 | 必修 | 已修 | 7aa8276 | CORE 6.1-2 |
| C-03 | ht-core/src/session | `core.rs:848/894` | `materialize_zh_lane` 與 `flush_zh_lane_for_mixed` 是同一條 lane handoff 的兩份實作 | 必修 | 已修 | 5c0f346 | CORE 6.1-3 |
| C-04 | ht-core/src/session | `mod.rs:1276`、`core.rs:1767/1790` | `finish_composition`／`finalize_lane`／`commit` 各自做一次 finalize、grace 與 clear | 必修 | 已修 | e8275d9 | CORE 6.1-4 |
| C-05 | ht-core/src/session | `mod.rs`、`core.rs`、`mixed.rs`、`key_policy.rs` 等 5 個檔案 | 候選 UI 收尾散落：31×`candidate_window=false`、29×`navigating=false`、26×`keep_candidates=false`、19×`candidate_expanded=false`、39×`highlighted=0` | 必修 | 已修 | 080203f | CORE 6.1-5 |
| C-06 | ht-core/src/session | `mod.rs:497/502/508`、`core.rs:3344`、`composition_model.rs:415` | `unit_pin`／`unit_override`／`ja_units` 是同一畫面的三份真相 | 必修 | 已修 | 8ab5dcf | CORE 6.1-6、CORE 1.1 |
| C-07 | ht-core/src/session | `core.rs:3057/3128`（另 6 個設定點） | `zh_window_dirty` 是手動失效旗標，漏設就用到舊候選 | 必修 | 已修 | 29feabf | CORE 6.1-7 |
| C-08 | ht-core/src/session | `engine/prefix.rs:309`、`input_style.rs:498/513/723/820`、`mod.rs:1048-1061` | 反引號前導有三套實作共用 `symbol_prefix`，哪張標點表生效取決於 `PrefixEngine` 是否 release | 必修 | 已修 | 46e721a | CORE 6.1-8 |
| C-09 | ht-core/src/session | `mod.rs:460-708` | 79 個欄位依生命週期收成 `CandidateUi`／`LiteralState`／`CandidateContext`／`RebuildHints`／`MenuStore`／`RuntimeFlags` | 建議 | 待處理 | - | CORE 6.2-1 |
| C-10 | ht-core/src/session | `mod.rs` 各欄位 | `pending`、`unit_spans`、`locks`、`literal_offset`、`ja_run_keys`、`style` 改成方法或直接讀來源 | 建議 | 待處理 | - | CORE 6.2-2 |
| C-11 | ht-core/src/session | `mixed.rs:1-4368` | 4,368 行生產碼拆成 `ascii_input`／`mixed_plan`／`mixed_candidates`／`mixed_apply`／`mixed_rebuild`／`latin_plan` | 建議 | 待處理 | - | CORE 6.2-3、CORE 2 |
| C-12 | ht-core/src/session | `units.rs:1-1461` | 通用 provenance、注音切分、日文切分拆成 `units/zh.rs`、`units/ja.rs` | 建議 | 待處理 | - | CORE 6.2-4 |
| C-13 | ht-core/src/session | `segments.rs:1-868` | 游標視圖、聲調閘門、片段編輯拆成 `cursor.rs`、`tone_gate.rs` | 建議 | 待處理 | - | CORE 6.2-5 |
| C-14 | ht-core/src/session | `composition_model.rs:44/76/351/365` | `Unit` 併回 `DisplayUnit`，`Composition` 只留 `cursor_unit`，`ja_units` 只留游標 | 建議 | 待處理 | - | CORE 6.2-6、CORE 1.1 |
| C-15 | ht-core/src/session | `key_policy.rs:298-920` | 刪除段 620 行、10 個函式抽成 `delete.rs` 加 `DeleteTarget` | 建議 | 待處理 | - | CORE 6.2-7 |
| C-16 | ht-core/src/session | `input_style.rs:144-261` | 8 組標點表集中成 `PunctuationTable` | 建議 | 待處理 | - | CORE 6.2-8 |
| C-17 | ht-core/src/session | `mixed.rs:1081/1147` | `learn_mixed_languages` 與 `learn_zh_lane_languages` 抽 `learn_zh_evidence()` | 建議 | 待處理 | - | CORE 6.2-9 |
| C-18 | ht-core/src/session | `core.rs:3767/3950/3994` | `rebuild_ja`、`rebuild_ja_live`、`apply_live_plan` 抽 `commit_ja_result()` | 建議 | 待處理 | - | CORE 6.2-10 |
| C-19 | ht-core/src/session | `segments.rs:793`、`core.rs:3694` | `fuzzy_spellings` 與 `fuzzy_variants` 抽 `swap_fuzzy_pairs()` | 建議 | 待處理 | - | CORE 6.2-11 |
| C-20 | ht-core/src/session | `mixed.rs:1350/1716/1856` | 三個 `MixedTarget` 建構抽 `MixedTarget::from_units()` | 建議 | 待處理 | - | CORE 6.2-12 |
| C-21 | ht-core/src/session | `core.rs:2083` | `navigate` 拆成選單／候選／游標三個函式 | 建議 | 待處理 | - | CORE 6.2-13 |
| C-22 | ht-core/src/session | `engine/trait.rs:28-78`、`composition.rs:1141/651`、`session/backends.rs:1-284`、`mod.rs:137/842/1122/203`、`lang.rs:8`、`input_style.rs:53` | 死 API／死設定清理：引擎 P2 介面、`ConvertBackend`、`Mode`、`document_context`、`AsciiInput` 死方法 | 建議 | 待處理 | - | CORE 6.2-14、CORE 3.1、3.2、1.2 |
| C-23 | ht-core/src/session | `mod.rs`：`zh_syllable_keys`、`zh_pending_keys`、`zh_pending_caps` | 注音按鍵收成 `Vec<KeyStroke { ch, caps }>`，少 2 個欄位 | 建議 | 待處理 | - | CORE 1.1 |
| C-24 | ht-core/src/session | `mod.rs`：`cursor_rune`、`pending_cursor` | 游標收成 `Cursor { End, Rune, ZhPending }` | 建議 | 待處理 | - | CORE 1.1 |
| C-25 | ht-core/src/session | `mod.rs`：`accepted_completion`、`suggestion` | 補全收成 `Completion` | 建議 | 待處理 | - | CORE 1.1 |
| C-26 | ht-core/src/session | `core.rs:2619/2893`、`mixed.rs:3191/3946` | `base` 在注音／日文只放穩定前綴，在混打已含 `pending`；同一欄位兩種語意 | 建議 | 待處理 | - | CORE 5.6 |
| C-27 | ht-core/src/session | `mod.rs:526-528/694/850`、`command.rs:38-73`、`mixed.rs:541` | `Session.ctx`／`zh_lm`／`style` 是 `SessionConfig` 的 runtime 複本，`apply_config()` 不同步 | 建議 | 待處理 | - | CORE 5.7 |
| C-28 | ht-core/src/session | `cand_pool.rs:1-462`、`core.rs:3675-3685/4215` | 平行模糊音 pool：有實測門檻（`MIN_TASK_MICROS=50`、`MIN_BATCH_MICROS=1600`）與逐項 parity 測試，刪掉會讓長句模糊音變慢 | 保留 | 保留 | - | CORE 6.3-1、CORE 3.3 |
| C-29 | ht-core/src/session | `composition.rs:76` 與 `User` 標記 | `User` 標記是「哪一段不可改寫」的唯一真相，注音 `locks` 與日文 `UserSegment` 都由它推導 | 保留 | 保留 | - | CORE 6.3-2 |
| C-30 | ht-core/src/session | `units.rs` 的 `keys` | 刪除、候選、重播都要實際按鍵，不能只用顯示字面還原 | 保留 | 保留 | - | CORE 6.3-3 |
| C-31 | ht-core/src/session | `core.rs` 的 `live`、`live_plan` | 日文非同步 debounce 與神經補正是獨立功能，`live_plan` 是重畫快取 | 保留 | 保留 | - | CORE 6.3-4 |
| C-32 | ht-core/src/session | `core.rs` 的 `zh_window`、`fuzzy_cache` | 效能快取；保留，但失效策略改成 key 比對（與 C-07 一起） | 保留 | 保留 | - | CORE 6.3-5 |
| C-33 | ht-core/src/session | `literal` 與 `literal_tail` | 插入點與所有權不同：`literal` 有音節錨點，`literal_tail` 永遠在最後；可收進同一個 struct，不應合成一個字串 | 保留 | 保留 | - | CORE 6.3-6 |
| C-34 | ht-core/src/session | 選單 `recent`／`stats` | 是持久資料，不屬於組字狀態；可以搬出 `Session`，但不要刪 | 保留 | 保留 | - | CORE 6.3-7 |
| C-35 | ht-core/src/session | `mod.rs:465` 的 `engines` | 若 0.2.x 確定要做 P2 就保留；不做則依 CORE 3.1 關掉（與 C-22 同一決策） | 保留 | 保留 | - | CORE 6.3-8 |
| T-01 | ht-tsf | `session.rs:1238-1284`、`service.rs:334-339/992-998`、重設點 `service.rs:587-596/1979-1997/2400-2413/2691-2700` | 組字狀態有三份（`english_state`、`State` 三布林、文件 `composition`），重設清單四份已不同步 | 必修 | 已修 | b1a416f | T1 A1 |
| T-02 | ht-tsf／ht-engine | `ht-tsf/session.rs:1245/2108-2111`、`ht-engine/lib.rs:547-553`、`main.rs:797-804` | 中英模式以 TSF bool 為權威，`Mode::Zh/English` 從 CLI 與設定都到不了，文件仍描述 `--mode en` | 必修 | 已修 | 14b18fe | T1 A2 |
| T-03 | ht-tsf | `session.rs:2111/2123-2125`、`langbar.rs:273-321`、`ht-engine/lib.rs:1239-1245` | 簡體輸出三份狀態；`state_to_snapshot_value` 不輸出 `output_simplified`，`apply_reply` 的覆蓋是無作用往返 | 必修 | 已修 | fdc6204 | T1 A3 |
| T-04 | ht-tsf | `session.rs:1684-1690/1973-2050/884-886` | `available()` 的 `down` 與 `Client.connected()` 是兩套可用性判斷 | 必修 | 已修 | 2b77f19 | T1 A4 |
| T-05 | ht-tsf | `pending.rs:16-245` | `PendingIdle.outstanding` 加半個 header/body 的續讀狀態，讓 async idle 與按鍵不互相污染 | 保留 | 保留 | - | T1 B1 |
| T-06 | ht-tsf | `ipc_retry.rs:21-50` | 單次 IO 逾時（1 s）與整體 deadline 兩層重試，就是 overlapped IO 的語意 | 保留 | 保留 | - | T1 B2 |
| T-07 | ht-tsf | `ipc_budget.rs:19-82`、`session.rs:48-51/1040-1050` | 預算做成 JSON in-band 的 `_ht_key`／`_ht_teardown`，送訊框前再剝掉 | 建議 | 待處理 | - | T1 B3 |
| T-08 | ht-tsf | `session.rs:785-1042`、`ipc.rs:148-679` | `session::Client` 與 `ipc::Client` 各自維護 generation／restart／failure 分類 | 必修 | 已修 | a07f7a1 | T1 B4 |
| T-09 | ht-tsf | `session.rs:708-759` | `Transport` 11 個必要方法加 5 個預設方法，`request_idle`／`send_idle`／`poll_idle` 可收成子 trait | 建議 | 待處理 | - | T1 B5 |
| T-10 | ht-tsf | `service.rs:822-1021` | `present_in_edit` 同時做顯示決策、`edit::apply`、`UiMessage`、`State` 更新、`watch_layout` | 建議 | 待處理 | - | T1 C1 |
| T-11 | ht-tsf | `ui_message.rs:34-39`、`service.rs:963-980`、`ui_window.rs:733-754` | `UiMessage` 同時有 `kind`/`menu_kind`、`title`/`menu_title`，`owner` 沒有讀者，實際只畫 `menu_title` | 建議 | 已修 | ecf5934 | T1 C2、T1 E3 |
| T-12 | ht-tsf | `service.rs:2778-2883/2911-3134/2189-2303` | `OnTestKeyDown`、`OnKeyDown`、`wants_key` 三段幾乎相同的判斷序列，必須手動同步 | 建議 | 待處理 | - | T1 C3 |
| T-13 | ht-engine | `lib.rs:710-954`（`handle`）、`578-643`（`replay_into`）、`1402-1423`（`request_op`） | 兩個 request 分派器已語意分歧：`Select` 越界、Enter commit、`Restore` lane、`Literal` 長度 | 必修 | 已修 | 035821d | T1 D1 |
| T-14 | ht-engine | `lib.rs:840-845/863-868` | `literal` 與 `restore` 的長度檢查是同一段複製，replay 漏掉 | 建議 | 已修 | acfb366 | T1 D2 |
| T-15 | ht-engine | `lib.rs:720-727/728-953` | 握手 allowlist 與分派 `match` 是兩份清單，新 op 只改一邊就會被擋 | 建議 | 已修 | acfb366 | T1 D3 |
| T-16 | ht-engine／ht-tsf | `lib.rs:1387-1394/1479`、`ht-tsf/session.rs:2077-2085` | 三種不同的失敗都回 `ErrorCode::Internal`，外殼無法區分「session 過期」與「引擎壞了」 | 必修 | 已修 | cfc8659 | T1 D4 |
| T-17 | ht-engine | `main.rs:283-295`、`lib.rs:984-990/1113-1125/1213-1216` | 建 session 有四條路徑，各套不同子集（personal seed、`output_simplified`、`session_config`） | 建議 | 待處理 | - | T1 D5 |
| T-18 | ht-engine | `lib.rs:761/776/784/846/870` | `last_key` 在五個分支手動更新，漏寫就讓 health 的 `idle_seconds` 不準 | 建議 | 已修 | acfb366 | T1 D6 |
| T-19 | ht-tsf | `session.rs:1424/1476/1523/1525/1600/1612/1655/1730` | health 有八條路徑、五份快取；按鍵路徑誤送 health 會讓整個 session 進重啟等待（已發生過） | 必修 | 已修 | 3d6f93e | T1 E1 |
| T-20 | ht-tsf | `session.rs:1269-1277`、`service.rs:371`、`candidate.rs:37-41` | 「idle 正在飛」的紀錄有三份，漏 kill 就多送一次 idle 或永遠不輪詢 | 建議 | 待處理 | - | T1 E2 |
| T-21 | ht-tsf | `session.rs:278-341/431-549` | 0c 快照相容層的欄位沒有生產者（`full_width`、`notices`、`reading_hint`、`candidate_title` 等） | 建議 | 已修 | ecf5934 | T1 E4 |
| T-22 | ht-engine | `main.rs:72-99/654-794/455-494/843-886` | CLI 選項在 `Options`、`parse_args`、`child_args`、`print_usage` 各列一次 | 建議 | 已修 | 14b18fe | T1 E5 |
| T-23 | ht-engine | `config.rs:132-198/203-255/269-302` | `EffectiveSettings` 有一批只印不用的欄位（`selection`、`esc_clear`、`space_selects`、`advance_after_select`、`left_shift`） | 必修 | 已修 | 14b18fe | T1 E6 |
| T-24 | ht-tsf | `service.rs:2136-2187`、`hotkey.rs:101-149`、`ht-engine/lib.rs:1145-1168`、`session.rs:1410-1465` | chord 綁定有三個來源（全域、本地、引擎 health），查詢順序與更新時機不同 | 建議 | 待處理 | - | T1 E7 |
| R-01 | ht-core/src/session | `mixed.rs:1004`（`pending_display_with`）、`mixed.rs:3474`（`plan_latin_text`） | 待定按鍵的顯示用 `prototype`／詞表前綴／`mixed_reachable`，實際切分用 `mixed_latin` DP，兩套判斷 | 建議 | 待處理 | - | REST M2 |
| R-02 | ht-core/src/mixed | `mixed.rs:1842/1799/3190`、`mixed_latin.rs:193` | `mixed::Config` 的 `min_english_len`／`prefer_kana` 沒有影響，`spacing`／`max_candidates` 只有 `Router` 讀 | 建議 | 待處理 | - | REST M3 |
| R-03 | ht-core/src/mixed* | `mixed_latin.rs:1`、`mixed.rs:2211`、`ht-cli/diff_cmd.rs:5`、`corpus_cmd.rs:10` | module doc 說「研究原型、預設關閉」，實際是唯一 Latin 分詞器；CLI 文件還留著已刪的 `mixed_latin_split` | 建議 | 待處理 | - | REST M4 |
| R-04 | ht-core/src/session | `mixed.rs:3474/3556/3596/3622/3678/356/463` | 長 run 的凍結與注音鏈重建是一組 6 個互相依賴的中介層，各自決定一次前段／尾巴／字面 | 必修 | 已修 | bf92246 | REST M5 |
| R-05 | ht-core/src/mixed | `mixed.rs:363/2017/2026/720/732/746`、`symbols.rs:160/172/186`、`ja/rewrite.rs:84/97` | `scan`、`Router::segments`／`detect` 沒有生產 caller；全半形寬度轉換有三份 | 建議 | 待處理 | - | REST M6 |
| R-06 | ht-core/src/ja | `personal.rs:246/784/990/53/572/1161/1321`、`personal/ja.rs:6` | `ja::personal` 有一整套舊 `Store`／`Learner`／`Converter` 與第二個 `personal.ja.json` 路徑，生產只用 `UnifiedLearning` | 建議 | 已修 | 7cb1066 | REST J1 |
| R-07 | ht-core/src/ja | `lm.rs:51`、`decode.rs:1175/1181/1442` | `0CJLM001` LM 整套沒有生產者，`with_lm` 只在測試呼叫 | 建議 | 已修 | 7cb1066 | REST J2 |
| R-08 | ht-core/src/ja | `decode.rs:656/682/1085-1121` | `JaLearning`／`JaVerifier` 與 5 個 builder 沒有 caller，實際只有 reranker 會跑 | 建議 | 已修 | 7cb1066 | REST J3 |
| R-09 | ht-core/src/ja | `live.rs:348/372/386/391`、`ht-engine/config.rs:294`、`ht-cli/cli.rs:473-525` | live 有三種控制策略與 17 個 config 欄位，產品只跑 default deferred 一條 | 建議 | 待處理 | - | REST J4 |
| R-10 | ht-core/src/ja | `live.rs:1-20/425`、`ht-engine/loader.rs:1220` | live 文件寫「預設關閉」，`Config::default` 與設定預設都是開啟 | 建議 | 已修 | 7cb1066 | REST J5 |
| R-11 | ht-core/src/session | `core.rs:3950/3967/4037`、`core.rs:3787` | live 路徑傳 `JaContext::default()`，非 live 傳 `self.committed`；同一句在 live 與 sentence 看到不同文脈 | 必修 | 已修 | e7cc720 | REST J6 |
| R-12 | ht-core/src/ja | `rewrite.rs:497/526/591/840`、`ht-settings/settings.rs:318/1555` | `Rewriter` 候選產生器與 `ja-symbols` 設定沒有接上，約 300 行死碼 | 建議 | 已修 | 7cb1066 | REST J7 |
| R-13 | ht-core/src/session／ht-core/src/ja／ht-cli | `core.rs:3780-3850`、`live.rs:2052/2484`、`converter.rs:403/461/496/504` | 日文門檻準備（`results_with_gap`、`mean_candidates`、成本差）在 session／live／CLI 三份；CLI 另重寫 `live_display`／`clause_units`／`is_punctuation` | 必修 | 已修 | 1b3c01a | REST J8、REST C2 |
| R-14 | ht-settings | `settings.rs:266/1465/1542/1567/1599`、`profile_rules.rs:25`、`ht-settings-ui/options.rs` | 量化：35 個持久化欄位、48 個可 `set` 的 key、UI 只露 8 項、18 個 key 沒有 runtime 讀者 | 保留 | 保留 | - | REST S0 |
| R-15 | ht-settings | `settings.rs:1465/1542/1567/1599`、`profile_rules.rs:25`（18 個 key 見 REST S1 表） | 18 個有 spec 但沒有 runtime 讀者的設定 key（含 7 個 `style-*`、`ja-model`、`model-*`、`preview-0-2`） | 必修 | 已修 | 9e59fc2 | REST S1 |
| R-16 | ht-settings／ht-engine | `settings.rs:306/826/837/842`、`ht-engine/config.rs:250/299` | `shift-symbol-halfwidth=all` 在引擎層只剩 bool，第三個值只改兩個衍生旗標 | 建議 | 待處理 | - | REST S2 |
| R-17 | ht-settings／ht-engine | `settings.rs:56/1494`、`ht-engine/config.rs:244/178` | `output-variant=shinjitai` 被接受，投影成 `output_simplified: false`，實際輸出正體 | 建議 | 待處理 | - | REST S3 |
| R-18 | ht-core/src/inputstyle／ht-settings | `inputstyle.rs:35/134`、`session/input_style.rs:453/788/887/897/943`、`profiles.rs:24` | `Rules` 11 個欄位只讀 3 個、`Behavior` 13 個欄位只讀 4 個（其中一個只觸發警告） | 建議 | 待處理 | - | REST S4 |
| R-19 | ht-settings／ht-engine／ht-tsf | `docs/port/settings.md:52`、`config.rs:236`、`main.rs:252/306`、`ht-tsf/session.rs:1718` | 文件說 `start_mode` 已忽略，runtime 仍用它決定開機是否英文 | 建議 | 待處理 | - | REST S5 |
| R-20 | ht-settings-ui／ht-engine | `ht-settings-ui/data.rs:19/22-27/95`、`ht-engine/loader.rs:45/48/479` | UI 重抄一份 Jinen tokenizer 的探測順序與三個路徑常數 | 建議 | 已修 | fb3cc05 | REST S6 |
| R-21 | ht-cli | `diff_cmd.rs:433-1166`、`corpus_cmd.rs:1097-1658` | `Case`／`Bucket`／`classify`／`describe` 等約 500 行是複製貼上 | 建議 | 已修 | fb3cc05 | REST C1 |
| R-22 | ht-cli | `ht-cli/src/data.rs:1-240` | 載入全部委派 `ht_engine::loader`，個人資料用 `PersonalStore`，沒有另寫格式 | 保留 | 保留 | - | REST C3 |
| R-23 | ht-proto／ht-tsf | `ht-proto/lib.rs:428-473/43`、`ht-tsf/session.rs:518` | `candidates` 與 `details` 靠索引對齊；`cursor` 與 `cursor_rune` 是兩組平行游標 | 建議 | 待處理 | - | REST P1 |
| R-24 | ht-proto／ht-engine | `ht-proto/lib.rs:303-315`、`ht-engine/lib.rs:36` | `Restore` 的 `lane` 與舊 `japanese` 是同一件事的兩個表示法 | 作廢 | 已刪（v7） | - | REST P2 |
| R-25 | installer | `hachitype.iss:112-175`、`build.ps1:313` 之後、`check-payload.py:96-210`、`validate-linux.sh:137-198` | 同一份 payload 有 4 份檔案清單，靠驗證腳本互相對齊 | 建議 | 已修 | 42be116 | REST I1 |
| R-26 | installer | `hachitype.iss:269-716`、`build.ps1`、`ht-tip-register/src/platform.rs:482`、`post-install-doctor.ps1` | Windows 升級／反安裝的停止流程分散 4 處（檔案讓開、停 TSF host、`--stop`、強制結束） | 保留 | 保留 | - | REST I2 |
| R-27 | installer | `installer/__pycache__/check-payload.cpython-312.pyc` | Python bytecode 進版控，`.gitignore` 沒有 `__pycache__/`、`*.pyc` | 建議 | 已修 | 6883a20 | REST I3 |
| R-28 | .github/workflows | `ci.yml:189/399/478/806` 等、`release.yml:46-87/135-233/89-327` | 資料包 cache／下載／檢查各重複 3–4 次，版本解析兩份，release 重抄 CI 的 build job | 建議 | 待處理 | - | REST I4 |
| R-29 | .github/workflows／installer | `ci.yml:1054-1600`、`post-install-doctor.ps1`、`validate-linux.sh` | `install-smoke` 超過 500 行，但這是唯一驗證 setup.exe、TSF 註冊與反安裝的端到端測試 | 保留 | 保留 | - | REST I5 |

## crate 佈局（K-01–K-08）

來源是 `port/crate-layout.md` 的 A–H。這一節只追蹤 crate 名稱、邊界與拆分順序，不重複上面 88 列的技術判斷。P1／P2／P3 是重構優先序，與 0.2.0 必修範圍分開看。

| ID | 對應 | 位置 | 一句話說明 | 優先 | 狀態 | 依賴 | 來源 |
|---|---|---|---|---|---|---|---|
| K-01 | A | `crates/ht-transport/`、根 `Cargo.toml`、`ht-tsf`／`ht-engine`／`ht-tsf-smoke` 的 `use` 與文件 | `ht-windows` 改名 `ht-transport`，名稱反映跨平台 local socket | P1 | 已修（`crate-layout-p1`，`ffdde12`） | 無 | crate-layout A |
| K-02 | B | `crates/ht-tsf-smoke/`、`installer/`、`.github/workflows/ci.yml`、文件 | `ht-tsf-smoke` 改名 `ht-tsf-doctor`，對齊出貨診斷角色 | P2 | 待處理 | 無 | crate-layout B |
| K-03 | C | `crates/ht-linux/`、`crates/ht-mac/`、根 `Cargo.toml`、adapter 文件 | 刪除沒有依賴者的平台空殼，adapter 改用平台名稱 | P1 | 已修（`crate-layout-p1`，`1bd19b3`） | 無 | crate-layout C |
| K-04 | D | `crates/ht-proto/`、`crates/ht-core/`、wrapper 的 `use` | 切斷 `ht-proto -> ht-core`，client 不再建置推論堆疊 | P1 決策、P2 實作 | 待處理（待 B 階段決策） | K-01、K-03 | crate-layout D |
| K-05 | E | 新 crate `ht-input-rules`、`ht-core/src/inputstyle.rs`、`ht-settings/` | 抽出 `ht-input-rules`，切斷 `ht-settings -> ht-core` | P2 | 待處理 | 無 | crate-layout E |
| K-06 | F | `ht-core/src/{zh,ja,mixed*}`、`crates/ht-zh`、`crates/ht-ja`、`ht-en`（未建） | 語言 crate 對稱化，core 只留 router 與通用 session | P3 | 進行中（`model-split` 已搬模型，runtime 未搬） | K-05、K-08、語言引擎 P2 | crate-layout F |
| K-07 | G | `crates/ht-infer`、`crates/ht-zh`、`crates/ht-ja`、`ht-core/src/model_set.rs` | `ht-model` 拆成 `ht-infer` 與語言模型 crate | P2 | 進行中（`model-split` 已拆模型，core 仍直接依賴 `ht-zh`／`ht-ja`） | K-04 | crate-layout G |
| K-08 | H | `crates/ht-cli/`、`installer/`、`scripts/gen-rust-notices.py` | `ht-cli` 產品 bin 與開發 bin 分家 | P3 | 待處理 | 無 | crate-layout H |

## 必修（0.2.0 前）

依風險排序：先放「已經在產生錯誤或會靜默送錯內容」的項目，再放「重複實作、下次改動必踩」的項目，最後才是機械性大量替換。風險欄與修法欄取自來源 review，未新增判斷。

| 順序 | ID | 位置 | 為什麼 | 修法 | 風險 |
|---:|---|---|---|---|---|
| 1 | C-01 | `mixed.rs:693/764/816/863/899`、`core.rs:441` | 數字鍵可能落到候選選字而不是補聲調；`space`／`tone` 對一聲空白與長 run 的處理不同；舊 `boundary` 仍在 commit 路徑，是 R2／R14／R23 這類 bug 的來源 | 先讓 `tone_completes()` clone `AsciiInput` 後呼叫 `tone()`，用「pending 是否變短」判斷；再抽 `classify_pending(&self, key) -> PendingClass` 讓 `space`／`tone`／`tone_completes` 走同一入口，`long_run` 與 `planned` 只留內部分支 | 低（第 1 步）／中（第 2 步，需補邊界 corpus） |
| 2 | T-13 | `ht-engine/lib.rs:710-954/578-643/1402-1423` | 升級重播會遺失 commit 文字或重複提交；`Select` 越界在 live 與 replay 回不同 handled | `fn apply(session, request, policy: Apply) -> Response`，`handle` 與 `replay_into` 都呼叫；`request_op` 用 `Request` 的 serde tag 推導 | 高；replay 測試目前只覆蓋學習抑制 |
| 3 | T-01 | `ht-tsf/session.rs:1238-1284`、`service.rs:334-339/992-998`、4 個重設點 | 改一個路由條件要同步 6 處；漏清 `eaten` 會誤判按鍵已吃，`composing` 與文件不一致會吞 Enter | `State` 只留 `Session` 一份，三個布林改成方法；文件端另立 `composition_applied`；重設收斂成 `clear_focus_scope(reason)` | 高；四份清單已不同步 |
| 4 | C-06 | `mod.rs:497/502/508`、`core.rs:3344`、`composition_model.rs:415` | 同一畫面多份真相，選字後可能被舊 draft 蓋回 | 先合併 `unit_pin` 與 `unit_override`，`ja_units` 留到 C-14 一起處理 | 高 |
| 5 | R-11 | `core.rs:3950/3967/4037` | `ja_live` 預設開啟，live 與 sentence 對同一句看到不同文脈（例如「はし」少了左文訊號） | 把 `self.committed.clone()` 傳進 `live.input` 與 `apply_live_plan` 的 `decoder.results`；若刻意不做跨句文脈，在 doc 明寫並加 `use_document_context: false` | 中高；需 live 與 sentence 對照測試 |
| 6 | T-19 | `ht-tsf/session.rs` 8 個 health 入口 | 按鍵路徑送 health → 引擎慢 → 150 ms 或重啟等待，實機已發生 | 一個 `HealthCache { info, generation, at }` 加 `ensure_health(freshness)`；按鍵路徑只讀快取，`OnSetFocus`／`Activate` 才刷新 | 中 |
| 7 | R-04 | `mixed.rs:3474/3556/3596/3622/3678/356/463` | 長 run 每個 helper 各自決定一次前段／尾巴／字面，DP 邊界一動要跑 5 個 helper 與延遲測試 | 收成 `plan_tail_with_frozen_prefix`，由 `plan_input` 支援 offset；做不到至少集中到一個子 module | 高；影響延遲與已顯示漢字穩定度 |
| 8 | T-23 | `ht-engine/config.rs:132-198/203-255/269-302` | 使用者以為設定有效，實際不影響行為（含 `space_selects` 已停用、`advance_after_select` 由外殼處理但 TSF 沒讀） | 刪掉或標 `#[serde(skip)]` 並從 `--print-settings` 移除；要留契約就在文件標「僅輸出」 | 中 |
| 9 | T-02 | `ht-tsf/session.rs:1245/2108-2111`、`ht-engine/lib.rs:547-553`、`main.rs:797-804` | `--mode en` 實際拿到 Mixed，英文 direct commit 行為與文件不符 | 刪 `--mode` 或讓它直接寫 `effective.start_mode`；刪不可達的 `Mode` 分支並同步文件 | 中 |
| 10 | R-13 | `core.rs:3780-3850`、`live.rs:2052/2484`、`converter.rs:403/461/496/504` | `ht-cli eval` 是 release gate，卻與 production 走不同準備邏輯 | 在 `ht-core` 加 `decode_with_gate(decoder, reading, ctx, n, learning) -> (results, decision)`，session／live／CLI 共用；`live_display` 與 `clause_units` 一併抽到 core | 中；需 golden 對照 |
| 11 | R-15 | `settings.rs:1465/1542/1567/1599`、`profile_rules.rs:25` | schema 3 若要當穩定契約，現在是移除死 key 的最後時機 | 18 個 key 移到 `RETIRED_KEYS` 或刪 spec；保留有 runtime 讀者的 legacy alias（`selection`、`ja-live-conversion`、`left-shift`、`language`、`output-simplified`）；`space-selects` 一併退休 | 中；需 release note，CLI 設過舊 key 會開始報錯 |
| 12 | C-02 | `core.rs:1108/1316`、`mixed.rs:2524/2713` | action 說一套、`apply` 做另一套；新增 lane 或拿掉 `live` 就要改 `apply` | `ApplyKind` 擴充成 `Menu`／`Run`／`Insert`／`TypedReplace`／`UnitReplace`／`JaLiteralUnit`／`JaUnitFix`／`LiteralToken`，由 `candidate_action()` 填好，`apply()` 只 `match kind` | 中；先把現有分支寫成測試 |
| 13 | C-03 | `core.rs:848/894` | 新增組字欄位要在兩邊各清一次，漏清就殘留 | 合成 `handoff_zh_lane(extra: Option<(char, bool)>, record_literal: bool)`，保留「`materialize` 重播 `literal`」與「`flush` 記 `literal_spans`」兩個差異 | 中 |
| 14 | C-04 | `mod.rs:1276`、`core.rs:1767/1790` | 標點、空格、簡體可能套兩次或漏套；`clear_composition()` 被呼叫兩次 | `finalize_lane()` 只產生 pending 字串，`commit()` 只取走 pending、套 `output_text`、清狀態、記 grace；`clear_composition()` 從 `finalize_lane()` 拿掉 | 中；先確認 `pending_commit` 路徑 |
| 15 | T-03 | `ht-tsf/session.rs:2111/2123-2125`、`langbar.rs:273-321` | 狀態列與實際輸出可能不同步；切換簡體要動 5 處 | TSF 只留一個 `Option<bool>`，以 health／回覆更新；langbar 不自存，只讀 service 查詢結果 | 中 |
| 16 | T-16 | `ht-engine/lib.rs:1387-1394/1479`、`ht-tsf/session.rs:2077-2085` | `Close` 後再送一鍵會多一次失敗往返與 150 ms 延遲；log 分不出原因 | `NotHandshaked`／`Ownership` 各給明確 code；TSF 對 Ownership 直接重開 session，不設 restart | 中 |
| 17 | T-04 | `ht-tsf/session.rs:1684-1690/1973-2050` | `available()` 在 `down && client.connect()` 就清 `down`，transport 還持有 handle 時沒有健康證明 | 刪 `down`，統一問 `Client` 的 `connected`／`restart_pending`／`last_failure`，`available()` 改成 `client.usable()` | 中 |
| 18 | T-08 | `ht-tsf/session.rs:785-1042`、`ipc.rs:148-679` | 兩層各自判斷「引擎正在切換」，可能上層保留重播、下層已丟 pending | 由 `ipc::Client` 單獨擁有 generation／restart／failure；`session::Client` 只留測試 seam，`Transport` 方法數 12 降到 7 | 中高；重播策略要靠兩層一致 |
| 19 | C-05 | 5 個檔案、上述 5 種歸零賦值 | 漏一個就 stale，是最常重複的 bug 形狀 | 純機械替換（先收成 C-09 的 `CandidateUi` 再換，或先加 helper 統一關閉） | 低但量大；`mod.rs` 180 個測試 |
| 20 | C-07 | `core.rs:3057/3128`、6 個設定點 | 漏設就用到舊候選；與 `fuzzy_cache` 的 key 比對策略不一致 | 改成 key 比對（readings＋locks＋literal＋edit＋pending），刪 `zh_window_dirty` | 中 |
| 21 | C-08 | `engine/prefix.rs:309`、`input_style.rs:498/513/723/820`、`mod.rs:1048-1061` | 新增一個標點要改 3–4 處；`mod.rs:1057` 的 else-if 分支實際不可達 | 標點表集中到 `PrefixEngine`，由它回 `PrefixEffect::Display/Replace`，`Session` 只寫入組字；`symbol_prefix` 可消失 | 中；先補微軟／標準 style 等價測試 |

### 完成條件（必修）

- 21 項狀態都是 `已修`，且每列都填了 commit。
- 有行為改變的項目附對照測試：C-01 需邊界 corpus、T-13 需 replay 與 live 的等價測試、R-11 需 live 與 sentence 對照、C-06 需注音與日文釘住的失效條件測試。
- C-06 允許分階段：`unit_pin`／`unit_override` 完成即算本階段完成，`ja_units` 的收斂交由 C-14 追蹤，但要在 C-06 備註寫明。
- C-05 完成時 `candidate_window=false`、`navigating=false`、`highlighted=0` 等歸零賦值只出現在單一 helper／`CandidateUi` 內。
- 沒有新增的技術判斷只出現在本文件而沒回到來源 review；若修法偏離來源，需在「更新記錄」寫理由。

## 建議（0.2.x）

依區域分組。狀態與 commit 見總表；尚未處理的項目仍待排入。

**ht-core/src/session｜欄位與生命週期**

- `C-09` 欄位群組化：`CandidateUi`、`LiteralState`、`CandidateContext`、`RebuildHints`、`MenuStore`、`RuntimeFlags`。
- `C-10` 衍生欄位改方法：`pending`、`unit_spans`、`locks`、`literal_offset`、`ja_run_keys`、`style`。
- `C-23` 注音按鍵收成 `Vec<KeyStroke { ch, caps }>`。
- `C-24` 游標收成 `Cursor { End, Rune, ZhPending }`。
- `C-25` 補全收成 `Completion`。
- `C-27` 把資料依賴（`lexicon`、`personal`、`ctx`、`zh_lm`、`english`、`ja`）從 `SessionConfig` 拆出，或讓 `apply_config()` 明確同步 runtime 欄位。

**ht-core/src/session｜模組邊界與重複**

- `C-11` 拆 `session/mixed.rs`（4,368 行生產碼）。
- `C-12` 拆 `units.rs` 成 `units/zh.rs`、`units/ja.rs`。
- `C-13` 拆 `segments.rs` 成 `cursor.rs`、`tone_gate.rs`。
- `C-14` `Unit` 併回 `DisplayUnit`，`ja_units` 只留游標。
- `C-15` `key_policy.rs` 刪除段抽 `delete.rs` 加 `DeleteTarget`。
- `C-16` 8 組標點表集中成 `PunctuationTable`。
- `C-17` 注音學習抽 `learn_zh_evidence()`。
- `C-18` 日文重建抽 `commit_ja_result()`。
- `C-19` 模糊音抽 `swap_fuzzy_pairs()`。
- `C-20` `MixedTarget` 建構抽 `from_units()`。
- `C-21` `navigate` 拆成選單／候選／游標三個函式。
- `C-26` `base` 語意分岔：改名 `converted_base` 或在 `composed_text()` 明確分兩種 lane 規則。
- `C-22` 死 API／死設定清理（引擎 P2 介面、`ConvertBackend`、`Mode`、`document_context`、`AsciiInput::display/syllables`、`space_inserts_space`）；與 C-35 的 P2 決策一起做。

**ht-tsf／ht-engine**

- `T-07` `ipc_budget` 的 in-band 標記改成參數（`Transport::request(request, budget)`）。
- `T-09` `Transport` 收窄，idle 三方法合成子 trait。
- `T-10` `present_in_edit` 拆成「套文件」與「建 `UiMessage`」。
- `T-11` `UiMessage` 選單／標題欄位收成一組並刪死欄位。
- `T-12` 按鍵政策三段收成 `route_key(vk, lparam, phase) -> KeyRoute`。
- `T-14` 長度檢查抽 `check_len(op, len, max)`。
- `T-15` 握手 allowlist 改成 `Request::requires_hello()`。
- `T-17` 建 session 四條路徑收成 `Engine::make_session()`。
- `T-18` `last_key` 在 `with_current` 統一更新。
- `T-20` idle 三份紀錄收成 `IdleFlight { ticket, timer, deadline }`。
- `T-21` 0c 快照相容層死欄位：能刪就刪；若全形還要，先讓引擎在 wire 回報 `full_width`。
- `T-22` CLI 選項表：一個 `Opt { flag, takes_value, forward_to_child, help }` 表同時產生 `Options` 與 help。
- `T-24` chord 三來源收成 `ChordRouter` 單一查詢。

**ht-core/src/mixed／ja**

- `R-01` 待定顯示直接採用 `plan_latin_text` 對 `typed` 的結果，規劃不了才退回舊 `pending_display_with`。
- `R-02` 刪 `min_english_len`／`prefer_kana`；`spacing`／`max_candidates` 搬到 `Router` 專用設定。
- `R-03` 修正 `mixed_latin` 的 module doc 與 CLI 的 `mixed_latin_split` 字樣。
- `R-05` 刪 `mixed` 的寬度三函式並統一到 `crate::symbols`；`scan` 移到 test support；`detect`／`segments` 標明批次診斷用。
- `R-06` 刪 `ja::personal` 的舊 `Store`／`Learner`／`Converter` 與 `personal/ja.rs`，只留 `UnifiedLearning`；需要舊資料就做一次性 importer。
- `R-07` 刪 `ja::lm` 或移到實驗 feature。
- `R-08` 刪 `JaLearning`／`JaVerifier` 與 5 個沒有 caller 的 builder，保留 reranker。
- `R-09` live 只留 default deferred 路徑，其餘移到 CLI 實驗設定。
- `R-10` 修正 live 的 doc 為「預設開啟」，並在 `Config` 欄位註解寫清楚。
- `R-12` `Rewriter` 接進日文候選並用 `ja_symbols` 控制，或刪掉 `Rewriter`／`append`／`Symbols` 與 `ja-symbols` spec。

**設定**

- `R-16` `shift-symbol-halfwidth=all` 接進 `EffectiveSettings` 與 `SessionConfig.style`，或移除 `all`。
- `R-17` `output-variant=shinjitai` 接進輸出層，或移除。
- `R-18` `Rules` 縮到 3 個真正生效的欄位（或把其餘接上），`Behavior` 只留 flat settings 已有 runtime 的欄位。
- `R-19` 更新 `docs/port/settings.md`：`start_mode`／`toggle_key`／`left_shift` 標「外殼仍讀」，`mixed_input` 單獨列為忽略。
- `R-20` Jinen tokenizer 探測抽到 `ht-data`（或至少共用 `ht-engine` 的常數），UI 只把 `Err` 轉成缺件提示。

**ht-cli／ht-proto／installer／workflows**

- `R-21` 抽 `ht-cli/src/segment_diff.rs`，只留 `Case`／`Bucket`／`classify`／JSON 輸出。
- `R-23` engine 加一個 constructor 從單一 `Vec<Candidate>` 同時產生 `candidates` 與 `details`，debug build 加 `assert_eq!(len)`；協定 v4 再合併。
- `R-25` `hachitype.iss` 的 `[Files]` 由 manifest 與 legal 清單生成，`check-payload.py` 保留當 drift detector；`build.ps1` staging 讀同一份清單。
- `R-27` `git rm -r --cached installer/__pycache__`，`.gitignore` 加 `__pycache__/`、`*.pyc`。
- `R-28` 資料包流程抽 composite action，版本解析抽 `scripts/version.py`，release 用 `workflow_call` 重用 CI build job。

### 完成條件（建議）

- 該節每一列不是 `已修`，就是被明確改判成 `保留` 並在更新記錄寫理由；不允許長期停在 `待處理` 而沒有備註。
- `C-22` 完成時，`engine/` 的 27 個 `#[allow(dead_code)]` 與 `backends.rs` 都有對應處置（刪除、`cfg(test)` 或接上）。
- `C-11`～`C-13` 完成時，被拆出的檔案各自有獨立測試入口，且 `session/mod.rs` 不再直接包含這些責任的實作。
- `R-28` 完成時，ci 與 release 的資料包步驟只剩一份定義。

## 保留

| ID | 位置 | 理由（原文重點） |
|---|---|---|
| C-28 | `cand_pool.rs:1-462` | 效能最佳化，門檻 `MIN_TASK_MICROS=50`、`MIN_BATCH_MICROS=1600` 有實測依據，且與序列版有逐項 parity 測試；刪掉會讓長句模糊音變慢。要做的只有把共用解碼器抽一層，不要推廣到其他候選路徑。 |
| C-29 | `Composition` 的 `User` 標記 | 這是「哪一段不可改寫」的唯一真相；注音 `locks` 與日文 `UserSegment` 都由它推導，不是重複狀態。 |
| C-30 | `units` 的 `keys` | 刪除、候選、重播都要用實際按鍵，不能只用顯示字面還原（還原會丟失 Caps 與按鍵順序）。 |
| C-31 | `live`／`live_plan` | 日文非同步 debounce 與神經補正是獨立功能；`live_plan` 是 debounce 到期重畫的快取，不是第二份真相。 |
| C-32 | `zh_window`／`fuzzy_cache` | 都是效能快取。保留，只把失效改成 key 比對（與 C-07 同一個方向）。 |
| C-33 | `literal` 與 `literal_tail` | 插入點與所有權不同：`literal` 有音節錨點，`literal_tail` 永遠在最後。可以收進同一個 struct，但不應合成一個字串。 |
| C-34 | 選單 `recent`／`stats` | 是持久資料（符號與表情的使用順序、分數），不屬於組字狀態；可以搬出 `Session`，但不要刪。 |
| C-35 | `engines` | 若 0.2.x 確定要做 P2 就保留；若不做，依 CORE 3.1 用 `cfg` 關掉生產路徑的 P2 介面。這是產品決策，不是死碼清理。 |
| T-05 | `pending.rs:16-245` | `PendingIdle.outstanding` 與半個 header/body 的續讀是 async idle 與按鍵交錯的真實限制；10 個測試覆蓋五種錯位。要補的是文件化「`outstanding` 由 transport 擁有」。 |
| T-06 | `ipc_retry.rs:21-50` | 單次 IO 逾時（1 s）與整體 deadline 是 overlapped IO 的必要區分，拿不掉。 |
| R-14 | `ht-settings` 全體 | 這是量化資料（35 欄位／48 spec key／UI 8 項／18 個死 key），本身不是修改項；保留作為 R-15 的依據，schema 變動時要同步更新數字。 |
| R-22 | `ht-cli/src/data.rs:1-240` | 只做 CLI 專屬路徑解析、個人資料讀寫與錯誤轉換，載入全部委派 `ht_engine::loader`；這一層是正確的膠水。 |
| R-24 | `Restore` 的舊 `japanese` 欄位 | ~~保留到 0.3~~ 作廢（2026-12-08，使用者決策）：協定 v7 整個刪除 `restore` op，重連時把組字 commit 給應用程式再清空；「保留舊欄位」的前提消失。 |
| R-26 | `installer` 的 Windows 停止與檔案讓開流程 | Windows 檔案鎖與 TSF 註冊的現實限制，不是過度抽象；真正的成本是流程分散。保留，但把 process 清單收斂到 `ht-engine --stop` 一個入口。 |
| R-29 | `install-smoke`（`ci.yml:1054-1600`） | 唯一驗證 setup.exe、引擎自動啟動、TSF 註冊、語言清單與反安裝的端到端測試，Linux 靜態驗證取代不了；只抽走重複的資料包下載與版本解析。 |

### 完成條件（保留）

- 這一節的項目不改動程式；只在下列情況重新分類，並在更新記錄寫理由：
  - 前提消失（例如 C-35 的 P2 決策確定不做 → 轉 `建議` 走 C-22；C-28 的門檻實測失效 → 重新評估；R-24 的 op 已隨 v7 刪除 → 作廢）。
  - 外部契約改變（R-26 的停止流程收斂完成）。
- 保留項仍然要有位置與理由；不接受只寫「保留」而沒有理由的列。

## 更新記錄

| 日期 | ID | 變更 |
|---|---|---|
| 2026-12-03 | 全部 | 由 `review-core.md`、`review-tsf.md`、`review-rest.md` 合併建立；91 個來源項目併成 88 列。 |
| 2026-12-04 | K-01–K-08 | 新增 crate 佈局追蹤表，來源為 `port/crate-layout.md` A–H；P1／P2／P3 與 0.2.0 範圍分開看。 |
| 2026-12-04 | C-01、T-02、T-11、T-14、T-15、T-18、T-21、T-22、T-23、R-06、R-07、R-08、R-10、R-12、R-15、R-20、R-21、R-25、R-27 | 依 `git log main` 把已完成項目改成 `已修` 並填 commit；C-03／C-04／C-07 的實作在 `core-zh`，尚未併入 `main`，標 `進行中`。 |
| 2026-12-04 | K-01、K-03 | `crate-layout-p1` 完成 `ht-windows` → `ht-transport` 與刪除 `ht-linux`／`ht-mac`；K-01／K-03 改 `已修`。 |
| 2026-12-04 | C-06 | 第一階段完成：`unit_pin` 併入 `unit_override` 的階段快照（`UnitOverride::{Pending, Applied}`）；`ja_units` 依完成條件留給 C-14。 |
| 2026-12-08 | R-24 | 使用者決策：協定 v7 刪除 `restore` op（重連時把組字 commit 給應用程式再清空，與失焦同一語意）。「保留舊 `japanese` 欄位到 0.3」的前提消失，改 `作廢`。 |

## 更新規則

1. 修完一項：把狀態改成 `已修`，並在**同一列**補 commit 短 hash；不要另開一列、不要重排順序。
2. 動工但未完成：狀態 `進行中`，備註寫分支或 PR；超過一個 release 沒動就回到 `待處理` 並記原因。
3. 只改狀態與 commit 時，不要動「一句話說明」與「位置」；若位置已漂移，改成新位置並在更新記錄寫「位置更新」。
4. 改判類別（`建議` ↔ `必修`、`保留` → `建議`）必須在更新記錄寫理由與決策者，不能只改表格。
5. 新增項目：沿用對應前綴的下一個號碼，`來源` 填新 review 的編號；與既有項目重複時合併，來源欄並列兩個編號，並在「合併對照」補一列。
6. 編號不重用、不重排；刪除的項目保留列並把狀態改成 `已修` 加「作廢」備註，讓歷史對得上。
7. 每次 release 前檢查：必修節是否全 `已修`、`進行中` 是否有主、來源 project 數與合併對照是否仍然一致（91／88）。
