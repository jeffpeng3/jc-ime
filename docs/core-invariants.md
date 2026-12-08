# core 不變式與固定 pipeline

> 狀態：Phase 0 規格，2026-12-06 凍結。基準是 `main` 的 `05b863e`。
> 這份文件只定義目標與判準；現況對照只出現在 §3 的型別映射與 §9 的遷移表。
> 與 `docs/port/language-engines.md`、程式註解或舊 review 衝突時，以本文件為準；
> 但使用者約定的行為不變：按鍵手感、候選順序、Enter 語意、游標行為。

## 1. 目的

目前同一串按鍵會因為「這次組字被歸到哪個 lane」而被不同規則解釋：`zh_lane`、
`ja_run`、`ja_only` 三個布林加上 `press_char_zh()`／`press_char_ja()`／
`press_char_ascii()` 三條分派，各自維護游標、候選範圍、刪除與重建；結果是修好注音
的邊界就弄壞日文，修好日文的長 run 就弄壞英文混打。本文件定義一組不可協商的不變式
與一條固定的請求 pipeline，之後所有修改——hotfix、重構、新語言——都以這份文件為準。
只要不動不變式、不改使用者看得到的行為，實作方式都是自由的。

## 2. 原則與彈性

| 不可變（invariant） | 為什麼 |
|---|---|
| 游標只由 core 改，且永遠是插入點 | 語言只提議邊界；三套游標表示（rune、注音音節格、日文 byte）是現況最大的分歧來源。 |
| Unit 不可變，apply 是 delete + insert | 就地改 `surface` 會讓 `keys` 與顯示失去對應，候選、undo、重播全部只能靠猜。 |
| keys 全程保留 | 刪除、候選、handoff 都要原始按鍵；從 `surface` 反推 `keys` 不可逆。 |
| User unit 不被 auto 覆蓋 | 使用者選過的字是承諾；`idle`、`live`、重轉都只能動 `Auto`。 |
| segments 覆蓋整段 preedit | 有洞就找不到 target，候選與刪除會落到錯的 unit。 |
| State 一定帶 committed 與明確 handled | 「有沒有處理這一鍵」不能靠 bool 推測，否則外殼會重送或吞鍵。 |
| 候選範圍由 core 定為 cursor..end() | 候選範圍必須跟游標一致，不能由語言或 lane 自行放大縮小。 |
| 記憶 key 是 reading + context | 沒有 context 的學習會把不同句子的同音詞混在一起；`lang` 與 `surface` 只是 namespace。 |

| 可變（實作自由） | 界線 |
|---|---|
| 語言怎麼把 keys 變成 reading | 只能在中間值裡做；不得寫回 `Unit.keys` 或改游標。 |
| 候選怎麼排序（在記憶之上） | 排序可調，但 `User` 位置與 `cursor..end()` 範圍不可調。 |
| 各語言的 commit 單位（音節／文節／run） | 由 `commit_unit()` 宣告，回傳的是 `UnitRange`，不是新的 `Unit` 種類。 |
| 並行的粒度與執行緒數 | 只要合併順序由固定排序鍵決定，執行緒數與 timeout 可以調整。 |

灰色地帶的判準：如果一個改動會讓同一串 keys 在「有沒有先按過某鍵」之後得到不同的
`units` 或候選範圍，它就是在動不變式，不是在實作自由。

## 3. 型別

以下是目標型別；Phase 3 起逐步採用的就是這些形狀，Phase 4 完成替換。

```rust
pub struct Unit {
    pub keys: Arc<str>,          // 不可變，原始按鍵
    pub surface: Arc<str>,       // 不可變，顯示字
    pub lang_script: LangScript,
    pub provenance: Provenance,  // Auto | User
}

pub struct Cursor { pub unit: usize, pub offset: u16 }
pub struct UnitRange { pub start: usize, pub end: usize }

pub enum LangScript { ZhBopomofo, ZhHan, JaKana, JaHan, EnLatin, Literal }
pub enum Provenance { Auto, User }
```

- `Cursor.unit` 是 unit 索引；`offset` 是該 unit `surface` 內的 UTF-8 位元組位移，必須
  落在 char boundary。`offset > 0` 代表游標在 unit 中間；要插入或刪除時由 core 把該
  unit 拆成 delete + insert，Unit 本身不變。
- `offset > 0` 只允許出現在語言宣告可拆的 unit：`JaKana` 的拗音可在かな邊界拆；
  `ZhBopomofo` 的符號與 `EnLatin` 的字母是最小可刪單位，若引擎把它們併成較長的
  Unit，必須提供可拆點。`ZhHan`／`JaHan` 這類轉換後的詞只能停在 unit 邊界；
  core 不自行猜 keys 與 surface 的對應，方向鍵或外部指定的游標一律先 snap 到
  合法邊界。
