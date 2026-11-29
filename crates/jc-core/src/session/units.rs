//! 顯示字元 provenance。
//!
//! 候選、刪除與未來的記憶都以「一個顯示字元」為單位，不再用整段字面
//! span。每個 [`DisplayUnit`] 記住畫面上的那一個字元、產生它的原始按鍵、
//! 讀音、語言與所有權。`units.surface` 串接起來必須等於 `preedit`。
//!
//! `keys` 是正規化後的字串：注音是標準鍵盤按鍵（`ji3`），日文是羅馬字
//! （`shi`），英數與標點是字元本身。`meta` 說明這個單位是怎麼來的，讓
//! 後續規則不必再从字面猜。

use crate::composition::{CompSegment, Owner};
use crate::ja::input::RomajiInput;
use crate::key::Key;
use crate::lang::Lang;
use crate::zh::keyboard::Keyboard;
use crate::zh::syllable::{class_of, parse_reading, Class, TONE1, UNTONED_MARK};

use super::Session;

/// 顯示字元的來源種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DisplayUnitMeta {
    /// 注音按鍵切出來的漢字或注音字面。
    Zh,
    /// 注音符號本身（未轉換的 ㄨ、ㄛ、ˇ）。
    Zhuyin,
    /// かな。
    Kana,
    /// 漢字（注音或日文轉換結果）。
    Han,
    /// 英數、標點與其他字面。
    #[default]
    Literal,
    /// 無法判定來源；`keys` 等於字面本身。
    Unknown,
}

/// 一個顯示字元的來源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayUnit {
    /// 畫面上的那一個字元。
    pub surface: String,
    /// 產生這個字元的正規化原始按鍵。
    pub keys: String,
    /// 讀音；字面沒有讀音時為 `None`。
    pub reading: Option<String>,
    /// 語言。
    pub lang: Lang,
    /// 所有權。
    pub owner: Owner,
    /// 來源種類。
    pub meta: DisplayUnitMeta,
}

impl DisplayUnit {
    fn new(
        surface: impl Into<String>,
        keys: impl Into<String>,
        reading: Option<String>,
        lang: Lang,
        owner: Owner,
        meta: DisplayUnitMeta,
    ) -> Self {
        Self {
            surface: surface.into(),
            keys: keys.into(),
            reading,
            lang,
            owner,
            meta,
        }
    }
}

/// 固定下來的 provenance：units 與平行的按鍵範圍。
pub(super) type UnitSnapshot = (Vec<DisplayUnit>, Vec<(usize, usize)>);

/// 建立 unit 時暫存的顯示位置與按鍵範圍。
struct Built {
    rune: usize,
    unit: DisplayUnit,
    /// `AsciiInput::typed()` 的位元組範圍；沒有對應按鍵時是 `(0, 0)`。
    typed: (usize, usize),
}

impl Session {
    /// 重新計算顯示字元 provenance。
    pub(super) fn sync_units(&mut self) {
        if let Some((units, spans)) = self.unit_override.clone() {
            let joined: String = units.iter().map(|unit| unit.surface.as_str()).collect();
            if joined == self.composed_text() {
                self.units = units;
                self.unit_spans = spans;
                return;
            }
            self.unit_override = None;
        }
        let (units, spans) = self.compute_units();
        self.units = units;
        self.unit_spans = spans;
        #[cfg(test)]
        {
            let joined: String = self
                .units
                .iter()
                .map(|unit| unit.surface.as_str())
                .collect();
            debug_assert_eq!(
                joined,
                self.composed_text(),
                "units.surface 串接必須等於 preedit"
            );
        }
    }

    /// 目前的顯示字元 provenance。
    pub fn units(&self) -> &[DisplayUnit] {
        &self.units
    }

    pub(super) fn compute_units(&self) -> (Vec<DisplayUnit>, Vec<(usize, usize)>) {
        let text = self.composed_text();
        if let Some((units, spans)) = &self.unit_override {
            let joined: String = units.iter().map(|unit| unit.surface.as_str()).collect();
            if joined == text {
                return (units.clone(), spans.clone());
            }
        }
        let expected: Vec<char> = text.chars().collect();
        if expected.is_empty() {
            return (Vec::new(), Vec::new());
        }
        // 純 ASCII 畫面就是字面本身；長 run 不必每次重跑切分規劃。
        if expected.iter().all(|ch| ch.is_ascii()) {
            let typed = self.ascii.typed();
            let same = typed == text;
            let mut byte = 0usize;
            let mut units = Vec::with_capacity(expected.len());
            let mut spans = Vec::with_capacity(expected.len());
            for ch in &expected {
                units.push(DisplayUnit {
                    surface: ch.to_string(),
                    keys: ch.to_string(),
                    reading: None,
                    lang: Lang::En,
                    owner: Owner::Auto,
                    meta: DisplayUnitMeta::Literal,
                });
                if same && text.is_char_boundary(byte) {
                    spans.push((byte, byte + ch.len_utf8()));
                } else {
                    spans.push((0, 0));
                }
                byte += ch.len_utf8();
            }
            return (units, spans);
        }
        let built = self.build_units();
        let mut units = Vec::with_capacity(expected.len());
        let mut spans = Vec::with_capacity(expected.len());
        let mut ok = built.len() == expected.len();
        if ok {
            // `Built.rune` 只負責排序；字面插入點的起點可能被上游算成
            // 音節格而不是 rune，但輸出順序仍等於畫面。這裡用 surface
            // 序列驗證，避免一個偏移就讓整段退成 Unknown。
            for (index, item) in built.iter().enumerate() {
                if item.unit.surface.chars().count() != 1 {
                    ok = false;
                    break;
                }
                let want: String = expected[index].to_string();
                if item.unit.surface != want {
                    ok = false;
                    break;
                }
                units.push(item.unit.clone());
                spans.push(item.typed);
            }
        }
        if !ok {
            return fallback_units(&expected);
        }
        (units, spans)
    }

    fn build_units(&self) -> Vec<Built> {
        let base = self.displayed_base().to_string();
        let base_units = self.base_units(&base);
        let literal_at = rune_offset_ascii(&base, self.literal_offset);
        let mut built = base_units;
        if !self.literal.is_empty() {
            let items = self
                .literal
                .chars()
                .enumerate()
                .map(|(offset, ch)| Built {
                    rune: offset,
                    unit: DisplayUnit::new(
                        ch.to_string(),
                        ch.to_string(),
                        None,
                        Lang::Mixed,
                        Owner::User,
                        DisplayUnitMeta::Literal,
                    ),
                    typed: (0, 0),
                })
                .collect();
            built = insert_built(built, literal_at, items);
        }
        // 未完成的注音插在游標所在的音節格；與 `composed_text` 同一條規則。
        if !self.pending.is_empty() {
            let display = self.insert_literal(&base);
            let at = if self.in_zh_lane() && self.zh_cell() < self.syllables.len() {
                self.cell_byte(&display, self.zh_cell())
                    .map(|byte| rune_offset_ascii(&display, byte))
                    .unwrap_or(display.chars().count())
            } else {
                display.chars().count()
            };
            let items = self.pending_units();
            built = insert_built(built, at, items);
        }
        if !self.literal_tail.is_empty() {
            let at = built
                .iter()
                .map(|item| item.rune)
                .max()
                .map_or(0, |last| last + 1);
            let items = self
                .literal_tail
                .chars()
                .enumerate()
                .map(|(offset, ch)| Built {
                    rune: offset,
                    unit: DisplayUnit::new(
                        ch.to_string(),
                        ch.to_string(),
                        None,
                        Lang::En,
                        Owner::User,
                        DisplayUnitMeta::Literal,
                    ),
                    typed: (0, 0),
                })
                .collect();
            built = insert_built(built, at, items);
        }
        built
    }

