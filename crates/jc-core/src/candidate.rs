//! 候選詞、來源與跨語言的學習型別。
//!
//! [`LanguageId`] 原本住在 `personal::language`，Phase 4 要把語言邏輯搬進引擎、
//! 把學習抽成獨立引擎，所以移到這裡當共同型別；`personal` 仍從這裡 re-export，
//! 既有 `use` 路徑不變。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// 詞性名稱表。
///
/// 候選只保存 POS id，名稱由這張共用表查。表以 [`Arc`] 共用，複製候選時
/// 不會複製字串，也不會讓每個候選各自持有一份詞性名稱。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PosTable {
    names: Arc<[Box<str>]>,
}

impl PosTable {
    /// 以名稱清單建立表；索引就是 POS id。
    pub fn new<I, S>(names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<Box<str>>,
    {
        Self {
            names: names.into_iter().map(Into::into).collect(),
        }
    }

    /// 依 POS id 查名稱；越界回傳 `None`。
    pub fn name(&self, id: u32) -> Option<&str> {
        self.names.get(id as usize).map(|name| name.as_ref())
    }

    /// 名稱數量。
    pub fn len(&self) -> usize {
        self.names.len()
    }

    /// 是否沒有任何名稱。
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

/// 候選詞的來源。
///
/// 線格式為 snake_case（`lexicon`、`personal`、`predicted`、`literal`），
/// 由 `jc-proto` 的 `CandidateDetail` 直接沿用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateSource {
    /// 系統詞典。
    Lexicon,
    /// 使用者詞庫或學習結果。
    Personal,
    /// 由前文預測。
    Predicted,
    /// 原樣輸出的字面（英文、符號、數字）。
    Literal,
}

/// 分語言學習的語言 ID。
///
/// 字串形式固定是 `""`／`zh`／`ja`／`en`，`Und` 代表未知；`serde` 與學習資料的
/// 存檔格式直接沿用這個字串。Phase 4 起放在 `jc-core::candidate`，`personal`
/// 從這裡 re-export。
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum LanguageId {
    /// 未知。
    #[default]
    Und,
    /// 中文。
    Zh,
    /// 日文。
    Ja,
    /// 英文。
    En,
}

impl LanguageId {
    /// 字串形式。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Und => "",
            Self::Zh => "zh",
            Self::Ja => "ja",
            Self::En => "en",
        }
    }

    /// 從字串解析。
    pub fn parse(value: &str) -> Self {
        match value {
            "zh" => Self::Zh,
            "ja" => Self::Ja,
            "en" => Self::En,
            _ => Self::Und,
        }
    }
}

/// 一個轉換候選。
///
/// `cost` 沿用 MeCab 語意：**越小越優先**。長度等於讀音的候選通常成本較低。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// 輸出字面。
    pub surface: String,
    /// 對應讀音。
    pub reading: String,
    /// 路徑成本，越小越優先。
    pub cost: i32,
    /// 候選來源。
    pub source: CandidateSource,
    /// 選了這個候選之後要寫回 unit 的原始按鍵。
    ///
    /// 一般候選是 `None`：套用時沿用 target 已有的 keys。模糊音與かな
    /// 分解這類「詞面讀音和輸入不同」的候選由建立者明確帶上 keys，套用端
    /// 不得再從 `reading`／`surface` 反推。
    pub keys: Option<String>,
    /// pack 的 POS id；來源沒有詞性時是 `None`（注音一律如此）。
    pub pos: Option<u32>,
    /// 覆蓋幾個 unit（§7.3 選字只送出候選自己的範圍）。
    ///
    /// 建立候選時由產生者填真實值；`Candidate::new()` 的預設 0 只給不計較
    /// 範圍的測試與選單項目用。語意與 [`Self::start`] 成對：範圍是
    /// `start..start + span` 的 unit 半開區間。注音的 unit 是 session 的
    /// 顯示單位（已轉換的詞是 1 個 unit，還沒轉換的注音是一個符號 1 個
    /// unit），所以同一組讀音的 span 會隨顯示而不同；填法與舊的
    /// `candidate_spans`／`insert_unit_span` 相同。
    pub span: usize,
    /// 這個候選在 run 內的起始 unit index。
    ///
    /// run 是產生這個候選的語言輸入區段：注音與日文的整段候選從 0 起算，
    /// 單音節候選用該音節的 unit 索引；英數候選相對待定英文 run。
    pub start: usize,
    /// 學習 namespace；`new()` 預設 `Und`，學習引擎靠它分流。
    pub language: LanguageId,
    /// POS id 對應的名稱表，與其他候選共用。
    pos_table: Option<PosTable>,
}

