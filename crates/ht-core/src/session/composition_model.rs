//! Unit 組字模型的核心：型別、純推導與 `Session` 接線。
//!
//! `Session` 用 [`Composition`] 追蹤日文組字的 unit 與游標；中間插入與
//! 刪除都改寫這份模型，顯示文字再由模型推導。尾端逐鍵輸入仍走原本的
//! 羅馬字狀態機，只有游標被方向鍵移到中間時才由模型接手。
//!
//! 唯一的不變量是 [`concat_keys`] 等於使用者按過的鍵序；顯示文字、byte
//! 位移與游標全部由 `units` 推導，不另外保存。
//!
//! 座標約定：
//!
//! - [`Composition::cursor`] 是 unit 索引，範圍 `0..=units.len()`，指在兩個
//!   unit 之間。
//! - [`spans`] 是每個 unit 在 [`text`] 中的 UTF-8 byte 半開區間。
//! - 測試用的 `byte_to_unit` 取 floor：byte 落在某個 unit 內部時回傳該
//!   unit 的索引；游標換算用 `byte_to_cursor_unit`，內部時取右側邊界。

use crate::composition::Owner;
use crate::ja::input::{RomajiEvent, RomajiInput};
use crate::key::Key;

use super::{DisplayUnit, DisplayUnitMeta, Session};

/// `settle` 一次最多看幾個尾端 unit。
pub(super) const SETTLE_UNITS: usize = 8;

/// `settle` 一次最多看幾個按鍵位元組。
pub(super) const SETTLE_BYTES: usize = 16;

/// 一個組字單位。
///
/// `keys` 是產生這個 unit 的原始按鍵，也是唯一真相；`surface` 是畫面字面。
/// 一個 unit 可以佔多個 rune（`今日`），`keys` 也可以比 `surface` 長
/// （`た` = `ta`、`今日` = `kyou`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Unit {
    /// 原始按鍵。
    pub(super) keys: String,
    /// 顯示字面。
    pub(super) surface: String,
    /// 衍生讀音；字面沒有讀音時為 `None`。
    pub(super) reading: Option<String>,
    /// 所有權。
    pub(super) owner: Owner,
    /// 來源種類。
    pub(super) meta: UnitMeta,
}

/// unit 的來源種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum UnitMeta {
    /// 英數、標點等不轉換的字面。
    Literal,
    /// 日文假名。
    Kana,
    /// 漢字（日文或注音轉換結果）。
    Han,
    /// 注音按鍵或注音符號。
    Zh,
}

/// 組字狀態：units 與游標。
///
/// 游標是 unit 索引而不是顯示 rune；中間插入就是 `cursor != units.len()`，
/// 沒有其他隱藏狀態。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Composition {
    /// 依顯示順序排列的 unit。
    pub(super) units: Vec<Unit>,
    /// 游標，指在兩個 unit 之間；範圍 `0..=units.len()`。
    pub(super) cursor: usize,
}

impl Composition {
    /// 建立空的組字狀態。
    pub(super) fn new() -> Self {
        Self::default()
    }
}

/// 串接所有 unit 的顯示字面。
pub(super) fn text(units: &[Unit]) -> String {
    units.iter().map(|unit| unit.surface.as_str()).collect()
}

/// 每個 unit 在 [`text`] 中的 UTF-8 byte 半開區間。
///
/// 區間依序連續、不重疊，總長等於 [`text`] 的 byte 數。空字面的 unit 會
/// 產生零寬區間；正常由 [`insert_literal`] 建立的 unit 不會是空的。
pub(super) fn spans(units: &[Unit]) -> Vec<(usize, usize)> {
    let mut spans = Vec::with_capacity(units.len());
    let mut at = 0usize;
    for unit in units {
        let start = at;
        at += unit.surface.len();
        spans.push((start, at));
    }
    spans
}

/// 把 byte 位移換成 unit 索引。
///
/// 採 floor 語意：落在 unit 內部（包含多位元組字元中間）時回傳該 unit 的
/// 索引；剛好落在 unit 結尾時屬於下一個 unit；超出字串時夾在結尾。
#[cfg(test)]
pub(super) fn byte_to_unit(units: &[Unit], byte: usize) -> usize {
    let mut at = 0usize;
    for (index, unit) in units.iter().enumerate() {
        at += unit.surface.len();
        if byte < at {
            return index;
        }
    }
    units.len()
}

/// 把游標 byte 位移換成 unit 索引；落在 unit 內部時取右側邊界。
///
/// 游標是插入點：正好在 unit 起點時屬於該 unit，落在 unit 中間時視為
/// 該 unit 之後（多 rune 的選字詞只有一個 unit，游標停在中間仍應接尾端）。
pub(super) fn byte_to_cursor_unit(units: &[Unit], byte: usize) -> usize {
    if byte == 0 {
        return 0;
    }
    let mut at = 0usize;
    for (index, unit) in units.iter().enumerate() {
        let start = at;
        at += unit.surface.len();
        if byte == start {
            return index;
        }
        if byte < at {
            return index + 1;
        }
    }
    units.len()
}

/// 第 `index` 個 unit 在 [`text`] 中的 byte 起點；超出範圍時夾在結尾。
pub(super) fn unit_to_byte(units: &[Unit], index: usize) -> usize {
    units
        .iter()
        .take(index)
        .map(|unit| unit.surface.len())
        .sum()
}

/// 在游標位置插入一個字面 unit，游標移到它後面。
pub(super) fn insert_literal(c: &mut Composition, ch: char) {
    let text = ch.to_string();
    c.units.insert(
        c.cursor,
        Unit {
            keys: text.clone(),
            surface: text,
            reading: None,
            owner: Owner::Auto,
            meta: UnitMeta::Literal,
        },
    );
    c.cursor += 1;
}

/// 刪除游標前一個 unit；游標在開頭時不做事並回傳 `false`。
pub(super) fn backspace(c: &mut Composition) -> bool {
    if c.cursor == 0 {
        return false;
    }
    c.units.remove(c.cursor - 1);
    c.cursor -= 1;
    true
}

/// 串接所有 unit 的原始按鍵；必須等於使用者按過的鍵序。
pub(super) fn concat_keys(units: &[Unit]) -> String {
    units.iter().map(|unit| unit.keys.as_str()).collect()
}