    /// `base`（尚未插入 literal、pending、literal_tail）的逐字 provenance。
    fn base_units(&self, base: &str) -> Vec<Built> {
        let mut out = Vec::new();
        let spans = if self.in_zh_lane() || self.in_ja_lane() {
            Vec::new()
        } else {
            self.mixed_typed_spans()
        };
        let typed = self.ascii.typed();
        let comp = self.composition.segments();
        // `composition` 的 span 是「base + literal + pending」的 rune 座標；
        // `base` 不含字面，字面之後的片段要扣回字面寬度。字面本身的片段
        // 由 `build_units` 另外插入，這裡跳過才不會算兩次。
        let literal_at = rune_offset_ascii(base, self.literal_offset);
        let literal_width = self.literal.chars().count();
        let literal_span = literal_at..literal_at + literal_width;
        let mut ja_unit_at = 0usize;
        let mut zh_unit_at = 0usize;
        for (index, segment) in comp.iter().enumerate() {
            if literal_width > 0 && segment.span == literal_span {
                continue;
            }
            let (span_start, span_end) =
                if literal_width > 0 && segment.span.start >= literal_span.end {
                    (
                        segment.span.start - literal_width,
                        segment.span.end - literal_width,
                    )
                } else {
                    (segment.span.start, segment.span.end)
                };
            let surface = rune_slice(base, span_start, span_end);
            if surface.is_empty() {
                continue;
            }
            let typed_span = spans.get(index).copied().unwrap_or((0, 0));
            let raw = typed
                .get(typed_span.0..typed_span.1)
                .filter(|_| typed_span.0 < typed_span.1)
                .unwrap_or_default();
            let raw = if raw.is_empty() && self.in_zh_lane() {
                // 純注音 lane 沒有 `AsciiInput::typed()`；已完成的音節要拿
                // 實際按鍵（`ij3`），不能回頭用正規順序還原。
                let end = zh_unit_at.saturating_add(segment.units);
                self.zh_syllable_keys
                    .get(zh_unit_at..end)
                    .map(|items| items.concat())
                    .unwrap_or_default()
            } else if raw.is_empty() && self.in_ja_lane() {
                // 讀音單位對到羅馬字：一個漢字可能吃掉多個かな（私 → わたし），
                // 不能用顯示 rune span 切 raw_units。
                let end = ja_unit_at.saturating_add(segment.units);
                self.romaji
                    .raw_units()
                    .get(ja_unit_at..end)
                    .map(|items| items.concat())
                    .unwrap_or_default()
            } else {
                raw.to_string()
            };
            if segment.lang == crate::composition::Lang::Ja {
                ja_unit_at = ja_unit_at.saturating_add(segment.units);
            }
            if segment.lang == crate::composition::Lang::Zh {
                zh_unit_at = zh_unit_at.saturating_add(segment.units);
            }
            let units = split_segment_units(&surface, segment, &raw);
            for (offset, unit) in units.into_iter().enumerate() {
                out.push(Built {
                    rune: span_start + offset,
                    unit,
                    typed: unit_span(typed_span, &surface, offset, typed),
                });
            }
        }
        // 沒有 composition 片段時（例如直接字面），逐字補齊。
        let covered: usize = out
            .iter()
            .map(|item| item.unit.surface.chars().count())
            .sum();
        if covered != base.chars().count() {
            out.clear();
            for (rune, ch) in base.chars().enumerate() {
                out.push(Built {
                    rune,
                    unit: DisplayUnit::new(
                        ch.to_string(),
                        ch.to_string(),
                        None,
                        Lang::Mixed,
                        Owner::Auto,
                        DisplayUnitMeta::Literal,
                    ),
                    typed: (0, 0),
                });
            }
        }
        // 日文與純注音 lane 沒有可用的 `AsciiInput::typed()`；span 改成
        // 按鍵流（unit keys）的位元組範圍，候選套用才有正確的 provenance
        // 座標。混打 lane 仍用 `AsciiInput::typed()` 的實際位置。
        if self.in_ja_lane() || self.in_zh_lane() {
            let mut at = 0usize;
            for item in &mut out {
                let len = item.unit.keys.len();
                item.typed = (at, at + len);
                at += len;
            }
        }
        out
    }

    /// 刪一個日文顯示字元，只移除這個 unit 的按鍵。
    ///
    /// 日文 lane 用羅馬字單位刪；混打 lane 用 `AsciiInput::typed()` 的
    /// unit span。重播若把剩下的按鍵退成待定前綴（`k`），改用畫面字面固定，
    /// 但保留原本記下的 keys（`き` 仍是 `k`）。
    pub(super) fn delete_ja_unit_visible(&mut self, rune: usize) -> bool {
        let (units, spans) = self.compute_units();
        let Some(unit) = units.get(rune) else {
            return false;
        };
        if unit.lang != Lang::Ja
            || matches!(
                unit.meta,
                DisplayUnitMeta::Literal | DisplayUnitMeta::Unknown
            )
        {
            return false;
        }
        let expected: String = self
            .composed_text()
            .chars()
            .enumerate()
            .filter(|(index, _)| *index != rune)
            .map(|(_, ch)| ch)
            .collect();
        let desired: Vec<DisplayUnit> = units
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != rune)
            .map(|(_, unit)| unit.clone())
            .collect();

        if self.in_ja_lane() {
            let Some((start, count)) = self.ja_units_at_rune(rune) else {
                return false;
            };
            if !self.romaji.delete_units(start, count) {
                return false;
            }
            self.ja_delete_surface = (!expected.is_empty()).then(|| expected.clone());
            self.ja_run_keys = self.romaji.raw_keys();
            if let Some(live) = self.live.as_mut() {
                live.invalidate_for_edit();
            }
            self.leave_empty_japanese_run();
            self.rebuild();
            if self.composed_text() != expected {
                return false;
            }
            if !units_match(&self.units, &desired) {
                let spans = key_spans(&desired);
                self.set_unit_override(desired, spans);
            }
            return true;
        }