impl Candidate {
    /// 建立候選；沒有詞性。
    pub fn new(
        surface: impl Into<String>,
        reading: impl Into<String>,
        cost: i32,
        source: CandidateSource,
    ) -> Self {
        Self {
            surface: surface.into(),
            reading: reading.into(),
            cost,
            source,
            keys: None,
            pos: None,
            span: 0,
            start: 0,
            language: LanguageId::Und,
            pos_table: None,
        }
    }

    /// 指定覆蓋的 unit 數。
    ///
    /// `new()` 的簽章刻意不變（既有呼叫點太多）；產生候選的地方用這個
    /// builder 補真實範圍。
    pub fn with_span(mut self, span: usize) -> Self {
        self.span = span;
        self
    }

    /// 指定在 run 內的起始 unit index。
    pub fn with_start(mut self, start: usize) -> Self {
        self.start = start;
        self
    }

    /// 指定學習 namespace。
    pub fn with_language(mut self, language: LanguageId) -> Self {
        self.language = language;
        self
    }

    /// 明確指定套用後要寫回 unit 的按鍵。
    pub fn with_keys(mut self, keys: impl Into<String>) -> Self {
        self.keys = Some(keys.into());
        self
    }

    /// 附上 POS id 與查名用的表。
    ///
    /// 表由 [`std::sync::Arc`] 共用，候選之間不會各自複製詞性字串。
    pub fn with_pos(mut self, id: u32, table: PosTable) -> Self {
        self.pos = Some(id);
        self.pos_table = Some(table);
        self
    }

    /// 清掉詞性；候選字面被換掉時使用，避免顯示上一筆的詞性。
    pub fn clear_pos(&mut self) {
        self.pos = None;
        self.pos_table = None;
    }

    /// 查目前候選的詞性名稱。
    ///
    /// 沒有 POS id、沒有名稱表或 id 越界時回傳 `None`。
    pub fn pos_name(&self) -> Option<&str> {
        let id = self.pos?;
        self.pos_table.as_ref()?.name(id)
    }

    /// 候選在清單中的顯示附註。
    ///
    /// 所有來源都共用同一個欄位：詞典、個人、預測與字面候選都顯示讀音；
    /// 沒有讀音時是空字串。外殼不需要再依語言決定要不要畫附註。
    pub fn display_note(&self) -> &str {
        &self.reading
    }
}

/// 學習 boost 的種類。
///
/// 學習引擎（Phase 5）會用這些分類建立鍵；候選端只讀回權重。不認得的分類
/// 由呼叫端自行忽略，型別層面不需要處理。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BoostKind {
    /// 詞面（surface）加成。
    Surface,
    /// 讀音加成。
    Reading,
    /// 左文（context）加成。
    Context,
    /// 文節加成。
    Clause,
    /// 語言轉換加成。
    Transition,
}

/// 一筆 boost 的鍵：分類加上字串。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BoostKey {
    /// boost 分類。
    pub kind: BoostKind,
    /// 分類內的鍵字串。
    pub key: String,
}

impl BoostKey {
    /// 建立一筆 boost 鍵。
    pub fn new(kind: BoostKind, key: impl Into<String>) -> Self {
        Self {
            kind,
            key: key.into(),
        }
    }
}

/// 一個 `(surface, reading)` 的排序折抵：分組與成本 lifts。
///
/// 這是 [`LearningHint::rank`] 的結果，也是 [`crate::personal::Store::rank_key`]
/// 回傳鍵 `(group, cost - lift)` 裡與成本無關的那一半。演算法與 `rank_key`
/// 一致（共用 [`crate::personal`] 的常數），所以引擎改讀 hint 之後排序逐位元
/// 相同。
///
/// **group**：`0` 釘住（自訂詞／手選單字）、`1` 一般、`2` 被跳過壓後
/// （連續跳過達 [`crate::personal::SKIP_LIMIT`] 次）。數字越小越前面。
///
/// **lift**：從候選成本扣掉毫成本，已含跳過懲罰並 clamp 到
/// [`crate::personal::LIFT_CAP`] 以下、不得為負。沒有紀錄時是 `0`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RankBoost {
    /// 候選分組：`0` 釘住、`1` 一般、`2` 被跳過壓後。
    pub group: u8,
    /// 成本折抵（毫成本），已含跳過懲罰、已 clamp。
    pub lift: i32,
}

