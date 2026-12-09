//! `Session` 與語言無關 [`Composition`] 的橋接。
//!
//! 所有權的唯一來源是 [`Session::composition`]：注音路徑與日文路徑都只讀
//! [`Composition::user_marks`] 決定哪一段不能改寫，再把結果推回各語言後端
//! 的原生表示（注音的 [`crate::decode::Locks`]、日文的
//! [`crate::ja::live::UserSegment`]）。兩邊不再各自保存「哪一段鎖定」。
//!
//! 每次轉換後的寫回點只有一個：[`Session::sync_composition_zh`] 與
//! [`Session::sync_composition_ja`] 都走 [`Composition::replace_segments`]，
//! 依讀音單位把 `User` 標記套回新片段；編輯過的片段因為讀音不同而自動退回
//! `Auto`。

use super::*;
use crate::composition::{CompSegment, Composition, Owner, UserMark};
use crate::lang::Lang;

/// 兩段讀音共同前綴的讀音單位數。
///
/// 日文以假名為單位，所以字元數就是單位數；編輯點之後的 `User` 標記一律
/// 失效。
pub(super) fn common_prefix_units(left: &str, right: &str) -> usize {
    left.chars()
        .zip(right.chars())
        .take_while(|(a, b)| a == b)
        .count()
}

impl Session {
    /// 目前的語言無關組字模型。
    pub fn composition(&self) -> &Composition {
        &self.composition
    }

    /// 目前連續的 `Auto` 區段；外殼可用來觀察哪些讀音會被送去轉換。
    pub fn auto_runs(&self) -> Vec<crate::composition::AutoRun> {
        self.composition.auto_runs()
    }

    /// 使用者固定片段的讀音座標紀錄。
    pub fn user_marks(&self) -> &[UserMark] {
        self.composition.user_marks()
    }

    /// 快照片段對應的所有權。
    ///
    /// 找不到對應片段時視為 `Auto`；外殼只把 `User` 當成不可改寫的提示，
    /// 真正的保護在 [`Session::composition`]。
    pub(super) fn segment_owners(&self, text: &str, segments: &[Segment]) -> Vec<Owner> {
        let composition = self.composition.segments();
        segments
            .iter()
            .map(|segment| {
                let start = crate::output::rune_offset(text, segment.start);
                composition
                    .iter()
                    .find(|candidate| {
                        candidate.span.start == start || candidate.span.contains(&start)
                    })
                    .map(|candidate| candidate.owner)
                    .unwrap_or(Owner::Auto)
            })
            .collect()
    }

    /// 依目前注音轉換結果重建 `Composition`。
    ///
    /// 實作在 [`ZhEngine::sync_composition_zh`]
    /// （[`crate::engine::zh_candidates`]，P4 起組裝在引擎）；這裡只是
    /// `Session` 的呼叫端：從自己的欄位建出 [`ZhDisplay`](crate::engine::zh_candidates::ZhDisplay)
    /// 視圖交進引擎。`readings` 是每個音節的讀音，`segs` 是最佳路徑的片段。
    pub(crate) fn sync_composition_zh(&mut self, readings: &[String], segs: &[crate::decode::Seg]) {
        use crate::engine::zh_candidates::ZhDisplay;
        let display = ZhDisplay {
            zh_lane: self.zh_lane,
            cursor_rune: self.cursor_rune,
            pending_cursor: self.pending_cursor,
            syllables_len: self.syllables.len(),
            base: &self.base,
            literal: &self.literal,
            literal_offset: self.literal_offset,
            literal_tail: &self.literal_tail,
            pending: &self.pending,
            last_hypotheses: &self.last_hypotheses,
            unit_override: &self.unit_override,
            zh_syllable_keys: &self.zh_syllable_keys,
            accepted_completion: &self.accepted_completion,
        };
        self.zh_engine
            .sync_composition_zh(&display, &mut self.composition, readings, segs);
    }

    /// 從 `Composition` 產生注音解碼器的鎖定。
    ///
    /// 計算在 [`zh_locks_from`]（[`crate::engine::zh_candidates`]，與引擎
    /// 共用同一份）；`User` 標記的讀音起點就是音節索引，超出目前音節數的
    /// 舊標記會自然被丟掉。
    pub(crate) fn sync_zh_locks(&mut self) {
        self.locks =
            crate::engine::zh_candidates::zh_locks_from(&self.composition, self.syllables.len());
    }