- 帶非 0 `offset` 的游標在進入任何 edit（候選、刪除、插入、commit）前，core 先依
  語言回報的可拆點把 unit 拆成兩個、`cursor.offset` 歸零；pipeline 之後只看 unit
  邊界。
- `UnitRange` 是半開的 unit 索引區間（`start..end`），不是位元組、也不是 rune。
  音節、詞、文節一律是 `UnitRange`，不是 `Unit`。
- 刪除可以讓 `Unit.keys` 變成未完成前綴（`kyo` 刪掉 `ょ` 後剩 `ky`）；keys 仍是
  原始按鍵，reading 由引擎從前綴重算，不得用 surface 補回。
- `Unit` 相等性只看四個欄位；`keys` 與 `surface` 都用 `Arc<str>`，替換 unit 是換一個
  新值，不是改舊值。

明確規則：

```text
沒有 reading 欄位。reading 是語言內部的中間值，由 keys 即時算出。
沒有獨立 script 欄位。LangScript 綁定語言與字形，杜絕 En+Bopomofo 這種非法組合。
最小可刪單位：注音一個符號、日文一個かな、英文一個字母、字面一個字元。
音節、詞、文節都是 UnitRange，不是 Unit。
```

`LangScript` 的對應：`ZhBopomofo` 是還沒轉換的注音符號本身；`ZhHan` 是注音轉出的
漢字；`JaKana` 是かな；`JaHan` 是日文轉出的漢字；`EnLatin` 是英數；`Literal` 是
標點、空白與其他字面。`EnLatin` 不可能搭配注音，`ZhHan` 不可能搭配拉丁字母，這是
型別層的保證，不需要再放一個 `Script` 欄位去對照。

從現況過渡時，目標型別對應如下；差異在 §9 逐步移除，不要一次改完：

| 目標 | 現況 | 差異 |
|---|---|---|
| `Unit` | `session/units.rs:40` `DisplayUnit` | 多了 `reading`、`lang`、`owner`、`meta`；`keys`／`surface` 是 `String`。 |
| `Cursor` | `mod.rs` 的 `cursor_rune`、`pending_cursor` 與 lane 的 cell／byte 視圖 | 三套座標（C-24）；目標只剩 unit + offset。 |
| `UnitRange` | `CandidateAction` 的 target、`composition_model::Unit` 的索引 | 目標只有一種區間語意。 |
| `LangScript` | `crate::lang::Lang` + `crate::segment::Script` | 兩欄可以組成非法組合。 |
| `Provenance` | `composition.rs:40` `Owner` | 名稱不同，語意相同（`Auto`／`User`）。 |

## 4. 語言介面

```rust
pub trait LanguageEngine: Send {
    fn interest(&self, key: &Key, ctx: &InputContext) -> Interest;
    fn feed(&mut self, keys: &str, ctx: &InputContext) -> Option<Hypothesis>;
    fn candidates(&mut self, range: UnitRange, ctx: &InputContext) -> Vec<Candidate>;
    fn apply(&mut self, action: ApplyAction) -> ApplyOutcome;
    fn delete(&mut self, at: Cursor, dir: Dir) -> DeleteOutcome;
    fn on_idle(&mut self, now: Instant) -> Option<IdleOutcome>;
    fn commit_unit(&self) -> CommitUnit;
    fn snapshot(&self) -> LanguageSnapshot;
    fn boundary(&self, at: Cursor, dir: Dir) -> Cursor;
}
```

| 方法 | 責任 | 不得做的事 |
|---|---|---|
| `interest` | 用 O(1) 判斷這一鍵是否屬於自己，回 `No`／`Maybe`／`Claim`。 | 讀 `ctx` 的字串欄位、查詞典、轉換、配置大記憶體。 |
| `feed` | 吃一段新增的 keys（UTF-8，可能多鍵），回目前整段的最佳 `Hypothesis`；沒有就 `None`。 | 改畫面、改游標、commit、開候選窗。 |
| `candidates` | 對 core 給的 `range` 產生候選，順序即建議順序；可快取但不可改 Unit。 | 放大 `range`、把 `User` unit 放進可改範圍。 |
| `apply` | 套用 `Select`，回要換掉的 `range` 與新 units；由 core 執行 delete + insert。 | 直接改 session 的 units、自己 commit、自己記學習。 |
| `delete` | 對 `at` 往 `dir` 刪最小可刪單位，回要替換的 `range`、剩餘 units 與新游標提議。 | 刪整段、把游標移到尾端、從 `surface` 反推 keys。 |
| `on_idle` | 時間到才動作；只回可覆寫 unit 的新版本，沒有就 `None`。 | commit、移動游標、碰 `User` unit。 |
| `commit_unit` | 宣告 Enter／空白一次送出的單位（`Char`／`Syllable`／`Clause`／`Run`）。 | 自己決定實際 commit 的範圍；範圍由 core 依游標換算。 |
| `snapshot` | 回一份 owned、便宜的狀態快照（keys、preedit、cursor、left context、units、deadline）。 | 借用 `&mut Session`、把鎖或可變參照帶進平行 job。 |
| `boundary` | 純函式：給 `at` 與方向，回下一個插入點提議。 | 真的移動游標；core 會 clamp 到合法 char boundary。 |