/// 沒有學習紀錄時的預設折抵：與 `rank_key` 對未知詞的結果一致
/// （`group = 1`、`lift = 0`）。
impl Default for RankBoost {
    fn default() -> Self {
        Self { group: 1, lift: 0 }
    }
}

/// 一次排序用的學習提示。
///
/// 這一包只定型別，不實作 `prepare`／`settle`／`observe`。`none()` 是主要
/// 建構子：沒有任何 boost、`revision` 與 `depth` 都是 0。accessor 對不存在
/// 的鍵一律回 `0`，不 panic。
///
/// **單位**：boost 是「毫成本」，與 [`crate::personal::Store::rank_key`] 的
/// `lift` 同一個尺度（[`crate::personal::HIT_LIFT`] 起跳、
/// [`crate::personal::LIFT_CAP`] 上限）。值是要從候選成本**扣掉**的量，越大
/// 越優先；接線時直接用 `cost - boost`，不需要再換算。
///
/// **rank（P8a）**：[`LearningHint::rank`] 重現 `rank_key` 的 `(group, lift)`。
/// `prepare` 只把「這次會被查到、且有紀錄」的鍵折進 [`RankTables`]，不放整個
/// store；查不到的鍵回 [`RankBoost::default`]，與 `rank_key` 對未知詞的結果相同。
/// rank 表以 [`Arc`] 共用：`refresh_boost` 重折 boost 時只複製提示外殼，不複製
/// rank 表（同一個 revision 的表直接共用）。
///
/// **boost 讀取端（P8c）**：[`LearningHint::surface`]／[`reading`]／
/// [`context`]／[`clause`] 這四個 accessor 由學習引擎 `prepare` 填入；引擎的
/// 候選排序透過 [`LearningHint::boost_lift`] 讀它們（surface＋reading＋
/// context／clause 的總和，上限 [`crate::learn::hint::BOOST_TOTAL_CAP`]），
/// 與 [`rank`] 的 lift 一起從成本扣掉。`rank.group` 仍是主排序鍵：boost 再大
/// 也不能把被跳過的詞搬回較高群組。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LearningHint {
    /// 學習資料的修訂號；學習引擎更新後遞增。
    pub revision: u64,
    /// 語言本身（不是候選）的偏好強度。
    pub lane_bias: f32,
    boosts: BTreeMap<BoostKey, i32>,
    /// 被封鎖的鍵，帶語言；[`LanguageId::Und`] 代表不分語言（legacy 全域
    /// tombstone，對所有語言都生效）。
    ///
    /// 以 `(語言, 分類)` 分桶：查詢端拿 `&str` 直接比對，不必為每次查詢
    /// 配置一個 `BoostKey`。`populate_boost` 的 tombstone 過濾原本要對整張
    /// 詞面表逐一建鍵，5000 筆時多出約 270µs；移到 `surface()` 的查詢端後，
    /// 只有真正被查的候選才付一次 O(log n) 比對。
    blocked: BTreeMap<(LanguageId, BoostKind), BTreeSet<String>>,
    /// 這份提示是哪個語言的 boost；`surface()` 查 tombstone 時用。
    pub(crate) blocked_language: LanguageId,
    /// 這次提示往上追了幾層文脈。
    pub depth: usize,
    /// `prepare` 這份提示時用的左文尾端；context／clause boost 掛在這個尾端
    /// 上（[`boost_lift`](Self::boost_lift) 查它）。[`none()`](Self::none) 與
    /// 沒走 `prepare` 的提示是空字串。
    pub(crate) tail: String,
    /// rank 折抵表；[`Arc`] 共用，`refresh_boost` 不複製它。
    pub(crate) rank: Arc<RankTables>,
}

/// `prepare` 折出來的 rank 表：[`LearningHint::rank`] 的資料來源。
///
/// 只放「這次會被查到、且有紀錄」的鍵，不放整個 store；同一個 revision 的表
/// 在提示之間共用（[`Arc`]），重折 boost 不必重建。
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct RankTables {
    /// 每個有紀錄詞面的 `lift`（毫成本，已含跳過懲罰、已 clamp）。
    ///
    /// 對齊 [`crate::personal::Store::rank_key`] 的 `lift`：`uni` 換成毫成本、
    /// 扣掉跳過懲罰。`prepare` 只放這次會被查到的鍵，不放整個 store。
    pub(crate) lift: BTreeMap<String, i32>,
    /// 被跳過達 [`crate::personal::SKIP_LIMIT`] 次、不釘住時 `group = 2` 的詞面。
    pub(crate) demoted: BTreeSet<String>,
    /// 自訂詞：詞面 → 登記的讀音；`rank` 用它重現 `vocab_has_reading`。
    pub(crate) vocab: BTreeMap<String, BTreeSet<String>>,
    /// 手選釘選：讀音（單音節）→ 詞面；`rank` 用它重現 `is_picked`。
    pub(crate) picked: BTreeMap<String, BTreeSet<String>>,
}