        let (start, end) = spans.get(rune).copied().unwrap_or((0, 0));
        let typed = self.ascii.typed().to_string();
        if start >= end || end > typed.len() || !typed.is_char_boundary(start) {
            return false;
        }
        let literal_spans = self.mixed_literal_spans_after(start, end);
        let mut next = String::with_capacity(typed.len().saturating_sub(end - start));
        next.push_str(&typed[..start]);
        next.push_str(&typed[end..]);
        self.ascii.replay(&next, &self.lexicon);
        self.literal_spans = literal_spans;
        if self.composed_text() != expected {
            self.ascii.replay(&expected, &self.lexicon);
            let spans = char_spans(&expected);
            if !units_match(&self.units, &desired) {
                self.set_unit_override(desired, spans);
            }
        }
        true
    }

    fn set_unit_override(&mut self, units: Vec<DisplayUnit>, spans: Vec<(usize, usize)>) {
        self.unit_override = Some((units, spans));
    }

    fn pending_units(&self) -> Vec<Built> {
        let symbols: Vec<char> = self.pending.chars().collect();
        // 畫面是正規順序，按鍵流是實際按下順序；用類別對回各自的鍵
        // （`ky` → `ㄗ`：`y`、`ㄜ`：`k`）。
        let by_class = class_key_map(&self.zh_pending_keys);
        symbols
            .into_iter()
            .enumerate()
            .map(|(offset, symbol)| {
                let class = class_of(symbol);
                let key = match class {
                    Class::Initial | Class::Medial | Class::Final | Class::Tone => by_class
                        [class as usize - 1]
                        .map(|key| key.to_string())
                        .unwrap_or_else(|| symbol.to_string()),
                    Class::None => symbol.to_string(),
                };
                Built {
                    rune: offset,
                    unit: DisplayUnit::new(
                        symbol.to_string(),
                        key,
                        Some(symbol.to_string()),
                        Lang::Zh,
                        Owner::Auto,
                        DisplayUnitMeta::Zhuyin,
                    ),
                    typed: (0, 0),
                }
            })
            .collect()
    }
}

fn units_match(current: &[DisplayUnit], desired: &[DisplayUnit]) -> bool {
    current.len() == desired.len()
        && current.iter().zip(desired).all(|(left, right)| {
            left.surface == right.surface
                && left.keys == right.keys
                && left.reading == right.reading
                && left.lang == right.lang
                && left.meta == right.meta
        })
}

fn key_spans(units: &[DisplayUnit]) -> Vec<(usize, usize)> {
    let mut at = 0usize;
    units
        .iter()
        .map(|unit| {
            let start = at;
            at += unit.keys.len();
            (start, at)
        })
        .collect()
}

fn char_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    for (byte, ch) in text.char_indices() {
        spans.push((byte, byte + ch.len_utf8()));
    }
    spans
}

fn fallback_units(chars: &[char]) -> (Vec<DisplayUnit>, Vec<(usize, usize)>) {
    let units = chars
        .iter()
        .map(|ch| DisplayUnit {
            surface: ch.to_string(),
            keys: ch.to_string(),
            reading: None,
            lang: Lang::Mixed,
            owner: Owner::Auto,
            meta: DisplayUnitMeta::Unknown,
        })
        .collect();
    (units, vec![(0, 0); chars.len()])
}

fn insert_built(mut built: Vec<Built>, at: usize, items: Vec<Built>) -> Vec<Built> {
    if items.is_empty() {
        return built;
    }
    let width = items.len();
    for item in &mut built {
        if item.rune >= at {
            item.rune += width;
        }
    }
    built.extend(items.into_iter().map(|mut item| {
        item.rune += at;
        item
    }));
    // 插入點在片段中間時，append 的項目 rune 會比既有項目小；排序才保證
    // `compute_units` 逐 index 對 surface 時看到畫面順序。
    built.sort_by_key(|item| item.rune);
    built
}

fn rune_offset_ascii(text: &str, byte: usize) -> usize {
    let mut at = byte.min(text.len());
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    text[..at].chars().count()
}

fn rune_slice(text: &str, start: usize, end: usize) -> String {
    text.chars()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect()
}

fn unit_span(span: (usize, usize), surface: &str, offset: usize, typed: &str) -> (usize, usize) {
    if span.0 >= span.1 || span.1 > typed.len() {
        return (0, 0);
    }
    let chars = surface.chars().count().max(1);
    // 字面一鍵一字時直接按 UTF-8 邊界切，注音字面不會切在 byte 中間。
    let mut end = span.1;
    if !typed.is_char_boundary(end) || typed[span.0..end].chars().count() != chars {
        if typed[span.0..].starts_with(surface) {
            end = span.0 + surface.len();
        } else {
            while end < typed.len() && !typed.is_char_boundary(end) {
                end += 1;
            }
        }
    }
    let slice = &typed[span.0..end];
    if slice.chars().count() == chars {
        let boundaries: Vec<usize> = slice
            .char_indices()
            .map(|(byte, _)| byte)
            .chain(std::iter::once(slice.len()))
            .collect();
        let start = span.0 + boundaries[offset.min(chars)];
        let end = span.0 + boundaries[(offset + 1).min(chars)];
        return (start, end.max(start));
    }
    let start = span.0 + offset * (span.1 - span.0) / chars;
    let end = span.0 + (offset + 1) * (span.1 - span.0) / chars;
    (start, end.max(start))
}

fn split_segment_units(surface: &str, segment: &CompSegment, raw: &str) -> Vec<DisplayUnit> {
    let chars: Vec<char> = surface.chars().collect();
    // 直接選回注音字面時，管線可能把它記成 Literal；畫面全是注音符號
    // 仍要保留 j／i／3 的按鍵 provenance。
    let units = if !chars.is_empty() && chars.iter().all(|ch| class_of(*ch) != Class::None) {
        split_zh_units(&chars, segment, raw)
    } else if chars.iter().all(|ch| is_kana_surface(*ch)) {
        // 混打 lane 沒有 decoder 時，`ko-` 這種かな＋長音會被判成字面。
        // 畫面只要全是かな（含長音符），來源就是日文；按鍵照羅馬字還原，
        // 不要因為 segment 語言標成 Literal 就丟掉 `ko`／`-`。
        split_ja_units(&chars, segment, raw)
    } else {
        match segment.lang {
            crate::composition::Lang::Zh => split_zh_units(&chars, segment, raw),
            crate::composition::Lang::Ja => split_ja_units(&chars, segment, raw),
            crate::composition::Lang::Literal => chars
                .iter()
                .map(|ch| literal_unit(*ch, segment.owner))
                .collect(),
        }
    };
    // fallback 只套在對不上的這一個 segment；其他 segment 的 provenance
    // 原樣保留。`compute_units` 只在整個結構壞掉時才退成整段字面。
    let joined: String = units.iter().map(|unit| unit.surface.as_str()).collect();
    if joined != surface || units.iter().any(|unit| unit.surface.chars().count() != 1) {
        // 這一段的 provenance 對不上：只讓這一段失去來源（Unknown），
        // 不能退成 Literal 假裝 keys = surface。
        return chars
            .iter()
            .map(|ch| unknown_unit(*ch, segment.owner))
            .collect();
    }
    units
}

fn unknown_unit(ch: char, owner: Owner) -> DisplayUnit {
    DisplayUnit::new(
        ch.to_string(),
        ch.to_string(),
        None,
        Lang::Mixed,
        owner,
        DisplayUnitMeta::Unknown,
    )
}