語言的**不能**做的事，一句話：

```text
不改游標、不 commit、不開關候選窗、不決定 lane。
```

另外，語言不得直接寫學習資料；學習只在 core 成功套用 `ApplyOutcome`（以及 commit
確認）之後記錄。語言也不持有畫面狀態：`preedit`、`segments`、候選窗開關都從
`Unit` 串與 core 的 State 推導。

`interest` 必須 O(1)：不查詞典、不轉換、不配置大記憶體。它只能讀 `Key` 與
`InputContext` 裡已經是 O(1) 的欄位；不確定時回 `Maybe`，把判斷留給 `feed`。

舊介面的 `release()` handoff 不需要保留：`keys` 全程保留，`feed` 回 `None` 就是
放手，core 用同一串 keys 重跑下一個假設；已吃掉的按鍵不會被當成已送出。

介面的輸出型別都用 owned 資料，避免把 `&mut Session` 傳進 trait object：

```rust
pub enum Dir { Left, Right }

pub struct ApplyAction {
    pub range: UnitRange,
    pub choice: usize,          // 對應 candidates() 的順序
}

pub struct ApplyOutcome {
    pub replace: UnitRange,     // 要換掉的 unit 範圍
    pub units: Vec<Unit>,       // 新 unit；core 以 delete + insert 套用
}

pub struct DeleteOutcome {
    pub replace: UnitRange,     // 受影響的 unit（可能只有一個）
    pub units: Vec<Unit>,       // 剩下的 unit（0..2 個，允許把一個 unit 拆開）
    pub cursor: Cursor,         // 刪完後的插入點提議
}

pub struct IdleOutcome {
    pub replace: UnitRange,     // 只能是 Auto unit
    pub units: Vec<Unit>,
}

pub struct LanguageSnapshot {
    pub keys: Arc<str>,
    pub preedit: Arc<str>,
    pub cursor: Cursor,
    pub units: Arc<[Unit]>,
    pub left_context: Arc<str>,
    pub deadline: Option<Instant>,
}
```

`ApplyOutcome` 沒有 `commit` 旗標：語言不決定要不要送出。`DeleteOutcome` 用
「替換」而不是「刪除範圍」，是因為最小可刪單位可能小於一個 Unit（`きょ` 是一個
Unit，但 Backspace 只刪一個かな）；把剩下的部分用新 units 回傳，仍然符合
「Unit 不可變、apply 是 delete + insert」。

註冊、`LanguageId`、`EngineKind`、診斷名稱屬於 registry 外殼，不是語言行為，不在這
九個方法內。顯示風格由 `LangScript` 與 `Provenance` 推導，不再另外問引擎。

## 5. Hypothesis 與 StateToken

沿用 `engine/hypothesis.rs` 與 `engine/span.rs` 的既有定義：

```rust
pub struct Hypothesis {
    pub span: Span,              // 這段按鍵在 keys 的 UTF-8 位元組半開區間
    pub surface: String,
    pub reading: String,         // 注音音節以空白分隔；日文是かな；ASCII 可空
    pub score: i64,              // 越小越優先，沿用 Candidate::cost 的方向
    pub state_token: StateToken,
}

pub struct StateToken {
    pub engine: LanguageId,
    pub epoch: u64,              // press() 入口 +1；引擎從 ctx 蓋章
    pub revision: u64,           // 同一鍵內引擎自己的修訂號
}
```

- `Span` 的座標是「按鍵流」的 UTF-8 位元組，起終點必須在 char boundary；
  不是 preedit 的 rune、也不是 `UnitRange`。三種座標不可混用。
- `Hypothesis.span` 可以是多鍵（`kyou`、`ㄨㄛˇ`），不要求一鍵一個 hypothesis。
- `reading` 只在中間值與診斷使用；目標 `Unit` 沒有 reading，畫面與候選都從
  `keys` 重算。`CompSegment.reading` 若保留，只能當可重算的快取，不得當真相。

`StateToken` 是版本戳，不是狀態機：

```text
epoch 由 Session::press() 入口遞增，每鍵 +1；引擎從 InputContext::epoch 蓋章，不自己遞增
回來時 epoch 較舊就丟棄
並行結果只能用這個機制過期，不要另外發明 generation
```