impl LearningHint {
    /// 空的提示：`revision` 0、沒有 boost／blocked、`lane_bias` 0、`depth` 0。
    pub fn none() -> Self {
        Self::default()
    }

    /// 任一 boost 的權重；沒有時回 `0`。
    fn boost(&self, kind: BoostKind, key: &str) -> i32 {
        self.boosts
            .get(&BoostKey::new(kind, key))
            .copied()
            .unwrap_or(0)
    }

    /// 詞面 boost。
    ///
    /// tombstone（使用者按「不要」忘記的詞面）在查詢端歸零：`prepare` 不再
    /// 掃整張詞面表逐一呼叫 `is_blocked`，只把封鎖留在這裡查。這是每次候選
    /// 查詢一次的 O(log n)，不是每個鍵對整張表一次。
    pub fn surface(&self, s: &str) -> i32 {
        if self.is_blocked_surface(self.blocked_language, s) {
            return 0;
        }
        self.boost(BoostKind::Surface, s)
    }

    /// 讀音 boost。
    pub fn reading(&self, r: &str) -> i32 {
        self.boost(BoostKind::Reading, r)
    }

    /// 左文 boost。
    pub fn context(&self, c: &str) -> i32 {
        self.boost(BoostKind::Context, c)
    }

    /// 文節 boost。
    pub fn clause(&self, c: &str) -> i32 {
        self.boost(BoostKind::Clause, c)
    }

    /// 這個候選的 boost 總量（毫成本）：surface＋reading＋context／clause。
    ///
    /// 引擎排序鍵的額外一層：`(rank.group, cost - rank.lift - boost_lift)`。
    /// context／clause 查的是 [`prepare`](crate::learn) 這份提示自己的左文
    /// 尾端（[`tail`](Self::tail)），同一份提示裡對所有候選是同一個值。
    ///
    /// 總量 clamp 在 [`crate::learn::hint::BOOST_TOTAL_CAP`]：多類證據頂多
    /// 疊到兩份滿額，第三類疊不進去；[`rank`](Self::rank) 的 `group` 仍是
    /// 主排序鍵，boost 不能把被跳過的詞搬回較高群組。沒有紀錄時是 `0`，
    /// 空 store 的順序因此完全不變。
    pub fn boost_lift(&self, surface: &str, reading: &str) -> i32 {
        let total = self.surface(surface)
            + self.reading(reading)
            + self.context(&self.tail)
            + self.clause(&self.tail);
        total.min(crate::learn::hint::BOOST_TOTAL_CAP)
    }

    /// 這筆鍵是否在 `language` 被封鎖（不得排出）。
    ///
    /// 帶語言封鎖只擋同一個 namespace；不分語言（[`LanguageId::Und`]）的封鎖
    /// 擋所有語言，那是舊版全域 tombstone 的讀取路徑。
    pub fn is_blocked(&self, language: LanguageId, k: &BoostKey) -> bool {
        self.is_blocked_kind(language, k.kind, &k.key)
    }

    /// 某個分類與字串是否在 `language` 被封鎖；不配置新的 `BoostKey`。
    pub(crate) fn is_blocked_kind(&self, language: LanguageId, kind: BoostKind, key: &str) -> bool {
        let blocked = |language: LanguageId| {
            self.blocked
                .get(&(language, kind))
                .is_some_and(|set| set.contains(key))
        };
        blocked(language) || blocked(LanguageId::Und)
    }

    /// 詞面 tombstone 查詢；`surface()` 每次候選查詢各呼叫一次。
    pub(crate) fn is_blocked_surface(&self, language: LanguageId, surface: &str) -> bool {
        self.is_blocked_kind(language, BoostKind::Surface, surface)
    }