fn literal_unit(ch: char, owner: Owner) -> DisplayUnit {
    DisplayUnit::new(
        ch.to_string(),
        ch.to_string(),
        None,
        Lang::Mixed,
        owner,
        DisplayUnitMeta::Literal,
    )
}

fn split_zh_units(chars: &[char], segment: &CompSegment, raw: &str) -> Vec<DisplayUnit> {
    let readings: Vec<&str> = segment.reading.split_whitespace().collect();
    let surface_reading: String = chars.iter().collect();
    let canonical = zh_keys_for(&surface_reading)
        .or_else(|| zh_keys_for(&segment.reading))
        .unwrap_or_default();
    // 有原始按鍵就用它，即使順序不是正規的（`ij3`）；沒有才退回正規按鍵。
    let keys = if !raw.is_empty() && raw.is_ascii() {
        raw.to_string()
    } else {
        canonical.clone()
    };
    // 未轉換的注音符號：每個符號記住自己的按鍵（`ㄨㄛˇ` → `ㄨ:j`、
    // `ㄛ:i`、`ˇ:3`）。畫面是正規順序，不能拿按鍵流逐位硬對。
    if !chars.is_empty() && chars.iter().all(|ch| class_of(*ch) != Class::None) {
        if let Some(units) = split_zhuyin_units(chars, &readings, raw, &keys, &canonical, segment) {
            return units;
        }
    }
    // 一個音節一個字（`我` → `ij3`）。
    if readings.len() == chars.len() && !readings.is_empty() {
        let key_parts = split_zh_keys(raw, &keys, chars.len());
        return chars
            .iter()
            .enumerate()
            .map(|(index, ch)| {
                let reading = readings[index];
                let keys = key_parts
                    .get(index)
                    .cloned()
                    .filter(|keys| !keys.is_empty())
                    .unwrap_or_else(|| zh_keys_for(reading).unwrap_or_else(|| ch.to_string()));
                let meta = if crate::zh::han::is_han(*ch) {
                    DisplayUnitMeta::Han
                } else {
                    DisplayUnitMeta::Zh
                };
                DisplayUnit::new(
                    ch.to_string(),
                    keys,
                    Some(reading.to_string()),
                    Lang::Zh,
                    segment.owner,
                    meta,
                )
            })
            .collect();
    }
    if chars.len() == 1 {
        let ch = chars[0];
        let reading = (!segment.reading.is_empty()).then(|| segment.reading.clone());
        let keys = if segment.reading.is_empty() {
            ch.to_string()
        } else {
            keys
        };
        return vec![DisplayUnit::new(
            ch.to_string(),
            keys,
            reading,
            Lang::Zh,
            segment.owner,
            if crate::zh::han::is_han(ch) {
                DisplayUnitMeta::Han
            } else {
                DisplayUnitMeta::Zh
            },
        )];
    }
    // 一個音節解出多個顯示字元（`台灣/ㄊㄞˊ`）：把音節的顯示符號與按鍵
    // 由左往右分給各字元。每個字元都拿到自己那一段可刪除、可當 target 的
    // keys；分不出來時才退回字面，不讓 display 與 keys 脫節。
    if readings.len() == 1 && chars.len() > 1 {
        let display: Vec<char> = zh_reading_display(readings[0]).chars().collect();
        if display.len() >= chars.len() {
            let mut bounds: Vec<usize> = (0..=chars.len())
                .map(|index| (index * display.len()).div_ceil(chars.len()))
                .collect();
            bounds[chars.len()] = display.len();
            let by_class = class_key_map(&keys);
            let mut out = Vec::with_capacity(chars.len());
            for (index, ch) in chars.iter().enumerate() {
                let start = bounds[index];
                let end = bounds[index + 1].max(start + 1).min(display.len());
                let symbols = &display[start..end];
                let part_reading: String = symbols.iter().collect();
                let mut part_keys = String::new();
                for symbol in symbols {
                    let class = class_of(*symbol);
                    let key = match class {
                        Class::Initial | Class::Medial | Class::Final | Class::Tone => by_class
                            [class as usize - 1]
                            .map(|key| key.to_string())
                            .unwrap_or_else(|| symbol.to_string()),
                        Class::None => symbol.to_string(),
                    };
                    part_keys.push_str(&key);
                }
                out.push(DisplayUnit::new(
                    ch.to_string(),
                    part_keys,
                    Some(part_reading),
                    Lang::Zh,
                    segment.owner,
                    if crate::zh::han::is_han(*ch) {
                        DisplayUnitMeta::Han
                    } else {
                        DisplayUnitMeta::Zh
                    },
                ));
            }
            return out;
        }
    }
    // 對不上單位數：這一段失去 provenance（Unknown），不假裝 keys = surface。
    chars
        .iter()
        .map(|ch| unknown_unit(*ch, segment.owner))
        .collect()
}

/// 全注音字面的逐符號 provenance。
///
/// 每個音節先用自己的按鍵片段建立「類別 → 實際按鍵」對照，再把畫面符號
/// 對回自己的鍵；畫面對不上讀音時回傳 `None` 讓呼叫端走原本的保守路徑。
fn split_zhuyin_units(
    chars: &[char],
    readings: &[&str],
    raw: &str,
    keys: &str,
    canonical: &str,
    segment: &CompSegment,
) -> Option<Vec<DisplayUnit>> {
    let displays: Vec<String> = if readings.is_empty() {
        vec![chars.iter().collect()]
    } else {
        readings
            .iter()
            .map(|reading| zh_reading_display(reading))
            .collect()
    };
    if !displays
        .iter()
        .flat_map(|display| display.chars())
        .eq(chars.iter().copied())
    {
        return None;
    }
    let key_parts: Vec<String> = if displays.len() == 1 {
        vec![keys.to_string()]
    } else if !raw.is_empty() {
        let parts = split_zh_keys(raw, canonical, displays.len());
        if parts.len() == displays.len() {
            parts
        } else {
            readings
                .iter()
                .map(|reading| zh_keys_for(reading).unwrap_or_default())
                .collect()
        }
    } else {
        readings
            .iter()
            .map(|reading| zh_keys_for(reading).unwrap_or_default())
            .collect()
    };
    let mut out = Vec::new();
    for (display, part) in displays.iter().zip(key_parts) {
        out.extend(zh_symbol_units(display, &part, segment.owner));
    }
    Some(out)
}

/// 一個注音音節的顯示符號，去掉不顯示的內部記號。
fn zh_reading_display(reading: &str) -> String {
    reading
        .chars()
        .filter(|ch| *ch != TONE1 && *ch != UNTONED_MARK)
        .collect()
}