epoch 的擁有權在 `Session`：`press()` 入口遞增一次，不論走哪條分支
（提前 return、具名鍵、候選窗開著被忽略的 printable 鍵）都算一鍵；
非鍵的組字變更入口（`choose_candidate`、`undo_learning`、`forget_word`、
`apply_config`、`set_mode`）共用同一個 `bump_epoch()`。
引擎側的 `observe()` 只更新 lane 快照，不負版本責任；`StateToken.epoch`
一律蓋 `InputContext::epoch`（派工時的 Session epoch）。epoch 不進
`Snapshot`：不是 wire 資料，golden 比對不受影響。

補充規則：

- 合併前先比 `epoch`；`token.epoch < current_epoch` 一律丟棄，不得「補套用」到下一鍵。
- `epoch` 相同時才看 `revision`；`revision` 只解決同一鍵內的重複結果，不是全域序號。
- late result 丟棄是無聲的：不移動游標、不 commit、不開窗、不留錯誤訊息給使用者。
- 逾時（`ctx.deadline`）只影響參與合併，不影響已產生結果的版本判斷；兩者不能互相取代。

## 6. 不變式 I-1..I-8

每一條都寫定義、理由與一條可執行的驗證序列。驗證序列是 Phase 5 的測試草案；現在
跑會紅是預期的事，紅的地方就是還沒遷移完的地方。

### I-1 游標只由 core 改，且永遠是插入點

- **定義**：`State.cursor` 是唯一游標；語言只能透過 `boundary()` 或
  `DeleteOutcome.cursor` 提議，最後由 core clamp。游標永遠代表「下一個字會插在這裡」，
  不是選取範圍、也不是「目前編輯中的 unit」。
- **為什麼**：現況同時存在 `cursor_rune`、注音音節格、日文 byte 與
  `pending_cursor`（C-24）；每一條 lane 各自換算，才會出現「注音往左一次、
  日文往左一次」位置不同。
- **怎麼驗**：

  ```text
  keys: a b Left c
  期望：preedit == "acb"，cursor == { unit: 2, offset: 0 }（c 之後）
  再按 Left Delete：preedit == "ab"，cursor == { unit: 1, offset: 0 }
  ```

  插入在中間時，被拆開的 unit 以 delete + insert 重建；`units` 的 `keys` 串接仍等於
  原始按鍵（見 I-3）。

### I-2 Unit 不可變；apply 是 delete + insert

- **定義**：任何候選、修正、idle 轉換都回傳新的 `Unit`，core 以「移除舊 range、
  插入新 units」套用；不得就地改 `surface`、`keys`、`lang_script` 或 `provenance`。
- **為什麼**：`surface` 一被就地改，`keys` 就失去唯一真相；現況的 `reading` 快取、
  `locks`、`unit_override` 都是在補這個洞。
- **怎麼驗**：

  ```text
  keys: ji3（我）
  開候選窗，選一個非首位候選（例如 窩）
  期望：units.len() == 1；units[0].keys == "ji3"；units[0].surface == "窩"
        新的 State 不再含舊的 "我" Unit；沒有任何 unit 的 surface 被就地改寫
  ```

  用 `choose_candidate(index)` 前後各取一次 `units()`；比對「舊 unit 是否仍等於
  舊值」與「新 unit 的 keys 是否相同」。

### I-3 keys 全程保留；不存在沒有 raw 的狀態

- **定義**：每個 `Unit.keys` 非空；整個 composition 的 `State.keys` 是實際按過的
  按鍵流（扣掉已刪除的部分）。commit、候選、handoff 都不得產生
  「有 surface 但沒有 keys」的 unit。
- **為什麼**：刪除與重播需要原始按鍵；`surface` 反推 `keys` 不可逆（C-30）。
  現況的 `literal_tail` 就是沒有 raw 時的特例；真的拿不到按鍵流的片段標
  `DisplayUnitMeta::Rebuilt`、`keys` 留空，不假裝有按過。
- **怎麼驗**：

  ```text
  keys: ji3 su3（我你）
  Backspace 一次
  期望：units 的 keys 依序是 "ji3"、"su"；State.keys == "ji3su"
        pending keys（若有）接在後面，兩者串接等於輸入減去刪除
  對每個 unit 檢查：!keys.is_empty() 且 keys 的每個字元都是可顯示按鍵
  ```

  純注音／純日文 run 才做「串接等於按鍵流」的嚴格比對；標點轉全形可能改變
  surface，但 keys 仍必須是原始按鍵。

### I-4 User unit 不被 auto 覆蓋

- **定義**：`Provenance::User` 的 unit 在 idle、live、重轉、候選重排中都不得改
  `surface` 或 `keys`；auto 只能動它前後或 range 外的 `Auto` unit。
- **為什麼**：使用者選字是承諾。現況靠 `ja_delete_surface`、`sync_ja_users()`、
  `sync_zh_locks()` 分別補，漏一條路徑就會把 `わたし` 重轉回 `はし`。
