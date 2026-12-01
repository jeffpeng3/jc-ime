//! Unit 組字模型的最小核心：型別與純推導。
//!
//! 這一版只落地資料形狀與純函式，**沒有接線**：`Session` 的欄位、`press`
//! 路徑、快照與既有 `crate::composition::Composition` 都不受影響。
//!
//! 唯一的不變量是 [`concat_keys`] 等於使用者按過的鍵序；顯示文字、byte
//! 位移與游標全部由 `units` 推導，不另外保存。
//!
//! 座標約定：
//!
//! - [`Composition::cursor`] 是 unit 索引，範圍 `0..=units.len()`，指在兩個
//!   unit 之間。
//! - [`spans`] 是每個 unit 在 [`text`] 中的 UTF-8 byte 半開區間。
//! - [`byte_to_unit`] 取 floor：byte 落在某個 unit 內部時回傳該 unit 的索引。

#![allow(dead_code)] // Task 1：先建立型別與純函式，尚未接到任何路徑。

use crate::composition::Owner;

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
pub(super) struct Composition {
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
                let root = jc_testdata::root()?;
                let ja_path = jc_testdata::path("packs/ja-lexicon-mozc-v2.pack")?;
                let ja = JaDecoder::open_with_context(ja_path).ok()?;
                let bundle = jc_data::zh::Bundle::open_split(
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
                // 子行程的 `case` 判定，必須像 jc-engine loader 一樣載入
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
            jc_testdata::report_missing("缺少日文或注音測試資料，跳過引擎對照");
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
                units: vec![
                    unit("shinbu", "深部", Some("しんぶ"), UnitMeta::Han),
                    unit("n", "n", Some("n"), UnitMeta::Zh),
                ],
                // 引擎目前只回報已轉換的 深部；尾巴的 n 是未完成單位，
                // 不在 segments 裡（見下方已知落差）。
                groups: &[1],
            },
        ];
        for case in &cases {
            let Some(mut session) = ja_session() else {
                return;
            };
            assert_matches_engine(&mut session, case, true);
        }

        // 已知落差：`shinbun` 的引擎 preedit 是 `深部n`，但 segments 只到
        // `深部`（byte 6）。新模型的 spans 仍涵蓋尾巴的 n。
        let Some(mut session) = ja_session() else {
            return;
        };
        press(&mut session, "shinbun");
        session.ja_live_idle();
        let snapshot = session.snapshot();
        assert_eq!(snapshot.preedit, "深部n");
        assert_eq!(
            spans(&[
                unit("shinbu", "深部", Some("しんぶ"), UnitMeta::Han),
                unit("n", "n", Some("n"), UnitMeta::Zh),
            ]),
            [(0, 6), (6, 7)]
        );
        assert_eq!(snapshot.segments.last().map(|segment| segment.end), Some(6));
    }

    #[test]
    fn matches_existing_engine_for_zh_sequences() {
        if engine_fixture().is_none() {
            jc_testdata::report_missing("缺少日文或注音測試資料，跳過引擎對照");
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
            jc_testdata::report_missing("缺少日文或注音測試資料，跳過引擎對照");
            return;
        }
        if engine_fixture()
            .and_then(|fixture| fixture.english.as_ref())
            .is_none()
        {
            jc_testdata::report_missing("缺少 english/ 詞表，跳過混合路徑對照");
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