    /// 把一段音節標成使用者固定。
    ///
    /// 讀音由目前音節推導；`surface` 是固定在畫面上的文字。
    pub(super) fn mark_zh_user_syllables(
        &mut self,
        start: usize,
        len: usize,
        surface: &str,
    ) -> bool {
        if len == 0 || start.saturating_add(len) > self.syllables.len() {
            return false;
        }
        let reading = self
            .zh_readings(&self.syllables[start..start + len])
            .join(" ");
        self.composition
            .mark_user_units(Lang::Zh, start, len, &reading, surface)
    }

    /// 解除一段音節上的使用者標記。
    pub(super) fn demote_zh_syllables(&mut self, start: usize, len: usize) -> bool {
        self.composition.demote_user_units(Lang::Zh, start, len)
    }

    /// 音節插入或刪除後平移所有權；跨過編輯點的片段退回 `Auto`。
    pub(super) fn shift_zh_ownership(&mut self, at: usize, delta: isize) {
        self.composition.shift_units(Lang::Zh, at, delta);
    }

    /// 依目前日文轉換結果重建 `Composition`。
    ///
    /// 片段的讀音單位是假名字元數；尚未轉換的尾巴也保留成 `Auto`，但因為
    /// 沒有轉換結果，外殼看到的仍是假名。
    pub(super) fn sync_composition_ja(&mut self) {
        let base = self.base.clone();
        let units = self.romaji.units().to_vec();
        let raw_units = self.romaji.raw_units().to_vec();
        let reading: String = units.iter().map(Unit::as_str).collect();
        let mut segments: Vec<CompSegment> = Vec::new();
        let mut at = 0usize;
        let mut covered = 0usize;
        if let Some(draft) = self.live.as_ref().and_then(|live| live.draft()) {
            // draft 只是快取：字面必須是這次 base 的前綴才能拿來切片段。
            // 選字後 draft 還是舊的 `私`，硬套會把 `わたし` 切成 `私たし`。
            let draft_surface: String = draft
                .clauses
                .iter()
                .map(|clause| clause.surface.as_str())
                .collect();
            let compatible = base.starts_with(&draft_surface);
            for clause in draft.clauses.iter().filter(|_| compatible) {
                let start = crate::output::rune_len(&base[..at.min(base.len())]);
                at = at.saturating_add(clause.surface.len()).min(base.len());
                let end = crate::output::rune_len(&base[..at]);
                let units = clause.reading.chars().count();
                let keys = raw_units
                    .get(covered..covered.saturating_add(units))
                    .map(|parts| parts.concat())
                    .unwrap_or_default();
                covered = covered.saturating_add(units);
                segments.push(
                    CompSegment::new(
                        start..end,
                        clause.reading.clone(),
                        units,
                        Lang::Ja,
                        Owner::Auto,
                    )
                    .with_keys(keys),
                );
            }
        }
        let mut text = base;
        let covered_units: usize = segments.iter().map(|segment| segment.units).sum();
        if !text.is_empty() && segments.is_empty() {
            let chars = crate::output::rune_len(&text);
            segments.push(
                CompSegment::new(
                    0..chars,
                    reading.clone(),
                    reading.chars().count(),
                    Lang::Ja,
                    Owner::Auto,
                )
                .with_keys(raw_units.concat()),
            );
        } else if covered_units < units.len() {
            let tail: String = units[covered_units..].iter().map(Unit::as_str).collect();
            let start = crate::output::rune_len(&text);
            text.push_str(&tail);
            segments.push(
                CompSegment::new(
                    start..start + crate::output::rune_len(&tail),
                    reading.chars().skip(covered_units).collect::<String>(),
                    units.len() - covered_units,
                    Lang::Ja,
                    Owner::Auto,
                )
                .with_keys(
                    raw_units
                        .get(covered_units..)
                        .map(|parts| parts.concat())
                        .unwrap_or_default(),
                ),
            );
        }
        if !self.pending.is_empty() {
            let start = crate::output::rune_len(&text);
            text.push_str(&self.pending);
            segments.push(CompSegment::new(
                start..start + crate::output::rune_len(&self.pending),
                "",
                0,
                Lang::Ja,
                Owner::Auto,
            ));
        }
        segments.sort_by_key(|segment| segment.span.start);
        let cursor = crate::output::rune_offset(&text, self.ja_byte().min(text.len()))
            .min(crate::output::rune_len(&text));
        self.composition.replace_segments(text, cursor, segments);
        self.sync_ja_users();
    }

    /// 把 `Composition` 的日文使用者片段推回逐字変換控制器。
    pub(super) fn sync_ja_users(&mut self) {
        let users: Vec<live::UserSegment> = self
            .composition
            .user_marks()
            .iter()
            .filter(|mark| mark.lang == Lang::Ja && mark.units > 0)
            .map(|mark| live::UserSegment {
                start: mark.start,
                units: mark.units,
                reading: mark.reading.clone(),
                surface: mark.surface.clone(),
            })
            .collect();
        if let Some(live) = self.live.as_mut() {
            live.set_user_segments(users);
        }
    }