/// 在游標插入一個按鍵；未完成的 Literal 前綴會直接接在後面。
///
/// 游標前一個 unit 是這次輸入留下的未完成前綴時，按鍵加在它尾端；否則
/// 在游標位置建立新的 Literal unit。兩種情況游標都停在新按鍵之後。
pub(super) fn insert_key(c: &mut Composition, ch: char) {
    if c.cursor > 0 {
        if let Some(last) = c.units.get_mut(c.cursor - 1) {
            if last.owner == Owner::Auto && last.meta == UnitMeta::Literal && last.keys.is_ascii() {
                last.keys.push(ch);
                last.surface.push(ch);
                return;
            }
        }
    }
    insert_literal(c, ch);
}

/// 把游標前可以重解的尾巴解成かな，回傳被改寫的 unit 範圍。
///
/// 只看游標前、`Auto` 且按鍵仍是 ASCII 的 `Literal` unit；範圍是以游標
/// 為終點、向左連續的字面 run，不往右看，也不跨越 `User` unit 或已完成
/// 的かな／漢字。上限是 [`SETTLE_UNITS`] 個 unit／[`SETTLE_BYTES`] 個
/// 位元組。前後 unit 的字面與按鍵都不會被改寫。沒有可解的尾巴時回傳
/// `None`。
pub(super) fn settle(c: &mut Composition) -> Option<std::ops::Range<usize>> {
    let mut start = c.cursor;
    let mut units = 0usize;
    let mut bytes = 0usize;
    while start > 0 {
        let unit = &c.units[start - 1];
        if unit.owner != Owner::Auto || unit.meta != UnitMeta::Literal || !unit.keys.is_ascii() {
            break;
        }
        if units >= SETTLE_UNITS || bytes + unit.keys.len() > SETTLE_BYTES {
            break;
        }
        units += 1;
        bytes += unit.keys.len();
        start -= 1;
    }
    if start == c.cursor {
        return None;
    }
    let keys = concat_keys(&c.units[start..c.cursor]);
    let (mut replacement, pending) = decode_run(&keys)?;
    if !pending.is_empty() {
        replacement.push(literal_unit(&pending));
    }
    let count = replacement.len();
    if replacement != c.units[start..c.cursor] {
        c.units.splice(start..c.cursor, replacement);
    }
    c.cursor = start + count;
    Some(start..c.cursor)
}

/// 用一個全新的羅馬字狀態機解一整串未完成按鍵。
///
/// 回傳解出的かな單位（拗音與促音已併成一個 unit）與剩下的前綴。任何一鍵
/// 不合法就回傳 `None`，呼叫端維持原狀。
pub(super) fn decode_run(keys: &str) -> Option<(Vec<Unit>, String)> {
    if keys.is_empty() || !keys.is_ascii() {
        return None;
    }
    let mut input = RomajiInput::new();
    for ch in keys.chars() {
        match input.press(Key::char(ch, false)) {
            RomajiEvent::Accepted { .. } => {}
            RomajiEvent::Rejected => return None,
        }
    }
    let mut units: Vec<Unit> = Vec::new();
    for (reading, raw) in input.units().iter().zip(input.raw_units()) {
        let surface = reading.as_str().to_string();
        let merge = units.last().is_some_and(|last| {
            last.meta == UnitMeta::Kana && merges_into_previous(&last.surface, &surface)
        });
        if merge {
            let last = units.last_mut().expect("merge 需要前一個 unit");
            last.surface.push_str(&surface);
            last.keys.push_str(raw);
            match last.reading.as_mut() {
                Some(reading) => reading.push_str(&surface),
                None => last.reading = Some(surface),
            }
        } else {
            units.push(Unit {
                keys: raw.clone(),
                surface: surface.clone(),
                reading: Some(surface),
                owner: Owner::Auto,
                meta: UnitMeta::Kana,
            });
        }
    }
    let pending = input.pending().to_string();
    // 單獨的促音還在等後面的かな；留在字面前綴，下一個按鍵才能把
    // `っ` 和後面的音節併成同一個 unit。
    if !pending.is_empty()
        && units.last().is_some_and(|unit| {
            unit.meta == UnitMeta::Kana
                && unit.surface.chars().count() == 1
                && unit.surface.chars().all(super::units::is_sokuon)
        })
    {
        let merged = units.pop_if(|_| true).expect("剛檢查過有促音").keys;
        return Some((units, format!("{merged}{pending}")));
    }
    Some((units, pending))
}

/// 下一個かな是否要併進前一個 unit（促音組與拗音）。
fn merges_into_previous(previous: &str, next: &str) -> bool {
    previous.chars().last().is_some_and(super::units::is_sokuon)
        || next
            .chars()
            .next()
            .is_some_and(|ch| ch != 'っ' && super::units::is_small_kana(ch))
}

fn literal_unit(text: &str) -> Unit {
    Unit {
        keys: text.to_string(),
        surface: text.to_string(),
        reading: None,
        owner: Owner::Auto,
        meta: UnitMeta::Literal,
    }
}

impl UnitMeta {
    /// 這個來源對應的顯示語言。
    fn lang(self) -> crate::lang::Lang {
        match self {
            Self::Kana | Self::Han => crate::lang::Lang::Ja,
            Self::Zh => crate::lang::Lang::Zh,
            Self::Literal => crate::lang::Lang::Mixed,
        }
    }

    /// 這個來源對應的顯示 meta。
    fn display(self) -> DisplayUnitMeta {
        match self {
            Self::Kana => DisplayUnitMeta::Kana,
            Self::Han => DisplayUnitMeta::Han,
            Self::Zh => DisplayUnitMeta::Zh,
            Self::Literal => DisplayUnitMeta::Literal,
        }
    }

    /// 這個來源在日文 lane 片段裡的語言。
    ///
    /// 日文 lane 只區分字面與非字面；注音來源在這裡仍算日文片段，維持
    /// 原本逐字変換路徑的標籤。
    fn ja_segment_lang(self) -> crate::lang::Lang {
        match self {
            Self::Literal => crate::lang::Lang::Mixed,
            Self::Kana | Self::Han | Self::Zh => crate::lang::Lang::Ja,
        }
    }

    /// 這個來源在片段裡的書寫系統。
    fn script(self) -> crate::segment::Script {
        match self {
            Self::Literal => crate::segment::Script::Latin,
            Self::Kana | Self::Han | Self::Zh => crate::segment::Script::Kana,
        }
    }
}