    /// 這個 `(surface, reading)` 的排序折抵；重現
    /// [`crate::personal::Store::rank_key`] 的 `(group, lift)`。
    ///
    /// `prepare` 沒折進來的鍵（沒有學習紀錄）回 [`RankBoost::default`]
    /// （`group = 1`、`lift = 0`），與 `rank_key` 對未知詞的結果相同。引擎
    /// 的排序鍵仍然是 `(group, cost - lift)`，與 `rank_key` 逐位元一致。
    ///
    /// `group`：釘住（自訂詞登記這個讀音，或單音節讀音手選過這個詞面）是
    /// `0`；被跳過達 [`crate::personal::SKIP_LIMIT`] 次是 `2`；否則 `1`。
    /// `lift`：`prepare` 已把 `uni` 換成毫成本、扣掉跳過懲罰並 clamp。
    pub fn rank(&self, surface: &str, reading: &str) -> RankBoost {
        let lift = self.rank.lift.get(surface).copied().unwrap_or(0);
        let demoted = self.rank.demoted.contains(surface);
        // 與 rank_key 相同：單音節讀音才查手選釘選。
        let single = reading.split_whitespace().count() == 1;
        let pinned = self
            .rank
            .vocab
            .get(surface)
            .is_some_and(|readings| readings.contains(reading))
            || (single
                && self
                    .rank
                    .picked
                    .get(reading)
                    .is_some_and(|words| words.contains(surface)));
        let group = if pinned {
            0
        } else if demoted {
            2
        } else {
            1
        };
        RankBoost { group, lift }
    }

    /// 加上一筆 boost；builder 給測試與學習引擎用。
    ///
    /// 值是毫成本（與 `rank_key` 的 lift 同單位）。
    pub fn with_boost(mut self, key: BoostKey, weight: i32) -> Self {
        self.boosts.insert(key, weight);
        self
    }

    /// 原地加上一筆 boost；`prepare`／`refresh_boost` 一次折多筆時用。
    ///
    /// 與 [`with_boost`](Self::with_boost) 同一個語意，只是吃 `&mut self`。
    pub(crate) fn add_boost(&mut self, key: BoostKey, weight: i32) {
        self.boosts.insert(key, weight);
    }

    /// 清掉全部 boost；`populate_boost` 先清後折用（見
    /// [`crate::learn::hint::populate_boost`] 的文件）。
    pub(crate) fn clear_boosts(&mut self) {
        self.boosts.clear();
    }

    /// 封鎖一筆鍵；builder 給測試與學習引擎用。
    ///
    /// `language` 是這個封鎖所屬的 namespace；[`LanguageId::Und`] 表示不分
    /// 語言（legacy 全域 tombstone）。
    pub fn with_blocked(mut self, language: LanguageId, key: BoostKey) -> Self {
        self.blocked
            .entry((language, key.kind))
            .or_default()
            .insert(key.key);
        self
    }

    /// 設定語言偏好。
    pub fn with_lane_bias(mut self, lane_bias: f32) -> Self {
        self.lane_bias = lane_bias;
        self
    }

    /// 設定文脈深度。
    pub fn with_depth(mut self, depth: usize) -> Self {
        self.depth = depth;
        self
    }
}

/// 學習引擎觀察到的事件。
///
/// 這包只定型別；`Applied`／`Committed`／`Undone` 的處理留給 Phase 5 的學習
/// 引擎。`seq` 是引擎自己的單調序號。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LearnEvent {
    /// 候選被套用（高亮或選取）但還沒送出。
    Applied {
        /// 事件序號。
        seq: u64,
        /// 語言 namespace。
        language: LanguageId,
        /// 讀音。
        reading: String,
        /// 左文。
        left: String,
        /// 覆蓋的 unit 數。
        span: usize,
        /// 詞面。
        surface: String,
    },
    /// 候選被送出。
    Committed {
        /// 事件序號。
        seq: u64,
        /// 語言 namespace。
        language: LanguageId,
        /// 讀音。
        reading: String,
        /// 左文。
        left: String,
        /// 覆蓋的 unit 數。
        span: usize,
        /// 詞面。
        surface: String,
    },
    /// 上一次套用被反悔。
    Undone {
        /// 要反悔的事件序號。
        seq: u64,
    },
}