- **怎麼驗**：

  ```text
  keys: kyou → Idle（今日，Auto）
  開窗選 今日（即使 surface 相同，選字也必須把 provenance 設成 User）
  keys: ha → Idle
  期望：units[0] 仍是 今日、provenance == User；只有後面的 unit 變成 は
  ```

### I-5 segments 覆蓋整段 preedit

- **定義**：`State.segments` 以 `UnitRange` 表示，從 unit 0 連到 `units.len()`，
  相鄰、無洞、無重疊；把每段 range 的 unit `surface` 串起來等於完整 `preedit`。
  顯示用的 rune span 是推導值，不是真相。
- **為什麼**：片段有洞時，候選與刪除會找不到 target。現況用
  `literal_tail` 在尾端補一個 segment（`segments.rs:104`），正是洞的補丁。
- **怎麼驗**：

  ```text
  keys: watashiwaㄉㄚˋㄐㄧㄅㄚdesu is a good sentence（golden 的 scenario-a）
  送一次 Idle
  期望：segments[0].range.start == 0
        segments[i].range.end == segments[i+1].range.start
        segments.last().range.end == units.len()
        串接 units[range].surface == preedit()
  ```

### I-6 State 一定帶 committed 與明確 handled

- **定義**：每次回覆的 `State` 都有 `committed`（沒有送出就是空字串）與 `handled`
  列舉；不得用「preedit 有沒有變」或「committed 是否為 None」推測這一鍵是否被吃掉。
- **為什麼**：外殼要決定是否把按鍵送給系統；不明確的 handled 會造成重送或吞鍵
  （T-13 的 Select 越界與 Enter 分歧就是同類問題）。
- **怎麼驗**：

  ```text
  keys: a b [（英文 run 中的字面）
  期望：handled == Handled::Literal、committed == ""
  keys: ji3 Enter
  期望：handled == Handled::Committed、committed == "我"、post_state.preedit == ""
  keys: ji3 Down 9（候選索引越界）
  期望：handled == Handled::Ignored、preedit 與 units 完全不變
  ```

### I-7 候選範圍由 core 決定為 cursor..end()，User 不可改但可當 context

- **定義**：core 用目前 `State.cursor` 算出 `UnitRange { start: cursor.unit, end:
  units.len() }` 交給語言；語言不得放大或縮小。帶非 0 `offset` 的游標先依 §3 的規則
  拆成 unit 邊界，才開始算範圍。`User` unit 若落在範圍內，不得被替換，但它的
  `surface`／`keys` 可以作為候選排序的 context。
- **為什麼**：現況注音只給當前音節、日文只給當前 unit、混打給整段，同一畫面按
  同一個鍵會得到不同候選。候選範圍必須跟游標一致，才沒有第二套真相。
- **怎麼驗**：

  ```text
  keys: ji3 su3（我你）
  Left（游標到 unit 1 的開頭）
  Down（開候選）
  期望：候選範圍 == { start: 1, end: 2 }；unit 0（我）不在可改範圍
        候選排序可讀 unit 0 的 surface 當 context，但不得改它
  ```

### I-8 記憶的 key 是 reading + context

- **定義**：學習資料的識別 key 至少包含 `reading` 與正規化後的 left context；
  儲存時再加上 `lang` 與 `surface` 當 namespace。相同 reading 在不同 context 下
  是不同 key；不同語言不共用同一筆記憶。
- **為什麼**：只記 reading 會把「這句的 他」學到下一句；沒有 lang 會讓注音與日文
  的同形讀音互相污染。
- **怎麼驗**：

  ```text
  1. 空 context：keys ji3 → 開窗選 窩
     記錄 key：lang=zh、reading=ㄨㄛˇ、surface=窩、context=""
  2. 重新開始：keys ji3 Enter（不選字，送出 我）；再 keys ji3 → 開窗選 窩
     此時 left context == "我"，記錄 key：lang=zh、reading=ㄨㄛˇ、surface=窩、context="我"
  期望：兩個 key 不相等；第二次選字不得沿用第一次的排序
  3. 同樣的 ji3 在日文 context 下：記憶 key 的 lang 必須是 ja，不得命中 zh 的紀錄
  ```

## 7. 請求流程

所有請求都回一個 State；State 的形狀固定如下（`Segment` 使用 `UnitRange`）：