impl Unit {
    /// 由顯示 unit 建立模型 unit。
    pub(super) fn from_display(unit: &DisplayUnit) -> Self {
        Self {
            keys: unit.keys.clone(),
            surface: unit.surface.clone(),
            reading: unit.reading.clone(),
            owner: unit.owner,
            meta: match unit.meta {
                DisplayUnitMeta::Kana => UnitMeta::Kana,
                DisplayUnitMeta::Han => UnitMeta::Han,
                DisplayUnitMeta::Zh | DisplayUnitMeta::Zhuyin => UnitMeta::Zh,
                DisplayUnitMeta::Literal | DisplayUnitMeta::Unknown | DisplayUnitMeta::Rebuilt => {
                    UnitMeta::Literal
                }
            },
        }
    }

    /// 轉回顯示 unit；語言只由來源種類決定，日文 lane 不另外保存語言。
    pub(super) fn to_display(&self) -> DisplayUnit {
        DisplayUnit {
            surface: self.surface.clone(),
            keys: self.keys.clone(),
            reading: self.reading.clone(),
            lang: self.meta.lang(),
            owner: self.owner,
            meta: self.meta.display(),
        }
    }

    /// 這個 unit 在讀音序列裡佔幾個かな。
    ///
    /// 已轉換的詞帶完整讀音；來源不明的漢字（例如 `良`）在既有路徑只佔一個
    /// 讀音單位，這裡維持同樣的算法，不去猜它真正的讀音。
    pub(super) fn reading_units(&self) -> usize {
        if self.meta == UnitMeta::Literal {
            return 0;
        }
        self.reading
            .as_deref()
            .map(|reading| reading.chars().count())
            .unwrap_or(1)
    }
}

/// 由模型推導片段；前端看到的 japanese 片段與逐字変換一致。
fn ja_segments(model: &Composition) -> Vec<crate::segment::Segment> {
    let mut out = Vec::with_capacity(model.units.len());
    let mut at = 0usize;
    for unit in &model.units {
        let end = at + unit.surface.len();
        out.push(crate::segment::Segment::new(
            at,
            end,
            unit.meta.ja_segment_lang(),
            unit.meta.script(),
        ));
        at = end;
    }
    out
}

impl Session {
    /// 由目前顯示的 units 同步日文 lane 的模型。
    ///
    /// 游標是 unit 索引；顯示 units 已經把拗音、促音與詞典詞併成一個
    /// unit，所以模型與方向鍵看到的是同一組邊界。
    pub(super) fn sync_ja_units(&mut self) {
        if !self.in_ja_lane() {
            self.ja_units = Composition::new();
            return;
        }
        self.ja_units = self.ja_model_from_display();
    }

    /// 由顯示 units 建立模型；游標用 byte 位移換算成 unit 索引。
    ///
    /// 畫面上的游標在未完成前綴之前，但打字實際上接在前綴之後；游標停在
    /// 穩定字串結尾時，把模型游標放到整個顯示的結尾，尾端才會繼續走原本
    /// 的羅馬字狀態機。游標移到前綴裡面時仍保留實際的 unit 位置。
    fn ja_model_from_display(&self) -> Composition {
        let units: Vec<Unit> = self.units.iter().map(Unit::from_display).collect();
        let mut cursor = byte_to_cursor_unit(&units, self.cursor_byte()).min(units.len());
        if cursor < units.len()
            && !self.pending.is_empty()
            && self.cursor_runes() == self.base_rune_count()
        {
            cursor = units.len();
        }
        Composition { units, cursor }
    }

    /// 日文 lane 的中間插入；游標在結尾或按鍵不是羅馬字時回傳 `false`。
    ///
    /// 按鍵先變成 Literal unit 插在 `cursor`，再由 [`settle`] 把游標前
    /// 可解的尾巴併成かな。前後 unit 的 surface 與按鍵原樣保留，新的かな
    /// 用 [`RomajiInput::splice_units`] 接回讀音；整段顯示由模型推導，游標
    /// 停在插入的かな之後。
    pub(super) fn ja_insert_at_cursor(&mut self, ch: char) -> bool {
        if !self.in_ja_lane() || !ch.is_ascii() || ch == ' ' {
            return false;
        }
        // 字面尾巴不屬於日文 unit 流；新按鍵接在整段後面，不切開字面。
        if !self.literal.is_empty() || !self.literal_tail.is_empty() {
            return false;
        }
        self.sync_units();
        let base_model = self.ja_model_from_display();
        if base_model.units.is_empty() {
            return false;
        }
        // 第一次插入前 `ja_units` 是空的；結尾仍走羅馬字狀態機。模型一旦
        // 接手過，游標在結尾就由模型接新按鍵，不再讓 live 重推既有 unit。
        if base_model.cursor >= base_model.units.len() && self.ja_units.units.is_empty() {
            return false;
        }
        if base_model.cursor > base_model.units.len() {
            return false;
        }
        let mut model = base_model.clone();
        let before = model.cursor;
        insert_key(&mut model, ch);
        let Some(range) = settle(&mut model) else {
            return false;
        };
        // 被改寫的範圍對應的讀音：舊的換成新的かな。
        let reading_index: usize = model.units[..range.start]
            .iter()
            .map(Unit::reading_units)
            .sum();
        let removed: usize = base_model.units[range.start..before]
            .iter()
            .map(Unit::reading_units)
            .sum();
        let mut kana = Vec::new();
        let mut raws = Vec::new();
        for unit in &model.units[range.clone()] {
            for (index, kana_unit) in unit.surface.chars().enumerate() {
                if unit.reading_units() == 0 {
                    break;
                }
                kana.push(crate::reading::Unit::new(kana_unit.to_string()));
                raws.push(if index == 0 {
                    unit.keys.clone()
                } else {
                    String::new()
                });
            }
        }
        if reading_index > self.romaji.units().len()
            || !self.romaji.splice_units(reading_index, removed, kana, raws)
        {
            return false;
        }

        self.apply_ja_model(model);
        true
    }

    /// 在日文 lane 的游標插入字面；游標在結尾時回 `false`。
    ///
    /// 字面直接成為 `Literal` unit，右側既有的かな與漢字不重解；游標停在
    /// 插入字面之後。
    pub(super) fn insert_ja_literal_at_cursor(&mut self, text: &str) -> bool {
        // 混打管線也可能直接顯示かな；游標停在かな旁邊時同樣用 unit 模型
        // 插入，不能把整串按鍵重播回切分器。
        let has_kana = self
            .units
            .iter()
            .any(|unit| unit.meta == DisplayUnitMeta::Kana);
        if text.is_empty() || (!self.in_ja_lane() && !has_kana) {
            return false;
        }
        if self.cursor_runes() >= self.rune_count() {
            return false;
        }
        self.sync_units();
        let mut model = self.ja_model_from_display();
        if model.units.is_empty() {
            return false;
        }
        for ch in text.chars() {
            insert_literal(&mut model, ch);
        }
        self.apply_ja_model(model);
        if !self.in_ja_lane() {
            // 模型接管後由 `ja_model_active()` 繼續持有畫面；lane 標記只
            // 表示「這段顯示由日文 unit 模型維護」，不改變使用者模式。
            self.ja_run = true;
        }
        true
    }