    /// 依混合模式目前的分段重建 `Composition`。
    ///
    /// 注音片段是一個音節一個單位，英數字面片段不帶讀音；尚未完成的按鍵
    /// 也是零單位，不會被當成 `Auto` 讀音送出去。
    pub(super) fn sync_composition_mixed(&mut self) {
        if self.ascii.is_empty() {
            self.composition.clear();
            return;
        }
        let base = self.base.clone();
        let typed = self.ascii.typed().to_string();
        let typed_spans = self.mixed_typed_spans();
        let mut pieces = Vec::new();
        let mut at = 0usize;
        for (index, piece) in self.ascii.pieces().iter().enumerate() {
            let (text, lang, reading, units) = match piece {
                super::mixed::AsciiPiece::Zh(syllable) => {
                    let surface = self.decode_syllable(syllable);
                    (surface, Lang::Zh, syllable.as_str().to_string(), 1usize)
                }
                super::mixed::AsciiPiece::Literal(text) => {
                    (text.clone(), Lang::Mixed, String::new(), 0usize)
                }
            };
            let mut keys = typed_spans
                .get(index)
                .and_then(|&(start, end)| typed.get(start..end))
                .unwrap_or_default()
                .to_string();
            if !keys.is_ascii() {
                if let Some(&(start, end)) = typed_spans.get(index) {
                    if let Some(span) = self
                        .literal_spans
                        .iter()
                        .find(|span| span.start < end && start < span.end)
                    {
                        if let Some(keys_override) = &span.keys {
                            keys = keys_override.clone();
                        }
                    }
                }
            }
            let start = crate::output::rune_len(&base[..at.min(base.len())]);
            at = at.saturating_add(text.len()).min(base.len());
            let end = crate::output::rune_len(&base[..at]);
            pieces.push(
                CompSegment::from_lang(start..end, reading, units, lang, Owner::Auto)
                    .with_keys(keys),
            );
        }
        let mut text = base;
        if !self.ascii.pending().is_empty() {
            let pending = self.ascii.display_pending(&self.lexicon);
            let start = crate::output::rune_len(&text);
            text.push_str(&pending);
            pieces.push(CompSegment::literal(
                start..start + crate::output::rune_len(&pending),
                "",
                0,
                Owner::Auto,
            ));
        }
        pieces.sort_by_key(|segment| segment.span.start);
        let cursor = crate::output::rune_len(&text);
        self.composition.replace_segments(text, cursor, pieces);
    }