```rust
pub struct State {
    pub committed: Arc<str>,        // 這次回覆送出的文字；沒有就是空字串
    pub preedit: Arc<str>,
    pub units: Arc<[Unit]>,
    pub segments: Arc<[Segment]>,
    pub cursor: Cursor,
    pub keys: Arc<str>,
    pub handled: Handled,
    pub candidates: CandidateView,  // 只有開窗時有內容
}

pub struct Segment {
    pub range: UnitRange,
    pub lang_script: LangScript,
    pub provenance: Provenance,
}

pub enum Handled {
    Language(LanguageId),
    Literal,
    Committed,
    Idle,
    Ignored,   // 吃掉按鍵但狀態不變（例如候選索引越界）
    No,        // 不屬於 core，交回外殼
}
```

`State.preedit`、`State.segments` 都是從 `units` 推導的顯示值；唯一真相是 `units`、
`keys` 與 `cursor`。任何一條流程都不得只改 preedit 而不改 units。

### 7.1 Key

```text
interest → 並行 feed → StateToken 過濾 → score 合併 → delete+insert → State
```

1. 控制引擎（前導）先問；回 `Claim` 就獨佔，不進語言合併。
2. 對每個語言引擎呼叫 `interest(key, ctx)`；只讀 O(1) 欄位。
3. 參與者為 0 → 走 Literal（§7.2）。恰好一個 `Claim` 且其他都是 `Maybe` → 只跑
   那個 `Claim`；多個參與者（含多個 `Claim`）→ 用各自的 `snapshot()` 平行 `feed`，
   每個引擎序列化，不共用可變狀態。
4. 收到的 `Hypothesis` 先比 `state_token`：`epoch` 較舊的直接丟棄；同 `epoch` 取
   `revision` 較大者。不得用完成順序或抵達時間當版本。
5. 合併排序鍵固定為：

   ```text
   (span.start, span.end, score, language_id.as_str(), surface.as_bytes())
   ```

   同一 span 上同 surface 的假設去重，留 score 最小者；score 相同時用後兩欄決勝，
   保證 deterministic。
6. 取最佳假設，core 以 delete + insert 把該 span 的 keys 換成新 units（Unit 不可變）。
7. core 更新游標到新插入內容之後（插入點），重算 segments，回 State；
   `handled = Handled::Language(id)`。候選清單延後到開窗時才算，不隨每鍵重建。

回傳：`State`。沒有參與者時不得讓 preedit 空白卡住，必須走 Literal 邊。

### 7.2 Literal

```text
依游標插入；沒有 lane 時 core 直接插
```

1. 沒有語言 `Claim`／`Maybe`，或按鍵是 core 保留的字面（標點、空白、符號表）。
2. core 依自己的 literal 規則決定 surface（全形、標點對應），建立
   `Unit { keys, surface, lang_script: EnLatin | Literal, provenance: Auto }`。
3. 游標在 unit 中間時，先把該 unit 拆成 delete + insert，再插入新 unit。
4. `handled = Handled::Literal`，`committed` 不變。語言不得把 Literal 偷改成 Claim。

回傳：`State`。這條路徑不開候選窗，也不記語言記憶。

### 7.3 Select

```text
查候選 → apply → 無窗選字 commit affected range／開窗選只改 unit
```

1. core 用 `cursor..end()` 向擁有者（或合併後的候選集）要候選；索引越界回
   `Handled::Ignored`，不改任何狀態。
2. 合法索引 → 呼叫 `apply(ApplyAction { range, choice })`；語言只回
   `ApplyOutcome`，不直接改 units。
3. core 驗證 `outcome.replace` 必須落在 `cursor..end()` 且不得含 `User` unit；
   不合法就丟棄並回 `Ignored`（視為程式錯誤，debug 記錄）。
4. 沒有開窗的直接選字（例如只有一個候選、API 指定 index）→ 套用後把 affected
   range commit 出去，清掉該 range，回 `Handled::Committed`。
5. 開窗選字 → 只換 unit，不 commit；窗續開，候選清單重算時只重排 `Auto`，
   `User` 位置不動。
6. 套用成功後才記錄記憶（§8）；失敗或越界不記。

回傳：`State`（開窗時 `candidates` 有內容）。

### 7.4 Commit

```text
依 commit_unit 政策 → 寫 committed → 清 composition → Committed{text, post_state}
```

**步驟 1：找擁有者。** Enter（或空白的 commit 分支）進來，core 找目前擁有者與
`commit_unit()`。

**步驟 2：選範圍。** 依政策把游標位置換成 `UnitRange`：

| CommitUnit | 範圍 |
|---|---|
| `Char` | 游標所在的一個最小可刪單位（unit 中間時先拆；注音一符號、日文一かな、英文一字母） |
| `Syllable` | 游標所在的注音音節（`ZhBopomofo` run，或一個 `ZhHan`） |
| `Clause` | 游標所在的日文文節（`JaKana`／`JaHan` run） |
| `Run` | 連續同 `LangScript` 的 `Auto` run，遇到 `User` 或語言邊界停止 |