    /// 刪掉游標所在的中間字面按鍵；尾巴的未完成前綴與其他 unit 不變。
    ///
    /// 只有使用者明確把游標移到中間、而且目標是 ASCII Literal unit 時接手；
    /// 尾巴的 `k`／`ky` 仍由羅馬字狀態機刪除，已完成的かな走既有 unit 刪除。
    pub(super) fn ja_delete_middle_literal(&mut self, index: usize) -> bool {
        if !self.in_ja_lane() {
            return false;
        }
        self.sync_units();
        let before_model = self.ja_model_from_display();
        // 結尾的多鍵前綴由尾端羅馬字狀態機刪除；這裡只接手中間。
        if before_model.cursor >= before_model.units.len() {
            return false;
        }
        let Some(unit) = self.units.get(index) else {
            return false;
        };
        if unit.meta != DisplayUnitMeta::Literal || !unit.keys.is_ascii() {
            return false;
        }
        // 單一按鍵的字面走既有刪除路徑；這裡只處理尚未完成的多鍵前綴
        // （`ky`），否則會和釘住的 provenance 各說各話。
        if unit.keys.chars().count() < 2 {
            return false;
        }
        let mut model = self.ja_model_from_display();
        let target = if index >= model.cursor {
            // Delete：目標是游標右側的 unit，先把它放到游標前再刪。
            model.cursor = index.saturating_add(1).min(model.units.len());
            index
        } else {
            index
        };
        if model.cursor != target.saturating_add(1) {
            return false;
        }
        // 未完成前綴（`ky`）在畫面上是一個 Literal unit；退回尾端逐鍵
        // 輸入時 Backspace 一次只刪一個按鍵，中間刪除也一樣。
        let multi = model
            .units
            .get(target)
            .is_some_and(|unit| unit.keys.chars().count() > 1);
        if multi {
            if let Some(unit) = model.units.get_mut(target) {
                unit.keys.pop();
                unit.surface.pop();
            }
        } else if !backspace(&mut model) {
            return false;
        }
        if model.units.is_empty() {
            // 刪到沒有 unit 就是取消整段組字（Escape 等價）。
            self.clear_composition();
            return true;
        }
        self.apply_ja_model(model);
        true
    }

    /// 把模型推導出的顯示寫回 session：base、units、片段與游標都只看模型。
    fn apply_ja_model(&mut self, model: Composition) {
        let display = text(&model.units);
        let units_spans = spans(&model.units);
        let cursor_byte = units_spans
            .get(model.cursor)
            .map(|(start, _)| *start)
            .unwrap_or_else(|| unit_to_byte(&model.units, model.cursor));
        let cursor_rune = crate::output::rune_offset(&display, cursor_byte);
        self.base = display.clone();
        self.pending.clear();
        self.literal.clear();
        self.literal_offset = 0;
        self.cursor_rune = cursor_rune;
        self.units = model.units.iter().map(Unit::to_display).collect();
        self.unit_spans = super::units::key_spans(&self.units);
        self.unit_override = Some(super::units::UnitOverride::Applied((
            self.units.clone(),
            self.unit_spans.clone(),
        )));
        self.segments = ja_segments(&model);
        self.ja_run_keys = self.romaji.raw_keys();
        self.ja_units = model;
        self.freeze_ja_display(&display, cursor_rune);
        self.pin_live_to_model();
    }

    /// 對整個模型套用假名轉換；中間插入後 F6／F7／F8 以模型為準。
    ///
    /// 只有畫面仍完全等於模型時才接手；尾端已追加新輸入就留給既有的
    /// 片段轉換。回傳 `false` 表示這次沒有改動，呼叫端照原路徑處理。
    pub(super) fn transform_ja_model(&mut self, transform: crate::ja::live::KanaTransform) -> bool {
        if !self.in_ja_lane() || self.ja_units.units.is_empty() {
            return false;
        }
        if text(&self.ja_units.units) != self.composed_text() {
            return false;
        }
        let mut model = self.ja_units.clone();
        let mut changed = false;
        for unit in &mut model.units {
            if unit.reading_units() == 0 {
                continue;
            }
            let source = unit
                .reading
                .clone()
                .filter(|reading| !reading.is_empty())
                .unwrap_or_else(|| unit.surface.clone());
            let surface = transform.apply(&source);
            if surface != unit.surface {
                unit.surface = surface;
                unit.meta = UnitMeta::Kana;
                unit.owner = Owner::User;
                changed = true;
            }
        }
        if changed {
            self.apply_ja_model(model);
        }
        changed
    }

    /// 依整個模型目前的字形切換平假名／片假名。
    pub(super) fn toggle_ja_model(&mut self) -> bool {
        if !self.in_ja_lane() || self.ja_units.units.is_empty() {
            return false;
        }
        if text(&self.ja_units.units) != self.composed_text() {
            return false;
        }
        let has_katakana = self.ja_units.units.iter().any(|unit| {
            unit.surface
                .chars()
                .any(|ch| ('ァ'..='ヺ').contains(&ch) || ('｡'..='ﾟ').contains(&ch))
        });
        let transform = if has_katakana {
            crate::ja::live::KanaTransform::Hiragana
        } else {
            crate::ja::live::KanaTransform::Katakana
        };
        self.transform_ja_model(transform)
    }

    /// 目前畫面是否仍完全由中間插入的模型產生。
    pub(super) fn ja_model_active(&self) -> bool {
        self.in_ja_lane()
            && !self.ja_units.units.is_empty()
            && text(&self.ja_units.units) == self.base
    }

    /// 候選套用後把模型跟新的顯示 units 對齊，再把整段鎖回 live。
    ///
    /// 只有原本就是模型產生的畫面才接手；一般尾端選字仍走原有路徑。
    pub(super) fn adopt_ja_override_units(&mut self, units: &[DisplayUnit]) {
        if !self.in_ja_lane() || self.ja_units.units.is_empty() {
            return;
        }
        let model_units: Vec<Unit> = units.iter().map(Unit::from_display).collect();
        let cursor = byte_to_cursor_unit(&model_units, self.cursor_byte()).min(model_units.len());
        self.apply_ja_model(Composition {
            units: model_units,
            cursor,
        });
    }