/// 逐符號建立 provenance：符號的類別決定它該拿哪一顆實際按鍵。
fn zh_symbol_units(display: &str, keys: &str, owner: Owner) -> Vec<DisplayUnit> {
    let by_class = class_key_map(keys);
    display
        .chars()
        .map(|ch| {
            let class = class_of(ch);
            let key = match class {
                Class::Initial | Class::Medial | Class::Final | Class::Tone => by_class
                    [class as usize - 1]
                    .map(|key| key.to_string())
                    .unwrap_or_else(|| ch.to_string()),
                Class::None => ch.to_string(),
            };
            DisplayUnit::new(
                ch.to_string(),
                key,
                Some(ch.to_string()),
                Lang::Zh,
                owner,
                DisplayUnitMeta::Zhuyin,
            )
        })
        .collect()
}

/// 按鍵流中每個類別最後一次按下的鍵。
///
/// 組音器同類別後按的取代先按的，所以只有最後一顆是畫面上那個符號的來源。
fn class_key_map(keys: &str) -> [Option<char>; 4] {
    let keyboard = Keyboard::standard();
    let mut map = [None; 4];
    for key in keys.chars() {
        let Some(symbol) = keyboard.symbol(key) else {
            continue;
        };
        let class = class_of(symbol);
        if class != Class::None {
            map[class as usize - 1] = Some(key);
        }
    }
    map
}

fn split_zh_keys(raw: &str, keys: &str, count: usize) -> Vec<String> {
    if count == 0 {
        return Vec::new();
    }
    if !raw.is_empty() {
        // 音節以聲調鍵結束；同一個音節內符號可以照任意順序打（`ij3`），
        // 所以不能用「類別倒退」當切點，只能看聲調。
        let chunks = zh_key_chunks(raw);
        if chunks.len() == count {
            return chunks;
        }
        let spans = zh_key_spans(raw);
        if spans.len() == count {
            return spans
                .into_iter()
                .map(|(start, end)| raw[start..end].to_string())
                .collect();
        }
    }
    let key_chars: Vec<char> = keys.chars().collect();
    if key_chars.len() == count {
        return key_chars.into_iter().map(|ch| ch.to_string()).collect();
    }
    Vec::new()
}

/// 把按鍵流切成音節：每個聲調鍵都結束一個音節。
fn zh_key_chunks(raw: &str) -> Vec<String> {
    let keyboard = Keyboard::standard();
    let mut out = Vec::new();
    let mut start = 0usize;
    for (index, ch) in raw.char_indices() {
        let next = index + ch.len_utf8();
        let is_tone = keyboard
            .symbol(ch)
            .is_some_and(|symbol| class_of(symbol) == Class::Tone);
        if is_tone {
            out.push(raw[start..next].to_string());
            start = next;
        }
    }
    if start < raw.len() {
        out.push(raw[start..].to_string());
    }
    out
}

fn zh_keys_for(reading: &str) -> Option<String> {
    let syllables = parse_reading(reading);
    if syllables.is_empty() {
        return None;
    }
    let keyboard = Keyboard::standard();
    let mut keys = String::new();
    for syllable in syllables {
        keys.push_str(&keyboard.keys(&syllable).ok()?);
    }
    Some(keys)
}

fn zh_key_spans(raw: &str) -> Vec<(usize, usize)> {
    let keyboard = Keyboard::standard();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut last = Class::None;
    for (index, ch) in raw.char_indices() {
        let next = index + ch.len_utf8();
        let Some(symbol) = keyboard.symbol(ch) else {
            if start < index {
                out.push((start, index));
            }
            start = next;
            last = Class::None;
            continue;
        };
        let class = class_of(symbol);
        if class == Class::Tone {
            out.push((start, next));
            start = next;
            last = Class::None;
            continue;
        }
        if class <= last && start < index {
            out.push((start, index));
            start = index;
        }
        last = class;
    }
    if start < raw.len() {
        out.push((start, raw.len()));
    }
    out
}

fn split_ja_units(chars: &[char], segment: &CompSegment, raw: &str) -> Vec<DisplayUnit> {
    // 混打 lane 的かな segment 可能沒有 reading（`ko-` 被判成字面）；畫面
    // 就是讀音，用畫面補上，才不會讓整段退回字面。
    let reading: Vec<char> = if segment.reading.is_empty() {
        chars.to_vec()
    } else {
        segment.reading.chars().collect()
    };
    if chars.len() == 1 {
        let ch = chars[0];
        return vec![DisplayUnit::new(
            ch.to_string(),
            if raw.is_empty() {
                ch.to_string()
            } else {
                raw.to_string()
            },
            (!reading.is_empty()).then(|| reading.iter().collect()),
            Lang::Ja,
            segment.owner,
            if crate::zh::han::is_han(ch) {
                DisplayUnitMeta::Han
            } else {
                DisplayUnitMeta::Kana
            },
        )];
    }
    if chars.iter().all(|ch| is_kana_surface(*ch)) && reading.len() == chars.len() {
        let parts = split_kana_keys(raw, chars.len());
        return chars
            .iter()
            .enumerate()
            .map(|(index, ch)| {
                DisplayUnit::new(
                    ch.to_string(),
                    parts
                        .get(index)
                        .cloned()
                        .filter(|keys| !keys.is_empty())
                        .unwrap_or_else(|| ch.to_string()),
                    Some(ch.to_string()),
                    Lang::Ja,
                    segment.owner,
                    DisplayUnitMeta::Kana,
                )
            })
            .collect();
    }
    // 一個文節有多個漢字／非かな顯示字元時，把讀音單位平均分給每個字元。
    // `東京`（とうきょう）的 `京` 因此拿到 `きょう` 與 keys `kyou`，候選
    // 才能只針對游標所在的那一個顯示字元。
    if chars.len() < segment.units && reading.len() == segment.units {
        let key_parts = if raw.is_empty() {
            Vec::new()
        } else {
            split_kana_keys(raw, segment.units)
        };
        // 先按字數平均分，再用かな字元從右往左對齊讀音；`私は` 的 `は`
        // 才不會拿到前一段的 `しわ`。漢字之間沒有かな錨點時維持平均分。
        // 讀音單位比字元多時，依平均分配找切點，但切點要落在 mora 邊界
        // （下一個單位不是小書きかな）。`今日/きょう` 因此切成
        // `今:きょ`＋`日:う`；`東京/とうきょう` 切成 `東:とう`＋`京:きょう`。
        let mut bounds = vec![0usize];
        for index in 1..chars.len() {
            let lo = bounds[index - 1] + 1;
            let hi = segment.units.saturating_sub(chars.len() - index).max(lo);
            let ideal = (index * segment.units + chars.len() / 2) / chars.len();
            let mut at = ideal.clamp(lo, hi);
            let valid = |at: usize| at == segment.units || !is_small_kana(reading[at]);
            if !valid(at) {
                for delta in 1..=segment.units {
                    if at >= lo + delta && valid(at - delta) {
                        at -= delta;
                        break;
                    }
                    if at + delta <= hi && valid(at + delta) {
                        at += delta;
                        break;
                    }
                }
            }
            bounds.push(at);
        }
        bounds.push(segment.units);
        let mut read_end = segment.units;
        for index in (0..chars.len()).rev() {
            if !is_kana(chars[index]) {
                continue;
            }
            let Some(at) = reading[..read_end]
                .iter()
                .rposition(|symbol| *symbol == chars[index])
            else {
                continue;
            };
            bounds[index] = at;
            bounds[index + 1] = read_end;
            read_end = at;
        }
        // 小書きかな不能當一個顯示字元的開頭；併回前一段。前一個顯示字元
        // 是漢字時不併，否則 `今日` 的 `ょ` 會被拉進 `日`，`今` 只剩 `k`。
        for index in 1..chars.len() {
            while is_kana(chars[index - 1])
                && bounds[index] > bounds[index - 1]
                && reading
                    .get(bounds[index])
                    .is_some_and(|symbol| is_small_kana(*symbol))
            {
                bounds[index] -= 1;
            }
        }
        return chars
            .iter()
            .enumerate()
            .map(|(index, ch)| {
                let start = bounds[index];
                let end = bounds[index + 1].max(start + 1);
                let reading: String = reading[start..end.min(reading.len())].iter().collect();
                let keys: String = if key_parts.len() == segment.units {
                    key_parts[start..end.min(key_parts.len())].concat()
                } else {
                    ch.to_string()
                };
                DisplayUnit::new(
                    ch.to_string(),
                    keys,
                    (!reading.is_empty()).then_some(reading),
                    Lang::Ja,
                    segment.owner,
                    if crate::zh::han::is_han(*ch) {
                        DisplayUnitMeta::Han
                    } else {
                        DisplayUnitMeta::Kana
                    },
                )
            })
            .collect();
    }
    chars
        .iter()
        .map(|ch| unknown_unit(*ch, segment.owner))
        .collect()
}