**步驟 3：送出。** 把該 range 的 units 依序串成 `text` 放進 `committed`；從
composition 移除，`keys` 同步扣掉。剩下的 units 依序補位，游標設在移除位置
（不是無條件跳到尾端）。

**步驟 4：收尾。** 清候選窗、結束 composition（若已空）、確認記憶（§8）。

**步驟 5：回傳。** 回 `Committed { text, post_state }`，其中 `post_state` 是
commit 後的完整 `State`；外殼不得自己推導 post_state。

回傳：`State`，`handled = Handled::Committed`。Enter 的語意與現況一致：送出的範圍
由 commit 政策決定，不是「整段一定送出」。

### 7.5 Idle

```text
語言只轉可覆寫的 unit；core 不移動游標、不 commit
```

1. 外殼送 `Idle(now)`；core 逐一呼叫 `on_idle(now)`，沒有結果就結束。
2. `IdleOutcome.replace` 只能是 `Auto` unit；碰到 `User` 就截斷，不得整段重轉。
3. core 以 delete + insert 套用；不改 `committed`、不開窗、不 commit。
4. 唯一允許的游標變動是座標換算：若替換範圍在游標之前，把同一個插入點換算到新
   unit 座標；不得把游標移到尾端、下一個 unit 或候選窗。
5. 回 `State`，`handled = Handled::Idle`（有套用）或 `No`（沒有 idle 工作）。

回傳：`State`。Idle 不是按鍵：不消耗按鍵、不改 `keys`、不改 `committed`；套用
`IdleOutcome` 只換掉 units 的 surface，回傳的每個 unit `keys` 必須與被替換的
unit 逐字相同。

## 8. 候選與記憶

| 項目 | 規則 |
|---|---|
| 候選範圍 | `cursor .. composition.end()`；由 core 算，語言不得放大。 |
| User unit | 不進可改範圍，可當 context；候選排序可讀它的 surface／keys。 |
| 同窗重排 | 選字後只重排 `Auto`，`User` 位置不動；窗內索引與顯示順序一致。 |
| 記憶 key | `lang + reading + surface + context`；識別核心是 reading + context。 |
| 記憶時機 | `apply` 後記錄、commit 確認、undo 回滾。 |
| 記憶效果 | 只影響排序，不碰 Unit；不得用記憶直接替換 surface。 |

補充：

- context 是正規化後的左文（已 commit 的文字與組字內游標前的 `User` unit），
  長度由 core 固定；改長度要同步更新 golden。
- 「apply 後記錄」是暫時證據；commit 才升級為確認。undo 要把這段時間內的紀錄
  回滾，不能只把畫面改回去。
- 候選去重以 `(surface, reading)` 為鍵，留 score 最小者；顯示順序由排序鍵決定，
  不由插入順序決定。
- 記憶不得跨語言命中；`lang` 是 namespace，不是排序權重。

## 9. 從現況遷移

現況的路由事實（以 `05b863e` 為準）：

| 現況 | 位置 | 現在的用途 |
|---|---|---|
| `Session::zh_lane` | `session/mod.rs:637` | 這次組字走純注音狀態機。 |
| `Session::ja_run` | `session/mod.rs:666` | 混打自動推斷出的日文片段。 |
| `SessionConfig::ja_only` | `session/mod.rs:139` | 「Mixed 但只走羅馬字」的手動入口。 |
| `in_zh_lane()`／`in_ja_lane()` | `session/mod.rs:905`／`913` | 三條 lane 的分派依據。 |
| `try_japanese_run()` | `session/mixed.rs:873` | 把英數 run 開頭改判成日文。 |
| `press_char()` | `session/core.rs:374` | 先問 router，再分派到 `press_char_zh`／`_ja`／`_ascii`／`_legacy`。 |

三個 bool 的退場：

| 項目 | 移除階段 | 去處 |
|---|---|---|
| `zh_lane` | Phase 4a | 由注音引擎的 `feed` 狀態取代；Session 不再持有 lane，`Claim` 的 sticky 由 router 的合併順序表達。 |
| `ja_run` | Phase 4b | 由日文引擎對同一串 keys 的假設取代；是不是日文由 merge score 決定，不再由「先前有沒有接手」決定。 |
| `ja_only` | Phase 4b（lane bool） | 使用者設定永久保留；改成 `InputContext` 的強制偏好（要求 ja 參與），不再是一個 lane bool。不得改變「Mixed 只走羅馬字」的行為。 |

五個 rebuild 函數的退場：