    /// 把模型整段固定進 live 控制器；完成的かな單位才能對上讀音序列。
    ///
    /// 每個 unit 一個 `UserSegment`，候選仍可只換其中一格；尾端新輸入只會
    /// 轉換鎖定範圍後的讀音，不會把左邊已插入的 unit 重推。
    fn pin_live_to_model(&mut self) {
        let Some(live) = self.live.as_mut() else {
            return;
        };
        let seq: Vec<crate::reading::Unit> = self.romaji.units().to_vec();
        let mut start = 0usize;
        let mut users = Vec::with_capacity(self.ja_units.units.len());
        for unit in &self.ja_units.units {
            let units = unit.reading_units();
            if units == 0 {
                return;
            }
            let reading = unit
                .reading
                .clone()
                .filter(|reading| !reading.is_empty())
                .unwrap_or_else(|| unit.surface.clone());
            users.push(crate::ja::live::UserSegment {
                start,
                units,
                reading,
                surface: unit.surface.clone(),
            });
            start += units;
        }
        if start == seq.len() && !users.is_empty() {
            let _ = live.fix_seq(&seq, users);
        }
    }

    /// 把模型推導出的顯示固定成 User 片段，前後 unit 不再被重轉。
    fn freeze_ja_display(&mut self, display: &str, cursor_rune: usize) {
        let mut segments = Vec::with_capacity(self.ja_units.units.len());
        let mut at = 0usize;
        for unit in &self.ja_units.units {
            let width = unit.surface.chars().count();
            let reading_units = unit.reading_units();
            // 選過的 unit 可能只剩字面（`た` 的 keys 就是「た」）；讀音仍要
            // 用字面補齊，否則 Composition 的讀音會少一段，live 會把前後
            // unit 重推成別的詞。
            let reading = if reading_units > 0 {
                unit.reading
                    .clone()
                    .filter(|reading| !reading.is_empty())
                    .unwrap_or_else(|| unit.surface.clone())
            } else {
                String::new()
            };
            segments.push(crate::composition::CompSegment::from_lang(
                at..at + width,
                reading,
                reading_units,
                if reading_units > 0 {
                    crate::lang::Lang::Ja
                } else {
                    crate::lang::Lang::Mixed
                },
                Owner::Auto,
            ));
            at += width;
        }
        let reading: String = self
            .romaji
            .units()
            .iter()
            .map(crate::reading::Unit::as_str)
            .collect();
        self.composition.clear();
        self.composition
            .replace_segments(display.to_string(), cursor_rune, segments);
        if !reading.is_empty() {
            self.composition.mark_user_units(
                crate::lang::Lang::Ja,
                0,
                reading.chars().count(),
                &reading,
                display,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, OnceLock};

    use super::*;
    use crate::ja::decode::JaDecoder;
    use crate::ja::live;
    use crate::key::Key;
    use crate::lattice::{InMemoryLexicon, LexEntry};
    use crate::mixed::English;
    use crate::score::{probability_cost, BigramLm, ZhLm};
    use crate::session::{Session, SessionConfig};
    use crate::{KeyCode, Mode};

    fn unit(keys: &str, surface: &str, reading: Option<&str>, meta: UnitMeta) -> Unit {
        Unit {
            keys: keys.to_string(),
            surface: surface.to_string(),
            reading: reading.map(str::to_string),
            owner: Owner::Auto,
            meta,
        }
    }

    fn assert_spans_invariants(units: &[Unit]) {
        let text = text(units);
        let spans = spans(units);
        let mut previous_end = 0;
        for (start, end) in &spans {
            assert_eq!(*start, previous_end, "span 必須連續：{spans:?}");
            assert!(start < end, "span 不得是零寬：{spans:?}");
            assert!(
                text.is_char_boundary(*start) && text.is_char_boundary(*end),
                "span 必須落在字元邊界：{spans:?}"
            );
            previous_end = *end;
        }
        assert_eq!(previous_end, text.len(), "span 必須覆蓋整個字串");
    }

    #[test]
    fn empty_composition_has_no_units_and_zero_cursor() {
        let c = Composition::new();
        assert!(c.units.is_empty());
        assert_eq!(c.cursor, 0);
        assert_eq!(text(&c.units), "");
        assert_eq!(spans(&c.units), []);
        assert_eq!(concat_keys(&c.units), "");
        assert_eq!(byte_to_unit(&c.units, 0), 0);
        assert_eq!(byte_to_unit(&c.units, 99), 0);
        assert_eq!(unit_to_byte(&c.units, 0), 0);
        assert_eq!(unit_to_byte(&c.units, 99), 0);
    }

    #[test]
    fn insert_literal_and_backspace_keep_keys_in_sync() {
        let mut c = Composition::new();
        for ch in "今日は".chars() {
            insert_literal(&mut c, ch);
        }
        assert_eq!(concat_keys(&c.units), "今日は");
        assert_eq!(text(&c.units), "今日は");
        assert_eq!(c.cursor, 3);

        assert!(backspace(&mut c));
        assert_eq!(concat_keys(&c.units), "今日");
        assert_eq!(c.cursor, 2);

        assert!(backspace(&mut c));
        assert!(backspace(&mut c));
        assert_eq!(c.cursor, 0);
        assert!(!backspace(&mut c), "游標在開頭時不得再刪");
        assert!(c.units.is_empty());
    }

    fn press_run(c: &mut Composition, keys: &str) {
        for ch in keys.chars() {
            insert_key(c, ch);
            settle(c);
        }
    }

    #[test]
    fn insert_key_and_settle_merge_one_syllable() {
        let mut c = Composition::new();
        press_run(&mut c, "ta");
        assert_eq!(text(&c.units), "た");
        assert_eq!(concat_keys(&c.units), "ta", "かな unit 仍記得原始按鍵");
        assert_eq!(c.cursor, 1);

        press_run(&mut c, "kya");
        assert_eq!(text(&c.units), "たきゃ", "拗音是一個 unit");
        assert_eq!(c.units.len(), 2);
        assert_eq!(c.units[1].keys, "kya");
        assert_eq!(concat_keys(&c.units), "takya");
    }

    #[test]
    fn settle_keeps_sokuon_with_the_syllable() {
        let mut c = Composition::new();
        press_run(&mut c, "kka");
        assert_eq!(text(&c.units), "っか");
        assert_eq!(c.units.len(), 1, "促音組是一個 unit");
        assert_eq!(c.units[0].keys, "kka");
        assert_eq!(concat_keys(&c.units), "kka");

        let mut c = Composition::new();
        press_run(&mut c, "xtu");
        assert_eq!(text(&c.units), "っ");
        assert_eq!(c.units[0].keys, "xtu");
    }

    #[test]
    fn unfinished_keys_stay_literal_and_cursor_follows() {
        let mut c = Composition::new();
        press_run(&mut c, "k");
        assert_eq!(text(&c.units), "k");
        assert_eq!(c.units[0].meta, UnitMeta::Literal);
        assert_eq!(c.cursor, 1);

        insert_key(&mut c, 'y');
        settle(&mut c);
        assert_eq!(text(&c.units), "ky");
        assert_eq!(c.units.len(), 1, "未完成前綴接在同一個 Literal unit");
        assert_eq!(c.units[0].keys, "ky");

        insert_key(&mut c, 'a');
        settle(&mut c);
        assert_eq!(text(&c.units), "きゃ");
        assert_eq!(c.units.len(), 1);
    }

    #[test]
    fn settle_never_touches_finished_units() {
        let mut c = Composition {
            units: vec![unit("ta", "た", Some("た"), UnitMeta::Kana)],
            cursor: 1,
        };
        press_run(&mut c, "k");
        assert_eq!(text(&c.units), "たk");
        press_run(&mut c, "a");
        assert_eq!(text(&c.units), "たか");
        assert_eq!(c.units[0], unit("ta", "た", Some("た"), UnitMeta::Kana));
        assert_eq!(c.units[1], unit("ka", "か", Some("か"), UnitMeta::Kana));
        assert_eq!(c.cursor, 2);
    }

    #[test]
    fn settle_window_is_bounded_by_units_and_bytes() {
        // 9 個各自合法的單鍵 unit：只解尾巴 8 個，第一個維持 Literal。
        let mut c = Composition {
            units: (0..9)
                .map(|_| unit("a", "a", None, UnitMeta::Literal))
                .collect(),
            cursor: 9,
        };
        assert!(settle(&mut c).is_some());
        assert_eq!(text(&c.units), "aああああああああ");
        assert_eq!(c.cursor, 9);
        assert_eq!(concat_keys(&c.units), "aaaaaaaaa");
        assert_eq!(c.units[0].meta, UnitMeta::Literal);

        // 16 bytes 上限：前一個 unit 太長就不進視窗。
        let long = "a".repeat(17);
        let mut c = Composition {
            units: vec![
                unit(&long, &long, None, UnitMeta::Literal),
                unit("a", "a", None, UnitMeta::Literal),
            ],
            cursor: 2,
        };
        assert!(settle(&mut c).is_some(), "後一個 unit 在 16 bytes 內");
        assert_eq!(c.units[0].meta, UnitMeta::Literal);
        assert_eq!(c.units[1].surface, "あ");
    }

    #[test]
    fn decode_run_rejects_invalid_keys() {
        assert!(decode_run("ka").is_some());
        assert!(decode_run("kz").is_none(), "k 後面接 z 不是合法羅馬字");
        assert!(decode_run("").is_none());
        assert!(decode_run("か").is_none(), "只解 ASCII 按鍵");
    }

    #[test]
    fn insert_key_does_not_rederive_neighbors() {
        let mut c = Composition {
            units: vec![
                unit("kyou", "今日", Some("きょう"), UnitMeta::Han),
                unit("ha", "は", Some("は"), UnitMeta::Kana),
            ],
            cursor: 1,
        };
        press_run(&mut c, "ka");
        assert_eq!(text(&c.units), "今日かは");
        assert_eq!(concat_keys(&c.units), "kyoukaha");
        assert_eq!(c.cursor, 2);
        assert_eq!(
            c.units[0],
            unit("kyou", "今日", Some("きょう"), UnitMeta::Han),
            "前面的詞典詞不得被重解"
        );
        assert_eq!(c.units[2], unit("ha", "は", Some("は"), UnitMeta::Kana));
        assert_eq!(spans(&c.units), [(0, 6), (6, 9), (9, 12)]);
    }

    #[test]
    fn display_units_round_trip_through_the_model() {
        let display = super::super::DisplayUnit {
            surface: "今日".to_string(),
            keys: "kyou".to_string(),
            reading: Some("きょう".to_string()),
            lang: crate::lang::Lang::Ja,
            owner: Owner::Auto,
            meta: super::super::DisplayUnitMeta::Han,
        };
        let model = Unit::from_display(&display);
        assert_eq!(model.meta, UnitMeta::Han);
        assert_eq!(model.reading_units(), 3, "今日 的讀音是 きょう 三個かな");
        let back = model.to_display();
        assert_eq!(back.surface, display.surface);
        assert_eq!(back.keys, display.keys);
        assert_eq!(back.reading, display.reading);
        assert_eq!(back.meta, display.meta);
        assert_eq!(back.lang, display.lang);

        let literal = unit("k", "k", None, UnitMeta::Literal);
        assert_eq!(literal.reading_units(), 0);
        let missing = unit("良", "良", None, UnitMeta::Han);
        assert_eq!(
            missing.reading_units(),
            1,
            "既有路徑把來源不明的漢字算一個讀音"
        );
    }

    #[test]
    fn text_and_spans_cover_concatenated_surfaces() {
        let units = [
            unit("ta", "た", Some("た"), UnitMeta::Kana),
            unit("kyou", "今日", Some("きょう"), UnitMeta::Han),
            unit("hello", "hello", None, UnitMeta::Literal),
        ];
        assert_eq!(text(&units), "た今日hello");
        assert_eq!(
            spans(&units),
            [(0, 3), (3, 9), (9, 14)],
            "た 3 bytes、今日 6 bytes、hello 5 bytes"
        );
        assert_spans_invariants(&units);
    }

    #[test]
    fn byte_and_unit_offsets_round_trip_on_boundaries() {
        let units = [
            unit("ta", "た", Some("た"), UnitMeta::Kana),
            unit("kyou", "今日", Some("きょう"), UnitMeta::Han),
        ];
        let text_bytes = text(&units).len();
        assert_eq!(text_bytes, 9);

        // `byte_to_unit(unit_to_byte(i)) == i` 的邊界值：0、每個 unit 起點、結尾。
        assert_eq!(unit_to_byte(&units, 0), 0);
        assert_eq!(unit_to_byte(&units, 1), 3);
        assert_eq!(unit_to_byte(&units, 2), 9);
        assert_eq!(unit_to_byte(&units, 3), 9, "超出範圍夾在結尾");

        for index in 0..=units.len() {
            assert_eq!(
                byte_to_unit(&units, unit_to_byte(&units, index)),
                index,
                "unit {index} 的起點必須換算回同一個索引"
            );
        }

        // unit 內部的 byte 取 floor；`た` 是 3 bytes、`今日` 是 6 bytes。
        for byte in [0, 1, 2] {
            assert_eq!(byte_to_unit(&units, byte), 0, "byte {byte} 在 た 內");
        }
        for byte in [3, 4, 8] {
            assert_eq!(byte_to_unit(&units, byte), 1, "byte {byte} 在 今日 內");
        }
        assert_eq!(byte_to_unit(&units, 9), 2, "結尾是 unit 數");
        assert_eq!(byte_to_unit(&units, 100), 2, "超出字串夾在結尾");
    }

    #[test]
    fn insert_literal_in_the_middle_keeps_keys_order() {
        let mut c = Composition {
            units: vec![
                unit("kyou", "今日", Some("きょう"), UnitMeta::Han),
                unit("ha", "は", Some("は"), UnitMeta::Kana),
            ],
            cursor: 1,
        };
        insert_literal(&mut c, '，');
        assert_eq!(text(&c.units), "今日，は");
        assert_eq!(concat_keys(&c.units), "kyou，ha");
        assert_eq!(c.cursor, 2);
        assert_eq!(spans(&c.units), [(0, 6), (6, 9), (9, 12)]);
        assert_spans_invariants(&c.units);

        // 中間插入後再刪，只會刪掉剛插入的字面。
        assert!(backspace(&mut c));
        assert_eq!(text(&c.units), "今日は");
        assert_eq!(concat_keys(&c.units), "kyouha");
        assert_eq!(c.cursor, 1);
    }

    struct EngineFixture {
        ja: Arc<JaDecoder>,
        lexicon: Arc<InMemoryLexicon>,
        lm: Arc<ZhLm>,
        english: Option<Arc<English>>,
    }

    #[test]
    fn cursor_can_sit_before_between_and_after_units() {
        // 游標是 unit 之間的點：`cursor` 0、中間與 `units.len()` 都合法，
        // 而且不影響已推導出的文字與鍵序。
        let units = vec![
            unit("a", "a", None, UnitMeta::Literal),
            unit("b", "b", None, UnitMeta::Literal),
            unit("c", "c", None, UnitMeta::Literal),
        ];
        for cursor in 0..=units.len() {
            let c = Composition {
                units: units.clone(),
                cursor,
            };
            assert_eq!(text(&c.units), "abc");
            assert_eq!(concat_keys(&c.units), "abc");
            assert_eq!(unit_to_byte(&c.units, c.cursor), cursor);
        }

        for (cursor, want) in [(0, "Xabc"), (1, "aXbc"), (2, "abXc"), (3, "abcX")] {
            let mut c = Composition {
                units: units.clone(),
                cursor,
            };
            insert_literal(&mut c, 'X');
            assert_eq!(text(&c.units), want);
            assert_eq!(c.cursor, cursor + 1);
            assert_eq!(concat_keys(&c.units), want);
        }
    }

    fn engine_fixture() -> Option<&'static EngineFixture> {
        static CACHE: OnceLock<Option<EngineFixture>> = OnceLock::new();
        CACHE
            .get_or_init(|| {
                let root = ht_testdata::root()?;
                let ja_path = ht_testdata::path("packs/ja-lexicon-mozc-v2.pack")?;
                let ja = JaDecoder::open_with_context(ja_path).ok()?;
                let bundle = ht_data::zh::Bundle::open_split(
                    root.join("build-zh"),
                    root.join("build-zh-bigram"),
                )
                .ok()?;
                let lm = ZhLm::from_lm(bundle.lm);
                let mut lexicon = InMemoryLexicon::new();
                for view in bundle.lexicon.entries() {
                    let unigram = lm.uni(view.surface);
                    let cost =
                        probability_cost(view.prw as f64).saturating_add(probability_cost(unigram));
                    lexicon.push(LexEntry::new(
                        view.surface,
                        bundle.lexicon.reading(view.index),
                        cost,
                        0,
                    ));
                }
                // 單元測試的 `default_english()` 只有內建原型詞；要重現引擎
                // 子行程的 `case` 判定，必須像 ht-engine loader 一樣載入
                // 出貨英文詞表。
                let english = English::load_optional(&root.join("english")).map(Arc::new);
                Some(EngineFixture {
                    ja: Arc::new(ja),
                    lexicon: Arc::new(lexicon),
                    lm: Arc::new(lm),
                    english,
                })
            })
            .as_ref()
    }

    fn ja_session() -> Option<Session> {
        let fixture = engine_fixture()?;
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new((*fixture.ja).clone().with_particle_rewrite(false)));
        config.ja_only = true;
        config.ja_live = live::Config {
            enabled: true,
            idle_delay: std::time::Duration::ZERO,
            ..live::Config::default()
        };
        Some(Session::new(config))
    }