/// 把一段羅馬字切成かな數量相符的按鍵片段。
///
/// 先讓 [`RomajiInput`] 依實際對照表產生讀音單位，再把它記下的原始按鍵分配
/// 給各かな。促音（`kka` → `っ:k`、`か:ka`）、拗音（`kyou` → `き:k`、
/// `ょ:yo`、`う:u`）與長音（`ko-` → `こ:ko`、`ー:-`）因此都跟實際按鍵
/// 一致；一組表項產生多個かな時，第一個かな拿 onset、其餘拿剩下的部分
/// （`kyo` → `k`＋`yo`，`sha` → `sh`＋`a`）。
fn split_kana_keys(raw: &str, count: usize) -> Vec<String> {
    if count == 0 {
        return Vec::new();
    }
    if raw.is_empty() {
        return vec![String::new(); count];
    }
    if let Some(parts) = romaji_key_parts(raw, count) {
        return parts;
    }
    if raw.chars().count() == count {
        return raw.chars().map(|ch| ch.to_string()).collect();
    }
    let mut chunks = vowel_chunks(raw);
    while chunks.len() < count {
        // 先拆有 `y` 的長音（`kyo` → `k`＋`yo`）；它本來就代表兩個かな，
        // 比把 `to` 硬拆成 `t`＋`o` 更接近實際讀音單位。
        let index = chunks
            .iter()
            .position(|chunk| chunk.contains('y') && split_onset(chunk).is_some())
            .or_else(|| chunks.iter().position(|chunk| split_onset(chunk).is_some()));
        let Some(index) = index else {
            break;
        };
        let chunk = chunks.remove(index);
        let (head, tail) = split_onset(&chunk).expect("position 已確認可切");
        chunks.insert(index, tail);
        chunks.insert(index, head);
    }
    while chunks.len() > count {
        let tail = chunks.pop().unwrap_or_default();
        if let Some(last) = chunks.last_mut() {
            last.push_str(&tail);
        }
    }
    chunks
}

/// 用 [`RomajiInput`] 的實際單位切出每個かな的原始按鍵。
///
/// `raw` 必須是完整的已轉換按鍵流；未完成前綴或單位數對不上時回 `None`，
/// 由呼叫端退回舊的母音切法。
fn romaji_key_parts(raw: &str, count: usize) -> Option<Vec<String>> {
    let mut input = RomajiInput::new();
    for ch in raw.chars() {
        input.press(Key::char(ch, false));
    }
    if !input.pending().is_empty() || input.units().len() != count {
        return None;
    }
    let raws = input.raw_units();
    if raws.len() != count {
        return None;
    }
    let mut parts = Vec::with_capacity(count);
    let mut index = 0usize;
    while index < count {
        let group_raw = raws[index].as_str();
        if group_raw.is_empty() {
            return None;
        }
        let mut end = index + 1;
        while end < count && raws[end].is_empty() {
            end += 1;
        }
        let mut group = split_raw_group(group_raw, end - index)?;
        parts.append(&mut group);
        index = end;
    }
    (parts.len() == count).then_some(parts)
}

/// 一個對照表項的 raw 依かな數量分配：第一個拿 onset，其餘遞迴拿剩下的。
fn split_raw_group(raw: &str, count: usize) -> Option<Vec<String>> {
    if count == 1 {
        return Some(vec![raw.to_string()]);
    }
    let (head, tail) = split_onset(raw)?;
    let mut parts = vec![head];
    parts.extend(split_raw_group(&tail, count - 1)?);
    Some(parts)
}