| 函數 | 位置 | 移除階段 | 去處 |
|---|---|---|---|
| `rebuild_menu()` | `session/core.rs:1976` | Phase 3 | 選單只是 State 的一種 candidate view，不該有獨立 rebuild。 |
| `rebuild()` | `session/core.rs:2809` | Phase 3 | 函式本體併入 pipeline 的 `render_state()`；不再用 `if lane` 選路徑。`rebuild_zh()`／`rebuild_ja()` 在 Phase 4 前仍是內部實作，由 `render_state()` 呼叫。 |
| `rebuild_zh()` | `session/core.rs:3136` | Phase 4a | 注音引擎產生 units／segments，core 只 render。 |
| `rebuild_ja()` | `session/core.rs:3781` | Phase 4b | 日文引擎產生 units；同步解碼路徑消失。 |
| `rebuild_ja_live()` | `session/core.rs:3961` | Phase 4b | 改成 `on_idle()` 回 `IdleOutcome`，由 core 套用。 |

`mixed.rs:2798` 的 `rebuild_mixed()` 不另立編號，跟著 Phase 4c 一起移除；它的
工作由英數／混打引擎的 `feed` 與 core 的 render 分擔。`press_char_legacy()`（596）、
`press_char_ja()`（605）、`press_char_zh()`（632）、`press_char_ascii()`（664）在
Phase 4c 結束時只剩一個 `press_char()` 入口，直接走 §7.1。

階段對應：

| 階段 | 內容 | 完成判準 |
|---|---|---|
| Phase 1 | 現有 registry 與 shadow adapter（已存在） | `feed`／`candidates`／`apply` 仍不被 production 呼叫。 |
| Phase 2 hotfix | 不改介面，只修會壞資料的 bug；把 I-1..I-8 寫成紅燈測試或標記 `#[ignore]` 的草案。 | 每個 hotfix 都有對應按鍵序列；不新增 lane 特例。 |
| Phase 3 Router + shadow | 建固定 pipeline 與 `StateToken`；shadow 每鍵比對新舊 State；parity 通過後刪 `press_char_legacy`、`Route::Fallback`、`rebuild()` 的 lane 分派與 `rebuild_menu()`。 | 同一批 golden 在 shadow 與舊路徑輸出相同；差異為零後才切換權威。 |
| Phase 4a 注音 | 注音改成 Unit＋`feed`；候選固定 `cursor..end()`；刪 `zh_lane`、`rebuild_zh()`、`mixed_zh_lane_starts`／`continues`、`leave_zh_lane_for_mixed`／`flush_zh_lane_for_mixed`。 | 注音 golden 45/45 不變；同一 keys 有無先按空白都得到同 units。 |
| Phase 4b 日文 | 日文改成 Unit＋`feed`＋`on_idle`；刪 `ja_run`、`ja_run_keys`、`ja_lane_grace`、`try_japanese_run()`、`leave_ja_run_for_mixed()`、`rebuild_ja()`／`rebuild_ja_live()`；`ja_only` 改成 context 偏好。 | `kka`／`kyou`／`今日は` 等 unit 與跨 lane 候選一致；`ja_only` 行為不變。 |
| Phase 4c 英文混打 | 英數與混打只剩 hypotheses；`MAX_ENGLISH_CHARS`／`trailing_literal_english` 的凍結規則改成 score；刪 `press_char_ascii()` 與 `rebuild_mixed()`。 | 英文 run、長 run 凍結、`watashiwaㄉㄚˋ...` 混打 golden 不變。 |
| Phase 5 不變式測試 | 把 I-1..I-8 變成正式測試（`crates/jc-core/tests/invariants_*.rs`），加隨機 keys 的 property／fuzz；刪 shadow、`legacy_routing` 與所有舊 lane 狀態。 | 不變式測試全綠；gate 的 nextest 與 doctest 全綠；沒有 production 讀 `zh_lane`／`ja_run`。 |

Phase 之間不要合併成一個 commit：每個階段都要能單獨 revert，且 golden 差異要能
單獨說明。Phase 2 的 hotfix 不改介面；Phase 3 的 shadow 不改變權威路徑；Phase 4
才切換。這個順序是為了讓「行為不變」可以被逐階段驗證，而不是最後才發現。

## 10. 明確不做

```text
不向前相容舊引擎
不保留 zh_lane / ja_run / try_japanese_run
不從 surface 反推 keys
```

另外：

- 不新增 `reading` 或獨立 `script` 欄位；需要時從 `keys`／`LangScript` 推導。
- 不為舊 golden 保留雙路徑；行為要改就同步更新 `testdata/golden/` 的案例與
  expected，不能只讓新路徑繞過。
- 不發明第二套版本機制（generation、request id、完成序號）；過期只認
  `StateToken`。同步快取有效性金鑰（`zh_rank_epoch`／`ZhWindowKey.rank_epoch`）
  不屬第二套版本機制：它只在排序資料變動時失效解碼快取，不參與結果過期判斷。
- 不把 `User` unit 的保護下放給語言；所有權由 core 與 `Composition` 決定。
- 不用「先按過哪個鍵」的隱藏 lane 狀態決定候選；候選範圍只由游標決定。