    fn zh_session() -> Option<Session> {
        let fixture = engine_fixture()?;
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(Arc::clone(&fixture.lexicon));
        config.zh_lm = Some(Arc::clone(&fixture.lm));
        Some(Session::new(config))
    }

    fn mixed_session() -> Option<Session> {
        let fixture = engine_fixture()?;
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new((*fixture.ja).clone()));
        config.zh_lexicon = Some(Arc::clone(&fixture.lexicon));
        config.zh_lm = Some(Arc::clone(&fixture.lm));
        config.english = fixture.english.clone();
        Some(Session::new(config))
    }

    fn press(session: &mut Session, keys: &str) {
        for ch in keys.chars() {
            let key = if ch == ' ' {
                Key::new(KeyCode::Space, None, false)
            } else {
                Key::char(ch, false)
            };
            session.press(key);
        }
    }

    fn byte_at_rune(text: &str, rune: usize) -> usize {
        text.char_indices()
            .nth(rune)
            .map(|(byte, _)| byte)
            .unwrap_or(text.len())
    }

    struct Case {
        label: &'static str,
        keys: &'static str,
        units: Vec<Unit>,
        /// 引擎片段各由幾個連續 unit 組成；用來從 unit spans 推導 segments。
        groups: &'static [usize],
    }

    /// 把同一串鍵送進現有引擎，再用手算的 units 推導 preedit／cursor／
    /// segments 並逐項比對。
    ///
    /// 游標換算規則：現有 `Snapshot::cursor_rune` 是顯示 rune 座標，新模型
    /// 的 `cursor` 是 unit 索引。兩者只能經 byte 對齊：
    ///
    /// ```text
    /// unit_index = byte_to_unit(units, byte_at_rune(preedit, cursor_rune))
    /// rune_cursor = rune_offset(preedit, unit_to_byte(units, unit_index))
    /// ```
    ///
    /// `byte_to_unit` 取 floor，所以游標落在 unit 內部時會吸附到該 unit 的
    /// 左緣；既有的打字與方向鍵移動都停在 unit 邊界，兩式互為反函式。
    fn assert_matches_engine(session: &mut Session, case: &Case, settle: bool) {
        press(session, case.keys);
        if settle {
            session.ja_live_idle();
        }
        let snapshot = session.snapshot();

        assert_eq!(
            concat_keys(&case.units),
            case.keys,
            "{}：unit keys 必須等於原鍵序",
            case.label
        );
        assert_eq!(
            text(&case.units),
            snapshot.preedit,
            "{}：surface 串接必須等於引擎 preedit",
            case.label
        );
        assert_spans_invariants(&case.units);

        let cursor_unit = byte_to_unit(
            &case.units,
            byte_at_rune(&snapshot.preedit, snapshot.cursor_rune),
        );
        let cursor_rune =
            crate::output::rune_offset(&snapshot.preedit, unit_to_byte(&case.units, cursor_unit));
        assert_eq!(
            cursor_rune, snapshot.cursor_rune,
            "{}：unit 游標換算回 rune 必須等於引擎游標",
            case.label
        );

        let mut derived = Vec::new();
        let mut at = 0usize;
        for &count in case.groups {
            let start = unit_to_byte(&case.units, at);
            at += count;
            assert!(at <= case.units.len(), "{}：分組超出 unit 數", case.label);
            derived.push((start, unit_to_byte(&case.units, at)));
        }
        let engine: Vec<(usize, usize)> = snapshot
            .segments
            .iter()
            .map(|segment| (segment.start, segment.end))
            .collect();
        assert_eq!(
            derived, engine,
            "{}：units 分組必須推導出引擎 segments",
            case.label
        );
    }

    #[test]
    fn matches_existing_engine_for_ja_sequences() {
        let Some(_) = engine_fixture() else {
            ht_testdata::report_missing("缺少日文或注音測試資料，跳過引擎對照");
            return;
        };
        let cases = [
            Case {
                label: "watashi",
                keys: "watashi",
                units: vec![unit("watashi", "私", Some("わたし"), UnitMeta::Han)],
                groups: &[1],
            },
            Case {
                label: "tachibana",
                keys: "tachibana",
                units: vec![unit("tachibana", "立花", Some("たちばな"), UnitMeta::Han)],
                groups: &[1],
            },
            Case {
                label: "kyouhaiitenki",
                keys: "kyouhaiitenki",
                units: vec![
                    unit("kyou", "今日", Some("きょう"), UnitMeta::Han),
                    unit("ha", "は", Some("は"), UnitMeta::Kana),
                    unit("i", "良", None, UnitMeta::Han),
                    unit("i", "い", Some("い"), UnitMeta::Kana),
                    unit("tenki", "天気", Some("てんき"), UnitMeta::Han),
                ],
                groups: &[2, 2, 1],
            },
            Case {
                label: "gakkou",
                keys: "gakkou",
                units: vec![unit("gakkou", "学校", Some("がっこう"), UnitMeta::Han)],
                groups: &[1],
            },
            Case {
                label: "shinbun",
                keys: "shinbun",
                units: vec![unit("shinbun", "新聞", Some("しんぶん"), UnitMeta::Han)],
                groups: &[1],
            },
        ];
        for case in &cases {
            let Some(mut session) = ja_session() else {
                return;
            };
            assert_matches_engine(&mut session, case, true);
        }
    }

    #[test]
    fn matches_existing_engine_for_zh_sequences() {
        if engine_fixture().is_none() {
            ht_testdata::report_missing("缺少日文或注音測試資料，跳過引擎對照");
            return;
        }
        let cases = [
            Case {
                label: "5k4ek4",
                keys: "5k4ek4",
                units: vec![
                    unit("5k4", "這", Some("ㄓㄜˋ"), UnitMeta::Han),
                    unit("ek4", "個", Some("ㄍㄜˋ"), UnitMeta::Han),
                ],
                groups: &[2],
            },
            Case {
                label: "ji3",
                keys: "ji3",
                units: vec![unit("ji3", "我", Some("ㄨㄛˇ"), UnitMeta::Han)],
                groups: &[1],
            },
            Case {
                label: "su3",
                keys: "su3",
                units: vec![unit("su3", "你", Some("ㄋㄧˇ"), UnitMeta::Han)],
                groups: &[1],
            },
        ];
        for case in &cases {
            let Some(mut session) = zh_session() else {
                return;
            };
            assert_matches_engine(&mut session, case, false);
        }
    }

    #[test]
    fn matches_existing_engine_for_mixed_sequences() {
        if engine_fixture().is_none() {
            ht_testdata::report_missing("缺少日文或注音測試資料，跳過引擎對照");
            return;
        }
        if engine_fixture()
            .and_then(|fixture| fixture.english.as_ref())
            .is_none()
        {
            ht_testdata::report_missing("缺少 english/ 詞表，跳過混合路徑對照");
            return;
        }
        let hello: Vec<Unit> = "hello"
            .chars()
            .map(|ch| unit(&ch.to_string(), &ch.to_string(), None, UnitMeta::Literal))
            .collect();
        let case: Vec<Unit> = "case"
            .chars()
            .map(|ch| unit(&ch.to_string(), &ch.to_string(), None, UnitMeta::Literal))
            .collect();
        let cases = [
            Case {
                label: "5k4ek4 + ji3",
                keys: "5k4ek4ji3",
                units: vec![
                    unit("5k4", "這", Some("ㄓㄜˋ"), UnitMeta::Han),
                    unit("ek4", "個", Some("ㄍㄜˋ"), UnitMeta::Han),
                    unit("ji3", "我", Some("ㄨㄛˇ"), UnitMeta::Han),
                ],
                groups: &[2, 1],
            },
            Case {
                label: "hello",
                keys: "hello",
                units: hello,
                groups: &[5],
            },
            Case {
                label: "case",
                keys: "case",
                units: case,
                groups: &[4],
            },
        ];
        for case in &cases {
            let Some(mut session) = mixed_session() else {
                return;
            };
            assert_matches_engine(&mut session, case, false);
        }
    }
}