fn vowel_chunks(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for ch in raw.chars() {
        current.push(ch);
        if is_vowel(ch) {
            out.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn is_vowel(ch: char) -> bool {
    matches!(ch, 'a' | 'i' | 'u' | 'e' | 'o')
}

fn split_onset(chunk: &str) -> Option<(String, String)> {
    let chars: Vec<char> = chunk.chars().collect();
    if chars.len() < 2 {
        return None;
    }
    // `kyo` → `k` + `yo`；`sha` → `sh` + `a`。
    if let Some(at) = chars.iter().position(|ch| *ch == 'y') {
        if at > 0 {
            let head: String = chars[..at].iter().collect();
            let tail: String = chars[at..].iter().collect();
            return Some((head, tail));
        }
    }
    let at = chars
        .iter()
        .rposition(|ch| is_vowel(*ch))
        .filter(|at| *at > 0)?;
    let head: String = chars[..at].iter().collect();
    let tail: String = chars[at..].iter().collect();
    Some((head, tail))
}

fn is_kana(ch: char) -> bool {
    matches!(ch,
        '\u{3041}'..='\u{3096}'
        | '\u{309d}'..='\u{309f}'
        | '\u{30a1}'..='\u{30fa}'
        | '\u{30fd}'..='\u{30ff}'
        | '\u{ff66}'..='\u{ff9d}'
    )
}

/// 可以直接視為日文讀音的顯示字元：かな與長音符。
fn is_kana_surface(ch: char) -> bool {
    is_kana(ch) || ch == 'ー' || ch == 'ｰ'
}

/// 小書きかな（`ゃ`、`ょ`、`っ` 等）；不能當顯示字元讀音的起點。
fn is_small_kana(ch: char) -> bool {
    matches!(
        ch,
        'ぁ' | 'ぃ'
            | 'ぅ'
            | 'ぇ'
            | 'ぉ'
            | 'っ'
            | 'ゃ'
            | 'ゅ'
            | 'ょ'
            | 'ゎ'
            | 'ァ'
            | 'ィ'
            | 'ゥ'
            | 'ェ'
            | 'ォ'
            | 'ッ'
            | 'ャ'
            | 'ュ'
            | 'ョ'
            | 'ヮ'
            | 'ｧ'
            | 'ｨ'
            | 'ｩ'
            | 'ｪ'
            | 'ｫ'
            | 'ｯ'
            | 'ｬ'
            | 'ｭ'
            | 'ｮ'
            | 'ヵ'
            | 'ヶ'
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::{Key, KeyCode};
    use crate::lattice::{InMemoryLexicon, LexEntry};
    use crate::session::SessionConfig;
    use crate::Mode;
    use std::sync::Arc;

    fn typed(session: &mut Session, keys: &str) {
        for ch in keys.chars() {
            let key = if ch == ' ' {
                Key::new(KeyCode::Space, None, false)
            } else {
                Key::char(ch, false)
            };
            session.press(key);
        }
    }

    fn assert_invariant(session: &Session, label: &str) {
        let joined: String = session
            .units()
            .iter()
            .map(|unit| unit.surface.as_str())
            .collect();
        assert_eq!(joined, session.preedit(), "{label}: units 串接 != preedit");
        assert_eq!(
            session.units().len(),
            session.preedit().chars().count(),
            "{label}: unit 數 != 顯示字元數"
        );
    }

    fn zh_session() -> Session {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("我", "ㄨㄛˇ", 0, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(Arc::new(lex));
        Session::new(config)
    }

    #[test]
    fn units_invariant_holds_for_every_lane() {
        let mut s = zh_session();
        typed(&mut s, "ji3");
        assert_invariant(&s, "注音轉換");
        assert_eq!(s.units()[0].surface, "我");
        assert_eq!(s.units()[0].keys, "ji3");

        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        typed(&mut s, "ji3");
        assert_invariant(&s, "未轉換注音");
        let keys: Vec<&str> = s.units().iter().map(|unit| unit.keys.as_str()).collect();
        assert_eq!(keys, ["j", "i", "3"]);

        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        typed(&mut s, "watashi");
        assert_invariant(&s, "日文");
        let keys: Vec<&str> = s.units().iter().map(|unit| unit.keys.as_str()).collect();
        assert_eq!(keys, ["wa", "ta", "shi"]);

        let mut s = zh_session();
        typed(&mut s, "ji3hello");
        assert_invariant(&s, "混打");
        let has_literal = s
            .units()
            .iter()
            .any(|unit| unit.meta == DisplayUnitMeta::Literal);
        assert!(has_literal, "英文字面要有 Literal unit");

        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        typed(&mut s, "abc;def");
        assert_invariant(&s, "字面");
        assert!(s
            .units()
            .iter()
            .all(|unit| unit.meta == DisplayUnitMeta::Literal));

        let mut s = zh_session();
        typed(&mut s, "ji3");
        s.press(Key::new(KeyCode::Down, None, false));
        let index = s
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == "ㄨㄛˇ")
            .expect("注音字面候選");
        s.choose_candidate(index);
        assert_invariant(&s, "候選套用");
        assert_eq!(s.preedit(), "ㄨㄛˇ");
    }

    #[test]
    fn split_kana_keys_keeps_small_kana_separate() {
        assert_eq!(split_kana_keys("kyo", 2), ["k", "yo"]);
        assert_eq!(split_kana_keys("kyou", 3), ["k", "yo", "u"]);
        assert_eq!(split_kana_keys("wata", 2), ["wa", "ta"]);
        assert_eq!(
            split_kana_keys("toukyou", 5),
            ["to", "u", "k", "yo", "u"],
            "長音以かな單位對齊，不要把 to 硬拆開"
        );
    }

    #[test]
    fn zh_key_spans_split_syllables() {
        assert_eq!(zh_key_spans("ji3"), [(0, 3)]);
        assert_eq!(zh_key_spans("su3ji3"), [(0, 3), (3, 6)]);
    }

    /// 從 golden 注音 baseline 載入真實詞庫。
    fn real_zh_session() -> Option<Session> {
        let path = jc_testdata::path("0c-testdata/golden/zh/data/lexicon.tsv")?;
        let text = std::fs::read_to_string(path).expect("讀取注音詞庫");
        let mut lex = InMemoryLexicon::new();
        for line in text.lines() {
            if line.trim().is_empty() || line.starts_with('#') {
                continue;
            }
            let mut fields = line.split('\t');
            let Some(surface) = fields.next() else {
                continue;
            };
            let Some(reading) = fields.next() else {
                continue;
            };
            lex.push(LexEntry::new(surface, reading, 0, 0));
        }
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(Arc::new(lex));
        Some(Session::new(config))
    }

    fn real_ja_session() -> Option<Session> {
        let path = jc_testdata::path("packs/ja-lexicon-mozc-v2.pack")?;
        let decoder = crate::ja::decode::JaDecoder::open_with_context(&path)
            .expect("載入日文 pack")
            .with_particle_rewrite(true);
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(decoder));
        config.ja_only = true;
        Some(Session::new(config))
    }

    fn keys_of(session: &Session) -> Vec<String> {
        session
            .units()
            .iter()
            .map(|unit| unit.keys.clone())
            .collect()
    }

    fn surfaces_of(session: &Session) -> Vec<String> {
        session
            .units()
            .iter()
            .map(|unit| unit.surface.clone())
            .collect()
    }

    #[test]
    fn pending_keys_follow_each_displayed_symbol_real_data() {
        let Some(mut s) = real_zh_session() else {
            return;
        };
        typed(&mut s, "ky");
        assert_eq!(s.preedit(), "ㄗㄜ");
        assert_eq!(surfaces_of(&s), ["ㄗ", "ㄜ"]);
        assert_eq!(
            keys_of(&s),
            ["y", "k"],
            "keys 要跟著各自符號：ㄗ 是 y、ㄜ 是 k"
        );

        s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(s.preedit(), "ㄗ", "Backspace 要刪最右邊的 ㄜ");
        assert_eq!(keys_of(&s), ["y"], "剩下的 ㄗ 仍記 y");
        assert_invariant(&s, "ky backspace");
    }

    #[test]
    fn han_unit_keeps_typed_key_order_real_data() {
        let Some(mut s) = real_zh_session() else {
            return;
        };
        typed(&mut s, "ij3");
        assert_eq!(s.preedit(), "我");
        assert_eq!(keys_of(&s), ["ij3"], "我 的 keys 是實際順序 ij3");
        s.press(Key::new(KeyCode::Down, None, false));
        assert!(
            s.candidates()
                .iter()
                .any(|candidate| candidate.surface == "ij3"),
            "候選的原始輸入要用目標 unit 的 keys：{:?}",
            s.candidates()
                .iter()
                .map(|candidate| candidate.surface.as_str())
                .collect::<Vec<_>>()
        );

        let mut s = real_zh_session().expect("真實詞庫");
        typed(&mut s, "su3");
        assert_eq!(s.preedit(), "你");
        assert_eq!(keys_of(&s), ["su3"]);

        // 一聲用空白完成時，按鍵流包含空白（與正規按鍵一致）。
        let mut s = real_zh_session().expect("真實詞庫");
        typed(&mut s, "su");
        s.press(Key::new(KeyCode::Space, None, false));
        assert_eq!(s.preedit(), "ㄋㄧ");
        assert_eq!(
            keys_of(&s),
            ["s", "u"],
            "一聲不顯示符號；空白只完成音節，不佔 unit"
        );

        // 一聲轉成漢字時，按鍵仍包含完成音節的空白。
        let mut s = real_zh_session().expect("真實詞庫");
        typed(&mut s, "gj");
        s.press(Key::new(KeyCode::Space, None, false));
        assert_eq!(s.preedit(), "書");
        assert_eq!(keys_of(&s), ["gj "], "一聲的空白要留在實際按鍵裡");
    }

    #[test]
    fn zhuyin_literal_units_use_symbol_own_key_real_data() {
        let Some(mut s) = real_zh_session() else {
            return;
        };
        typed(&mut s, "ij3");
        s.press(Key::new(KeyCode::Down, None, false));
        let index = s
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == "ㄨㄛˇ")
            .expect("注音字面候選");
        s.choose_candidate(index);
        assert_eq!(s.preedit(), "ㄨㄛˇ");
        assert_eq!(surfaces_of(&s), ["ㄨ", "ㄛ", "ˇ"]);
        assert_eq!(
            keys_of(&s),
            ["j", "i", "3"],
            "畫面是正規順序，keys 要跟著符號而不是輸入索引"
        );
        assert_invariant(&s, "注音字面");
    }

    #[test]
    fn duplicate_class_keys_are_pruned_real_data() {
        // 同類別的新鍵取代舊鍵：`kka` 的兩個 k 都是韻母，畫面只有 ㄇㄜ。
        // 混打會把 `kka` 判成日文，所以注音路徑直接驗證逐符號 provenance。
        let segment = CompSegment::new(
            0..2,
            "ㄇㄜ".to_string(),
            1,
            crate::composition::Lang::Zh,
            Owner::Auto,
        );
        let units = split_zh_units(&['ㄇ', 'ㄜ'], &segment, "kka");
        assert_eq!(
            units
                .iter()
                .map(|unit| unit.keys.as_str())
                .collect::<Vec<_>>(),
            ["a", "k"]
        );
    }

    #[test]
    fn japanese_sokuon_units_keep_real_keys_real_data() {
        let Some(mut s) = real_ja_session() else {
            return;
        };
        typed(&mut s, "kka");
        assert_eq!(s.preedit(), "っか");
        assert_eq!(surfaces_of(&s), ["っ", "か"]);
        assert_eq!(
            keys_of(&s),
            ["k", "ka"],
            "日文 lane 的 っ／か 要拿各自的羅馬字按鍵"
        );
    }

    /// 促音在混打 lane 也要用同一個羅馬字單位：`kka` → `っ:k`、`か:ka`。
    #[test]
    fn mixed_sokuon_units_use_romaji_units() {
        for (input, surfaces, keys) in [
            ("kka", ["っ", "か"], ["k", "ka"]),
            ("tta", ["っ", "た"], ["t", "ta"]),
            ("sshi", ["っ", "し"], ["s", "shi"]),
        ] {
            let mut s = Session::new(SessionConfig::new(Mode::Mixed));
            typed(&mut s, input);
            assert_eq!(surfaces_of(&s), surfaces, "{input}");
            assert_eq!(keys_of(&s), keys, "{input}");
            assert_invariant(&s, input);
        }
    }

    /// `ko-` 在混打 lane 仍是日文：`こ:ko`、`ー:-`，不因沒有 decoder 退成字面。
    #[test]
    fn mixed_long_vowel_keeps_japanese_provenance() {
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        typed(&mut s, "ko-");
        assert_eq!(s.preedit(), "こー");
        assert_eq!(surfaces_of(&s), ["こ", "ー"]);
        assert_eq!(keys_of(&s), ["ko", "-"]);
        assert!(s.units().iter().all(|unit| unit.lang == Lang::Ja));
    }

    /// 多字漢字把讀音單位分給各字：`今日/きょう` → `今:きょ(kyo)`、`日:う(u)`。
    #[test]
    fn japanese_multi_han_split_reading_units_real_data() {
        let Some(mut s) = real_ja_session() else {
            return;
        };
        typed(&mut s, "kyou");
        s.ja_live_idle();
        assert_eq!(s.preedit(), "今日");
        assert_eq!(surfaces_of(&s), ["今", "日"]);
        assert_eq!(
            keys_of(&s),
            ["kyo", "u"],
            "讀音單位比字多時，多出來的單位分給前面的字"
        );
    }

    /// 刪掉中間的 `ょ` 後，剩餘單位重算按鍵：`き` 仍是 `k`，不會留 `yo`。
    #[test]
    fn deleting_middle_kana_recomputes_remaining_keys() {
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        typed(&mut s, "kyou");
        assert_eq!(keys_of(&s), ["k", "yo", "u"]);
        s.press(Key::new(KeyCode::Home, None, false));
        s.press(Key::new(KeyCode::ArrowRight, None, false));
        let snap = s.press(Key::new(KeyCode::Delete, None, false));
        assert_eq!(snap.preedit, "きう");
        assert_eq!(keys_of(&s), ["k", "u"]);
        assert_invariant(&s, "刪中間かな");
    }

    /// 一音節多字：`台灣/ㄊㄞˊ` 的 `台`、`灣` 各有自己的 keys。
    #[test]
    fn zh_multi_char_syllable_units_are_addressable() {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("台灣", "ㄊㄞˊ", 0, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(Arc::new(lex));
        let mut s = Session::new(config);
        typed(&mut s, "w96");
        assert_eq!(s.preedit(), "台灣");
        assert_eq!(surfaces_of(&s), ["台", "灣"]);
        assert!(
            s.units().iter().all(|unit| !unit.keys.is_empty()),
            "每個字元都要有 keys：{:?}",
            keys_of(&s)
        );
        assert_eq!(keys_of(&s), ["w9", "6"], "音節符號由左往右分配");
    }

    /// 壞掉的 segment 只退自己，不動其他 segment 的 provenance。
    #[test]
    fn bad_segment_falls_back_without_touching_neighbors() {
        let good = CompSegment::new(
            0..1,
            "我".to_string(),
            1,
            crate::composition::Lang::Zh,
            Owner::Auto,
        );
        let bad = CompSegment::new(
            1..3,
            "今日".to_string(),
            9,
            crate::composition::Lang::Ja,
            Owner::Auto,
        );
        let good_units = split_segment_units("我", &good, "ji3");
        let bad_units = split_segment_units("今日", &bad, "kyou");
        assert_eq!(good_units[0].keys, "ji3");
        assert_eq!(
            bad_units.iter().map(|unit| unit.meta).collect::<Vec<_>>(),
            [DisplayUnitMeta::Unknown, DisplayUnitMeta::Unknown],
            "對不上的 segment 只失去 provenance"
        );
    }
}