/// 候選清單的選字鍵標籤。
///
/// 鍵是「直排的列號」：第 `index % 10` 列，依序 `1`–`9`、`0`。多欄時每一欄
/// 各自有一組 `1`–`0`，所以不同欄會看到相同標籤；選取只作用在目前這一欄。
/// 所有來源（中文、英文、日文、字面與選單）都用同一條規則。
pub fn selection_key(index: usize) -> String {
    let position = index % crate::candidate_layout::DEFAULT_ROWS;
    if position + 1 == crate::candidate_layout::DEFAULT_ROWS {
        "0".to_string()
    } else {
        (position + 1).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_keeps_fields_and_accepts_str_and_string() {
        let a = Candidate::new("我", "ㄨㄛˇ", 12, CandidateSource::Lexicon);
        assert_eq!(a.surface, "我");
        assert_eq!(a.reading, "ㄨㄛˇ");
        assert_eq!(a.cost, 12);
        assert_eq!(a.source, CandidateSource::Lexicon);

        let b = Candidate::new(
            String::from("watashi"),
            String::from("わたし"),
            0,
            CandidateSource::Literal,
        );
        assert_eq!(b.surface, "watashi");
        assert_eq!(b.reading, "わたし");
        assert_eq!(b.cost, 0);
        assert_eq!(b.source, CandidateSource::Literal);
        assert_ne!(a, b);
    }

    #[test]
    fn new_defaults_span_start_and_undefined_language() {
        let candidate = Candidate::new("我", "ㄨㄛˇ", 0, CandidateSource::Lexicon);
        assert_eq!(candidate.span, 0, "測試與選單可以不計較 span");
        assert_eq!(candidate.start, 0);
        assert_eq!(candidate.language, LanguageId::Und);
    }

    #[test]
    fn builder_fills_span_start_and_language() {
        let candidate = Candidate::new("台北", "ㄊㄞˊ ㄅㄟˇ", 3, CandidateSource::Lexicon)
            .with_span(2)
            .with_start(1)
            .with_language(LanguageId::Zh);
        assert_eq!(candidate.span, 2);
        assert_eq!(candidate.start, 1);
        assert_eq!(candidate.language, LanguageId::Zh);
        // builder 不碰其他欄位。
        assert_eq!(candidate.surface, "台北");
        assert_eq!(candidate.reading, "ㄊㄞˊ ㄅㄟˇ");
        assert_eq!(candidate.cost, 3);
    }

    /// `LanguageId` 的字串形式是學習存檔格式，移模組不得改變。
    #[test]
    fn language_id_strings_are_stable() {
        assert_eq!(LanguageId::Und.as_str(), "");
        assert_eq!(LanguageId::Zh.as_str(), "zh");
        assert_eq!(LanguageId::Ja.as_str(), "ja");
        assert_eq!(LanguageId::En.as_str(), "en");
        assert_eq!(LanguageId::parse("zh"), LanguageId::Zh);
        assert_eq!(LanguageId::parse("ja"), LanguageId::Ja);
        assert_eq!(LanguageId::parse("en"), LanguageId::En);
        assert_eq!(LanguageId::parse("xx"), LanguageId::Und);
        assert_eq!(LanguageId::default(), LanguageId::Und);
    }

    #[test]
    fn learning_hint_none_is_empty() {
        let hint = LearningHint::none();
        assert_eq!(hint.revision, 0);
        assert_eq!(hint.lane_bias, 0.0);
        assert_eq!(hint.depth, 0);
        assert_eq!(hint.surface("我"), 0);
        assert_eq!(hint.reading("ㄨㄛˇ"), 0);
        assert_eq!(hint.context("前文"), 0);
        assert_eq!(hint.clause("文節"), 0);
        assert!(!hint.is_blocked(LanguageId::Zh, &BoostKey::new(BoostKind::Surface, "我")));
        assert!(hint.boosts.is_empty());
        assert!(hint.blocked.is_empty());
    }

    #[test]
    fn learning_hint_accessors_split_by_kind_and_default_to_zero() {
        let key = BoostKey::new(BoostKind::Surface, "台北");
        let hint = LearningHint::none().with_boost(key.clone(), 1500);
        assert_eq!(hint.surface("台北"), 1500);
        // 同名但不同 kind 不會互相污染。
        assert_eq!(hint.reading("台北"), 0);
        assert_eq!(hint.context("台北"), 0);
        assert_eq!(hint.clause("台北"), 0);
        // 不存在的鍵回 0，不 panic。
        assert_eq!(hint.surface("不存在"), 0);
    }

    #[test]
    fn learning_hint_builder_sets_every_field() {
        let hint = LearningHint::none()
            .with_lane_bias(0.25)
            .with_depth(3)
            .with_boost(BoostKey::new(BoostKind::Reading, "ㄊㄞˊ"), 2000)
            .with_blocked(LanguageId::Zh, BoostKey::new(BoostKind::Clause, "壞文節"));
        assert_eq!(hint.lane_bias, 0.25);
        assert_eq!(hint.depth, 3);
        assert_eq!(hint.reading("ㄊㄞˊ"), 2000);
        assert!(hint.is_blocked(LanguageId::Zh, &BoostKey::new(BoostKind::Clause, "壞文節")));
        assert!(!hint.is_blocked(LanguageId::Zh, &BoostKey::new(BoostKind::Clause, "好文節")));
        // `revision` 只由學習引擎設定，builder 不動它。
        assert_eq!(hint.revision, 0);
    }

    /// 封鎖帶語言：zh 的封鎖不擋 ja；`Und` 的封鎖擋所有語言（legacy 全域）。
    #[test]
    fn learning_hint_blocked_is_language_scoped() {
        let key = BoostKey::new(BoostKind::Surface, "不要");
        let scoped = LearningHint::none().with_blocked(LanguageId::Zh, key.clone());
        assert!(scoped.is_blocked(LanguageId::Zh, &key));
        assert!(!scoped.is_blocked(LanguageId::Ja, &key));
        assert!(!scoped.is_blocked(LanguageId::Und, &key));

        let global = LearningHint::none().with_blocked(LanguageId::Und, key.clone());
        for language in [
            LanguageId::Und,
            LanguageId::Zh,
            LanguageId::Ja,
            LanguageId::En,
        ] {
            assert!(
                global.is_blocked(language, &key),
                "legacy 全域封鎖擋 {language:?}"
            );
        }
    }

    /// boost 是「毫成本」：與 `rank_key` 的 lift 同一個尺度（一次命中 1000）。
    #[test]
    fn learning_hint_boost_uses_ranker_milli_cost() {
        let hint = LearningHint::none().with_boost(
            BoostKey::new(BoostKind::Surface, "我"),
            crate::personal::HIT_LIFT,
        );
        assert_eq!(hint.surface("我"), 1000);
        // 直接從成本扣掉，不需要換算。
        assert_eq!(5000 - hint.surface("我"), 4000);
    }

    /// `boost_lift` 是 surface＋reading＋context／clause 的總和，查的是這份
    /// 提示自己的尾端；沒有紀錄時是 0（空 store 的順序不變）。
    #[test]
    fn boost_lift_sums_kinds_and_reads_the_hint_tail() {
        let hint = LearningHint::none();
        assert_eq!(hint.boost_lift("我", "ㄨㄛˇ"), 0, "空提示不得折抵");

        // 尾端是 prepare 折進來的；builder 建的提示尾端是空字串，
        // context／clause 查不到東西。
        let mut hint = LearningHint::none();
        hint.tail = "去".to_string();
        hint.add_boost(BoostKey::new(BoostKind::Surface, "我"), 1000);
        hint.add_boost(BoostKey::new(BoostKind::Reading, "ㄨㄛˇ"), 1000);
        hint.add_boost(BoostKey::new(BoostKind::Context, "去"), 500);
        assert_eq!(hint.boost_lift("我", "ㄨㄛˇ"), 2500);
        // 換一個詞面／讀音：只有 context 還在（它掛尾端，不掛詞）。
        assert_eq!(hint.boost_lift("你", "ㄋㄧˇ"), 500);
        // clause 與 context 同一個尾端鍵空間：ja 的提示折的是 clause。
        hint.add_boost(BoostKey::new(BoostKind::Clause, "去"), 300);
        assert_eq!(hint.boost_lift("我", "ㄨㄛˇ"), 2800);
    }

    /// 總量上限：多類證據疊到 [`crate::learn::hint::BOOST_TOTAL_CAP`] 為止，
    /// 第三類疊不進去；`rank.group` 還是主排序鍵，boost 不能搬動群組。
    #[test]
    fn boost_lift_is_capped_and_rank_group_still_wins() {
        let mut hint = LearningHint::none();
        hint.tail = "去".to_string();
        // 三類都頂到單類上限：總量 4500，clamp 到 2×1500。
        hint.add_boost(
            BoostKey::new(BoostKind::Surface, "我"),
            crate::learn::hint::BOOST_LIFT_CAP,
        );
        hint.add_boost(
            BoostKey::new(BoostKind::Reading, "ㄨㄛˇ"),
            crate::learn::hint::BOOST_LIFT_CAP,
        );
        hint.add_boost(
            BoostKey::new(BoostKind::Context, "去"),
            crate::learn::hint::BOOST_LIFT_CAP,
        );
        assert_eq!(
            hint.boost_lift("我", "ㄨㄛˇ"),
            crate::learn::hint::BOOST_TOTAL_CAP
        );
        assert_eq!(
            crate::learn::hint::BOOST_TOTAL_CAP,
            2 * crate::learn::hint::BOOST_LIFT_CAP
        );

        // 排序鍵的語意：group 是主鍵。被跳過的詞（group 2）就算有最大
        // boost，也排在 group 1 之後——與 `rank_zh_hypotheses` 同一條規則。
        let skipped = RankBoost { group: 2, lift: 0 };
        let normal = RankBoost::default();
        let cost: i32 = 20;
        let skipped_key = (
            skipped.group,
            cost.saturating_sub(skipped.lift)
                .saturating_sub(hint.boost_lift("我", "ㄨㄛˇ")),
        );
        let normal_key = (
            normal.group,
            cost.saturating_sub(normal.lift).saturating_sub(0),
        );
        assert!(
            skipped_key > normal_key,
            "group 2 不得因 boost 排到 group 1 之前：{skipped_key:?} vs {normal_key:?}"
        );
    }

    #[test]
    fn learn_event_carries_language_reading_and_span() {
        let applied = LearnEvent::Applied {
            seq: 7,
            language: LanguageId::Zh,
            reading: "ㄊㄞˊ ㄅㄟˇ".to_string(),
            left: "去".to_string(),
            span: 2,
            surface: "台北".to_string(),
        };
        let committed = LearnEvent::Committed {
            seq: 7,
            language: LanguageId::Zh,
            reading: "ㄊㄞˊ ㄅㄟˇ".to_string(),
            left: "去".to_string(),
            span: 2,
            surface: "台北".to_string(),
        };
        assert_ne!(applied, committed, "Applied 與 Committed 是不同事件");
        assert_eq!(
            LearnEvent::Undone { seq: 7 }.clone(),
            LearnEvent::Undone { seq: 7 }
        );
    }

    #[test]
    fn test_new_candidate_has_no_pos() {
        let candidate = Candidate::new("我", "ㄨㄛˇ", 12, CandidateSource::Lexicon);
        assert_eq!(candidate.pos, None, "注音候選沒有詞性");
        assert_eq!(candidate.pos_name(), None);
    }

    #[test]
    fn test_with_pos_keeps_id_and_shares_names() {
        let table = PosTable::new(["名詞,普通名詞,一般,*", "動詞,自立,*,*"]);
        let noun = Candidate::new("今日", "きょう", 1, CandidateSource::Lexicon)
            .with_pos(0, table.clone());
        let verb =
            Candidate::new("食べる", "たべる", 2, CandidateSource::Lexicon).with_pos(1, table);

        assert_eq!(noun.pos, Some(0));
        assert_eq!(noun.pos_name(), Some("名詞,普通名詞,一般,*"));
        assert_eq!(verb.pos_name(), Some("動詞,自立,*,*"));

        let missing = Candidate::new("京", "きょう", 3, CandidateSource::Lexicon)
            .with_pos(9, PosTable::new(["名詞"]));
        assert_eq!(missing.pos, Some(9));
        assert_eq!(missing.pos_name(), None, "id 越界不 panic");
    }

    #[test]
    fn test_english_candidates_have_number_keys() {
        let hello = Candidate::new("hello", "hello", 1, CandidateSource::Lexicon);
        let help = Candidate::new("help", "help", 2, CandidateSource::Lexicon);
        assert_eq!(selection_key(0), "1");
        assert_eq!(selection_key(1), "2");
        assert_eq!(selection_key(8), "9");
        assert_eq!(selection_key(9), "0");
        assert_eq!(selection_key(10), "1", "第二欄從 1 重新開始");
        assert_eq!(hello.display_note(), "hello");
        assert_eq!(help.display_note(), "help");
    }

    #[test]
    fn test_selection_key_unique_within_column() {
        let first: Vec<String> = (0..10).map(selection_key).collect();
        let second: Vec<String> = (10..20).map(selection_key).collect();
        assert_eq!(first.len(), 10);
        let unique: std::collections::HashSet<&String> = first.iter().collect();
        assert_eq!(unique.len(), 10, "同一欄的 1–0 不重複：{first:?}");
        assert_eq!(first, second, "下一欄可以有同一組列號");
    }
}