    /// 把控制器內部剛標記的使用者片段抄回 `Composition`。
    ///
    /// 選字、假名變換與拆回讀音都由後端回報實際的讀音單位範圍，再由
    /// `Composition` 統一保存。
    pub(super) fn capture_ja_users(&mut self) {
        let users = match self.live.as_ref() {
            Some(live) => live.user_segments().to_vec(),
            None => return,
        };
        for user in users {
            self.composition.mark_user_units(
                Lang::Ja,
                user.start,
                user.units,
                &user.reading,
                &user.surface,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::Seg;

    fn session_with_base(base: &str) -> Session {
        let mut session = Session::new(SessionConfig::new(crate::lang::Mode::Mixed));
        session.base = base.to_string();
        session
    }

    #[test]
    fn sync_composition_zh_uses_rune_offsets_when_widths_differ() {
        // `base` 退回原始注音（每個音節 6 到 8 bytes），`segs` 仍是轉換後的
        // 單字（每個 3 bytes）。舊碼累加位元組位移會在 9 切進 `ㄇ` 的中間。
        let mut session = session_with_base("ㄕㄣˊㄇㄧˋ的");
        let readings = [
            "ㄕㄣˊ".to_string(),
            "ㄇㄧˋ".to_string(),
            "ㄉㄜ˙".to_string(),
        ];
        let segs = [
            Seg::new("神", 0, 1),
            Seg::new("秘", 1, 2),
            Seg::new("的", 2, 3),
        ];
        session.sync_composition_zh(&readings, &segs);

        let runes = crate::output::rune_len(session.composition().text());
        let segments = session.composition().segments();
        assert_eq!(segments.len(), 3);
        assert!(segments.iter().all(|seg| seg.span.end <= runes));
        assert!(segments
            .windows(2)
            .all(|pair| pair[0].span.end <= pair[1].span.start));
    }

    #[test]
    fn sync_composition_zh_inserts_literal_after_multibyte_segments() {
        let mut session = session_with_base("神秘的");
        session.literal = "，".to_string();
        session.literal_offset = "神秘".len();
        let readings = [
            "ㄕㄣˊ".to_string(),
            "ㄇㄧˋ".to_string(),
            "ㄉㄜ˙".to_string(),
        ];
        let segs = [
            Seg::new("神", 0, 1),
            Seg::new("秘", 1, 2),
            Seg::new("的", 2, 3),
        ];
        session.sync_composition_zh(&readings, &segs);

        assert_eq!(session.composition().text(), "神秘，的");
        let spans: Vec<(usize, usize)> = session
            .composition()
            .segments()
            .iter()
            .map(|segment| (segment.span.start, segment.span.end))
            .collect();
        assert_eq!(spans, [(0, 1), (1, 2), (2, 3), (3, 4)]);
    }

    /// 每個片段都必須落在顯示字串的 rune 邊界，且不超出長度。
    fn assert_spans_are_valid(session: &Session) {
        let text = session.composition().text();
        let runes = crate::output::rune_len(text);
        let mut previous_end = 0;
        for segment in session.composition().segments() {
            let span = &segment.span;
            assert!(
                span.start <= previous_end && span.end <= runes,
                "片段 {span:?} 必須依序且不超出 {runes} 個 rune：{text:?}"
            );
            let start_byte = text
                .char_indices()
                .nth(span.start)
                .map(|(byte, _)| byte)
                .unwrap_or(text.len());
            let end_byte = text
                .char_indices()
                .nth(span.end)
                .map(|(byte, _)| byte)
                .unwrap_or(text.len());
            assert!(
                text.is_char_boundary(start_byte) && text.is_char_boundary(end_byte),
                "片段 {span:?} 的位元組邊界不在字元邊界上：{text:?}"
            );
            previous_end = span.end;
        }
    }

    #[test]
    fn sync_composition_zh_keeps_offset_inside_zhuyin_i_on_rune_boundary() {
        // `segs` 每個顯示詞 3 bytes；`base` 退回注音後，累加位元組位移 9
        // 會落在「ㄧ」（8..11）中間。舊碼的 `&base[..9]` 會直接 panic。
        let mut session = session_with_base("ㄕㄣˊㄧ");
        let readings = [
            "ㄕㄣˊ".to_string(),
            "ㄇㄧˋ".to_string(),
            "ㄉㄜ˙".to_string(),
        ];
        let segs = [
            Seg::new("神", 0, 1),
            Seg::new("秘", 1, 2),
            Seg::new("的", 2, 3),
        ];
        session.sync_composition_zh(&readings, &segs);

        assert_spans_are_valid(&session);
        let spans: Vec<_> = session
            .composition()
            .segments()
            .iter()
            .map(|segment| segment.span.clone())
            .collect();
        assert_eq!(spans, [0..1, 1..2, 2..3]);
    }

    #[test]
    fn sync_composition_zh_keeps_offset_inside_hanzi_on_rune_boundary() {
        // 同上，但 `base` 是注音加漢字「ㄕㄣˊ秘」；位元組位移 9 落在
        // 漢字「秘」（8..11）中間，舊碼照樣在切片時 panic。
        let mut session = session_with_base("ㄕㄣˊ秘");
        let readings = [
            "ㄕㄣˊ".to_string(),
            "ㄇㄧˋ".to_string(),
            "ㄉㄜ˙".to_string(),
        ];
        let segs = [
            Seg::new("神", 0, 1),
            Seg::new("秘", 1, 2),
            Seg::new("的", 2, 3),
        ];
        session.sync_composition_zh(&readings, &segs);

        assert_spans_are_valid(&session);
        let spans: Vec<_> = session
            .composition()
            .segments()
            .iter()
            .map(|segment| segment.span.clone())
            .collect();
        assert_eq!(spans, [0..1, 1..2, 2..3]);
    }

    #[test]
    fn sync_composition_zh_clamps_segments_longer_than_base() {
        let mut session = session_with_base("神");
        let readings = ["ㄕㄣˊ".to_string(), "ㄇㄧˋ".to_string()];
        let segs = [Seg::new("神", 0, 1), Seg::new("秘", 1, 2)];
        session.sync_composition_zh(&readings, &segs);

        let runes = crate::output::rune_len(session.composition().text());
        assert_eq!(runes, 1);
        assert!(session
            .composition()
            .segments()
            .iter()
            .all(|seg| seg.span.end <= runes));
    }

    // 從目前的 `Session` 欄位建出引擎的 `ZhDisplay` 視圖；與
    // `Session::sync_composition_zh` 交進引擎的是同一組欄位。
    fn zh_display_of(session: &Session) -> crate::engine::zh_candidates::ZhDisplay<'_> {
        use crate::engine::zh_candidates::ZhDisplay;
        ZhDisplay {
            zh_lane: session.zh_lane,
            cursor_rune: session.cursor_rune,
            pending_cursor: session.pending_cursor,
            syllables_len: session.syllables.len(),
            base: &session.base,
            literal: &session.literal,
            literal_offset: session.literal_offset,
            literal_tail: &session.literal_tail,
            pending: &session.pending,
            last_hypotheses: &session.last_hypotheses,
            unit_override: &session.unit_override,
            zh_syllable_keys: &session.zh_syllable_keys,
            accepted_completion: &session.accepted_completion,
        }
    }

    // 同一狀態下，引擎注音游標鏈必須與 `Session` 同名方法一致。
    fn assert_zh_cursor_parity(session: &Session, stage: &str) {
        use crate::engine::zh_candidates::{cursor_runes_zh, zh_cell_zh};
        let display = zh_display_of(session);
        assert_eq!(
            cursor_runes_zh(&display),
            session.cursor_runes(),
            "{stage}：引擎 cursor_runes_zh 與 Session::cursor_runes 分岔"
        );
        assert_eq!(
            zh_cell_zh(&display),
            session.zh_cell(),
            "{stage}：引擎 zh_cell_zh 與 Session::zh_cell 分岔"
        );
    }

    /// 引擎注音 lane 的顯示游標鏈與 `Session` 同名方法必須取值相同
    /// （cursor-dedup 的「兩側一致」斷言）。
    ///
    /// 引擎的 `cursor_runes_zh`／`zh_cell_zh` 與 `Session::cursor_runes`／
    /// `Session::zh_cell` 成對，但過去沒有測試看守這個成對關係：改壞任何一邊
    /// 都不會紅，「顯示游標」與「候選範圍」會無聲分岔。這條鏈原本還有一份
    /// `composed_text_zh`→`cursor_byte_zh`→`Composition.cursor` 的複製，只餵
    /// production 從不讀的 `Composition.cursor`，已移除；留下的就是這兩條成對
    /// 函式，由本測試逐狀態比對鎖住。
    #[test]
    fn engine_zh_cursor_chain_matches_session() {
        use crate::key::{Key, KeyCode};
        use crate::lattice::{InMemoryLexicon, LexEntry};
        use std::sync::Arc;

        let lexicon = Arc::new({
            let mut lexicon = InMemoryLexicon::new();
            lexicon.push(LexEntry::new("我", "ㄨㄛˇ", 0, 0));
            lexicon.push(LexEntry::new("你", "ㄋㄧˇ", 0, 0));
            lexicon
        });
        let new_session = || {
            let mut config = SessionConfig::new(crate::lang::Mode::Mixed);
            config.zh_lexicon = Some(Arc::clone(&lexicon));
            Session::new(config)
        };

        // 已完成音節＋游標移動：涵蓋 `zh_cell_zh` 的音節格迴圈與
        // `cursor_runes_zh` 的尾端／中間／最前／往後各種落點。
        let mut session = new_session();
        for (index, ch) in "ji3su3".chars().enumerate() {
            session.press(Key::char(ch, false));
            assert_zh_cursor_parity(&session, &format!("輸入第 {} 鍵 {:?} 後", index + 1, ch));
        }
        for _ in 0..5 {
            session.press(Key::new(KeyCode::ArrowLeft, None, false));
            assert_zh_cursor_parity(&session, "ArrowLeft 後");
        }
        for _ in 0..5 {
            session.press(Key::new(KeyCode::ArrowRight, None, false));
            assert_zh_cursor_parity(&session, "ArrowRight 後");
        }

        // 未完成注音＋游標移入：`ky` → ㄗㄜ 是未完成注音（pending），ArrowLeft
        // 把游標移進 pending 區塊，涵蓋 `cursor_runes_zh` 的 `pending_cursor`
        // 分支與 `zh_pending_start_rune_zh` 的推導。
        let mut pending = new_session();
        for ch in "ky".chars() {
            pending.press(Key::char(ch, false));
            assert_zh_cursor_parity(&pending, &format!("輸入未完成注音 {:?} 後", ch));
        }
        for _ in 0..3 {
            pending.press(Key::new(KeyCode::ArrowLeft, None, false));
            assert_zh_cursor_parity(&pending, "未完成注音後 ArrowLeft（游標在 pending 內）");
        }
    }
}
