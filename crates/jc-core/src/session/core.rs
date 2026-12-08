//! [`Session`] 的主狀態機：按鍵處理、候選重建與送出。
//!
//! 型別、設定與公開 API 在上層模組；這裡只放實作細節。

use std::borrow::Cow;

use super::candidate_set::{AssemblyOptions, CandidateSet, SurfaceMatch};
use super::*;
use crate::engine::LanguageEngine;
use crate::ja::decode::decode_with_gate;
use crate::lattice::Lattice;
use crate::lattice::Lexicon;
use crate::score::BigramLm;

/// 「常用」候選標示的系統詞頻門檻，對照上游 `commonLabelProbability`。
pub(super) const COMMON_LABEL_PROBABILITY: f64 = 1e-4;

/// 「關聯」候選標示所需的鄰詞機率提升倍數，對照上游 `relatedLabelLift`。
pub(super) const RELATED_LABEL_LIFT: f64 = 2.0;

/// BopoMola 的 log10 扣分換成 jc 的詞典成本（`-ln(p) × 1000`）。
fn log10_cost(delta: f64) -> i32 {
    (delta * std::f64::consts::LN_10 * 1000.0).round() as i32
}

/// 目前 Unix 秒數；時鐘早於 epoch 時回傳 0。
pub(super) fn now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

/// 把 `text` 的 rune 範圍換成 `insert`；超出長度時夾在結尾。
pub(super) fn replace_runes(text: &str, start: usize, len: usize, insert: &str) -> String {
    let start_byte = text
        .char_indices()
        .nth(start)
        .map(|(byte, _)| byte)
        .unwrap_or(text.len());
    let end_byte = text
        .char_indices()
        .nth(start.saturating_add(len))
        .map(|(byte, _)| byte)
        .unwrap_or(text.len());
    let (start_byte, end_byte) = (start_byte.min(end_byte), end_byte.max(start_byte));
    let mut out = String::with_capacity(text.len() + insert.len());
    out.push_str(&text[..start_byte]);
    out.push_str(insert);
    out.push_str(&text[end_byte..]);
    out
}

/// 目前 Unix 毫秒數；時鐘早於 epoch 時回傳 0。
///
/// rollback 窗口以毫秒計，秒數的精度不夠。
pub(super) fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

impl Session {
    /// 把送出的文字接到左文尾巴，長度上限對齊前身 `MaxLeftContextUnits`。
    pub(super) fn remember_committed(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.committed.push_str(text);
        let len = self.committed.chars().count();
        if len > MAX_LEFT_CONTEXT_UNITS {
            let skip = len - MAX_LEFT_CONTEXT_UNITS;
            self.committed = self.committed.chars().skip(skip).collect();
        }
    }

    pub(super) fn max_candidates(&self) -> usize {
        self.config
            .max_candidates
            .clamp(1, super::DEFAULT_MAX_CANDIDATES)
    }

    /// 下一次輸入決定上一次提交的學習要留下還是補償。
    ///
    /// Backspace、Esc 與 Ctrl+Z 視為撤銷：rollback 窗口內把學習還原成提交前的
    /// 樣子；其他按鍵或窗口到期則保留學習。對照 Mozkey 的 rollback window。
    pub(super) fn resolve_pending_learning(&mut self, key: &Key) {
        if !self.personal.has_pending_learning() {
            return;
        }
        let undo = matches!(key.code, KeyCode::Backspace | KeyCode::Escape)
            || (key.ctrl && key.code == KeyCode::Char('z'));
        if undo {
            self.personal.rollback_learning(now_millis());
            // 排名資料回到提交前，讓視窗 key 失配但保留前後已釘住的片段。
            self.zh_rank_epoch = self.zh_rank_epoch.wrapping_add(1);
            return;
        }
        self.personal.accept_learning();
    }

    /// Ctrl 組合鍵：目前只處理啟用後的 `Ctrl+,`。
    pub(super) fn press_ctrl(&mut self, key: Key) {
        if !self.config.ctrl_punct {
            return;
        }
        if key.code == KeyCode::Char(',') {
            self.push_literal("，");
        }
    }

    /// 把字面文字插進組字結果；記錄插入位置。
    pub(super) fn push_literal(&mut self, text: &str) {
        let anchor = if self.literal.is_empty() {
            self.syllables.len()
        } else {
            self.literal_anchor
        };
        // 字面插在游標之前時，canonical rune 要跟著右移，否則游標會退回
        // 字面前面。正常按鍵流程多半插在結尾，這裡也涵蓋前導符號。
        let shift = self.in_zh_lane() && anchor <= self.zh_cell();
        if self.literal.is_empty() {
            self.literal_anchor = self.syllables.len();
            self.literal_tail_absorbed = false;
            // 混打／日文沒有音節格可以推導插入點，字面接在目前組字尾端。
            // 固定當下的長度，後續追加的按鍵才不會把字面擠到最前面。
            if !self.in_zh_lane() {
                self.literal_offset = self.base.len();
            }
        }
        self.literal.push_str(text);
        if shift {
            self.cursor_rune = self.cursor_rune.saturating_add(text.chars().count());
        }
    }

    /// Shift＋字母要當成字面，不讓前面的注音被重播成原始按鍵。
    ///
    /// 外殼可能送大寫鍵碼，也可能送小寫鍵碼配 `shift = true`（0c 協定把
    /// `Shift+A` 編成 `a` 加 Shift）；兩種都轉成同一個大寫字面。標點與
    /// 符號不走這裡，Shift＋符號仍由注音／前導表決定。沒有 Shift 的大寫
    /// 輸入仍交給混打規劃，不能一律當字面。
    ///
    /// 這個函式只負責「是不是 Shift 字面」與辨識用的鍵碼；最後大小寫由
    /// [`shift_literal_output`] 依 `caps XOR shift` 決定。
    pub(super) fn shift_literal_text(key: &Key) -> Option<String> {
        if !key.shift || key.ctrl || key.alt {
            return None;
        }
        let KeyCode::Char(code) = key.code else {
            return None;
        };
        code.is_ascii_alphabetic()
            .then(|| code.to_ascii_uppercase().to_string())
    }

    /// Shift 字面最後要插入的文字；Caps Lock＋Shift 反轉成小寫。
    pub(super) fn shift_literal_output(key: &Key) -> Option<String> {
        let text = Self::shift_literal_text(key)?;
        Some(if key.caps {
            text.to_ascii_lowercase()
        } else {
            text
        })
    }

    /// 把 Shift＋字母附加成字面，並保持 preedit 長度與游標一致。
    ///
    /// 候選窗開著時先關窗：字面接在整段最後，游標也移到最後。候選窗是選字
    /// 介面，Shift＋字母不是選字鍵，關窗後再把字面接上。
    pub(super) fn append_shift_literal(&mut self, text: &str) -> Snapshot {
        let window = self.candidate_window || self.menu.is_some();
        if window {
            self.menu = None;
            self.close_candidate_ui();
            self.edit = None;
            self.mixed_target = None;
            self.mixed_choices.clear();
            self.rebuild();
        }
        let _ = self.literal(text);
        // 游標本來就在結尾時，字面接在最後是等價的；中間插入已由
        // `literal()` 放在游標，不再把游標踢回尾端。
        self.snapshot()
    }

    /// 把混打 lane 中已固定在尾端的字面併回按鍵流，讓後續輸入接在它之後。
    ///
    /// 一個 `literal` 只能記一個插入點；第二段字面若發生在後續按鍵之後，
    /// 先併回按鍵流才會得到 `abcXdYe`，不會兩段都黏在第一個插入點。
    fn flush_literal_to_ascii(&mut self) {
        if !self.literal_tail_absorbed
            || self.literal.is_empty()
            || self.in_zh_lane()
            || self.in_ja_lane()
        {
            return;
        }
        if self.literal_offset != self.base.len() {
            return;
        }
        let start = self.ascii.typed().len();
        let text = std::mem::take(&mut self.literal);
        self.ascii.seed_literal(&text);
        let end = self.ascii.typed().len();
        if start < end {
            self.literal_spans.push(LiteralSpan::new(start, end));
        }
        self.literal_anchor = 0;
        self.literal_offset = 0;
        self.literal_tail_absorbed = false;
    }

    /// 把英文／Shift 附加的字面尾巴併回一般組字，讓下一個按鍵接在後面。
    ///
    /// 注音路徑先把未完成的音節收成音節，字面才會落在它之後；所有權仍由
    /// [`Session::composition`] 的既有規則決定，不會因此變成 `User`。
    pub(super) fn absorb_literal_tail(&mut self) {
        if self.literal_tail.is_empty() {
            return;
        }
        let tail = std::mem::take(&mut self.literal_tail);
        if self.in_zh_lane() {
            // 未完成的音節先收成音節，字面才會落在它之後。
            self.complete_pending();
        }
        self.push_literal(&tail);
        // 只有英文／Shift 字面尾巴可以提前併回按鍵流。
        self.literal_tail_absorbed = true;
    }

    /// 在音節索引 `at` 插入一個完成的音節，游標移到它後面。
    ///
    /// `keys` 是使用者實際按下的按鍵流（`ij3`），與音節平行保存，供顯示
    /// provenance 與候選使用。鎖定、字面插入點與手動片段一起依插入位置平移；
    /// 被插入點切到的鎖定直接解除，因為它原本覆蓋的讀音已經被拆開。對照上游
    /// `shiftLocks(at, +1)`。
    pub(super) fn insert_syllable(&mut self, at: usize, syllable: Syllable, keys: String) {
        let at = at.min(self.syllables.len());
        self.pending_cursor = None;
        // 先取插入點在目前顯示字串的 rune 位置，再把新音節佔用的 rune 數加上去；
        // 游標 canonical 只有這一份，重建後不必再猜結尾。
        let start = self.zh_rune_at_cell(at);
        let advance = self.decode_syllable(&syllable).chars().count();
        self.syllables.insert(at, syllable);
        let key_at = at.min(self.zh_syllable_keys.len());
        self.zh_syllable_keys.insert(key_at, keys);
        self.shift_locks(at, 1);
        self.cursor_rune = start.saturating_add(advance);
        self.zh_insert_cell = Some(self.syllables.len().min(at + 1));
        self.edit = None;
        // 只撤銷保留旗標：窗與高亮不動（插入音節不關窗）。
        self.keep_candidates = false;
    }

    /// 刪除音節索引 `at` 的音節；游標不動，呼叫端自己決定位置。
    ///
    /// 對照上游 `eraseBeforeCursor` 與 `shiftLocks(at, -1)`。
    pub(super) fn remove_syllable(&mut self, at: usize) -> bool {
        if at >= self.syllables.len() {
            return false;
        }
        let before = self.zh_cell();
        let cells = self.syllables.len();
        let removed = self
            .zh_cell_rune(at + 1)
            .saturating_sub(self.zh_cell_rune(at));
        self.syllables.remove(at);
        if at < self.zh_syllable_keys.len() {
            self.zh_syllable_keys.remove(at);
        }
        self.shift_locks(at, -1);
        if before >= cells {
            self.cursor_rune = Self::MIXED_CURSOR_END;
        } else {
            if at < before {
                self.cursor_rune = self.cursor_rune.saturating_sub(removed);
            }
            self.cursor_rune = self.cursor_rune.min(self.base_rune_count());
        }
        self.edit = None;
        // 只撤銷保留旗標：窗與高亮不動（刪除音節不關窗）。
        self.keep_candidates = false;
        true
    }

    /// 某個已完成音節的實際按鍵；沒有記錄時回空字串，不從音節反推。
    pub(super) fn zh_syllable_key(&self, index: usize) -> String {
        // 只回傳實際存下來的按鍵；沒有存過就回空字串，不從音節反推。
        self.zh_syllable_keys
            .get(index)
            .cloned()
            .unwrap_or_default()
    }

    /// 一段連續音節的實際按鍵，照使用者按下的順序串接。
    pub(super) fn zh_keys_for_range(&self, start: usize, len: usize) -> String {
        let end = start.saturating_add(len).min(self.syllables.len());
        (start..end)
            .map(|index| self.zh_syllable_key(index))
            .collect()
    }

    /// 游標所在音節的索引；游標在組字結尾時算最後一個音節。
    ///
    /// 原始輸入候選的粒度是游標所在的一個音節；沒有音節時回 `None`。
    pub(super) fn zh_cursor_syllable(&self) -> Option<usize> {
        let syllables = self.syllables.len();
        if syllables == 0 {
            return None;
        }
        Some(self.zh_cell().min(syllables - 1))
    }

    /// 在 `at` 插入（`delta = +1`）或刪除（`delta = -1`）音節後平移鎖定。
    ///
    /// 完全在編輯點之前的鎖定不動；完全在之後的平移；被切到的解除。字面的
    /// 插入點也用同一條規則。對照上游 `shiftLocks`。
    pub(super) fn shift_locks(&mut self, at: usize, delta: isize) {
        // 所有權由 `Composition` 統一平移；注音的 `Locks` 只是推導結果。
        self.shift_zh_ownership(at, delta);
        self.sync_zh_locks();
        // 字面字串的插入點是音節索引；編輯點在它之前才平移。
        if at < self.literal_anchor {
            self.literal_anchor = self.literal_anchor.saturating_add_signed(delta);
        }
        // 待定聲調記的是字面內的位元組位置，編輯後不再可靠。
        self.pending_tone = None;
    }

    /// 把尚未完成的注音收成一個音節，插到游標位置。
    ///
    /// `ZhInput` 只留暫存注音；收成音節後立刻清空它的內部清單，避免兩份狀態
    /// 各記一次。回傳是否真的完成了一個音節。
    pub(super) fn complete_pending(&mut self) -> bool {
        if self.zh.pending().is_empty() {
            return false;
        }
        match self.zh.press(Key::new(KeyCode::Space, None, false)) {
            crate::zh::input::ZhInputEvent::SyllableComplete(syllable) => {
                // 空白就是一聲鍵；實際按鍵流要留著，候選與 provenance 才知道
                // 使用者是按空白補聲調，而不是打了 `ˉ`。
                let keys = format!("{} ", self.zh_pending_keys);
                self.zh_pending_keys.clear();
                self.zh_pending_caps.clear();
                self.insert_syllable(self.zh_cell(), syllable, keys);
                self.zh.reset();
                true
            }
            _ => false,
        }
    }

    /// 游標格所在的片段（音節起點與長度）。
    ///
    /// 以目前最佳路徑為準；游標在整段結尾時算最後一個片段。沒有路徑時退回
    /// 單一音節。對照上游 `unitStart`／`unitEnd`。
    pub(super) fn cell_segment(&self, cell: usize) -> Option<(usize, usize)> {
        if self.syllables.is_empty() {
            return None;
        }
        if let Some(path) = self.last_hypotheses.first() {
            for segment in &path.segments {
                if segment.start <= cell && cell < segment.end {
                    return Some((segment.start, segment.end - segment.start));
                }
            }
        }
        let at = cell.min(self.syllables.len().saturating_sub(1));
        Some((at, 1))
    }

    /// 接受目前的補全建議；沒有建議時回傳 `false`。
    pub(super) fn accept_suggestion(&mut self) -> bool {
        let Some(text) = self.suggestion.take() else {
            return false;
        };
        self.accepted_completion = Some(text);
        self.close_candidate_window();
        true
    }

    pub(super) fn press_char(&mut self, ch: char, caps: bool) {
        // 游標在中間時，ASCII 與直接送來的漢字都插在游標；結尾仍走原本
        // 的接尾端路徑（內含注音／日文 lane 的既有狀態機）。
        if self.insert_char_at_cursor(ch) {
            return;
        }
        // 新字元讓先前的片段候選失效；Tab 用自動轉換開的窗不能沿用。
        // 字面尾巴要先併回組字，下一個按鍵才會接在它後面。
        if !self.literal_tail.is_empty() && !self.candidate_window {
            self.absorb_literal_tail();
        }
        // 已固定在尾端的字面先併回按鍵流，第二段字面才有自己的插入點。
        self.flush_literal_to_ascii();
        // 外殼可能把空白送成字元而不是 `KeyCode::Space`；兩條路徑要走同一套
        // 空白處理（注音 lane 的字面空白、混打的字面空格）。注音還沒完成時
        // 空白仍是一聲鍵，照原路徑交給注音狀態機。
        if ch == ' ' && !(self.in_zh_lane() && !self.zh_pending_keys.is_empty()) {
            self.space();
            return;
        }
        // 注音 lane 按過空白：短組字照舊整段交回混打，讓 `我 hello` 的
        // 英文能接手。長句（3 個以上完成音節）先留在注音 lane；整段重播
        // 會被混打的長英文 run 規則凍結，前面中文就變成 raw（R14）。
        if self.zh_lane && self.zh_space_closed {
            self.zh_space_closed = false;
            if self.syllables.len() < 3 {
                self.flush_zh_lane_for_mixed();
            }
        }
        // 選取模式中 j／k 換前後一個候選；其他時候 j／k 仍是注音鍵。
        if self.in_zh_lane()
            && self.candidate_window
            && self.navigating
            && (self.edit.is_some() || self.mixed_target.is_some())
        {
            match ch {
                'j' => {
                    self.move_highlight(-1);
                    return;
                }
                'k' => {
                    self.move_highlight(1);
                    return;
                }
                _ => {}
            }
        }
        // 候選窗開著時不接受 printable 輸入：只有數字選字、j／k 移動與
        // 具名鍵（方向鍵、Enter、Esc）有效。要恢復打字先關窗（Esc 或
        // 選定候選）。不能偷偷把字元改成 literal 塞進組字區。
        if self.candidate_window && self.navigating && self.menu.is_none() {
            if let Some(selected) = self.select_by_digit(ch) {
                if selected {
                    // 數字選字成功：只關窗，選取旗標與高亮維持既有行為。
                    self.candidate_window = false;
                }
                return;
            }
            return;
        }
        // 聲調鍵先於選字鍵：未完成的注音前綴遇到數字時先補成音節，
        // 即使外殼在單一數字鍵前補了 Down，也不會選到英文補全候選。
        if !self.in_zh_lane()
            && self.candidate_window
            && self.ascii.tone_completes(ch, &self.lexicon)
        {
            self.ascii.tone(ch, &self.lexicon);
            self.accepted_completion = None;
            self.suggestion = None;
            self.close_candidate_ui_keep_layout();
            self.cursor_rune = Self::MIXED_CURSOR_END;
            self.rebuild();
            return;
        }
        // 選字鍵先處理：超出候選數時吃掉按鍵但完全不改狀態，不能退回注音鍵。
        if self.candidate_window {
            if let Some(selected) = self.select_by_digit(ch) {
                if selected {
                    // 數字選字成功：只關窗，選取旗標與高亮維持既有行為。
                    self.candidate_window = false;
                }
                return;
            }
        }
        self.accepted_completion = None;
        self.suggestion = None;
        // 窗已在上方分支關閉，這裡只退出選取模式。
        self.navigating = false;
        let window = self.candidate_window;
        if self.menu.is_some() {
            let kind = self.menu.map(|menu| menu.kind);
            if ch == '=' && kind == Some(MenuKind::Emoji) {
                self.menu = None;
                self.close_candidate_window();
                self.clear_candidate_highlight();
                self.push_literal("=");
                return;
            }
            if ch == '`' && kind == Some(MenuKind::Symbols) {
                self.menu = None;
                self.close_candidate_window();
                self.clear_candidate_highlight();
                return;
            }
            self.menu = None;
            self.clear_candidate_highlight();
        }
        self.close_candidate_window();
        if !window {
            self.clear_candidate_highlight();
        }
        // 注音 lane 遇到撇號：先交回已完成音節，再把鍵盤上的中文標點接在
        // 後面。撇號不是注音鍵，整段重播會讓混打把 `u ek7m,4'` 當成英數
        // 字面，整段退成原始按鍵。其他標點仍走 router，與批次轉換一致。
        if self.in_zh_lane() && ch == '\'' && !self.mixed_zh_lane_continues(ch) {
            self.flush_zh_lane_for_mixed();
            let text = self
                .zh
                .keyboard()
                .punct(ch)
                .map(str::to_string)
                .unwrap_or_else(|| ch.to_string());
            let start = self.ascii.typed().len();
            self.ascii.seed_literal(&text);
            let end = self.ascii.typed().len();
            if start < end {
                self.literal_spans.push(LiteralSpan::new(start, end));
            }
            self.cursor_rune = Self::MIXED_CURSOR_END;
            self.rebuild();
            return;
        }
        // 剛送出日文組字：下一個小寫羅馬字按鍵先交給混打管線，不要因為
        // `AsciiInput` 已清空就讓注音引擎用 `n`→`ㄙ` 開新組字。混打管線
        // 會用既有的英文詞前綴與 `kana_for()` 判斷這段是英文還是日文；
        // 單獨的 `n` 完成 `ん`，`ka`／`na` 也回到 `か`／`な`。
        // 非小寫鍵已在 `press()` 入口清掉 grace，數字、標點與其他鍵照
        // 原本的 lane 決策，注音入口不變。
        if self.ja_lane_grace {
            self.ja_lane_grace = false;
            // `ja_only` 或已回到日文 lane 時不需要 grace，照原本的日文
            // 路徑走；grace 只用來擋掉混打從空白狀態直接開注音 lane。
            if !self.in_ja_lane() && ch.is_ascii_lowercase() {
                self.press_char_ascii(ch, caps);
                return;
            }
        }
        // 符號與表情選單改由外殼或公開 API 開啟；一般標點與等號照字面。
        // P1：先問 router。只有單一 `Claim` 或單一參與者時直接跑該 lane；
        // 多個參與者退回既有決策，行為與 base 完全相同。
        match self.route_char(ch) {
            Route::Fast(LanguageId::ZH) => self.press_char_zh(ch, caps),
            Route::Fast(LanguageId::JA) => self.press_char_ja(ch, caps),
            Route::Fast(_) | Route::Literal => self.press_char_ascii(ch, caps),
            Route::Fallback => self.press_char_legacy(ch, caps),
        }
    }

    /// 在注音／混打游標插入字面，回傳是否接手。
    ///
    /// 注音字面以音節格為插入點；游標在未完成注音之前時，字面落在該
    /// 符號前面，游標留在字面之後，而不是被推到整段結尾。
    pub(super) fn insert_zh_literal_at_cursor(&mut self, text: &str) -> bool {
        if !self.in_zh_lane() || text.is_empty() {
            return false;
        }
        let before = self.cursor_runes();
        if before >= self.rune_count() {
            return false;
        }
        if self.literal.is_empty() {
            self.literal_anchor = self.zh_cell();
            self.literal_offset = 0;
            self.literal_tail_absorbed = false;
            self.literal.push_str(text);
        } else {
            // 已有字面時只在游標落在字面內插入；其他位置維持原本結構。
            let start = self
                .zh_rune_at_cell(self.literal_anchor)
                .min(self.rune_count());
            let width = self.literal.chars().count();
            if before < start || before > start.saturating_add(width) {
                return false;
            }
            let rel = before - start;
            let byte = self
                .literal
                .char_indices()
                .nth(rel)
                .map(|(byte, _)| byte)
                .unwrap_or(self.literal.len());
            self.literal.insert_str(byte, text);
        }
        self.rebuild();
        self.cursor_rune = before
            .saturating_add(text.chars().count())
            .min(self.rune_count());
        if !self.pending.is_empty() {
            // 字面插在未完成注音之前：游標停在注音區塊的左緣，不是整段結尾。
            self.pending_cursor = Some(0);
        } else {
            self.pending_cursor = None;
        }
        self.sync_units();
        true
    }

    /// 把一個可見字元插在混打游標；不在混打 lane 或游標在結尾時回 `false`。
    ///
    /// 漢字與非 ASCII 直接送來的字元當字面；ASCII 交給混打切分，和正常
    /// 逐鍵輸入一樣決定它是注音、かな或英文。
    fn insert_char_at_cursor(&mut self, ch: char) -> bool {
        // 空白有注音的聲調／字面與混打的分隔語意，不能當一般字元插入。
        if ch == ' ' || ch.is_ascii_control() {
            return false;
        }
        let literal = is_han(ch) || !ch.is_ascii();
        self.insert_mixed_text_at_cursor(&ch.to_string(), literal)
    }

    /// 問一次 P1 router。
    ///
    /// 測試可用 `legacy_routing` 強制走既有決策，對照快速路徑。
    fn route_char(&mut self, ch: char) -> Route {
        #[cfg(test)]
        if self.legacy_routing {
            return Route::Fallback;
        }
        let context = self.input_context();
        self.engines.route(&Key::char(ch, false), &context)
    }

    /// 測試專用：切換快速路徑與既有決策。
    #[cfg(test)]
    pub(crate) fn set_legacy_routing(&mut self, on: bool) {
        self.legacy_routing = on;
    }

    /// 測試專用：看這一鍵的 router 決策。
    #[cfg(test)]
    pub(crate) fn route_for_test(&mut self, ch: char) -> Route {
        self.route_char(ch)
    }

    /// 測試專用：註冊額外引擎，驗證多 `Claim` 的 fallback。
    #[cfg(test)]
    pub(crate) fn register_engine_for_test(
        &mut self,
        engine: Box<dyn crate::engine::LanguageEngine + Send + 'static>,
    ) {
        self.engines.register(engine);
    }

    /// 建立路由用的唯讀上下文。
    ///
    /// 字串欄位留空：P1 的 `interest()` 只能讀 O(1) lane 旗標，不得掃按鍵流
    /// 或呼叫轉換。
    pub(super) fn input_context(&self) -> InputContext<'static> {
        let lanes = LaneView {
            zh_lane: self.zh_lane,
            ja_lane: self.in_ja_lane(),
            ja_only: self.config.ja_only,
            ascii_empty: self.ascii.is_empty(),
            ascii_len: self.ascii.typed().len(),
            ascii_pieces_empty: self.ascii.pieces().is_empty(),
            syllables_empty: self.syllables.is_empty(),
            zh_pending: !self.zh_pending_keys.is_empty(),
            ja_available: self.config.ja.is_some(),
            prefix_active: self.engines.prefix().is_active(),
            keyboard: self.zh.keyboard(),
        };
        let active = if self.in_ja_lane() {
            Some(LanguageId::JA)
        } else if self.in_zh_lane() {
            Some(LanguageId::ZH)
        } else {
            None
        };
        let mut context = InputContext::routing(self.config.mode, active, lanes);
        // §5：引擎只蓋章；`StateToken.epoch` 一律蓋目前這鍵的 epoch。
        context.epoch = self.epoch;
        context
    }

    /// base 的決策順序：日文 lane → 注音 lane／注音開頭 → 一般英數。
    fn press_char_legacy(&mut self, ch: char, caps: bool) {
        if self.in_ja_lane() {
            self.press_char_ja(ch, caps);
        } else {
            self.press_char_zh(ch, caps);
        }
    }

    /// 日文 lane 的既有實作；沒有日文 lane 時回到一般英數路徑。
    fn press_char_ja(&mut self, ch: char, caps: bool) {
        // 混打推斷出來的日文片段：羅馬字接不上的按鍵（數字、標點）結束推斷，
        // 把原始羅馬字按鍵交回混打重算，這個鍵也一起送。
        if self.in_ja_lane() {
            // 游標不在結尾時走 units + cursor：新按鍵插在游標，前後 unit
            // 不重解。結尾逐鍵輸入仍走原本的羅馬字狀態機。
            if self.ja_insert_at_cursor(ch) {
                return;
            }
            // 中間插入失敗時不能退回「接在尾端」再偷偷把游標移到結尾：
            // 那會違反 I-1。保留游標與現有 units，只記錄這次 fallback。
            // 尾端逐鍵輸入時游標可能在穩定字串結尾、後面還有未完成羅馬字，
            // 這種情況仍算結尾，交回下面的羅馬字狀態機。
            let at_tail = self.cursor_rune == Self::MIXED_CURSOR_END
                || (self.pending_cursor.is_none() && self.cursor_runes() >= self.base_rune_count());
            if !at_tail {
                log::debug!(
                    "ja_insert_at_cursor 失敗（cursor {} / {}），保留游標不接尾端：{ch:?}",
                    self.cursor_runes(),
                    self.rune_count()
                );
                return;
            }
            let event = self.romaji.press(Key::char(ch, false));
            if event == crate::ja::input::RomajiEvent::Rejected {
                self.leave_ja_run_for_mixed(ch, caps);
            } else {
                // 留下原始按鍵，退回混打時用同一串按鍵重算切分。
                self.ja_run_keys.push(ch);
                // 走到這裡代表游標在結尾（中間插入失敗已在上方 fallback
                // 返回），逐鍵輸入仍把游標留在尾端；穩定字串後面的未完成
                // 羅馬字也要一起涵蓋。
                self.cursor_rune = Self::MIXED_CURSOR_END;
            }
            return;
        }
        self.press_char_ascii(ch, caps);
    }

    /// 注音 lane 的既有實作；打不成注音時整段交回混打管線。
    fn press_char_zh(&mut self, ch: char, caps: bool) {
        if self.zh_lane {
            // 直接送來的漢字或不是注音鍵的標點（`?`、括號等）是他方輸入
            // 法／Shift 字面的結果；接在目前組字後面即可。以前會走「打不成
            // 注音」的整段重播，把已完成的長句全部退成原始按鍵
            // （R10／R11／R14／R15）。
            if is_han(ch)
                || (ch.is_ascii()
                    && !ch.is_ascii_alphanumeric()
                    && self.zh.keyboard().symbol(ch).is_none())
            {
                self.push_literal(&ch.to_string());
                return;
            }
            if self.mixed_zh_lane_continues(ch) {
                self.press_zh_char(ch, caps);
            } else {
                self.leave_zh_lane_for_mixed(ch, caps);
            }
            return;
        }
        if self.mixed_zh_lane_starts(ch) {
            self.zh_lane = true;
            self.zh_pending_keys.clear();
            self.zh_pending_caps.clear();
            self.press_zh_char(ch, caps);
            return;
        }
        self.press_char_ascii(ch, caps);
    }

    /// 一般英數／混打路徑的既有實作。
    fn press_char_ascii(&mut self, ch: char, caps: bool) {
        // 直接送來的漢字照字面留下，不當成英數按鍵推斷。
        if is_han(ch) {
            self.push_literal(&ch.to_string());
            return;
        }
        if !self.ascii.tone(ch, &self.lexicon) {
            self.ascii.press_caps(ch, caps);
        }
        self.try_japanese_run();
    }

    /// 把一個按鍵交給注音狀態機；純注音與 Mixed 的注音路徑共用。
    fn press_zh_char(&mut self, ch: char, caps: bool) {
        match self.zh.press(Key::char(ch, false)) {
            crate::zh::input::ZhInputEvent::Consumed => {
                let inside = self.pending_cursor.is_some();
                self.record_zh_pending_key(ch, caps);
                // 游標停在注音區塊內時，新符號依正規順序落在它的類別位置；
                // 游標跟著移到新符號後面，不會跳到整段結尾。
                if inside {
                    if let Some(symbol) = self.zh.keyboard().symbol(ch) {
                        if let Some(at) = self.zh.pending().chars().position(|item| item == symbol)
                        {
                            self.pending_cursor = Some(at + 1);
                        }
                    }
                }
            }
            crate::zh::input::ZhInputEvent::SyllableComplete(syllable) => {
                // 音節完成後搬進工作階段自己的音節清單，才能在中間插字。
                // 聲調鍵也是實際按鍵的一部分（`ij3` 的 `3`）。
                let keys = format!("{}{}", self.zh_pending_keys, ch);
                self.zh_pending_keys.clear();
                self.zh_pending_caps.clear();
                self.insert_syllable(self.zh_cell(), syllable, keys);
                self.zh.reset();
            }
            crate::zh::input::ZhInputEvent::Commit(reading) => {
                self.zh_pending_keys.clear();
                self.zh_pending_caps.clear();
                // 空白鍵在沒有未完成注音時提交；改用轉換後的結果。
                if let Some(text) = self.convert_reading(&reading) {
                    self.pending_commit = Some(text);
                    self.zh.reset();
                }
            }
            crate::zh::input::ZhInputEvent::Cancel => {
                self.zh_pending_keys.clear();
                self.zh_pending_caps.clear();
                self.zh.reset();
            }
            crate::zh::input::ZhInputEvent::Ignored => {
                // 注音路徑接不住的標點照字面留下，不再轉全形。Caps Lock 只在
                // 這裡留下字面時套用；注音本身照基礎字元路由。
                let text = if caps && ch.is_ascii_alphabetic() {
                    ch.to_ascii_uppercase()
                } else {
                    ch
                };
                self.push_literal(&text.to_string());
            }
        }
    }

    /// 記下未完成音節的按鍵；同類別的新鍵取代舊鍵。
    ///
    /// 組音器每個類別只留最後一個符號（`ky` 的 `k`、`y` 各自佔一格），舊鍵
    /// 已被覆蓋，不能留在按鍵流裡讓 Backspace 或重播復活。
    pub(super) fn record_zh_pending_key(&mut self, ch: char, caps: bool) {
        let keyboard = self.zh.keyboard();
        let class = keyboard
            .symbol(ch)
            .map(crate::zh::syllable::class_of)
            .filter(|class| {
                matches!(
                    class,
                    crate::zh::syllable::Class::Initial
                        | crate::zh::syllable::Class::Medial
                        | crate::zh::syllable::Class::Final
                )
            });
        if let Some(class) = class {
            let mut keys = String::with_capacity(self.zh_pending_keys.len() + ch.len_utf8());
            let mut caps_out = String::with_capacity(self.zh_pending_caps.len() + 1);
            for (key, cap) in self
                .zh_pending_keys
                .chars()
                .zip(self.zh_pending_caps.chars())
            {
                let same = keyboard
                    .symbol(key)
                    .map(crate::zh::syllable::class_of)
                    .is_some_and(|other| other == class);
                if !same {
                    keys.push(key);
                    caps_out.push(cap);
                }
            }
            keys.push(ch);
            caps_out.push(if caps { '1' } else { '0' });
            self.zh_pending_keys = keys;
            self.zh_pending_caps = caps_out;
            return;
        }
        self.zh_pending_keys.push(ch);
        self.zh_pending_caps.push(if caps { '1' } else { '0' });
    }

    /// Mixed 從空白開始打注音鍵時，這次組字走注音路徑。
    fn mixed_zh_lane_starts(&self, ch: char) -> bool {
        if self.in_ja_lane() || !self.ascii.is_empty() || !self.syllables.is_empty() {
            return false;
        }
        // 按鍵分類與 `ZhEngine::interest()` 共用；這裡只補 lane 前置條件。
        crate::engine::starts_key(self.zh.keyboard(), ch)
    }

    /// 注音路徑中的下一個按鍵是否仍打得成注音。
    ///
    /// 標點、非注音鍵與環境鍵留在注音路徑當字面；字母或數字讓目前未完成的
    /// 音節出現同類別重複（`hel` 的兩個聲母）或剛好是英文詞時，代表使用者
    /// 在打英文，整段交回混打管線。
    fn mixed_zh_lane_continues(&self, ch: char) -> bool {
        if self.in_ja_lane() {
            return false;
        }
        if crate::zh::syllable::class_of(ch) != crate::zh::syllable::Class::None {
            return true;
        }
        let Some(symbol) = self.zh.keyboard().symbol(ch) else {
            // 不是注音鍵的標點一律照字面，交回混打管線。
            return false;
        };
        if crate::zh::syllable::class_of(symbol) == crate::zh::syllable::Class::Tone {
            return true;
        }
        // 標點鍵（`, . / ; -`）只有在延續目前未完成的音節時才是韻母。
        // `-` 是 ㄦ 的注音鍵，不當標點；其他鍵維持原本的字面語意。
        if ch.is_ascii_punctuation() && ch != '-' {
            return !self.zh.pending().is_empty();
        }
        let mut keys = self.zh_pending_keys.clone();
        keys.push(ch);
        if crate::mixed::prototype().has(&keys) {
            return false;
        }
        // 同一類別重打（`j1u` 的第二個介音）在注音狀態機是「取代上一個
        // 同類鍵」，不是英文。只有「介音被再一次介音取代」且整串混有
        // 數字／標點注音鍵時才留在注音 lane；其他同類別重複（`j0w9`、
        // `hello` 的 `he`、純數字）仍照原規則交回混打。長句中途的 `j`
        // 誤鍵才不會把前面中文打成 raw（R11／R14）。
        let keyboard = self.zh.keyboard();
        let new_class = keyboard.symbol(ch).map(crate::zh::syllable::class_of);
        let duplicate_medial = new_class == Some(crate::zh::syllable::Class::Medial)
            && self
                .zh_pending_keys
                .chars()
                .any(|key| keyboard.symbol(key).map(crate::zh::syllable::class_of) == new_class);
        let has_alpha = keys.chars().any(|ch| ch.is_ascii_alphabetic());
        let has_non_alpha = keys.chars().any(|ch| !ch.is_ascii_alphabetic());
        let keep_duplicate_medial = duplicate_medial && has_alpha && has_non_alpha;
        if !keep_duplicate_medial && super::mixed::compose_keys(&keys).is_none() {
            return false;
        }
        // 已經有完成的字、而且正在開新音節時，`,`、`.`、`/` 視為標點，
        // 整段交回混打管線，畫面與 Router 一致（`字.` 而不是 `字ㄡ`）。
        self.syllables.is_empty()
            || !self.zh_pending_keys.is_empty()
            || !matches!(ch, ',' | '.' | '/')
    }

    /// 結束這次的注音路徑，把整段按鍵重播進混打管線。
    pub(super) fn leave_zh_lane_for_mixed(&mut self, ch: char, caps: bool) {
        self.handoff_zh_lane(Some((ch, caps)), false);
    }

    /// 把純注音組字整段交回混打管線，不附加額外按鍵。
    ///
    /// 字面段在重播按鍵流裡的位元組範圍由這個函式自己記進 `literal_spans`，
    /// 避免重建時被混打規劃當成片段之間的停頓吃掉；呼叫端不可能漏記。
    pub(super) fn flush_zh_lane_for_mixed(&mut self) {
        self.handoff_zh_lane(None, true);
    }

    /// 把注音 lane 的按鍵流原樣交回混打管線。
    ///
    /// `extra` 是最後再補的一個鍵；`record_literal` 決定是否把字面在按鍵流
    /// 裡的位元組範圍記進 `literal_spans`。兩條路徑共用同一份重播與清狀態
    /// 流程，新增組字欄位只會被清一次。
    pub(super) fn handoff_zh_lane(&mut self, extra: Option<(char, bool)>, record_literal: bool) {
        // 已完成的音節還原成原本的按鍵，才能讓混打管線重新判斷前後片段；
        // 直接塞入漢字會讓前面的注音片段失去讀音與候選。按鍵照實際輸入
        // 順序（`ij3`），不是正規的 `ji3`。
        let mut keys = self.zh_keys_for_range(0, self.syllables.len());
        keys.push_str(&self.zh_pending_keys);
        let caps = extra.map(|(_, caps)| caps).unwrap_or(false);
        if let Some((ch, _)) = extra {
            keys.push(ch);
        }
        let literal_start = keys.len();
        keys.push_str(&self.literal);
        let literal_end = keys.len();
        keys.push_str(&self.literal_tail);
        self.zh.reset();
        self.zh_lane = false;
        self.zh_space_closed = false;
        self.zh_pending_keys.clear();
        self.zh_pending_caps.clear();
        self.syllables.clear();
        self.zh_syllable_keys.clear();
        self.locks.clear();
        self.composition.clear();
        self.edit = None;
        self.close_candidate_ui_keep_layout();
        if extra.is_some() {
            self.candidates.clear();
        }
        self.segment_manual = None;
        self.last_hypotheses.clear();
        self.pending.clear();
        self.base.clear();
        self.segments.clear();
        self.literal.clear();
        self.literal_anchor = 0;
        self.literal_offset = 0;
        self.literal_tail.clear();
        self.pending_tone = None;
        if record_literal {
            self.ascii.replay(&keys, &self.lexicon);
            self.literal_spans.clear();
            if literal_start < literal_end && literal_end <= self.ascii.typed().len() {
                self.literal_spans
                    .push(LiteralSpan::new(literal_start, literal_end));
            }
        } else {
            self.ascii.replay_caps(&keys, caps, &self.lexicon);
        }
        self.cursor_rune = Self::MIXED_CURSOR_END;
        self.rebuild();
    }

    /// 候選視窗開啟時，選字鍵選取目前頁的第幾項。
    ///
    /// 回傳 `None` 代表這個字元不是選字鍵，交回一般按鍵路徑；`Some(true)`
    /// 代表已選取；`Some(false)` 代表是選字鍵但超出候選數，按鍵已被吃掉，
    /// 狀態不變。
    pub(super) fn select_by_digit(&mut self, ch: char) -> Option<bool> {
        if self.candidates.is_empty()
            || !self.candidate_window
            || (self.in_zh_lane() && !self.zh.pending().is_empty() && self.menu.is_none())
        {
            return None;
        }
        // 只有按過 ↓／↑ 進入選取模式才用數字選字；空白開窗後
        // 直接打數字仍照一般按鍵走，避免吃掉下一個注音或英數。選單開著時
        // 仍然照選單的選字鍵處理。
        if !self.navigating && self.menu.is_none() {
            return None;
        }
        let row = self.selection_index(ch)?;
        // 數字鍵是「目前直排的列號」：先找高亮所在的頁與欄，再換算成
        // 該欄第 `row` 列的絕對索引。四欄時 1–0 只作用在目前這一欄。
        let layout = self.candidate_layout();
        let page_start = self.current_page() * layout.page_size();
        let column = self.highlighted.saturating_sub(page_start) / layout.rows();
        let index = page_start + column * layout.rows() + row;
        match self.choose_candidate_inner(index) {
            Some(_) => Some(true),
            None => Some(false),
        }
    }

    /// 依絕對索引套用候選，回傳套用後的快照；越界或無法套用時回 `None`。
    ///
    /// 只做三件事：找出這個候選的 [`CandidateAction`]、交給對應 lane 套用、
    /// 關窗收尾。候選窗滑鼠點選與外殼的 Select 請求走這條路徑。
    ///
    /// 非鍵入口（滑鼠點選、外殼的 Select 請求）：組字變了，§5 epoch +1。
    /// 數字選字已經走 `press()` 入口，改呼叫不遞增的
    /// [`Session::choose_candidate_inner`]，避免一鍵雙重計數。
    pub fn choose_candidate(&mut self, index: usize) -> Option<Snapshot> {
        self.bump_epoch();
        self.choose_candidate_inner(index)
    }

    /// `choose_candidate()` 的內層；不遞增 epoch，供 `press()` 路徑使用。
    fn choose_candidate_inner(&mut self, index: usize) -> Option<Snapshot> {
        let action = self.candidate_action(index)?;
        if !self.apply(&action) {
            return None;
        }
        Some(self.finish_choice())
    }

    /// 找出候選的套用動作；所有 lane 的差異都收在這一份資料裡。
    ///
    /// 優先序與原本的 `choose_candidate` 相同：選單、逐字元候選窗、日文
    /// 片段或顯示字元 target，最後才是直接插入。
    fn candidate_action(&self, index: usize) -> Option<CandidateAction> {
        if index >= self.candidates.len() {
            return None;
        }
        let insert = self.candidates[index].surface.clone();
        if self.menu.is_some() {
            return Some(CandidateAction {
                kind: ApplyKind::Menu,
                index,
                insert,
                ..CandidateAction::default()
            });
        }
        if self.candidate_window {
            // 逐字元候選窗有自己的套用動作（拆回原始輸入、換假名等）。
            // 動作直接帶著 target 的 span 與 keys，套用端不讀目前 lane。
            if let Some(Some(mut action)) = self.mixed_choices.get(index).cloned() {
                action.index = index;
                if let Some(target) = &self.mixed_target {
                    if action.typed_span.is_none() {
                        action.typed_span = Some(target.typed);
                    }
                    if action.rune_span.is_none() {
                        action.rune_span = Some((target.rune_start, target.rune_len));
                    }
                    if action.target.is_none() {
                        action.target = Some(target.clone());
                    }
                }
                action.kind = self.apply_kind_for(&action);
                action.learn = action.syllable_edit.is_some()
                    || action.target.as_ref().is_some_and(|target| {
                        target.ja
                            || (target.rune_len > 1 && target.reading.is_none() && !target.zhuyin)
                    });
                return Some(action);
            }
        }
        // 游標移到中間或調過詞長時，選字只鎖定這一段，不送出整段組字。
        if let Some(edit) = self.edit {
            return Some(self.edit_window_action(index, edit));
        }
        // 外殼直接開的英文補全窗沒有字元 target：它是獨立的英文 run
        // 補全動作，只作用在整段待定英文，不冒充一般候選。
        if !self.in_zh_lane() && !self.in_ja_lane() && !self.ascii.pending().is_empty() {
            let typed = self.ascii.typed().to_string();
            let raw = self.ascii.pending().to_string();
            let start = typed.len().saturating_sub(raw.len());
            let rune_start = self
                .composed_text()
                .chars()
                .count()
                .saturating_sub(raw.chars().count());
            return Some(CandidateAction {
                kind: ApplyKind::Run,
                index,
                insert,
                typed_span: Some((start, typed.len())),
                target: Some(MixedTarget {
                    typed: (start, typed.len()),
                    raw: raw.clone(),
                    raw_toneless: raw.clone(),
                    tone_key: None,
                    rune_start,
                    rune_len: raw.chars().count(),
                    syllable: None,
                    reading: None,
                    ja: false,
                    zhuyin: false,
                }),
                cursor: ChoiceCursor::AfterInsert,
                learn: true,
                ..CandidateAction::default()
            });
        }
        // 選取模式中的候選窗項目沒有字元 target 時，選字不能變成 commit。
        // 程式直接 `select()` 高亮、還沒進選取模式的路徑仍保留原本的
        // Enter 插入行為。
        if self.candidate_window && self.navigating {
            return None;
        }
        // 沒有字元 target 的清單（例如外殼直接開窗）只做整段插入。
        Some(CandidateAction {
            kind: ApplyKind::Insert,
            index,
            insert,
            cursor: ChoiceCursor::AfterInsert,
            learn: true,
            // 2.7：清單已帶逐項 range 時直接沿用同一份範圍；其他清單（外殼
            // 直接開窗、混打尾端）才由讀音反推。
            unit_span: match &self.candidate_spans {
                Some(spans) => spans.get(index).copied().flatten(),
                None => self.insert_unit_span(index),
            },
            ..CandidateAction::default()
        })
    }

    /// 片段編輯動作；`edit` 由呼叫端明確指定，範圍不從 lane 推導。
    fn edit_window_action(&self, index: usize, edit: EditWindow) -> CandidateAction {
        let start = edit.start.min(self.syllables.len());
        let end = start.saturating_add(edit.len).min(self.syllables.len());
        let rune_start: usize = self.syllables[..start]
            .iter()
            .map(|syllable| self.decode_syllable(syllable).chars().count())
            .sum();
        let rune_len: usize = self.syllables[start..end]
            .iter()
            .map(|syllable| self.decode_syllable(syllable).chars().count())
            .sum();
        CandidateAction {
            kind: ApplyKind::Edit,
            index,
            rune_span: Some((rune_start, rune_len)),
            insert: self.candidates[index].surface.clone(),
            syllable_edit: Some(edit),
            learn: true,
            ..CandidateAction::default()
        }
    }

    /// 由建立動作當下的狀態決定 [`ApplyKind`]；`apply()` 不再重推。
    ///
    /// 這裡是唯一讀 `live`／`literal_tail`／lane 來分類的地方。分類只在
    /// 動作建立時做一次，之後套用端只看 `kind`。
    fn apply_kind_for(&self, action: &CandidateAction) -> ApplyKind {
        if action.syllable_edit.is_some() {
            return ApplyKind::Edit;
        }
        let Some(target) = action.target.as_ref() else {
            return ApplyKind::Insert;
        };
        // 字面尾巴上的羅馬字音節（k、y、o 三個 unit）：target 不在解碼器
        // 按鍵流裡，只能換 `literal_tail` 上那幾個字元。
        if target.reading.is_none()
            && !target.ja
            && !target.zhuyin
            && target.rune_len > 1
            && target.raw.chars().all(|ch| ch.is_ascii_alphabetic())
            && target.typed == (0, 0)
            && !self.literal_tail.is_empty()
        {
            return ApplyKind::LiteralToken;
        }
        // 日文 lane 的字面 unit：romaji 已清空，或 live 關閉沒有控制器
        // 可以套用片段時，直接換顯示範圍。
        if self.in_ja_lane()
            && self.ascii.typed().is_empty()
            && target.reading.is_none()
            && !target.ja
            && !target.zhuyin
        {
            return ApplyKind::JaLiteralUnit;
        }
        // live 關閉時沒有控制器可以修 unit，只能直接改顯示範圍。
        if target.ja && self.in_ja_lane() && self.live.is_none() {
            return ApplyKind::JaLiteralUnit;
        }
        if target.ja {
            return if self.live.is_some() {
                ApplyKind::JaUnitFix
            } else {
                ApplyKind::UnitReplace
            };
        }
        if self.in_zh_lane() {
            ApplyKind::UnitReplace
        } else {
            ApplyKind::TypedReplace
        }
    }

    /// 執行一個候選動作；回傳是否真的套用成功。
    ///
    /// 這是唯一的套用入口：動作建立時已由 [`Self::apply_kind_for`] 決定
    /// `kind`，這裡只依 `kind` 分派，不再讀 `live`／`literal_tail`／
    /// `in_ja_lane()` 重推一次。
    pub(super) fn apply(&mut self, action: &CandidateAction) -> bool {
        match action.kind {
            ApplyKind::Menu => self.apply_commit_action(action),
            ApplyKind::Edit => self.apply_edit_action(action),
            ApplyKind::Insert => self.apply_insert(action),
            ApplyKind::LiteralToken => self.apply_literal_token(action),
            ApplyKind::JaLiteralUnit => self.apply_ja_literal_unit(action),
            ApplyKind::JaUnitFix => self.apply_ja_unit_fix(action),
            ApplyKind::UnitReplace => self.apply_units_action(action),
            ApplyKind::Run | ApplyKind::TypedReplace => self.apply_typed_action(action),
        }
    }

    /// 選單候選：插入字面並一次送出。
    fn apply_commit_action(&mut self, action: &CandidateAction) -> bool {
        self.remember_text(&action.insert);
        let text = self.compose_literal(&action.insert);
        self.pending_commit = Some(self.finalize(text));
        self.clear_composition();
        true
    }

    /// `commit()` 沒有待提交文字時，選單仍是一次插入：套用高亮項目並回傳結果。
    ///
    /// 選單不進組字區，所以 [`Session::display_text`] 維持原本的組字；真正
    /// 確認送出時才走同一個 [`CandidateAction`] 套用路徑。
    pub(super) fn commit_menu_choice(&mut self) -> Option<String> {
        self.menu?;
        let action = self.candidate_action(self.highlighted)?;
        if !self.apply(&action) {
            return None;
        }
        self.pending_commit.take()
    }

    /// 片段編輯：只換 action 指定的那段音節，整段組字留著。
    fn apply_edit_action(&mut self, action: &CandidateAction) -> bool {
        let Some(edit) = action.syllable_edit else {
            return false;
        };
        let candidate = self.candidates.get(action.index).cloned();
        let from_target = action.target.is_some();
        self.edit = Some(edit);
        if from_target {
            self.mixed_target = None;
            self.mixed_choices.clear();
        }
        let applied = self.select_window_candidate(action.index);
        self.edit = None;
        if !applied {
            return false;
        }
        if from_target {
            // 由 ↓ 開的單字元 target：選完關窗，組字留著。
            self.close_candidate_window();
            // 保留高亮：選字流程稍後自行決定 highlighted。
            self.candidate_expanded = false;
            self.keep_candidates = false;
        }
        self.set_zh_cell((edit.start + 1).min(self.syllables.len()));
        if action.learn {
            if let Some(candidate) = candidate {
                self.learn_window_candidate(edit, &candidate);
            }
        }
        true
    }

    /// 日文 lane 的字面 unit 套用：直接換顯示範圍，不重播整段按鍵。
    ///
    /// `わtaし` 的 `ta` 選 `た` 只改這兩個 rune；右側的 `し` 與左側的
    /// `わ` 保持原樣。`romaji` 已清空時沒有按鍵流可重播，只能改顯示。
    fn apply_ja_literal_unit(&mut self, action: &CandidateAction) -> bool {
        let Some(target) = action.target.clone() else {
            return false;
        };
        let target = &target;
        // 先依舊畫面取得要換的 unit 範圍，再改顯示字串；插入後字數可能
        // 變少（`ta` → `た`），不能拿新座標重算。
        self.sync_units();
        let start = self.unit_index_at_rune(target.rune_start);
        let end = self.unit_index_at_rune(target.rune_start.saturating_add(target.rune_len));
        let mut units = self.units.clone();
        let base = self.composed_text();
        let mut insert = action.insert.clone();
        insert.push_str(&action.leftover);
        let next = replace_runes(&base, target.rune_start, target.rune_len, &insert);
        self.base = next;
        self.pending.clear();
        self.literal.clear();
        self.literal_anchor = 0;
        self.literal_offset = 0;
        self.literal_tail.clear();
        if start < end && end <= units.len() {
            let meta = if insert.chars().any(is_han) {
                DisplayUnitMeta::Han
            } else if insert.is_ascii() {
                DisplayUnitMeta::Literal
            } else {
                DisplayUnitMeta::Kana
            };
            // 字面照最小單位拆：`ta` 是 t／a 兩個 unit；かな與漢字維持
            // 一個已解讀的 unit。
            let replacement: Vec<DisplayUnit> =
                if insert.is_ascii() && insert.chars().count() == target.raw.chars().count() {
                    insert
                        .chars()
                        .zip(target.raw.chars())
                        .map(|(ch, key)| DisplayUnit {
                            surface: ch.to_string(),
                            keys: key.to_string(),
                            reading: None,
                            lang: Lang::Ja,
                            owner: crate::composition::Owner::User,
                            meta,
                        })
                        .collect()
                } else if insert.chars().all(crate::session::units::is_kana_surface) {
                    // かな候選（`わたし`）照正常單位切：わ／た／し 各自可停
                    // 游標、各自帶 keys。整串當一個 unit 會讓中間插入與
                    // `わたs|hi` 的 target 對不到。
                    let normalized = crate::ja::live::KanaTransform::Hiragana.apply(&insert);
                    let decoded = crate::session::composition_model::decode_run(&target.raw)
                        .filter(|(_, pending)| pending.is_empty())
                        .map(|(units, _)| units)
                        .filter(|units| {
                            units
                                .iter()
                                .map(|unit| unit.surface.as_str())
                                .collect::<String>()
                                == normalized
                        });
                    if let Some(units) = decoded {
                        let mut chars = insert.chars();
                        units
                            .iter()
                            .map(|unit| {
                                let width = unit.surface.chars().count();
                                let surface: String = chars.by_ref().take(width).collect();
                                DisplayUnit {
                                    surface,
                                    keys: unit.keys.clone(),
                                    reading: Some(unit.surface.clone()),
                                    lang: Lang::Ja,
                                    owner: crate::composition::Owner::User,
                                    meta: DisplayUnitMeta::Kana,
                                }
                            })
                            .collect()
                    } else {
                        vec![DisplayUnit {
                            surface: insert.clone(),
                            keys: target.raw.clone(),
                            reading: target.reading.clone(),
                            lang: Lang::Ja,
                            owner: crate::composition::Owner::User,
                            meta,
                        }]
                    }
                } else {
                    vec![DisplayUnit {
                        surface: insert.clone(),
                        keys: target.raw.clone(),
                        reading: target.reading.clone(),
                        lang: Lang::Ja,
                        owner: crate::composition::Owner::User,
                        meta,
                    }]
                };
            units.splice(start..end, replacement);
            self.override_units(units);
        }
        self.mixed_target = None;
        self.mixed_choices.clear();
        self.candidates.clear();
        self.close_candidate_ui();
        let cursor = target.rune_start + insert.chars().count();
        let cursor = cursor.min(self.rune_count());
        self.set_mixed_rune(cursor);
        // 重建後仍要把游標放回插入 span 的結尾，不能讓它回到整段尾端。
        self.pending_choice_cursor = Some(cursor);
        self.ja_manual_display = true;
        true
    }

    /// 一般插入：字面接到組字結果後送出整段。
    fn apply_insert(&mut self, action: &CandidateAction) -> bool {
        self.remember_text(&action.insert);
        if action.learn {
            self.learn_candidate(action.index);
        }
        // 直接選字只送出候選涵蓋的 unit；其他已完成的組字留在畫面上
        // （§7.3 Select 步驟 4）。沒有 range 或無法局部移除時，維持原本
        // 的整段插入。
        if let Some((start, end)) = action.unit_span {
            let text = self.finalize(action.insert.clone());
            if self.commit_unit_range(start, end) {
                self.pending_commit = Some(text);
                self.pending_commit_keeps_composition = true;
                return true;
            }
        }
        let text = self.insert_literal(&action.insert);
        self.pending_commit = Some(self.finalize(text));
        self.clear_composition();
        true
    }

    /// 直接送出時，候選涵蓋的 unit 範圍；`None` 表示整段組字。
    ///
    /// 清單沒有帶 target 時（外殼直接選字、空白開窗後選字），用候選讀音
    /// 對回組字尾端的 unit 讀音：候選涵蓋幾個音節，就只送出那幾個 unit。
    /// 讀音對不上或中間有無讀音的 unit 時回 `None`，維持原本整段送出。
    fn insert_unit_span(&self, index: usize) -> Option<(usize, usize)> {
        let want: String = self
            .candidates
            .get(index)?
            .reading
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect();
        if want.is_empty() {
            return None;
        }
        let mut acc = String::new();
        for start in (0..self.units.len()).rev() {
            let reading = self.units[start].reading.as_deref()?;
            let piece: String = reading.chars().filter(|ch| !ch.is_whitespace()).collect();
            acc.insert_str(0, &piece);
            if acc == want {
                // 整個組字都涵蓋時走原本的整段送出。
                return (start > 0).then_some((start, self.units.len()));
            }
            if !want.ends_with(acc.as_str()) {
                return None;
            }
        }
        None
    }

    /// 把 `start..end` 這段 unit 從組字移除，其他 unit 原樣保留。
    ///
    /// 注音 lane 直接移除對應音節（unit 與音節一一對應），混打 lane 把這段
    /// 按鍵從 `AsciiInput` 的按鍵流移除後重播；剩下的 unit 都用快照釘住，
    /// 字面與 keys 不會被重解（I-2、I-3）。其他 lane／無法對應的 range 回
    /// `false`，由呼叫端維持整段送出。
    fn commit_unit_range(&mut self, start: usize, end: usize) -> bool {
        self.sync_units();
        if start >= end || end > self.units.len() {
            return false;
        }
        // 範圍內的 User unit 不可改；留給呼叫端的整段路徑處理。
        if self.units[start..end]
            .iter()
            .any(|unit| unit.owner == crate::composition::Owner::User)
        {
            return false;
        }
        if self.menu.is_some() {
            return false;
        }
        if self.in_zh_lane() {
            return self.commit_zh_unit_range(start, end);
        }
        if start == 0 || end != self.units.len() || self.in_ja_lane() {
            return false;
        }
        let removed: String = self.units[start..end]
            .iter()
            .map(|unit| unit.keys.as_str())
            .collect();
        if removed.is_empty() {
            return false;
        }
        let typed = self.ascii.typed().to_string();
        let Some(rest) = typed.strip_suffix(removed.as_str()) else {
            return false;
        };
        let rest = rest.to_string();
        let remaining: Vec<DisplayUnit> = self.units[..start].to_vec();
        let literal_spans = self.mixed_literal_spans_after(rest.len(), typed.len());
        self.ascii.replay(&rest, &self.lexicon);
        self.literal_spans = literal_spans;
        self.rebuild();
        // 剩下的 unit 是畫面唯一真相：重播若把前段解成別的詞，仍以原本的
        // 字面與 keys 為準（I-2、I-3）。
        let joined: String = remaining.iter().map(|unit| unit.surface.as_str()).collect();
        if joined == self.composed_text() {
            self.override_units(remaining);
            self.sync_units();
        }
        true
    }

    /// 注音 lane 的局部送出：移除 `start..end` 這段音節，其餘音節留在
    /// preedit，游標停在移除位置。
    ///
    /// 注音 lane 的 unit 由 `split_zh_units` 一個音節一個 unit 產生，所以
    /// `start..end` 同時是音節索引範圍；對不上時回 `false`，不猜。
    fn commit_zh_unit_range(&mut self, start: usize, end: usize) -> bool {
        let syllables = self.syllables.len();
        if syllables == 0 || end > syllables || self.units.len() != syllables {
            return false;
        }
        let remaining: Vec<DisplayUnit> = self
            .units
            .iter()
            .enumerate()
            .filter(|(index, _)| *index < start || *index >= end)
            .map(|(_, unit)| unit.clone())
            .collect();
        let cursor = self.zh_rune_at_cell(start);
        for _ in start..end {
            self.syllables.remove(start);
            if start < self.zh_syllable_keys.len() {
                self.zh_syllable_keys.remove(start);
            }
        }
        self.shift_locks(start, -((end - start) as isize));
        self.edit = None;
        self.keep_candidates = false;
        self.clear_candidate_highlight();
        self.cursor_rune = cursor.min(self.base_rune_count());
        self.rebuild();
        // 剩下的音節是畫面唯一真相；重解若換詞，仍以原本字面與 keys 為準。
        let joined: String = remaining.iter().map(|unit| unit.surface.as_str()).collect();
        if joined == self.composed_text() {
            self.override_units(remaining);
            self.sync_units();
        }
        true
    }

    /// 關閉混合候選窗，保留組字。
    fn close_mixed_choice_window(&mut self) {
        self.close_candidate_window();
        self.clear_candidate_highlight();
        self.cursor_rune = Self::MIXED_CURSOR_END;
    }

    /// 日文 live 控制器的 unit 修正；控制器沒有結果時退回顯示字元替換。
    ///
    /// `ライブ変換が無い、または固定結果が選んだ字を表示していない` 場合は
    /// unit の keys からそのまま差し替える。ここで止めると候補を選んでも
    /// 何も起きず、Enter が元のかなを送出してしまう（R25）。
    fn apply_ja_unit_fix(&mut self, action: &CandidateAction) -> bool {
        let fixed = self.apply_unit_fix(action);
        if fixed && self.composed_text().contains(&action.insert) {
            // 選過的 unit 標成 User：游標移動或下一次重建不得重推。
            self.sync_units();
            let index = self.unit_index_at_rune(action.target.as_ref().map_or(0, |t| t.rune_start));
            let mut units = self.units.clone();
            if let Some(unit) = units.get_mut(index) {
                unit.owner = crate::composition::Owner::User;
                self.override_units(units);
            }
            true
        } else {
            self.apply_units_action(action)
        }
    }

    /// 把字面尾巴上的羅馬字音節換成候選字面，並把 provenance 固定成一個
    /// unit；keys 保留原本的羅馬字。
    fn apply_literal_token(&mut self, action: &CandidateAction) -> bool {
        let Some(target) = action.target.clone() else {
            return false;
        };
        let tail = self.literal_tail.chars().count();
        let base = self.rune_count().saturating_sub(tail);
        if target.rune_start < base {
            return false;
        }
        let start = target.rune_start - base;
        let end = start + target.rune_len;
        let mut chars: Vec<char> = self.literal_tail.chars().collect();
        if end > chars.len() {
            return false;
        }
        chars.splice(start..end, action.insert.chars());
        if !action.leftover.is_empty() {
            let at = (start + action.insert.chars().count()).min(chars.len());
            chars.splice(at..at, action.leftover.chars());
        }
        self.literal_tail = chars.into_iter().collect();
        self.close_candidate_ui();
        self.mixed_target = None;
        self.mixed_choices.clear();
        self.candidates.clear();
        self.sync_units();
        let start_unit = self.unit_index_at_rune(target.rune_start);
        let end_unit = self.unit_index_at_rune(target.rune_start + target.rune_len);
        let meta = if action.insert.chars().any(is_han) {
            DisplayUnitMeta::Han
        } else {
            DisplayUnitMeta::Kana
        };
        let mut units = self.units.clone();
        if start_unit < end_unit && end_unit <= units.len() {
            units.splice(
                start_unit..end_unit,
                [DisplayUnit {
                    surface: action.insert.clone(),
                    keys: target.raw.clone(),
                    reading: None,
                    lang: Lang::Ja,
                    owner: crate::composition::Owner::User,
                    meta,
                }],
            );
            self.override_units(units);
        }
        self.sync_units();
        let cursor = target.rune_start + action.insert.chars().count();
        let cursor = cursor.min(self.rune_count());
        self.set_mixed_rune(cursor);
        self.pending_choice_cursor = Some(cursor);
        true
    }

    /// 選字完成後與 `press` 相同的收尾：關掉候選窗並重建顯示。
    pub(super) fn finish_choice(&mut self) -> Snapshot {
        self.close_candidate_ui();
        self.mixed_target = None;
        self.mixed_choices.clear();
        self.rebuild();
        if let Some(cursor) = self.pending_choice_cursor.take() {
            let end = self.rune_count();
            self.set_mixed_rune(cursor.min(end));
        }
        self.snapshot()
    }

    /// 把候選套用到游標所在的片段，其他片段保持原樣。
    ///
    /// 以片段鎖定讓解碼器固定這一段；`keepCandidates` 讓候選窗留著，直到
    /// Esc 或游標離開這個片段。回傳是否真的換了字。
    pub(super) fn select_window_candidate(&mut self, index: usize) -> bool {
        let Some(edit) = self.edit else {
            return false;
        };
        let Some(candidate) = self.candidates.get(index).cloned() else {
            return false;
        };
        if edit.len == 0 || edit.start.saturating_add(edit.len) > self.syllables.len() {
            return false;
        }
        self.mark_zh_user_syllables(edit.start, edit.len, &candidate.surface);
        self.segment_manual = None;
        self.rebuild();
        self.clear_candidate_highlight();
        self.candidate_window = true;
        self.navigating = true;
        self.keep_candidates = true;
        true
    }

    /// 片段候選成功套用後的學習；與「套用」分開，呼叫端只在成功後執行一次。
    pub(super) fn learn_window_candidate(&mut self, edit: EditWindow, candidate: &Candidate) {
        if self.suppress_learn {
            log::debug!("重播：跳過片段候選學習");
            return;
        }
        let readings = self.zh_readings(&self.syllables[edit.start..edit.start + edit.len]);
        let reading = readings.join(" ");
        if self.config.learning
            && !self.private
            && !crate::learn_guard::is_sensitive(&candidate.surface)
            && candidate
                .surface
                .chars()
                .next()
                .is_some_and(crate::zh::han::is_han)
        {
            self.personal.begin_rollback(now_millis());
            self.personal
                .note_manual(&candidate.surface, &reading, edit.len);
        } else if self.config.learning && crate::learn_guard::is_sensitive(&candidate.surface) {
            log::debug!("學習守門：片段候選像敏感資料，跳過寫入");
        }
    }

    /// 關閉逐字変換快取前，把目前顯示固定成 units。
    ///
    /// `live` 只負責把讀音轉成結果；結果一旦顯示過，就必須留在 units 裡。
    /// 少了這一步，下一次重建會從原始讀音重解，選過的字會被統計轉換蓋掉
    /// （`わたし` + `kana` 變成 `は確かな`）。
    pub(super) fn freeze_live_display(&mut self) {
        self.sync_units();
        if self.units.is_empty() {
            return;
        }
        let mut units = self.units.clone();
        let mut pinned = false;
        for unit in &mut units {
            if unit.lang == Lang::Ja && unit.meta != DisplayUnitMeta::Literal {
                unit.owner = crate::composition::Owner::User;
                pinned = true;
            }
        }
        if pinned {
            self.override_units(units);
        }
    }

    /// 依控制器目前的結果重畫日文組字字串與片段，不動游標以外的狀態。
    pub(super) fn refresh_ja_live(&mut self) {
        let Some(result) = self.live.as_ref().and_then(|live| live.draft().cloned()) else {
            return;
        };
        // 片段變換後舊候選已不對應目前詞面；清掉才不會用舊候選蓋住組字區。
        self.candidates.clear();
        self.clear_candidate_highlight();
        let units = self.romaji.units().to_vec();
        let mut base = String::new();
        let mut segments = Vec::new();
        for clause in &result.clauses {
            let start = base.len();
            base.push_str(&clause.surface);
            segments.push(Segment::new(start, base.len(), Lang::Ja, Script::Kana));
        }
        let covered: usize = result
            .clauses
            .iter()
            .map(|clause| clause.reading.chars().count())
            .sum();
        if covered < units.len() {
            let start = base.len();
            base.extend(units[covered..].iter().map(Unit::as_str));
            segments.push(Segment::new(start, base.len(), Lang::Ja, Script::Kana));
        }
        self.base = base;
        self.segments = segments;
        let byte = self.ja_byte().min(self.base.len());
        self.set_ja_byte(byte);
        self.sync_composition_ja();
    }

    /// 下鍵：第一次開候選窗並進入選取模式，之後往下換一項。
    pub(super) fn down(&mut self) {
        // 模型接手後，游標前是未完成的字面前綴時沒有有意義的候選；
        // 直接略過，讓下一個按鍵繼續接在前綴後面。
        if self.ja_model_active()
            && self.ja_units.cursor > 0
            && self
                .ja_units
                .units
                .get(self.ja_units.cursor - 1)
                .is_some_and(|unit| {
                    unit.meta == crate::session::composition_model::UnitMeta::Literal
                })
        {
            return;
        }
        // 選單開著時上下鍵只在目前分頁內移動，不重建候選或動組字游標。
        if self.menu.is_some() {
            self.navigating = true;
            if !self.candidates.is_empty() {
                self.move_row(1);
            }
            return;
        }
        // 三個 lane 共用同一個入口：target 只由 `compute_units()` 的顯示
        // 字元決定，語言只負責挑解碼器。未完成的注音、文節、音節與整段都
        // 不參與範圍；游標在哪個符號就只對那個符號。
        // 未完成的注音仍要用游標所在的注音符号當 target；即使候選清單
        // 先前已由 rebuild 列著，也在這裡換成 DisplayUnit target。其他
        // 已開的清單（英文補全、前導變體、UI select）直接移動反白。
        let pending_zh = !self.zh_pending_keys.is_empty() || !self.zh.pending().is_empty();
        // 候選窗開著而且已經有 target 時，↓ 只移動高亮；每次重開清單會把
        // 高亮歸零，看起來就像「↓ 沒反應」（R17）。只有窗還沒開，或窗是
        // 空白等其他路徑開的、沒有逐字元 target 時才重新建立 target。
        if !self.candidate_window || (pending_zh && self.mixed_target.is_none()) {
            if self.open_mixed_cursor_candidates() {
                return;
            }
            if !self.candidate_window {
                return;
            }
        }
        self.navigating = true;
        self.move_row(1);
    }

    /// 上鍵：候選窗開著時往上換一項並進入選取模式；還沒開窗時先走和 ↓
    /// 相同的開窗路徑，清單才有目前值、原始輸入與平行套用動作。
    pub(super) fn up(&mut self) {
        if self.menu.is_some() {
            self.navigating = true;
            if !self.candidates.is_empty() {
                self.move_row(-1);
            }
            return;
        }
        if !self.candidate_window {
            // 不准只設 `candidate_window = true` 就開一個沒有動作的窗：
            // 和 ↓ 共用同一個 lane open hook，清單與套用動作一起產生。
            if self.open_mixed_cursor_candidates() {
                // 第一次 ↑ 只開窗，停在第一項；再按才往上移動。
                return;
            }
            if !self.candidate_window {
                return;
            }
        }
        if self.candidates.is_empty() {
            return;
        }
        self.navigating = true;
        self.move_row(-1);
    }

    /// 移動組字游標到指定音節格；回傳是否真的移動。
    ///
    /// 音節打到一半（暫存注音非空）時不動游標，對照上游 `moveTo`。游標移到
    /// 中間時，候選清單改成游標所在片段的候選；回到結尾就恢復整段候選。
    pub(super) fn move_cursor_to(&mut self, pos: usize) -> bool {
        if !self.zh.pending().is_empty() {
            return false;
        }
        let pos = pos.min(self.syllables.len());
        let before = self.zh_cell();
        self.set_zh_cell(pos);
        if pos == before {
            return false;
        }
        self.clear_candidate_highlight();
        // 只退出選取並撤銷保留；候選窗狀態不在這裡關。
        self.navigating = false;
        self.keep_candidates = false;
        self.edit = if pos < self.syllables.len() {
            self.cell_segment(pos)
                .map(|(start, len)| EditWindow { start, len })
        } else {
            None
        };
        // 移動游標不順便開候選窗；候選窗只由 ↓／↑ 開啟。游標移到某個
        // 片段時先記下可調整的片段範圍，供 Shift＋←／→ 與片段選字使用。
        if !self.candidate_window {
            self.edit = None;
        }
        // 游標移動只讓未開窗清單失效；下一次需要時才重新修剪，不解碼。
        self.cand_dirty = true;
        true
    }

    /// 調整游標所在片段的讀音長度，重新解碼。
    ///
    /// `delta = +1` 加長（Shift＋→），`delta = -1` 縮短（Shift＋←）。長度界在
    /// 一個音節到剩餘音節數之間；沒有片段時不動作。
    pub(super) fn resize_segment(&mut self, delta: isize) {
        if !self.in_zh_lane() || !self.zh.pending().is_empty() || self.syllables.is_empty() {
            return;
        }
        let Some((anchor, len)) = self
            .edit
            .map(|edit| (edit.start, edit.len))
            .or_else(|| self.cell_segment(self.zh_cell()))
        else {
            return;
        };
        let max = self.syllables.len().saturating_sub(anchor).max(1);
        let target = (len as isize + delta).clamp(1, max as isize) as usize;
        if target == len && self.edit.is_some() {
            return;
        }
        self.edit = Some(EditWindow {
            start: anchor,
            len: target,
        });
        if self.zh_cell() < anchor || self.zh_cell() >= anchor + target {
            self.set_zh_cell(anchor);
        }
        self.candidate_window = true;
        // 以顯示模式重開：退出選取、撤銷保留、清高亮。
        self.clear_candidate_highlight();
        self.navigating = false;
        self.keep_candidates = false;
    }

    /// 快照的補全尾綴：注音用路徑補全，混打用英文前綴補全。
    pub(super) fn snapshot_suggestion(&self) -> Option<String> {
        if !self.literal_tail.is_empty() {
            return None;
        }
        if self.menu.is_some() || self.candidate_window || self.accepted_completion.is_some() {
            return None;
        }
        if !self.in_zh_lane() && !self.in_ja_lane() {
            if let Some(text) = self.ascii.suggestion() {
                let rest = text.strip_prefix(self.ascii.pending()).unwrap_or(&text);
                return (!rest.is_empty()).then(|| rest.to_string());
            }
        }
        let text = self.suggestion.as_ref()?;
        let rest = text.strip_prefix(self.base.as_str()).unwrap_or(text);
        (!rest.is_empty()).then(|| rest.to_string())
    }

    /// 高亮候選的顯示原因；只標個人詞彙、關聯與常用詞，不影響排序。
    ///
    /// 對照上游 `candidateLabels`：個人標示看使用者詞彙與使用證據，關聯標示
    /// 看已送出左文最後一個詞的 bigram 提升，常用標示看系統 unigram 機率。
    /// 每列只給一個標示，優先序是個人、關聯、常用。
    pub(super) fn highlighted_label(&self) -> Option<&'static str> {
        if !self.in_zh_lane() || self.menu.is_some() {
            return None;
        }
        let candidate = self.candidates.get(self.highlighted)?;
        if candidate.source == CandidateSource::Literal {
            return None;
        }
        if self.personal.is_vocab(&candidate.surface) {
            return Some("personal");
        }
        if let Some(reading) = candidate.reading.split_whitespace().next() {
            if self.personal.is_picked(reading, &candidate.surface) {
                return Some("personal");
            }
        }
        let lm = self.zh_lm.as_ref()?;
        let word = candidate.surface.as_str();
        let base = lm.uni(word);
        if let Some(left) = self.committed_context_word() {
            let context =
                self.ctx.bigram_mu * lm.bi(left, word) + (1.0 - self.ctx.bigram_mu) * base;
            if base > 0.0 && context >= RELATED_LABEL_LIFT * base {
                return Some("related");
            }
        }
        (base >= COMMON_LABEL_PROBABILITY).then_some("common")
    }

    /// 已送出左文尾巴的連續漢字（最多四個字）；當作鄰詞機率的左文。
    fn committed_context_word(&self) -> Option<&str> {
        let start = self
            .committed
            .char_indices()
            .rev()
            .take_while(|(_, ch)| is_han(*ch))
            .take(4)
            .last()
            .map(|(index, _)| index)?;
        Some(&self.committed[start..])
    }

    /// Enter：候選窗有動作就先套用並保留組字，否則走 lane 的送出流程。
    ///
    /// 兩段式、選單一次送出與前導變體例外都由 [`CandidateAction`] 決定，
    /// 不再為每個 lane 各寫一份。
    pub(super) fn finish_composition(&mut self) {
        self.prepare_ja_conversion();
        if let Some(action) = self.enter_action() {
            // 唯一的兩段式判斷點：高亮就是組字現值時，第一次 Enter 只關窗、
            // 保留組字；反引號前導變體由 action 的 `skip_when_current_literal`
            // 決定，直接送出整段。其他動作一律交給同一個 `apply()`。
            if action.kind.replaces_target() && self.highlighted_choice_is_current_literal() {
                if action.skip_when_current_literal {
                    self.stage_final_lane();
                } else {
                    self.close_mixed_choice_window();
                }
                return;
            }
            if self.apply(&action) {
                self.finish_choice();
                return;
            }
        }
        self.stage_final_lane();
    }

    /// 沒有要先套用的候選時，把整段組字收成待提交字串。
    ///
    /// 這裡只產生字串，不碰 pending、grace 或組字狀態。
    fn finalize_lane(&mut self) -> String {
        if !self.in_zh_lane() && !self.in_ja_lane() {
            self.ascii.flush();
            self.trim_mixed_candidate_space();
        }
        self.remember_selection();
        self.learn_composition();
        self.finalize(self.commit_text())
    }

    /// 把 `finalize_lane()` 的結果排進待提交區，並關閉這次組字。
    ///
    /// grace 必須在清狀態前算，日文轉換成漢字時才不會漏掉；`commit()` 只
    /// 負責取走 pending 並送出。
    fn stage_final_lane(&mut self) {
        let text = self.finalize_lane();
        let ja = self.grace_for_commit(&text);
        self.pending_commit = Some(text);
        self.clear_composition();
        self.ja_lane_grace = ja;
    }

    /// 這次 Enter 要套用的候選動作；沒有候選窗時回 `None`。
    ///
    /// 「高亮即現值只關窗」的兩段式判斷留在 [`Self::finish_composition`]，
    /// 這是唯一判斷點；這裡不提前把 action 變成 `None`。
    fn enter_action(&self) -> Option<CandidateAction> {
        if !self.candidate_window || self.candidates.is_empty() {
            return None;
        }
        self.candidate_action(self.highlighted)
    }

    /// 日文邊界：把 pending 的單獨 `n` 變成「ん」再交給 live／sentence。
    ///
    /// `RomajiInput::flush()` 只處理停在 pending 的單獨 `n`；其他未完成前綴
    /// 保持原狀。flush 後必須重新送進 live，或重建 sentence 的轉換，否則
    /// 新的 unit 只留在 romaji 裡，畫面與 commit 還是舊結果。
    pub(super) fn flush_ja_pending(&mut self) -> bool {
        if !self.in_ja_lane() {
            return false;
        }
        if self.romaji.flush().is_empty() {
            return false;
        }
        self.pending = self.romaji.pending().to_string();
        // 走一般重建路徑，釘住的片段與候選所有權才會保留；直接呼叫
        // `rebuild_ja()` 會把釘住的字面重解成原始按鍵。
        self.rebuild();
        true
    }

    /// 延遲整句模式：還在假名就同步轉換一次再提交，不默默送出假名。
    fn prepare_ja_conversion(&mut self) {
        if !self.in_ja_lane() {
            return;
        }
        // 候選窗正在選字時不重新推斷：推斷會重建 target 與候選，把使用者
        // 已高亮／選過的字蓋回原本的かな（R25）。
        if self.candidate_window && self.navigating {
            return;
        }
        let flushed = self.flush_ja_pending();
        let pending = self
            .live_plan
            .as_ref()
            .is_none_or(|plan| plan.result.is_none());
        let has_units = !self.romaji.units().is_empty();
        if (flushed || pending) && has_units {
            if let Some(live) = self.live.as_mut() {
                if live.sentence_mode() {
                    let plan = live.convert_now();
                    let units = self.romaji.units().to_vec();
                    let reading: String = units.iter().map(Unit::as_str).collect();
                    self.apply_live_plan(&plan, &units, &reading);
                }
            }
        }
    }

    /// 目前高亮的候選是否就是組字裡已經顯示的字面。
    ///
    /// 反引號前導的多變體符號會先插入預設值，再開候選窗列出同類寫法；游標
    /// 停在剛插入的符號上、高亮第一項時，套用候選不會換掉任何字。Enter
    /// 應該直接送出整段，只有真的選到不同字時才先套用。
    fn highlighted_choice_is_current_literal(&self) -> bool {
        if !self.candidate_window || self.edit.is_some() || !self.zh.pending().is_empty() {
            return false;
        }
        let Some(Some(choice)) = self.mixed_choices.get(self.highlighted) else {
            return false;
        };
        if choice.syllable_edit.is_some() || !choice.leftover.is_empty() || choice.force_literal {
            return false;
        }
        let Some(target) = choice.target.as_ref().or(self.mixed_target.as_ref()) else {
            return false;
        };
        if target.reading.is_some() || target.ja {
            return false;
        }
        let text = self.composed_text();
        let surface: String = text
            .chars()
            .skip(target.rune_start)
            .take(target.rune_len)
            .collect();
        surface == choice.insert
    }

    /// 送出前套用中英自動空格；簡體轉換留到 [`Session::commit`]。
    pub(super) fn finalize(&self, text: String) -> String {
        let text = self.puncted(text);
        if self.config.cjk_latin_space {
            space_text(&text, Spacing::Always)
        } else {
            text
        }
    }

    /// 依執行期開關把送出文字轉成簡體。
    ///
    /// 只在 [`Session::commit`] 呼叫，組字中的預覽與候選保持繁體。
    pub(super) fn output_text(&self, text: String) -> String {
        if !self.output_simplified {
            return text;
        }
        match &self.config.simplified {
            Some(converter) => converter.convert(&text),
            None => text,
        }
    }

    /// 依設定在最後一個漢字前插入標點；規則同 [`punct::apply`]。
    pub(super) fn puncted(&self, text: String) -> String {
        let Some(mark) = self.config.punct_mark else {
            return text;
        };
        let chars: Vec<char> = text.chars().collect();
        let Some(offset) = chars.iter().rposition(|ch| is_han(*ch)) else {
            return text;
        };
        let edits = [Edit::new(offset, mark.to_string())];
        match punct::apply(&text, &edits) {
            (out, true) => out,
            (_, false) => text,
        }
    }

    /// 開啟選單並重建候選；選取時插入到目前組字尾端。
    pub(super) fn open_menu(&mut self, kind: MenuKind, tab: usize) -> Snapshot {
        if self.literal.is_empty() {
            self.literal_anchor = self.syllables.len();
        }
        self.literal_offset = self
            .segments
            .last()
            .map(|segment| segment.end)
            .unwrap_or(self.base.len());
        let names = self.menu_tab_names(kind);
        let tab = tab.min(names.len().saturating_sub(1));
        self.menu = Some(Menu { kind, tab });
        self.clear_candidate_highlight();
        self.candidate_window = true;
        self.rebuild();
        self.snapshot()
    }

    /// 選單的分頁名稱。
    pub(super) fn menu_tab_names(&self, kind: MenuKind) -> Vec<&'static str> {
        match kind {
            MenuKind::Symbols => {
                let mut names = Vec::new();
                if !self.symbol_recent.is_empty() {
                    names.push(symbols::RECENT);
                }
                names.extend(symbols::TABS.iter().map(|tab| tab.name));
                names
            }
            MenuKind::Emoji => vec!["emoji", "kaomoji"],
        }
    }

    /// 目前分頁的候選字面。
    pub(super) fn menu_items(&self, menu: Menu) -> Vec<String> {
        match menu.kind {
            MenuKind::Symbols => {
                let names = self.menu_tab_names(menu.kind);
                let Some(name) = names.get(menu.tab) else {
                    return Vec::new();
                };
                if *name == symbols::RECENT {
                    symbols::clean_recent(&self.symbol_recent)
                        .into_iter()
                        .take(PAGE_SIZE)
                        .collect()
                } else {
                    symbols::tab_items(name)
                        .map(|items| items.iter().map(|item| (*item).to_string()).collect())
                        .unwrap_or_default()
                }
            }
            MenuKind::Emoji => {
                let kind = if menu.tab == 0 { "emoji" } else { "kaomoji" };
                let mut items = Vec::new();
                if kind == "emoji" {
                    items.push("=".to_string());
                }
                items.extend(emoji::palette(kind, &self.emoji_recent));
                items
            }
        }
    }

    pub(super) fn rebuild_menu(&mut self) {
        let Some(menu) = self.menu else {
            return;
        };
        let items = self.menu_items(menu);
        self.candidates = items
            .into_iter()
            .map(|text| {
                // 選單項目不是 unit 範圍：送出時走 `ApplyKind::Menu` 的字面
                // 插入（`apply_commit_action`），不讀 `span`/`start`，語言也
                // 不分。刻意留 `Candidate::new` 的預設 0／`Und`。
                Candidate::new(text, "", 0, CandidateSource::Literal)
            })
            .collect();
        self.candidate_window = true;
        if self.highlighted >= self.candidates.len() {
            self.clear_candidate_highlight();
        }
    }

    /// 選單開啟時的 Tab／Shift＋Tab 與退格；其他按鍵交回一般處理。
    pub(super) fn menu_key(&mut self, key: &Key) -> bool {
        let Some(menu) = self.menu else {
            return false;
        };
        match key.code {
            KeyCode::Tab | KeyCode::ShiftTab => {
                let names = self.menu_tab_names(menu.kind);
                if names.is_empty() {
                    return false;
                }
                let step = if key.shift || key.code == KeyCode::ShiftTab {
                    -1
                } else {
                    1
                };
                let len = names.len() as isize;
                let tab = (menu.tab as isize + step).rem_euclid(len) as usize;
                self.menu = Some(Menu {
                    kind: menu.kind,
                    tab,
                });
                self.clear_candidate_highlight();
                true
            }
            KeyCode::Backspace | KeyCode::Escape | KeyCode::Delete => {
                // 只關選單，不刪除已組好的字。
                self.menu = None;
                // 只關選單視窗：選取旗標與高亮維持既有行為。
                self.candidate_window = false;
                true
            }
            _ => false,
        }
    }

    /// 記下目前高亮候選的字面；只有明確開啟選單時才算。
    pub(super) fn remember_selection(&mut self) {
        let Some(text) = self
            .candidates
            .get(self.highlighted)
            .map(|candidate| candidate.surface.clone())
        else {
            return;
        };
        self.remember_text(&text);
    }

    /// 記下指定字面的選取；數字鍵直接選取時要高亮以外的項目。
    pub(super) fn remember_text(&mut self, text: &str) {
        if self.suppress_learn {
            return;
        }
        let Some(menu) = self.menu else {
            return;
        };
        let text = text.to_string();
        match menu.kind {
            MenuKind::Symbols => {
                if symbols::contains(&text) {
                    let order = symbols::clean_recent(&self.symbol_recent);
                    let (order, stats) =
                        emoji::rank(&order, &self.symbol_stats, &text, 0, symbols::MAX_RECENT);
                    self.symbol_recent = order;
                    self.symbol_stats = stats;
                }
            }
            MenuKind::Emoji => {
                if text != "=" {
                    let (order, stats) = emoji::rank(
                        &self.emoji_recent,
                        &self.emoji_stats,
                        &text,
                        0,
                        emoji::MAX_RECENT,
                    );
                    self.emoji_recent = order;
                    self.emoji_stats = stats;
                    self.palette_tab = menu.tab;
                }
            }
        }
    }

    /// 方向鍵：只是顯示候選時移動組字游標，選取模式中換項；還沒開窗時先開窗。
    ///
    /// 對照上游 `shownCandidateKey`：候選窗顯示中但還沒按 ↓ 時，左右鍵移動
    /// 組字游標；進入選取模式後才在候選間移動。游標移動後，候選清單改成
    /// 游標所在片段的候選。
    pub(super) fn navigate(&mut self, delta: isize) {
        // 符號／表情選單是格狀分頁：←／→ 一次翻一整頁，↑／↓ 才在格內
        // 移動（由 `down`／`up` 的 `move_row` 負責）。選單開著時方向鍵
        // 不能移動組字游標。
        if self.menu.is_some() {
            self.candidate_window = true;
            let len = self.candidates.len();
            if len > 0 {
                let layout = self.candidate_layout();
                self.highlighted = if delta < 0 {
                    layout.previous_page(self.highlighted, len)
                } else {
                    layout.next_page(self.highlighted, len)
                };
            }
            return;
        }
        // 候選窗開著時四方向鍵都屬於候選介面：游標不能移動。第一次按 →／←
        // 先展開成四欄，之後才在候選間移動；欄數與語言無關。
        if self.candidate_window && self.navigating && !self.candidates.is_empty() {
            if !self.candidate_expanded {
                self.candidate_expanded = true;
                return;
            }
            self.move_column(delta);
            return;
        }
        // 注音還沒打完就移動游標：保留注音符號，游標可以直接停在符號
        // 之間；新按鍵與 Backspace 都以游標位置為準，不退成原始按鍵。
        if self.in_zh_lane() && (!self.zh_pending_keys.is_empty() || !self.zh.pending().is_empty())
        {
            self.move_cursor_by_units(delta);
            return;
        }
        // 日文與混打：候選窗只是顯示時，左右鍵仍移動組字游標；進入選取
        // 模式後才由上面的候選介面處理。
        if !self.in_zh_lane() {
            self.move_cursor_by_units(delta);
            return;
        }
        if self.in_zh_lane() && self.candidate_window && !self.navigating {
            let target = self.zh_cell().saturating_add_signed(delta);
            if self.move_cursor_to(target) {
                return;
            }
            // 已經在組字頭尾：左右鍵改成換候選，與舊行為一致。
            if !self.candidates.is_empty() {
                self.move_highlight(delta);
            }
            return;
        }
        if !self.candidate_window {
            // 候選窗沒開時方向鍵只移動游標，不順便開窗；一次一個 unit。
            self.move_cursor_by_units(delta);
            return;
        }
        if self.candidates.is_empty() {
            return;
        }
        self.navigating = true;
        self.move_highlight(delta);
    }

    /// 依 unit 邊界移動游標；一次一個 unit，不是一個顯示 rune。
    ///
    /// `きょ`、`っか`、`今日` 都是一個 unit，游標直接跨過整個字面；
    /// pending 的注音符号與羅馬字母各自是一個 unit，所以也能停在裡面。
    pub(super) fn move_cursor_by_units(&mut self, delta: isize) -> bool {
        self.sync_units();
        let count = self.units.len();
        if count == 0 {
            return false;
        }
        let at = self.cursor_runes();
        let index = self.unit_index_at_rune(at).min(count);
        let step = delta.unsigned_abs();
        let target = if delta < 0 {
            index.saturating_sub(step)
        } else {
            index.saturating_add(step).min(count)
        };
        let rune = self.unit_start_rune(target);
        if rune == at {
            return false;
        }
        // 未完成注音的每個符號也是 unit；游標落在這一段內時記成區塊內
        // 位移，畫面與後續插入／刪除都以同一個位置為準。
        if self.in_zh_lane() && !self.pending.is_empty() {
            let start = self.zh_pending_start_rune();
            let len = self.pending.chars().count();
            if rune >= start && rune <= start + len {
                self.pending_cursor = Some(rune - start);
            } else {
                self.pending_cursor = None;
                self.cursor_rune = if target >= count {
                    Self::MIXED_CURSOR_END
                } else {
                    rune
                };
            }
        } else {
            self.pending_cursor = None;
            self.cursor_rune = if target >= count {
                Self::MIXED_CURSOR_END
            } else {
                rune
            };
        }
        self.close_candidate_ui();
        self.edit = None;
        self.mixed_target = None;
        self.mixed_choices.clear();
        // 游標移動只讓未開窗清單失效；下一次需要時才重新修剪（按需重建），
        // 這裡不重新解碼。
        self.cand_dirty = true;
        true
    }

    /// 把這次送出的候選記進個人學習。
    pub(super) fn learn_composition(&mut self) {
        if self.private {
            log::debug!("私密欄位：跳過這次提交的學習");
            return;
        }
        let index = self.highlighted;
        self.learn_candidate(index);
    }

    /// 把指定候選記進個人學習；數字鍵直接選取時用得到。
    ///
    /// 動手前先留一份快照：下一次輸入若是 Backspace／Esc／Ctrl+Z，就把這次
    /// 學習補償掉；否則在 [`Session::press`] 開頭丟掉快照。
    pub(super) fn learn_candidate(&mut self, index: usize) {
        if self.suppress_learn {
            log::debug!("重播：跳過候選學習");
            return;
        }
        if self.private {
            log::debug!("私密欄位：跳過候選學習");
            return;
        }
        if !self.config.learning || self.menu.is_some() {
            return;
        }
        self.personal.begin_rollback(now_millis());
        if self.in_zh_lane() {
            self.note_learning_event();
            self.learn_zh_candidate(index);
            self.learn_zh_lane_languages();
            return;
        }
        if self.in_ja_lane() {
            self.note_learning_event();
            self.learn_ja_candidate(index);
            return;
        }
        self.note_learning_event();
        self.learn_mixed_languages();
    }

    /// 推進時間並定期清理個人資料；上限與衰減沿用 `personal::prune`。
    pub(super) fn note_learning_event(&mut self) {
        self.learn_events += 1;
        self.personal.advance_time(now_seconds());
        if self.learn_events.is_multiple_of(LEARN_PRUNE_INTERVAL) {
            let policy = crate::personal::PrunePolicy::default();
            self.personal.prune_capacity(policy);
            self.personal.prune_languages(policy);
        }
    }

    /// 把一次注音提交記進個人學習。
    ///
    /// 被動接受且讀音短於 [`SessionConfig::min_trigger_len`] 時只留證據，不改
    /// 排序；明確手選不受門檻限制。
    pub(super) fn learn_zh_candidate(&mut self, index: usize) {
        let manual = self.candidate_window;
        let Some(candidate) = self.candidates.get(index).cloned() else {
            return;
        };
        let units: Vec<&str> = candidate
            .reading
            .split_whitespace()
            .filter(|unit| !unit.is_empty())
            .collect();
        if units.is_empty() {
            return;
        }
        // 學習會改變排序；下一次重建不能沿用舊的顯示，但保留視窗讓
        // `rebuild_zh` 只重解受影響的區段。
        self.zh_rank_epoch = self.zh_rank_epoch.wrapping_add(1);
        self.note_candidate_skips(index, &candidate.surface);
        let short = crate::personal::reading_len(&candidate.reading) < self.config.min_trigger_len;
        let hypothesis = self
            .last_hypotheses
            .iter()
            .find(|hypothesis| hypothesis.text == candidate.surface);
        if let Some(hypothesis) = hypothesis {
            for segment in &hypothesis.segments {
                if segment.partial
                    || segment.start >= segment.end
                    || segment.end > units.len()
                    || !segment.word.chars().next().is_some_and(is_han)
                    || crate::learn_guard::is_sensitive(&segment.word)
                {
                    continue;
                }
                let reading = units[segment.start..segment.end].join(" ");
                let syllables = segment.end - segment.start;
                if manual {
                    self.personal
                        .note_manual(&segment.word, &reading, syllables);
                } else if short {
                    self.personal
                        .note_passive_evidence(&segment.word, self.personal.passive_weight());
                } else {
                    self.personal.note_passive(&segment.word, &reading);
                }
            }
        } else if candidate.surface.chars().next().is_some_and(is_han) {
            if crate::learn_guard::is_sensitive(&candidate.surface) {
                log::debug!("學習守門：注音候選像敏感資料，跳過寫入");
                return;
            }
            // 模糊音或自訂詞候選沒有對應路徑，整串當一個單位學習。
            let syllables = units.len();
            if manual {
                self.personal
                    .note_manual(&candidate.surface, &candidate.reading, syllables);
            } else if short {
                self.personal
                    .note_passive_evidence(&candidate.surface, self.personal.passive_weight());
            } else {
                self.personal
                    .note_passive(&candidate.surface, &candidate.reading);
            }
        }
    }

    /// 記錄一次英文選取：修正或跳過。
    pub(super) fn learn_english_choice(&mut self, wrong: &str, chosen: &str) {
        if self.suppress_learn {
            log::debug!("重播：跳過英文修正學習");
            return;
        }
        if !self.config.learning
            || self.private
            || crate::learn_guard::is_sensitive(wrong)
            || crate::learn_guard::is_sensitive(chosen)
            || wrong.is_empty()
            || !wrong.chars().all(|ch| ch.is_ascii_alphabetic())
            || !chosen.chars().all(|ch| ch.is_ascii_alphabetic())
        {
            return;
        }
        if let Some(target) = self.personal.english_correction_target(wrong) {
            let target = target.to_string();
            let key = wrong.to_lowercase();
            if chosen.eq_ignore_ascii_case(&target) {
                self.personal.clear_skip(&key);
            } else {
                self.personal.note_skip(&key);
            }
        }
        // 修正不是原字的前綴；前綴補完只是把字補長，不當拼字修正學習。
        if !chosen.eq_ignore_ascii_case(wrong)
            && !chosen.to_lowercase().starts_with(&wrong.to_lowercase())
        {
            self.personal.note_english_correction(wrong, chosen);
        }
    }

    /// 把一次日文提交記進共用個人資料的 `ja` 命名空間。
    ///
    /// 優先使用這一輪 N-best 的文節切分；候選不是這一輪結果時，退化成整筆
    /// 候選一個文節。明確手選（候選窗開著）比被動接受多一倍證據。被動接受
    /// 且讀音短於 [`SessionConfig::min_trigger_len`] 時只記詞面證據，不改排序。
    pub(super) fn learn_ja_candidate(&mut self, index: usize) {
        let Some(candidate) = self.candidates.get(index).cloned() else {
            return;
        };
        let manual = self.candidate_window;
        self.learn_ja_candidate_data(index, &candidate, manual);
    }

    /// 日文候選套用成功後的學習；候選由套用前先留下，重建後仍記得到這一項。
    pub(super) fn learn_ja_choice(&mut self, index: usize, candidate: &Candidate, manual: bool) {
        if self.suppress_learn {
            log::debug!("重播：跳過日文候選學習");
            return;
        }
        if self.private {
            log::debug!("私密欄位：跳過候選學習");
            return;
        }
        if !self.config.learning || self.menu.is_some() {
            return;
        }
        self.personal.begin_rollback(now_millis());
        self.note_learning_event();
        self.learn_ja_candidate_data(index, candidate, manual);
    }

    fn learn_ja_candidate_data(&mut self, index: usize, candidate: &Candidate, manual: bool) {
        if crate::learn_guard::is_sensitive(&candidate.surface) {
            log::debug!("學習守門：日文候選像敏感資料，跳過寫入");
            return;
        }
        let weight = if manual {
            ja_personal::UNIFIED_MANUAL_WEIGHT
        } else {
            ja_personal::UNIFIED_PASSIVE_WEIGHT
        };
        let clauses = match self
            .last_ja_results
            .iter()
            .find(|result| result.surface() == candidate.surface)
        {
            Some(result) => result.clauses.clone(),
            None => vec![JaClause {
                reading: candidate.reading.clone(),
                surface: candidate.surface.clone(),
                segments: Vec::new(),
                cost: candidate.cost,
            }],
        };
        if clauses
            .iter()
            .any(|clause| crate::learn_guard::is_sensitive(&clause.surface))
        {
            log::debug!("學習守門：日文文節像敏感資料，跳過寫入");
            return;
        }
        self.note_ja_skips(index, &candidate.surface);
        let at = now_seconds();
        let short = crate::personal::reading_len(&candidate.reading) < self.config.min_trigger_len;
        if short && !manual {
            for clause in &clauses {
                self.personal.note_language_surface(
                    crate::personal::LanguageId::Ja,
                    &clause.surface,
                    weight,
                    at,
                );
            }
            return;
        }
        let left = self.committed.clone();
        ja_personal::learn_unified(&mut self.personal, &clauses, &left, weight, at);
    }

    /// 日文的弱負向訊號：選了非學習候選時，對前面被跳過的結果記一次跳過。
    pub(super) fn note_ja_skips(&mut self, index: usize, chosen: &str) {
        self.personal.clear_skip(chosen);
        if self
            .personal
            .language_surface_count(crate::personal::LanguageId::Ja, chosen)
            > 0
        {
            return;
        }
        let skipped: Vec<String> = self
            .last_ja_results
            .iter()
            .take(index)
            .map(|result| result.surface().to_string())
            .filter(|surface| {
                self.personal
                    .language_surface_count(crate::personal::LanguageId::Ja, surface)
                    > 0
            })
            .collect();
        for surface in skipped {
            self.personal.note_skip(&surface);
        }
    }

    /// 候選窗的反悔鍵：自訂詞刪除、學到的詞忘記。
    pub(super) fn forget_candidate(&mut self) {
        let Some(candidate) = self.candidates.get(self.highlighted).cloned() else {
            return;
        };
        let changed = if self.personal.is_vocab(&candidate.surface) {
            self.personal.remove_vocab(&candidate.surface);
            self.refresh_lexicon();
            true
        } else if self.personal.is_learned(&candidate.surface) {
            self.personal.forget(&candidate.surface)
        } else {
            false
        };
        if changed {
            // 排序資料已變，不能沿用視窗快取的顯示與名次，但保留 state
            // 讓重建仍能釘住前後片段。
            self.zh_rank_epoch = self.zh_rank_epoch.wrapping_add(1);
            // `rebuild()` 在候選窗開著且 `mixed_target` 還在時會直接 return；
            // 清掉逐字元 target，畫面與清單才會立刻反映忘記後的排序。
            self.mixed_target = None;
            self.mixed_choices.clear();
            // 只收合四欄，不動窗與高亮（忘記候選後重建）。
            self.candidate_expanded = false;
        }
        self.clear_candidate_highlight();
    }

    /// 自訂詞變動後重建詞典。
    pub(super) fn refresh_lexicon(&mut self) {
        self.lexicon = self.personal.augment_lexicon(&self.base_lexicon);
        self.fuzzy_cache.borrow_mut().take();
        self.zh_window = None;
        self.install_tone_gate();
    }

    pub(super) fn move_highlight(&mut self, delta: isize) {
        let len = self.candidates.len();
        if len == 0 {
            return;
        }
        self.candidate_window = true;
        if len == 1 {
            return;
        }
        let len = len as isize;
        let mut index = (self.highlighted as isize + delta) % len;
        if index < 0 {
            index += len;
        }
        self.highlighted = index as usize;
    }

    /// `↑`／`↓`：整份候選線性移動一項，跨欄、跨頁時自然接續。
    pub(super) fn move_row(&mut self, delta: isize) {
        let len = self.candidates.len();
        if len == 0 {
            return;
        }
        self.candidate_window = true;
        let layout = self.candidate_layout();
        self.highlighted = if delta < 0 {
            layout.up(self.highlighted, len)
        } else {
            layout.down(self.highlighted, len)
        };
    }

    /// `←`／`→`：跳一整欄（十項），停在同一個列號；單欄時不移動。
    pub(super) fn move_column(&mut self, delta: isize) {
        let len = self.candidates.len();
        if len == 0 {
            return;
        }
        self.candidate_window = true;
        let layout = self.candidate_layout();
        self.highlighted = if delta < 0 {
            layout.left(self.highlighted, len)
        } else {
            layout.right(self.highlighted, len)
        };
    }

    pub(super) fn clear_composition(&mut self) {
        self.ja_run = false;
        self.pending_commit_keeps_composition = false;
        self.ja_lane_grace = false;
        self.ja_run_keys.clear();
        self.ja_delete_surface = None;
        self.zh.reset();
        self.zh_lane = false;
        self.zh_space_closed = false;
        self.zh_pending_keys.clear();
        self.zh_pending_caps.clear();
        self.zh_run_breaks.clear();
        self.syllables.clear();
        self.zh_syllable_keys.clear();
        self.cursor_rune = Self::MIXED_CURSOR_END;
        self.edit = None;
        self.romaji.reset();
        self.ascii.reset();
        self.literal_spans.clear();
        self.literal.clear();
        self.literal_anchor = 0;
        self.literal_offset = 0;
        self.literal_tail.clear();
        self.candidates.clear();
        self.close_candidate_ui_keep_layout();
        self.segments.clear();
        self.composition.clear();
        self.locks.clear();
        self.segment_manual = None;
        self.pending_tone = None;
        self.base.clear();
        // 釘住的字面快取不能活過一次清空，否則 commit 之後 `京` 會被
        // 快照復活成新的組字。這裡只清已套用快照，待套用快照維持舊
        // `unit_override = None` 的失效範圍。
        self.clear_applied_unit_override();
        self.pending.clear();
        self.last_hypotheses.clear();
        self.last_ja_results.clear();
        self.accepted_completion = None;
        self.suggestion = None;
        self.menu = None;
        self.prefix_mark_literal = false;
        self.engines.prefix_mut().reset();
        if let Some(live) = &mut self.live {
            live.reset();
        }
        self.live_plan = None;
        self.pending_choice_cursor = None;
        self.ja_manual_display = false;
    }

    /// 目前畫面上的完整組字文字。
    ///
    /// 顯示與送出共用這一份：`Snapshot.preedit`、游標換算與
    /// [`Session::commit_text`] 都讀同一條路徑。接受的補全優先；日文候選
    /// 只預覽 [`Session::candidate_action`] 指到的文節，不會用候選字面蓋掉
    /// 整段組字。未完成的注音仍插在游標位置，字面尾巴接在最後。
    ///
    /// 已經放進待提交區的結果優先：那是這次按鍵決定要送出的字，畫面上即將
    /// 消失的組字不該再算另一份。
    pub fn display_text(&self) -> String {
        self.pending_commit
            .clone()
            .unwrap_or_else(|| self.composed_text())
    }

    /// 這次 commit 會送出的文字：待提交結果優先，否則就是畫面上的組字。
    ///
    /// 標點、中英空格與簡體轉換在 [`Session::commit`] 才套用；這裡回傳的是
    /// 套用前、與畫面完全一致的字串。顯示與送出因此不再各算一份。
    pub fn commit_text(&self) -> String {
        self.display_text()
    }

    /// 尚未取走待提交結果時的畫面組字。
    pub(super) fn composed_text(&self) -> String {
        let base = self.insert_literal(&self.displayed_base());
        let mut out = if self.pending.is_empty() {
            base
        } else if !self.in_zh_lane() || self.zh_cell() >= self.syllables.len() {
            format!("{}{}", base, self.pending)
        } else {
            let mut at = self.cell_byte(&base, self.zh_cell()).unwrap_or(base.len());
            while at > 0 && !base.is_char_boundary(at) {
                at -= 1;
            }
            let mut out = String::with_capacity(base.len() + self.pending.len());
            out.push_str(&base[..at]);
            out.push_str(&self.pending);
            out.push_str(&base[at..]);
            out
        };
        out.push_str(&self.literal_tail);
        out
    }

    /// 顯示用的轉換結果：接受的補全優先，日文候選只替換候選動作的 target。
    ///
    /// 選單是待選清單、片段編輯與注音候選要等套用後才進畫面，這幾種狀態
    /// 維持目前的組字；其他 lane 的候選一律只換 [`CandidateAction::rune_span`]
    /// 指到的範圍，前後文留在畫面上。
    pub(super) fn displayed_base(&self) -> Cow<'_, str> {
        if let Some(text) = &self.accepted_completion {
            return Cow::Borrowed(text);
        }
        if let Some(text) = self.user_override_display() {
            return Cow::Owned(text);
        }
        if self.menu.is_some()
            || self.edit.is_some()
            || !self.candidate_window
            || !self.in_ja_lane()
        {
            return Cow::Borrowed(&self.base);
        }
        let Some(action) = self.candidate_action(self.highlighted) else {
            return Cow::Borrowed(&self.base);
        };
        let Some(candidate) = self.candidates.get(self.highlighted) else {
            return Cow::Borrowed(&self.base);
        };
        let (start, len) = action.rune_span.unwrap_or((0, self.base.chars().count()));
        Cow::Owned(replace_runes(&self.base, start, len, &candidate.surface))
    }

    /// 使用者選過的字面：在原始按鍵不變前固定顯示。
    ///
    /// `unit_override` 是套用候選後的顯示字面。只要其中有一個
    /// [`Owner::User`] unit，就代表使用者明確選過；後續重建不得把它重推成
    /// 別的讀音（R25／R26）。按鍵流不再包含這組 keys 時自然失效。
    fn user_override_display(&self) -> Option<String> {
        if self.candidate_window {
            return None;
        }
        let pinned = self.pinned_display()?;
        // `base` 已經由 pinned 前綴加尾巴推導出來時，讓 base 當完整字面；
        // 只回 pinned 會把尾巴（`わたし` 後面的 `か`）吃掉。
        if self.base.starts_with(&pinned) {
            return None;
        }
        Some(pinned)
    }

    /// 已釘住的顯示字面，不受候選窗影響。
    ///
    /// 重建時 `base` 必須跟著釘住的字面走；否則日文後端會把 `base` 推回
    /// 舊的轉換結果，片段與候選預覽就會用錯座標。
    fn pinned_display(&self) -> Option<String> {
        self.pinned_display_and_keys().map(|(display, _)| display)
    }

    /// 釘住的顯示字面與它覆蓋的按鍵。
    fn pinned_display_and_keys(&self) -> Option<(String, String)> {
        let (units, _) = self.applied_unit_override()?;
        if !units
            .iter()
            .any(|unit| unit.owner == crate::composition::Owner::User)
        {
            return None;
        }
        // 沒有原始 keys 的 unit（反推不出按鍵流的片段）不能和其他 unit 的
        // keys 串成「已釘住」的按鍵流；否則重建會把字面再插一次。
        if units.iter().any(|unit| unit.keys.is_empty()) {
            return None;
        }
        let keys: String = units.iter().map(|unit| unit.keys.as_str()).collect();
        if keys.is_empty() {
            return None;
        }
        let current = if self.in_zh_lane() {
            self.zh_keys_for_range(0, self.syllables.len())
        } else if self.in_ja_lane() {
            self.ja_run_keys.clone()
        } else {
            self.ascii.typed().to_string()
        };
        if current.is_empty() {
            return None;
        }
        if !current.contains(&keys) {
            return None;
        }
        Some((
            units.iter().map(|unit| unit.surface.as_str()).collect(),
            keys,
        ))
    }

    /// 把釘住的字面寫回 `Composition`，讓之後的新輸入由正常重建接手。
    ///
    /// `unit_override` 只涵蓋已完成的字面；游標移動或新輸入讓它失效後，
    /// 所有權仍要留在 `Composition` 的 User 標記裡，否則日文後端會把釘住
    /// 的字重轉成別的讀音。
    fn rebuild_pinned_composition(
        &mut self,
        display: &str,
        keys: &str,
        tail: &str,
        tail_keys: &str,
    ) {
        let reading = Self::ja_keys_kana(keys).unwrap_or_else(|| display.to_string());
        let display_runes = display.chars().count();
        let tail_runes = tail.chars().count();
        let mut segments = vec![crate::composition::CompSegment::new(
            0..display_runes,
            reading.clone(),
            reading.chars().count(),
            Lang::Ja,
            crate::composition::Owner::Auto,
        )
        .with_keys(keys)];
        if tail_runes > 0 {
            segments.push(
                crate::composition::CompSegment::new(
                    display_runes..display_runes + tail_runes,
                    tail.to_string(),
                    tail_runes,
                    Lang::Ja,
                    crate::composition::Owner::Auto,
                )
                .with_keys(tail_keys),
            );
        }
        self.composition.clear();
        self.composition
            .replace_segments(format!("{display}{tail}"), display_runes, segments);
        self.composition
            .mark_user_units(Lang::Ja, 0, reading.chars().count(), &reading, display);
    }

    /// 釘住按鍵之後、已完成的日文讀音字面。
    ///
    /// `keys` 是釘住字面的按鍵長度；回傳 `None` 表示切點落在一個按鍵單位
    /// 中間，呼叫端應退回正常重建。
    fn ja_tail_surface_after(&self, keys: usize) -> Option<String> {
        let mut at = 0usize;
        let mut out = String::new();
        for (unit, raw) in self
            .romaji
            .units()
            .iter()
            .zip(self.romaji.raw_units().iter())
        {
            let end = at + raw.len();
            if end <= keys {
                at = end;
                continue;
            }
            if at < keys {
                return None;
            }
            out.push_str(unit.as_str());
            at = end;
        }
        (at >= keys).then_some(out)
    }

    /// 把字面按鍵插回轉換結果的對應位置。
    pub(super) fn insert_literal(&self, base: &str) -> String {
        if self.literal.is_empty() {
            return base.to_string();
        }
        let mut offset = self.literal_offset.min(base.len());
        while offset > 0 && !base.is_char_boundary(offset) {
            offset -= 1;
        }
        let mut out = String::with_capacity(base.len() + self.literal.len());
        out.push_str(&base[..offset]);
        out.push_str(&self.literal);
        out.push_str(&base[offset..]);
        out
    }

    /// 把選單選取的字面插回目前組字結果的對應位置。
    pub(super) fn compose_literal(&self, text: &str) -> String {
        let mut offset = self.literal_offset.min(self.base.len());
        while offset > 0 && !self.base.is_char_boundary(offset) {
            offset -= 1;
        }
        let mut out = String::with_capacity(self.base.len() + self.literal.len() + text.len());
        out.push_str(&self.base[..offset]);
        out.push_str(&self.literal);
        out.push_str(text);
        out.push_str(&self.base[offset..]);
        out
    }

    pub(super) fn rebuild(&mut self) {
        #[cfg(test)]
        crate::engine::probe::note_rebuild();
        // 候選範圍只跟著這一次重建產生的清單；早退或換清單時先失效。
        self.candidate_spans = None;
        // 游標移動只標記失效；這次重建需要清單時用已解碼的假設重新修剪，
        // 不重新解碼（按需重建）。
        let cand_dirty = std::mem::take(&mut self.cand_dirty);
        // 中間插入開始後，畫面由 units 模型持有；重建只同步 provenance，
        // 不再讓 live draft 重解既有 unit。模型推導的顯示等於 `base` 時，
        // 這次按鍵已經處理完，重建不必再從讀音重算一次。
        if self.ja_model_active() {
            self.sync_units();
            self.sync_ja_units();
            return;
        }
        // 未完成注音的游標只屬於注音 lane；離開 lane 後不能再留著，
        // 否則重建會把游標指向不存在的注音區塊。
        if !self.in_zh_lane() {
            self.pending_cursor = None;
            self.clear_pending_unit_override();
        }
        if !self.candidate_window {
            self.mixed_target = None;
            self.mixed_choices.clear();
            // 只收合四欄，不動窗與高亮（窗已關時重建）。
            self.candidate_expanded = false;
        }
        // 逐字元候選窗開著時，重建會把剛產生的清單換掉；游標與組字內容
        // 都沒變，直接保留。
        if self.candidate_window && self.mixed_target.is_some() {
            return;
        }
        if self.menu.is_some() {
            self.rebuild_menu();
            self.sync_units();
            return;
        }
        // 音節讀音沒變（同一個音節還在打聲調／注音）時顯示與候選都相同，
        // 只更新尾巴的未完成注音，不重跑視窗解碼。游標移動後清單失效時，
        // 這裡用快取重新修剪範圍（只有字面修剪與單音節候選接合，不解碼）。
        if self.zh_lane && self.reuse_zh_window() {
            if cand_dirty {
                self.retrim_zh_candidates();
            }
            return;
        }
        // 視窗以目前游標為中心；`base` 清掉前先換算成音節格。
        let zh_anchor = if self.zh_lane { self.zh_cell() } else { 0 };
        let manual_ja = self.ja_manual_display;
        // 釘住的字面是畫面唯一真相，但後面仍可能有新輸入（`わたし` + `n`
        // 或 `わたし` + `な`）。用按鍵長度切出釘住之後的讀音接回去，不能
        // 只留釘住字面。
        let pinned_parts = self.pinned_display_and_keys().and_then(|(display, keys)| {
            let current = self.romaji.raw_keys();
            let tail_keys = current.strip_prefix(keys.as_str())?;
            let tail = self.ja_tail_surface_after(keys.len())?;
            Some((display, keys, tail, tail_keys.to_string()))
        });
        let preserve_ja_base = manual_ja;
        if !preserve_ja_base {
            self.base.clear();
        }
        self.pending.clear();
        // 日文逐字変換的純重畫（游標移動、開候選窗）讀音沒變，保留候選
        // 清單；讀音一變就清掉，交給 `apply_live_plan` 重建。
        // 真正轉換時候選會整份換掉。
        let keep_ja_candidates = self.in_ja_lane() && self.live.is_some() && {
            let reading: String = self.romaji.units().iter().map(Unit::as_str).collect();
            reading == self.composition.reading(Lang::Ja)
        };
        if !keep_ja_candidates {
            self.candidates.clear();
        }
        self.segments.clear();
        // 注音路徑由 `rebuild_zh` 依字面插入點重算；混打與日文保留
        // `push_literal` 當下固定的尾端位置。
        if self.zh_lane {
            self.literal_offset = 0;
        }
        if self.in_ja_lane() {
            if let Some((display, keys, tail, tail_keys)) = pinned_parts {
                // 日文後端可能還留著舊的 draft（`わtaし`），不能拿它覆蓋
                // `わたし`。釘住字面加上之後打進來的讀音才是完整畫面；
                // 片段從同一份字串重切，byte 位移才不會對到別的內容。
                self.base = format!("{display}{tail}");
                self.segments = crate::segment::split(&self.base);
                self.pending = self.romaji.pending().to_string();
                if self.composition.text() != self.base {
                    self.rebuild_pinned_composition(&display, &keys, &tail, &tail_keys);
                }
                // 控制器只快取讀音；seq 要對齊目前的 romaji，否則下一次
                // Idle 會拿刪除前的讀音把剛刪掉的かな轉回來。
                let units = self.romaji.units().to_vec();
                if let Some(live) = self.live.as_mut() {
                    live.sync_reading(&units);
                }
                self.ja_manual_display = false;
            } else if manual_ja {
                // 顯示已由候選套用直接改好；draft 與畫面一致時用它重建
                // composition（保留 unit 邊界），否則只清掉舊 draft。
                self.ja_manual_display = false;
                let compatible = self
                    .live
                    .as_ref()
                    .and_then(|live| live.draft())
                    .is_some_and(|draft| draft.surface() == self.base);
                if compatible {
                    self.sync_composition_ja();
                } else {
                    self.composition.clear();
                }
            } else {
                self.rebuild_ja();
            }
        } else if manual_ja {
            // 候選套用後 ja_run 可能已結束，但畫面仍是剛才選定的字面；
            // 這一下重建不能再把它解成其他語言。
            self.ja_manual_display = false;
            self.composition.clear();
        } else if self.zh_lane {
            let inserted = self.zh_insert_cell.take();
            self.rebuild_zh(zh_anchor);
            // 顯示字可能在這一鍵換掉（混打把單音節換成漢字，下一鍵又換回
            // 注音字面），舊的 rune 游標位置就跟新字串對不上。游標在音節
            // 邊界時以音節格重算，下一個音節才會插在正確位置。
            if self.pending_cursor.is_none() {
                if let Some(cell) = inserted {
                    self.cursor_rune = self.zh_rune_at_cell(cell);
                } else if self.zh_cell() != zh_anchor {
                    self.cursor_rune = self.zh_rune_at_cell(zh_anchor);
                }
            }
        } else {
            self.rebuild_mixed();
        }
        if self.highlighted >= self.candidates.len() {
            self.clear_candidate_highlight();
        }
        self.sync_units();
        self.stamp_candidate_ranges();
        self.remember_zh_window_units();
    }

    /// 依讀音對回組字尾端的 unit 範圍；對不上時回 `None`。
    ///
    /// 這是舊 `insert_unit_span` 的規則（讀音忽略空白逐字比對尾端 units 的
    /// `reading`）。候選建立時用它填 `span`/`start`，兩者就與舊的「只送出
    /// 候選自己的範圍」同一套算法。
    fn reading_unit_match(&self, reading: &str) -> Option<(usize, usize)> {
        let whole = self.units.len();
        let want: String = reading.chars().filter(|ch| !ch.is_whitespace()).collect();
        if want.is_empty() {
            return None;
        }
        let mut acc = String::new();
        for start in (0..whole).rev() {
            let Some(piece) = self.units[start].reading.as_deref() else {
                break;
            };
            let piece: String = piece.chars().filter(|ch| !ch.is_whitespace()).collect();
            acc.insert_str(0, &piece);
            if acc == want {
                return Some((start, whole));
            }
            if !want.ends_with(acc.as_str()) {
                break;
            }
        }
        None
    }

    /// [`Self::reading_unit_match`]，對不上時當成整段 `0..units.len()`。
    pub(super) fn reading_unit_range(&self, reading: &str) -> (usize, usize) {
        self.reading_unit_match(reading)
            .unwrap_or((0, self.units.len()))
    }

    /// 把候選的 `span`/`start` 對齊舊的「只送出候選自己的範圍」。
    ///
    /// 注音 lane 的舊規則有兩份實作：清單建立時記好的 `candidate_spans`，與
    /// 依讀音從尾端反推的 `insert_unit_span`；其他 lane 只有讀音可反推。
    /// 三者都只在 units 同步後才有意義（注音的 unit 可能是一個音節，也可能是
    /// 還沒轉換的單一符號；日文則是かな而不是羅馬字），所以在重建結束、
    /// `sync_units()` 之後用同一份規則蓋一次。對不上（整段）記成
    /// `0..units.len()`。
    fn stamp_candidate_ranges(&mut self) {
        let whole = self.units.len();
        let zh_lane = self.zh_lane;
        for index in 0..self.candidates.len() {
            let (start, end) = if zh_lane {
                let range = match &self.candidate_spans {
                    Some(spans) => spans.get(index).copied().flatten(),
                    None => self.insert_unit_span(index),
                };
                range.unwrap_or((0, whole))
            } else {
                // 其他 lane 只有讀音可反推；對不上時與舊路徑一樣當整段。
                let reading = self.candidates[index].reading.clone();
                self.reading_unit_range(&reading)
            };
            let candidate = &mut self.candidates[index];
            candidate.start = start;
            candidate.span = end.saturating_sub(start);
            if zh_lane {
                candidate.language = crate::candidate::LanguageId::Zh;
            }
        }
    }

    /// 把這次重建完成的 unit 存進視窗快取，供下一個同音節按鍵沿用。
    fn remember_zh_window_units(&mut self) {
        if !self.zh_lane {
            return;
        }
        let pending = self.pending.chars().count();
        let completed = self.units.len().saturating_sub(pending);
        let segments = self
            .segments
            .len()
            .saturating_sub(usize::from(!self.pending.is_empty()));
        if let Some(state) = self.zh_window.as_mut() {
            state.unit_count = completed;
            state.segment_count = segments;
        }
    }

    /// 注音顯示與候選共用的排序：nbest → 個人學習 → rerank。
    ///
    /// 兩邊各自排序會分叉（`ji3` 顯示「我」、候選第一項「捰」），所以只在
    /// 這裡排一次，呼叫端都拿同一份結果。
    pub(super) fn rank_zh_hypotheses(
        &self,
        mut hypotheses: Vec<Hypothesis>,
        reading: &str,
    ) -> Vec<Hypothesis> {
        if self.config.learning {
            self.personal.rank_hypotheses(&mut hypotheses, reading);
        }
        if let Some(options) = &self.config.rerank {
            Self::apply_rerank(&mut hypotheses, options);
        }
        hypotheses
    }

    /// 有詞典字時不讓字面讀音排第一，並讓顯示與候選第一項指向同一條路徑。
    ///
    /// 優先取整條路徑都是詞典字的一條；`nbest` 會對非詞疊字加成本，
    /// `decoder.best` 不會，所以第一條可能是「字面讀音＋詞」而不是整串詞。
    fn prefer_dictionary_hypothesis(hypotheses: &mut Vec<Hypothesis>, literal: &str) {
        let dictionary_path = |hypothesis: &Hypothesis| {
            !hypothesis.segments.is_empty()
                && hypothesis
                    .segments
                    .iter()
                    .all(|segment| segment.word.chars().any(is_han))
        };
        let index = hypotheses
            .iter()
            .position(|hypothesis| hypothesis.text != literal && dictionary_path(hypothesis))
            .or_else(|| {
                hypotheses.iter().position(|hypothesis| {
                    hypothesis.text != literal && hypothesis.text.chars().any(is_han)
                })
            });
        let Some(index) = index else {
            return;
        };
        if index > 0 {
            let display = hypotheses.remove(index);
            hypotheses.insert(0, display);
        }
    }

    /// 注音候選範圍：游標 .. 組字結尾（Model A、I-7）。
    ///
    /// 範圍從游標涵蓋到組字結尾，不切在片段邊界；每個候選自帶的 span 由修剪
    /// 區塊決定。游標在組字結尾時右邊沒有東西，取最後一個已完成片段（剛打完
    /// 的詞）。回傳音節索引 `start..end`；注音 lane 的 unit 與音節一一對應，
    /// 同一組索引就是 `CandidateAction.unit_span`。
    fn zh_candidate_range(
        &self,
        display_segments: &[crate::decode::Seg],
    ) -> Option<(usize, usize)> {
        let syllables = self.syllables.len();
        if syllables == 0 {
            return None;
        }
        let cell = self.zh_cell();
        if cell < syllables {
            // Model A：游標 .. 組字結尾，不切在片段邊界。
            return Some((cell.min(syllables), syllables));
        }
        // 游標在組字結尾：右邊沒東西，取最後一個已完成片段。
        let mut last: Option<(usize, usize)> = None;
        for segment in display_segments {
            if segment.end > segment.start {
                last = Some((segment.start, segment.end.min(syllables)));
            }
        }
        last
    }

    /// 游標附近要重解的音節範圍；尾巴打字時取尾巴 N 個。
    fn zh_window_bounds(total: usize, anchor: usize, edit: Option<EditWindow>) -> (usize, usize) {
        let window = ZH_WINDOW_SYLLABLES.max(1);
        let left = window / 2;
        let right = window - left;
        // 明確選字時只重解 target 本身；左右鄰居用上下文鎖釘住。
        if let Some(edit) = edit {
            let start = edit.start.min(total.saturating_sub(1));
            let end = edit
                .start
                .saturating_add(edit.len.max(1))
                .max(start + 1)
                .min(total);
            return (start, end);
        }
        let cell = anchor.min(total);
        if cell >= total {
            (total.saturating_sub(window), total)
        } else {
            (cell.saturating_sub(left), (cell + right).min(total))
        }
    }

    /// 把整段鎖定平移到視窗內的索引；視窗外的鎖定由釘住的片段負責。
    fn window_locks(locks: &Locks, start: usize, end: usize) -> Locks {
        locks
            .iter()
            .filter_map(|(lock_start, lock)| {
                let lock_end = lock_start.saturating_add(lock.len);
                (*lock_start >= start && lock_end <= end).then(|| {
                    let shifted = lock.clone();
                    (*lock_start - start, shifted)
                })
            })
            .collect()
    }

    /// 把視窗解碼出來的片段接回前後已釘住的部分。
    fn stitch_segments(
        prefix: &[crate::decode::Seg],
        window: &[crate::decode::Seg],
        start: usize,
        suffix: &[crate::decode::Seg],
    ) -> Vec<crate::decode::Seg> {
        let mut joined = prefix.to_vec();
        joined.extend(window.iter().map(|seg| crate::decode::Seg {
            start: seg.start + start,
            end: seg.end + start,
            ..seg.clone()
        }));
        joined.extend_from_slice(suffix);
        joined
    }

    /// 目前注音視窗可重用的 key；任何一項不成立就不能沿用快取。
    ///
    /// key 只收會改變解碼結果的讀音與鎖定；字面、編輯、補全與未完成注音
    /// 的位置先排除，和 `fuzzy_cache` 一樣用輸入本身判斷失效。
    fn zh_window_key(&mut self) -> Option<ZhWindowKey> {
        if self.edit.is_some() || self.pending_unit_override().is_some() {
            return None;
        }
        // 字面與補全不屬於已釘住的注音片段，留給完整重建處理。
        if !self.literal.is_empty()
            || !self.literal_tail.is_empty()
            || self.accepted_completion.is_some()
        {
            return None;
        }
        // 未完成注音只在游標結尾時接在尾端；游標在中間時交給完整重建，
        // unit 與片段才會插在正確的音節格。
        let at_end = self.pending_cursor.is_none() && self.zh_cell() >= self.syllables.len();
        if !self.zh.pending().is_empty() && !at_end {
            return None;
        }
        self.sync_zh_locks();
        Some(ZhWindowKey {
            readings: self.zh_readings(&self.syllables),
            locks: self.locks.clone(),
            rank_epoch: self.zh_rank_epoch,
        })
    }

    /// 讀音與鎖定都沒變時，沿用上次解碼結果，只更新未完成注音。
    fn reuse_zh_window(&mut self) -> bool {
        let Some(key) = self.zh_window_key() else {
            #[cfg(test)]
            {
                self.zh_window_misses += 1;
            }
            return false;
        };
        let Some(state) = self.zh_window.take() else {
            #[cfg(test)]
            {
                self.zh_window_misses += 1;
            }
            return false;
        };
        if state.key != key {
            self.zh_window = Some(state);
            #[cfg(test)]
            {
                self.zh_window_misses += 1;
            }
            return false;
        }
        let at_end = self.pending_cursor.is_none() && self.zh_cell() >= self.syllables.len();
        self.pending = self.zh.pending();
        if self.pending.is_empty() {
            self.pending_cursor = None;
        } else if let Some(offset) = self.pending_cursor {
            self.pending_cursor = Some(offset.min(self.pending.chars().count()));
        }
        // 已完成的部分完全不動；只換掉尾巴的未完成注音。
        self.segments.truncate(state.segment_count);
        if !self.pending.is_empty() {
            let start = self.base.len();
            self.segments.push(Segment::new(
                start,
                start + self.pending.len(),
                Lang::Zh,
                Script::Bopomofo,
            ));
        }
        if self.pending_cursor.is_none() && at_end {
            self.composition
                .replace_zh_pending_tail(&self.pending, usize::MAX);
        } else {
            self.sync_composition_zh(&state.key.readings, &state.segments);
        }
        self.append_pending_units(state.unit_count);
        self.zh_window = Some(state);
        #[cfg(test)]
        {
            self.zh_window_hits += 1;
        }
        true
    }

    pub(super) fn rebuild_zh(&mut self, anchor: usize) {
        self.pending = self.zh.pending();
        if self.pending.is_empty() {
            self.pending_cursor = None;
        } else if let Some(offset) = self.pending_cursor {
            self.pending_cursor = Some(offset.min(self.pending.chars().count()));
        }
        let syllables = self.syllables.to_vec();
        if syllables.is_empty() {
            self.clear_pending_unit_override();
            self.zh_window = None;
            self.sync_composition_zh(&[], &[]);
            return;
        }
        let readings = self.zh_readings(&syllables);
        // 片段鎖定只涵蓋目前還在的音節；由 `Composition` 的 User 標記推導，
        // 過期的標記在推導時自然被丟掉。
        self.sync_zh_locks();
        let total = readings.len();
        let prev = self.zh_window.take();
        // 視窗外的片段直接沿用上一次結果；只有視窗內的音節重新解碼。
        let mut start = 0usize;
        let mut end = total;
        let mut pin_left = 0usize;
        let mut pin_right = total;
        if let Some(prev) = &prev {
            let (mut left, mut right) = Self::zh_window_bounds(total, anchor, self.edit);
            left = left.min(total.saturating_sub(1));
            right = right.max(left + 1).min(total);
            if self.edit.is_some() {
                pin_left = left;
                pin_right = right;
            }
            // 視窗邊界不得切開上一次的詞或使用者鎖定的詞；明確選字時
            // 只擴到 target 之外，target 本身仍留給解碼器換字。
            for seg in &prev.segments {
                if seg.start < left && left < seg.end {
                    if self.edit.is_none() || seg.end <= pin_left {
                        left = seg.start;
                    } else if seg.start < pin_left && pin_left < seg.end {
                        // target 落在這個詞中間：整個詞一起重解，詞外不動。
                        left = seg.start;
                        pin_left = seg.start;
                    }
                }
                if seg.start < right && right < seg.end {
                    if self.edit.is_none() || seg.start >= pin_right {
                        right = seg.end;
                    } else if seg.start < pin_right && pin_right < seg.end {
                        right = seg.end;
                        pin_right = seg.end;
                    }
                }
            }
            for (lock_start, lock) in &self.locks {
                let lock_end = lock_start.saturating_add(lock.len);
                if *lock_start < left && left < lock_end {
                    left = *lock_start;
                }
                if *lock_start < right && right < lock_end {
                    right = lock_end;
                }
            }
            left = left.min(total.saturating_sub(1));
            right = right.max(left + 1).min(total);
            // 讀音必須在同一個位置對得上；中間插入／刪除會讓索引位移，退回整段。
            let prev_readings = &prev.key.readings;
            let prefix_ok =
                left <= prev_readings.len() && prev_readings[..left] == readings[..left];
            let suffix_ok = right == total
                || (right <= prev_readings.len()
                    && prev_readings.len() == total
                    && prev_readings[right..] == readings[right..]);
            if prefix_ok && suffix_ok {
                let prefix_end = prev
                    .segments
                    .iter()
                    .filter(|seg| seg.end <= left)
                    .map(|seg| seg.end)
                    .max();
                let suffix_start = prev
                    .segments
                    .iter()
                    .filter(|seg| seg.start >= right)
                    .map(|seg| seg.start)
                    .min();
                if (left == 0 || prefix_end == Some(left))
                    && (right == total || suffix_start == Some(right))
                {
                    pin_left = left;
                    pin_right = right;
                    // 視窗左右各多帶幾個已釘住的音節當 bigram 上下文；
                    // 這些音節用鎖定固定，只有視窗內容會改變。
                    let mut ctx_start = left.saturating_sub(ZH_WINDOW_CONTEXT);
                    for seg in &prev.segments {
                        if seg.start < ctx_start
                            && ctx_start < seg.end
                            && (self.edit.is_none() || seg.end <= pin_left)
                        {
                            ctx_start = seg.start;
                        }
                    }
                    let mut ctx_end = (right + ZH_WINDOW_CONTEXT).min(total);
                    for seg in &prev.segments {
                        if seg.start < ctx_end
                            && ctx_end < seg.end
                            && (self.edit.is_none() || seg.start >= pin_right)
                        {
                            ctx_end = seg.end;
                        }
                    }
                    ctx_end = ctx_end.min(total);
                    start = ctx_start.min(total.saturating_sub(1));
                    end = ctx_end.max(start + 1).min(total);
                }
            }
            if start == 0 && end == total {
                pin_left = 0;
                pin_right = total;
            }
        }
        let mut prefix_text = String::new();
        let mut prefix_segments: Vec<crate::decode::Seg> = Vec::new();
        let mut suffix_text = String::new();
        let mut suffix_segments: Vec<crate::decode::Seg> = Vec::new();
        if let Some(prev) = &prev {
            for seg in &prev.segments {
                if start > 0 && seg.end <= start {
                    prefix_text.push_str(&seg.word);
                    prefix_segments.push(seg.clone());
                } else if end < total && seg.start >= end {
                    suffix_text.push_str(&seg.word);
                    suffix_segments.push(seg.clone());
                }
            }
        }
        let window_readings = readings[start..end].to_vec();
        let units: Vec<&str> = window_readings.iter().map(String::as_str).collect();
        let mut window_locks = Self::window_locks(&self.locks, start, end);
        // 已釘住、但落在解碼範圍內當上下文的片段：鎖成原本的詞。
        if let Some(prev) = &prev {
            for seg in &prev.segments {
                let left_context = seg.start >= start && seg.end <= pin_left;
                let right_context = seg.start >= pin_right && seg.end <= end;
                if left_context || right_context {
                    window_locks.insert(
                        seg.start - start,
                        crate::decode::Lock {
                            segmentation: true,
                            word: seg.word.clone(),
                            len: seg.end - seg.start,
                            ..crate::decode::Lock::default()
                        },
                    );
                }
            }
        }
        let window_reading = window_readings.join(" ");
        let window_literal = window_readings.join("");
        #[cfg(test)]
        crate::engine::probe::note_zh_decode();
        let lattice = Lattice::build(&units, &self.lexicon, &self.ctx).ok();
        let reading = readings.join(" ");
        let literal = readings.join("");
        let (window_base, window_segments, hypotheses, suggestion) = if let Some(lattice) = lattice
        {
            let scorer = zh_scorer(&self.ctx, self.zh_lm.as_deref());
            let decoder = zh_decoder(&self.lexicon, &self.ctx, scorer.as_ref());
            // 顯示與候選共用同一份排序：nbest → 個人學習 → rerank。
            let (found, _) = decoder.nbest(&lattice, &window_locks, false, self.max_candidates());
            let mut found = self.rank_zh_hypotheses(found, &window_reading);
            Self::prefer_dictionary_hypothesis(&mut found, &window_literal);
            let (surface, segments) = if let Some(best) = found.first() {
                (best.text.clone(), best.segments.clone())
            } else {
                // nbest 沒有結果時退回解碼器的最佳路徑，至少維持可顯示與可送出。
                let (segs, _) = decoder.best(&lattice, &window_locks, false);
                let conversion = decoder.conversion(&lattice, &segs, Lang::Zh);
                (conversion.surface, segs)
            };
            let (completion, _) = decoder.complete(&lattice, &segments);
            let suggestion = completion.found().then(|| completion.entry.surface.clone());
            let mapped = found
                .into_iter()
                .map(|mut hypothesis| {
                    hypothesis.text = format!("{prefix_text}{}{suffix_text}", hypothesis.text);
                    hypothesis.segments = Self::stitch_segments(
                        &prefix_segments,
                        &hypothesis.segments,
                        start,
                        &suffix_segments,
                    );
                    hypothesis
                })
                .collect();
            (surface, segments, mapped, suggestion)
        } else {
            (
                window_literal.clone(),
                vec![crate::decode::Seg::new(
                    window_literal.clone(),
                    0,
                    window_readings.len(),
                )],
                Vec::new(),
                None,
            )
        };
        let mut display_segments = prefix_segments;
        display_segments.extend(window_segments.iter().map(|seg| crate::decode::Seg {
            start: seg.start + start,
            end: seg.end + start,
            ..seg.clone()
        }));
        display_segments.extend(suffix_segments);
        self.base = format!("{prefix_text}{window_base}{suffix_text}");
        self.segments = Self::segments_of(&display_segments, Lang::Zh, Script::Bopomofo);
        // 刪除一個 unit 後，其餘 unit 的字面與 keys 不變；只有按鍵流仍
        // 完全相同時才套用，下一次真正改讀音就自然失效。
        if let Some((pin_units, pin_spans)) = self.take_pending_unit_override() {
            let pin_keys: String = pin_units.iter().map(|unit| unit.keys.as_str()).collect();
            let keys = self.zh_keys_for_range(0, self.syllables.len());
            if !pin_keys.is_empty() && pin_keys == keys {
                self.base = pin_units.iter().map(|unit| unit.surface.as_str()).collect();
                self.segments = vec![Segment::new(0, self.base.len(), Lang::Zh, Script::Bopomofo)];
                display_segments = vec![crate::decode::Seg::new(
                    self.base.clone(),
                    0,
                    self.syllables.len(),
                )];
                self.unit_override = Some(units::UnitOverride::Applied((pin_units, pin_spans)));
            }
        }
        // 字面插在音節格 `literal_anchor`。用片段路徑把音節格換成
        // 顯示字串的 byte 位置；不能拿 `segments[anchor-1].end`，因為新音節
        // 插在字面之後時，`anchor-1` 指的可能是新的那一段，字面就會被推到
        // 整段結尾（`你好aa你好` 變成 `你好你好aa`）。
        self.literal_offset = if self.literal_anchor == 0 {
            0
        } else {
            let mut byte = 0usize;
            let mut at = None;
            for segment in &display_segments {
                if self.literal_anchor <= segment.start {
                    at = Some(byte);
                    break;
                }
                if self.literal_anchor < segment.end {
                    let offset = self.literal_anchor - segment.start;
                    at = Some(byte + super::segments::byte_at_rune(&segment.word, offset));
                    break;
                }
                byte += segment.word.len();
            }
            at.unwrap_or(self.base.len()).min(self.base.len())
        };
        self.zh_window = Some(ZhWindowState {
            key: ZhWindowKey {
                readings: readings.clone(),
                locks: self.locks.clone(),
                rank_epoch: self.zh_rank_epoch,
            },
            segments: display_segments.clone(),
            unit_count: 0,
            segment_count: 0,
            span: (start, end),
            full: Vec::new(),
            syllable_cands: vec![Vec::new(); syllables.len()],
        });
        self.last_hypotheses = hypotheses.clone();
        let mixed_lane = self.zh_lane;
        let run_units = readings.len();
        let hypotheses: Vec<Candidate> = hypotheses
            .into_iter()
            .map(|hypothesis| {
                let source = if hypothesis.text == literal {
                    CandidateSource::Literal
                } else {
                    CandidateSource::Lexicon
                };
                Candidate::new(hypothesis.text, reading.clone(), hypothesis.cost, source)
                    // 整段重解的候選覆蓋整個 run；注音 lane 的 unit 與音節
                    // 一一對應，所以 unit 數就是讀音數。
                    .with_span(run_units)
                    .with_start(0)
                    .with_language(crate::candidate::LanguageId::Zh)
            })
            .collect();
        let mut set = CandidateSet::from_hypotheses(
            self.base.clone(),
            self.max_candidates(),
            SurfaceMatch::Exact,
            hypotheses,
        );
        // 模糊音插在字面讀音前；只跳過已存在的字面，不做整份去重。
        // 只對視窗尾端那一個詞算近音；前面已釘住的讀音不重跑。
        let mut fuzzy_start = if start == 0 && self.edit.is_none() {
            0
        } else {
            end.saturating_sub(1)
        };
        if start > 0 {
            for seg in &display_segments {
                if seg.start < fuzzy_start && fuzzy_start < seg.end {
                    fuzzy_start = seg.start;
                }
            }
        }
        let mut fuzzy_prefix = String::new();
        let mut fuzzy_suffix = String::new();
        if start > 0 {
            for seg in &display_segments {
                if seg.end <= fuzzy_start {
                    fuzzy_prefix.push_str(&seg.word);
                } else if seg.start >= end {
                    fuzzy_suffix.push_str(&seg.word);
                }
            }
        }
        let fuzzy_readings = readings[fuzzy_start..end].to_vec();
        // 單詞的近音／變調候選插在顯示字前；整句重解（沒有詞典讀音、
        // 讀音尾帶 `?`）不是讀音容錯，留在尾端，不要擠掉正常的同音候選。
        let (words, sentences): (Vec<_>, Vec<_>) = self
            .fuzzy_candidates(&fuzzy_readings)
            .into_iter()
            .partition(|candidate| !candidate.reading.ends_with('?'));
        let decorate = |mut candidate: Candidate| {
            if start > 0 {
                candidate.surface = format!("{fuzzy_prefix}{}{fuzzy_suffix}", candidate.surface);
            }
            candidate.reading = reading.clone();
            // 模糊音候選接回整段 run 後，範圍就是整段：前面補了 prefix、
            // 讀音換成整段讀音，`span`/`start` 也一起換。
            candidate.span = run_units;
            candidate.start = 0;
            candidate.language = crate::candidate::LanguageId::Zh;
            candidate
        };
        let near: Vec<Candidate> = words.into_iter().map(decorate).collect();
        let far: Vec<Candidate> = sentences.into_iter().map(decorate).collect();
        set.insert_before_unique(&self.base.clone(), near);
        set.append_unique(far);
        // 尾端差一個符號的完整詞：一般候選只是顯示，選了才改字。
        let phonetic = self.phonetic_candidates(&display_segments);
        set.append_unique(phonetic);
        // Mixed 的純注音顯示沿用混打管線：整段沒有詞可解時，若模糊音候選
        // 有真字就顯示那個字，而不是留一串注音。截斷不影響第一項。
        if mixed_lane && self.base == literal {
            if let Some(first) = set.first_surface().map(str::to_string) {
                if first.chars().next().is_some_and(is_han) {
                    self.base = first;
                    self.segments =
                        vec![Segment::new(0, self.base.len(), Lang::Zh, Script::Bopomofo)];
                }
            }
        }
        // 顯示字必須就是第一候選；模糊音或字面候選插在前面時把顯示字移回
        // 第一項，兩條路徑才不會再各說各話。
        self.candidates = set
            .assemble(AssemblyOptions {
                display_first: true,
            })
            .into_candidates();
        // 原始輸入候選只在清單不會被修剪時由這裡插入（開窗、有未完成注音
        // 或片段窗）；修剪路徑由 `trim_zh_candidate_range` 依游標插入。
        // 粒度是游標所在音節的按鍵，位置照分數，不固定第 2 項。
        let trimmed = self.edit.is_none() && !self.candidate_window && self.pending.is_empty();
        if !trimmed {
            self.insert_cursor_raw_candidate();
        }
        if self.candidates.len() > self.max_candidates() {
            self.candidates.truncate(self.max_candidates());
        }
        // 混打管線把一段連續注音當一個片段（`字字`），純注音模式則照詞切。
        // Mixed 的組字字串沿用前者：相鄰同字面、中間沒有空白打斷的片段合併。
        if mixed_lane && self.segments.len() == display_segments.len() {
            let mut merged: Vec<Segment> = Vec::with_capacity(self.segments.len());
            for (index, segment) in std::mem::take(&mut self.segments).into_iter().enumerate() {
                let boundary = display_segments[index].start;
                let joinable = self.zh_run_breaks.binary_search(&boundary).is_err();
                if let Some(last) = merged.last_mut() {
                    if joinable
                        && last.mode == segment.mode
                        && last.script == segment.script
                        && self.base.get(last.start..last.end)
                            == self.base.get(segment.start..segment.end)
                    {
                        last.end = segment.end;
                        continue;
                    }
                }
                merged.push(segment);
            }
            self.segments = merged;
        }
        self.suggestion = suggestion;
        if let Some(edit) = self.edit {
            if edit.len > 0 && edit.start.saturating_add(edit.len) <= syllables.len() {
                self.candidates = self.window_candidates(edit);
            }
        } else if !self.candidate_window && self.pending.is_empty() {
            // Model A 候選範圍（I-7）：整段顯示仍由上面的解碼決定，但未開窗的
            // 清單只涵蓋游標 .. 組字結尾。整段候選已在本鍵解碼好，這裡只把前後
            // 片段的字面剝掉，不重跑一次解碼（避免每鍵雙倍成本）。整段清單另存
            // 進視窗快取；游標移動後只重新修剪它，不重新解碼。
            if let Some(state) = self.zh_window.as_mut() {
                state.full = self.candidates.clone();
            }
            self.trim_zh_candidate_range(&display_segments, syllables.len());
        }
        // 尚未完成的注音也是組字的一部分；片段要覆蓋整個 preedit。
        if !self.pending.is_empty() {
            let start = self.base.len();
            self.segments.push(Segment::new(
                start,
                start + self.pending.len(),
                Lang::Zh,
                Script::Bopomofo,
            ));
        }
        // 所有權寫回點：語言無關模型只在這一步承接新的顯示片段。
        self.sync_composition_zh(&readings, &display_segments);
    }

    /// 游標移動後按需重建：用快取的整段清單重新修剪範圍，不重新解碼。
    ///
    /// `ArrowLeft`／`ArrowRight` 只移游標並標記清單失效；真正需要清單時
    /// （同鍵快照、選字、開窗）才走這裡。讀音與鎖定沒變時沿用
    /// [`Session::reuse_zh_window`] 的快取，只把字面修剪與單音節候選接合重算。
    /// 視窗開著或還有未完成注音時清單由其他路徑管理，不動作。
    fn retrim_zh_candidates(&mut self) {
        if self.candidate_window || !self.pending.is_empty() {
            return;
        }
        let Some(state) = self.zh_window.as_ref() else {
            return;
        };
        let syllables = self.syllables.len();
        if syllables == 0 {
            return;
        }
        // 整段清單沒存過（那次重建時視窗開著或還有未完成注音）時不要清空
        // 清單；等下一次完整重建再修剪。
        if state.full.is_empty() && !self.candidates.is_empty() {
            return;
        }
        let display_segments = state.segments.clone();
        self.candidates = state.full.clone();
        self.trim_zh_candidate_range(&display_segments, syllables);
    }

    /// 把整段清單修剪成游標 .. 組字結尾範圍（Model A、I-7）。
    ///
    /// `self.candidates` 必須是尚未修剪的整段清單（本鍵解碼結果或
    /// [`ZhWindowState::full`]）。游標在中間且範圍涵蓋兩個以上音節時，整段
    /// nbest 只有覆蓋整段的假設，另接範圍內各音節的單音節候選（重用
    /// [`Session::zh_syllable_candidates`] 的解碼，逐音節快取）；依分數排序，
    /// 短候選不會被長候選擠掉。
    fn trim_zh_candidate_range(
        &mut self,
        display_segments: &[crate::decode::Seg],
        syllables: usize,
    ) {
        let Some((start, end)) = self.zh_candidate_range(display_segments) else {
            return;
        };
        let count = syllables;
        // 游標在中間且範圍有兩個以上音節：整段假設之外的單音節候選要接進來。
        // 游標在結尾時範圍就是最後一個片段，清單本身已是單音節候選，不重接。
        let inject = self.zh_cell() < count && end >= start + 2;
        let mut list: Vec<Candidate> = Vec::new();
        let mut spans: Vec<Option<(usize, usize)>> = Vec::new();
        if start > 0 || end < count {
            let mut prefix = String::new();
            let mut suffix = String::new();
            let mut aligned = true;
            for segment in display_segments {
                if segment.end <= start {
                    prefix.push_str(&segment.word);
                } else if segment.start >= end {
                    suffix.push_str(&segment.word);
                } else if segment.start < start || segment.end > end {
                    // 游標落在詞中間：畫面前段是半個詞，剝不準；
                    // 保留整段清單，不猜。
                    aligned = false;
                }
            }
            if aligned {
                for candidate in &self.candidates {
                    let Some(surface) = strip_range_surface(&candidate.surface, &prefix, &suffix)
                    else {
                        // 剝不準：字面／原始輸入候選跳過（範圍的原始輸入
                        // 另行插入）。其餘是涵蓋游標左側、需要整串讀音才成立
                        // 的整詞候選（讀音容錯的成詞、別種分段），保留原字面、
                        // 範圍記成 `None`（整段送出），不因游標範圍縮小而消失。
                        if candidate.source == CandidateSource::Literal {
                            continue;
                        }
                        if list.iter().any(|item| item.surface == candidate.surface) {
                            continue;
                        }
                        list.push(candidate.clone());
                        spans.push(None);
                        continue;
                    };
                    if surface.is_empty() || list.iter().any(|item| item.surface == surface) {
                        continue;
                    }
                    let mut item = candidate.clone();
                    item.surface = surface;
                    list.push(item);
                    spans.push(Some((start, end)));
                }
                // 原始輸入候選在整個修剪完成後依游標插入（見函式尾端），
                // 這裡不再固定排第二項。
                // 整段尾巴差一個符號的完整詞是既有行為（`phoneticWindow`）；
                // 它涵蓋整段組字，逐項範圍記成 `None`（整段送出），不因
                // 游標範圍縮小而消失。
                for candidate in self.phonetic_candidates(display_segments) {
                    if list.iter().any(|item| item.surface == candidate.surface) {
                        continue;
                    }
                    let len = candidate.reading.split_whitespace().count();
                    let from = count.saturating_sub(len);
                    spans.push((from > start).then_some((from, count)));
                    list.push(candidate);
                }
            }
        } else if inject {
            // 游標 .. 組字結尾就是整段：清單原樣保留，只接單音節候選；
            // 每一項的範圍都明記，選字才只送出候選自己的 span。
            list = std::mem::take(&mut self.candidates);
            spans = vec![Some((start, end)); list.len()];
        } else {
            // 游標在結尾且範圍就是整段：清單原樣保留；範圍欄位不設，
            // 選字沿用讀音反推（原本行為）。
            list = std::mem::take(&mut self.candidates);
        }
        if inject && !list.is_empty() {
            self.merge_syllable_inserts(&mut list, &mut spans, start, end);
        }
        if !list.is_empty() {
            list.truncate(self.max_candidates());
            self.candidates = list;
            if !spans.is_empty() {
                spans.truncate(self.candidates.len());
                // 修剪後的範圍才是真正要送出的 unit 範圍：`None` 代表整段。
                // 候選自己的 `span`/`start` 一起補成這份範圍，兩者永遠一致。
                for (candidate, span) in self.candidates.iter_mut().zip(&spans) {
                    let (start, span) = span.unwrap_or((0, count));
                    candidate.start = start;
                    candidate.span = span.saturating_sub(start);
                    candidate.language = crate::candidate::LanguageId::Zh;
                }
                self.candidate_spans = Some(spans);
            }
            // 原始輸入候選：游標所在音節的按鍵，位置照分數。
            self.insert_cursor_raw_candidate();
        } else if !self.candidates.is_empty() {
            // 剝不準（片段邊界對不上）：整段清單原樣保留，原始輸入候選
            // 照樣接在分數位置。
            self.insert_cursor_raw_candidate();
        }
    }

    /// 把游標所在音節的原始輸入候選插進清單；位置由分數決定。
    ///
    /// 按鍵只取游標所在音節（[`Session::zh_syllable_key`]）；按鍵拿不到
    /// （沒有記錄、Rebuilt 等）時不出這個候選，也不退回整段按鍵。位置照
    /// 一般候選排序：跳過 [0] 目前值，插在第一項「分數不低於它」的候選之
    /// 前（`>=`，等分時排在既有候選前面，維持原本「原始輸入靠前」的穩定
    /// 順序）；分數比它低的候選（學習／rerank 給的負成本）會排在它前面。
    /// `candidate_spans` 存在時範圍記成該音節自己，選字只送出這一個音節。
    fn insert_cursor_raw_candidate(&mut self) {
        let Some(at) = self.zh_cursor_syllable() else {
            return;
        };
        let raw = self.zh_syllable_key(at);
        if raw.is_empty()
            || raw == self.base
            || self.candidates.iter().any(|item| item.surface == raw)
        {
            return;
        }
        let reading = self.zh_readings(&self.syllables[at..at + 1]).join(" ");
        let candidate = Candidate::new(raw, reading, 0, CandidateSource::Literal)
            // 原始輸入只送出游標所在的那一個音節。
            .with_span(1)
            .with_start(at)
            .with_language(crate::candidate::LanguageId::Zh);
        let position = self
            .candidates
            .iter()
            .skip(1)
            .position(|item| item.cost >= candidate.cost)
            .map_or(self.candidates.len(), |offset| offset + 1);
        self.candidates.insert(position, candidate);
        if let Some(spans) = self.candidate_spans.as_mut() {
            spans.insert(position, Some((at, at + 1)));
        }
        // 插入後仍守候選上限；原始輸入排在前段，被截掉的是尾端成本最高的。
        if self.candidates.len() > self.max_candidates() {
            self.candidates.truncate(self.max_candidates());
            if let Some(spans) = self.candidate_spans.as_mut() {
                spans.truncate(self.candidates.len());
            }
        }
    }

    /// 把範圍內各音節的單音節候選依分數接進清單。
    ///
    /// 解碼重用 [`Session::zh_syllable_candidates`]（與 `window_candidates`
    /// 同一條）；同一組讀音只解一次，快取在 [`ZhWindowState::syllable_cands`]，
    /// 方向鍵往返沿用。每一項的範圍是該音節自己；插入點在推薦段（跳過 [0]
    /// 顯示字；原始輸入候選其後才依分數插入）中分數較高的第一項之前，分數
    /// 相同保持既有順序。
    fn merge_syllable_inserts(
        &mut self,
        list: &mut Vec<Candidate>,
        spans: &mut Vec<Option<(usize, usize)>>,
        start: usize,
        end: usize,
    ) {
        let readings: Vec<String> = self
            .zh_window
            .as_ref()
            .map(|state| state.key.readings.clone())
            .unwrap_or_default();
        let mut inserts: Vec<(Candidate, (usize, usize))> = Vec::new();
        for (index, reading) in readings
            .iter()
            .enumerate()
            .take(end.min(readings.len()))
            .skip(start)
        {
            let cached = self
                .zh_window
                .as_ref()
                .and_then(|state| state.syllable_cands.get(index).cloned());
            let candidates = match cached {
                Some(candidates) if !candidates.is_empty() => candidates,
                _ => {
                    let candidates = self.zh_syllable_candidates(reading);
                    if let Some(state) = self.zh_window.as_mut() {
                        if let Some(slot) = state.syllable_cands.get_mut(index) {
                            *slot = candidates.clone();
                        }
                    }
                    candidates
                }
            };
            inserts.extend(
                candidates
                    .into_iter()
                    // `zh_syllable_candidates` 只知道自己解一個音節；起點由這裡
                    // 依音節索引補上，span 保持 1。
                    .map(|candidate| (candidate.with_start(index), (index, index + 1))),
            );
        }
        inserts.sort_by_key(|(candidate, _)| candidate.cost);
        for (candidate, span) in inserts {
            if list.iter().any(|item| item.surface == candidate.surface) {
                continue;
            }
            let at = list
                .iter()
                .skip(1)
                .position(|item| item.cost > candidate.cost)
                .map_or(list.len(), |offset| offset + 1);
            list.insert(at, candidate);
            spans.insert(at, Some(span));
        }
    }

    /// 游標所在片段的候選；整段解碼只負責顯示，選字由這份清單決定。
    ///
    /// 只解碼 `edit.start..edit.start + edit.len` 的讀音，因此換詞長會直接換掉
    /// 候選。這一段已有鎖定時把鎖定的詞排第一，讓 `keepCandidates` 看得到剛
    /// 換上的字。
    pub(super) fn window_candidates(&self, edit: EditWindow) -> Vec<Candidate> {
        let end = edit
            .start
            .saturating_add(edit.len)
            .min(self.syllables.len());
        if edit.start >= end {
            return Vec::new();
        }
        let readings = self.zh_readings(&self.syllables[edit.start..end]);
        let reading = readings.join(" ");
        // 鎖定的詞就是目前顯示值；沒鎖定時用這一段自己的最佳解。
        let current = match self.locks.get(&edit.start) {
            Some(lock) if lock.len == edit.len => lock.word.clone(),
            _ => self.decode_reading(&reading),
        };
        // 原始輸入用讀音傳進去，由共用排序還原成按鍵（多音節時就是整段
        // 按鍵）；第一項固定是目前值，第二項是原始輸入。這裡要傳實際按鍵
        // （`ij3`），不能先轉成正規順序，否則候選的原始輸入會錯。
        let raw = self.zh_keys_for_range(edit.start, end - edit.start);
        let raw = if raw.is_empty() {
            readings.join("")
        } else {
            raw
        };
        let (mut candidates, _) = self.zh_choice_candidates(&reading, &raw, &current, Some(edit));
        // 所有對外路徑共用同一個 200 硬上限；片段窗也一樣，截斷只砍尾端。
        candidates.truncate(super::DEFAULT_MAX_CANDIDATES);
        candidates
    }

    /// 目前音節要交給詞格的讀音。
    ///
    /// 聲調選填開啟時，沒有聲調的音節展開成五個聲調，從組合中挑成本最低的
    /// 一條；組合數超過上限（長句）時維持原樣，避免指數爆炸。
    pub(super) fn zh_readings(&self, syllables: &[Syllable]) -> Vec<String> {
        let exact: Vec<String> = syllables
            .iter()
            .map(|syllable| syllable.as_str().to_string())
            .collect();
        if !self.config.toneless {
            return exact;
        }
        let rows: Vec<Vec<String>> = syllables
            .iter()
            .map(|syllable| {
                if syllable.tone() != 1 {
                    return vec![syllable.as_str().to_string()];
                }
                (1..=5)
                    .map(|tone| syllable.with_tone(tone).as_str().to_string())
                    .collect()
            })
            .collect();
        let combinations: usize = rows.iter().map(Vec::len).product();
        if combinations == 0 || combinations > TONELESS_COMBINATIONS {
            return exact;
        }
        let mut best: Option<(i32, Vec<String>)> = None;
        let mut index = vec![0usize; rows.len()];
        loop {
            let readings: Vec<String> = rows
                .iter()
                .zip(index.iter())
                .map(|(row, &i)| row[i].clone())
                .collect();
            let units: Vec<&str> = readings.iter().map(String::as_str).collect();
            if let Ok(lattice) = Lattice::build(&units, &self.lexicon, &self.ctx) {
                let scorer = zh_scorer(&self.ctx, self.zh_lm.as_deref());
                let decoder = zh_decoder(&self.lexicon, &self.ctx, scorer.as_ref());
                let (_, cost) = decoder.best(&lattice, &Locks::new(), false);
                if best.as_ref().is_none_or(|(best_cost, _)| cost < *best_cost) {
                    best = Some((cost, readings));
                }
            }
            let mut at = index.len();
            loop {
                if at == 0 {
                    return best.map(|(_, readings)| readings).unwrap_or(exact);
                }
                at -= 1;
                index[at] += 1;
                if index[at] < rows[at].len() {
                    break;
                }
                index[at] = 0;
            }
        }
    }

    /// 依固定替身設定重排：偏好字串命中時扣掉換算後的成本。
    pub(super) fn apply_rerank(
        hypotheses: &mut [crate::decode::Hypothesis],
        options: &RerankOptions,
    ) {
        let score = if options.prefer_score > 0.0 {
            options.prefer_score
        } else {
            10.0
        };
        let bonus = (options.weight * score * 1000.0).round() as i32;
        hypotheses.sort_by_key(|hypothesis| {
            let preferred = options
                .prefer
                .iter()
                .any(|text| hypothesis.text.contains(text));
            if preferred {
                hypothesis.cost.saturating_sub(bonus)
            } else {
                hypothesis.cost
            }
        });
    }

    /// 讀音容錯候選：把已完成的音節換成近音／變調／輕聲讀音，取候選補進清單。
    pub(super) fn fuzzy_candidates(&self, readings: &[String]) -> Vec<Candidate> {
        let cached = self
            .fuzzy_cache
            .borrow()
            .as_ref()
            .filter(|(key, _)| key.as_slice() == readings)
            .map(|(_, candidates)| candidates.clone());
        if let Some(candidates) = cached {
            return candidates;
        }
        let candidates = self.compute_fuzzy_candidates(readings);
        self.fuzzy_cache
            .borrow_mut()
            .replace((readings.to_vec(), candidates.clone()));
        candidates
    }

    fn compute_fuzzy_candidates(&self, readings: &[String]) -> Vec<Candidate> {
        super::cand_pool::note_fuzzy_call();
        let variants = self.near_variants(readings);
        if variants.len() < 2 {
            return Vec::new();
        }
        let original = readings.join(" ");
        let plain: Vec<Vec<String>> = variants
            .iter()
            .map(|(variant, _)| variant.clone())
            .collect();
        // 近音變體固定先試常駐 pool；任務太短、pool 忙或沒有多個變體時
        // `try_decode_variants` 回 `None`，改走序列路徑。兩條路徑共用同一個
        // 變體解碼，平行批次依索引回傳，下面再照序列版順序去重與排序，因此
        // 輸出逐項相同。
        let mut decoded = super::cand_pool::try_decode_variants(
            &plain,
            &original,
            &self.lexicon,
            self.zh_lm.as_ref(),
            &self.ctx,
        )
        .unwrap_or_else(|| self.decode_fuzzy_variants(&plain, &original));
        // 扣分加在解碼成本上，讓變調／輕聲候選排在原讀音與模糊音後面。
        Self::apply_near_penalties(&mut decoded, &variants);
        Self::finish_fuzzy(decoded)
    }

    /// 把每個變體的扣分加到解出來的成本上。
    fn apply_near_penalties(decoded: &mut [Option<Candidate>], variants: &[(Vec<String>, i32)]) {
        for (slot, (_, penalty)) in decoded.iter_mut().zip(variants) {
            if let Some(candidate) = slot {
                candidate.cost = candidate.cost.saturating_add(*penalty);
            }
        }
    }

    /// 展開讀音容錯變體；第一項永遠是原讀音。
    ///
    /// 每個位置先放原音節，再放模糊音（扣分不變，維持既有行為），最後放
    /// 三聲變調與輕聲回推。後兩者只在多音節視窗生效，而且整個視窗讀音
    /// 必須真的在詞庫裡，避免替一般陽平詞製造假候選。
    fn near_variants(&self, readings: &[String]) -> Vec<(Vec<String>, i32)> {
        let mut variants: Vec<(Vec<String>, i32)> = vec![(Vec::new(), 0)];
        for (index, reading) in readings.iter().enumerate() {
            let mut alternatives = vec![(reading.clone(), 0)];
            for &(left, right) in &self.config.fuzzy_pairs {
                for (from, to) in [(left, right), (right, left)] {
                    if reading.contains(from) {
                        let swapped: String = reading
                            .chars()
                            .map(|ch| if ch == from { to } else { ch })
                            .collect();
                        if !alternatives.iter().any(|(alt, _)| alt == &swapped) {
                            alternatives.push((swapped, 0));
                        }
                    }
                }
            }
            if readings.len() > 1 {
                if let Some(third) = self.tone3_alternative(readings, index) {
                    alternatives.push((third, log10_cost(TONE3_DELTA_LOG10)));
                }
                for neutral in self.neutral_alternatives(reading) {
                    alternatives.push((neutral, log10_cost(NEUTRAL_DELTA_LOG10)));
                }
            }
            let mut next = Vec::new();
            for (prefix, prefix_penalty) in &variants {
                for (alternative, penalty) in &alternatives {
                    let mut variant = prefix.clone();
                    variant.push(alternative.clone());
                    next.push((variant, prefix_penalty.saturating_add(*penalty)));
                }
            }
            variants = next;
            if variants.len() > NEAR_COMBINATIONS {
                variants.sort_by_key(|(_, penalty)| *penalty);
                variants.truncate(NEAR_COMBINATIONS);
            }
        }
        // 有扣分的變體要整段讀音真的存在才保留；原讀音與模糊音維持原行為。
        variants.retain(|(variant, penalty)| {
            *penalty == 0 || !self.lexicon.lookup(&variant.join(" ")).is_empty()
        });
        variants
    }

    /// 三聲變調回推：`ˊ` 後接三聲或輕聲尾時，詞庫原本的讀音是 `ˇ`。
    fn tone3_alternative(&self, readings: &[String], index: usize) -> Option<String> {
        let syllable = Syllable::parse(&readings[index]).ok()?;
        if syllable.tone() != 2 {
            return None;
        }
        let next_tone = readings[index + 1..]
            .iter()
            .filter_map(|reading| Syllable::parse(reading).ok())
            .find(|next| next.tone() != 2)?
            .tone();
        if next_tone != 3 && next_tone != 5 {
            return None;
        }
        let third = syllable.with_tone(3);
        (!self.lexicon.lookup(third.as_str()).is_empty()).then(|| third.as_str().to_string())
    }

    /// 輕聲回推：詞庫沒有輕聲讀音時，依序試 X／Xˊ／Xˇ／Xˋ。
    fn neutral_alternatives(&self, reading: &str) -> Vec<String> {
        let Ok(syllable) = Syllable::parse(reading) else {
            return Vec::new();
        };
        if syllable.tone() != 5 {
            return Vec::new();
        }
        (1..=4)
            .map(|tone| syllable.with_tone(tone))
            .filter(|alternative| !self.lexicon.lookup(alternative.as_str()).is_empty())
            .map(|alternative| alternative.as_str().to_string())
            .collect()
    }

    /// 依序列版規則去重並穩定排序。
    fn finish_fuzzy(decoded: Vec<Option<Candidate>>) -> Vec<Candidate> {
        let mut out: Vec<Candidate> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for candidate in decoded.into_iter().flatten() {
            if seen.contains(&candidate.surface) {
                continue;
            }
            seen.push(candidate.surface.clone());
            out.push(candidate);
        }
        out.sort_by_key(|candidate| candidate.cost);
        out
    }

    /// 序列解一組模糊音變體；decoder 只建立一次，與平行化前的路徑相同。
    fn decode_fuzzy_variants(
        &self,
        variants: &[Vec<String>],
        original: &str,
    ) -> Vec<Option<Candidate>> {
        let scorer = zh_scorer(&self.ctx, self.zh_lm.as_deref());
        let decoder = zh_decoder(&self.lexicon, &self.ctx, scorer.as_ref());
        variants
            .iter()
            .enumerate()
            .map(|(index, variant)| {
                if index == 0 {
                    return None;
                }
                super::cand_pool::decode_variant_with(
                    &decoder,
                    variant,
                    original,
                    self.lexicon.as_ref(),
                )
            })
            .collect()
    }

    pub(super) fn rebuild_ja(&mut self) {
        self.pending = self.romaji.pending().to_string();
        let units = self.romaji.units().to_vec();
        let reading: String = units.iter().map(Unit::as_str).collect();
        if reading.is_empty() {
            self.ja_delete_surface = None;
            self.composition.clear();
            return;
        }
        if self.live.is_some() {
            self.rebuild_ja_live(&units);
            return;
        }
        self.ja_delete_surface = None;
        let Some(decoder) = self.config.ja.clone() else {
            self.base = reading;
            self.sync_composition_ja();
            return;
        };
        let ctx = JaContext {
            left: self.committed.clone(),
            right: String::new(),
        };
        let chars: Vec<char> = reading.chars().collect();
        // 門檻訊號取學習排序前的統計結果，與 gating 實驗一致；學習排序在
        // 下面才套用，不影響這裡的成本與平均候選數。
        let (mut results, gate) = decode_with_gate(&decoder, &chars, &ctx, self.max_candidates());
        self.rank_ja_learning(&mut results, &ctx.left);
        let Some(best) = results.first() else {
            self.base = reading;
            self.sync_composition_ja();
            return;
        };
        let baseline = best.surface();
        // 門檻沿用 gating 實驗的訊號：只看最前面兩條原始路徑，詞面相同就
        // 視為沒有備案、一定觸發。這與候選清單的 N-best 分開算。
        let needs_neural = self.config.ja_neural.enabled && self.config.ja_neural.runtime.is_some();
        let (statistical_cost, runner_up_cost, mean_candidates) = if needs_neural {
            (
                gate.statistical_cost,
                gate.runner_up_cost,
                gate.mean_candidates,
            )
        } else {
            (
                best.conversion().cost,
                results.get(1).map(|result| result.conversion().cost),
                1.0,
            )
        };
        // 統計結果先算好；只有門檻命中且通過驗證才換成神經輸出。
        //
        // 組字中的未知詞 fallback 會讓半截讀音（例如「きょ」）也產生一條
        // 路徑；那不是完整轉換，送模型只會每鍵呼叫一次。半截讀音的判定
        // 放在 `neural::maybe_convert` 內，與逐字変換共用同一條規則。
        let decision = neural::maybe_convert(
            &self.config.ja_neural,
            &NeuralInput {
                reading: &reading,
                left: &ctx.left,
                right: &ctx.right,
                statistical: &baseline,
                statistical_cost,
                runner_up_cost,
                mean_candidates,
                epoch: self.epoch,
            },
        );
        let replaced = decision.accepted_surface().map(str::to_string);
        self.base = replaced.clone().unwrap_or(baseline);
        self.segments = if replaced.is_some() {
            // 神經輸出沒有詞邊界；整段當一個文節，避免片段範圍對不上。
            vec![Segment::new(0, self.base.len(), Lang::Ja, Script::Kana)]
        } else {
            best.conversion().segments
        };
        let pos_table = decoder.pos_table();
        let run_units = units.len();
        let mut hypotheses: Vec<Candidate> = results
            .iter()
            .map(|result| {
                let conversion = result.conversion();
                let mut candidate = Candidate::new(
                    conversion.surface,
                    reading.clone(),
                    conversion.cost,
                    CandidateSource::Lexicon,
                )
                // 整段日文轉換的候選覆蓋整個 run。
                .with_span(run_units)
                .with_start(0)
                .with_language(crate::candidate::LanguageId::Ja);
                if let (Some(id), Some(table)) = (result.pos_id(), pos_table.clone()) {
                    candidate = candidate.with_pos(id, table);
                }
                candidate
            })
            .collect();
        if let (Some(surface), Some(candidate)) = (replaced, hypotheses.first_mut()) {
            // 顯示與提交都走候選清單，第一名必須跟著換；字面已不是原本的
            // 詞條，詞性一併清掉，避免顯示上一筆的詞性。
            candidate.surface = surface;
            candidate.clear_pos();
        }
        self.candidates = CandidateSet::from_hypotheses(
            self.base.clone(),
            self.max_candidates(),
            SurfaceMatch::Exact,
            hypotheses,
        )
        .assemble(AssemblyOptions::default())
        .into_candidates();
        self.last_ja_results = results;
        self.sync_composition_ja();
        self.insert_ja_raw_candidate();
    }

    /// 日文候選的 `[1]` 固定是游標所在讀音單位的原始羅馬字；`[0]` 已由
    /// `show_first()` 排好。
    ///
    /// かな、漢字或変換結果都不影響這一項；原始輸入只取游標所在的那一個
    /// 讀音單位（`今日` → `kyou`、`私詩` 的 `詩` → `shi`），不是整串 run。
    /// 該單位的按鍵拿不到（Rebuilt 等）時不插這一項，不退回整段。
    fn insert_ja_raw_candidate(&mut self) {
        let Some((index, raw, reading)) = self.ja_cursor_raw_unit() else {
            return;
        };
        if raw.is_empty() || raw == self.base {
            return;
        }
        let second = self
            .candidates
            .get(1)
            .map(|candidate| candidate.surface.as_str());
        if second != Some(raw.as_str()) {
            self.candidates.insert(
                1,
                Candidate::new(raw, reading, 0, CandidateSource::Literal)
                    // 原始羅馬字只送出遊標所在的那一個讀音 unit。
                    .with_span(1)
                    .with_start(index)
                    .with_language(crate::candidate::LanguageId::Ja),
            );
        }
        if self.candidates.len() > self.max_candidates() {
            self.candidates.truncate(self.max_candidates());
        }
        let last = self.candidates.len().saturating_sub(1);
        if self.candidates.len() > 2 && self.candidates[last].surface == self.candidates[1].surface
        {
            self.candidates.pop();
        }
    }

    /// 游標所在日文讀音單位的原始羅馬字與讀音。
    ///
    /// 讀音單位沿用 provenance 的切法：一個顯示 unit 的 `reading` 對應它
    /// 在 `romaji.units()` 涵蓋的かな。游標在結尾時取最後一個 unit。
    /// unit 沒有按鍵（Rebuilt）、不是日文或 reading 為空時回 `None`，
    /// 讓呼叫端直接略過原始輸入候選。
    pub(super) fn ja_cursor_raw_candidate(&self) -> Option<(String, String)> {
        self.ja_cursor_raw_unit()
            .map(|(_, raw, reading)| (raw, reading))
    }

    /// [`Self::ja_cursor_raw_candidate`] 加上該讀音單位在 run 內的 unit 索引。
    ///
    /// `span`/`start` 要填真正的範圍；索引與游標判定共用同一份 provenance 掃描。
    fn ja_cursor_raw_unit(&self) -> Option<(usize, String, String)> {
        let computed = self.compute_units().0;
        let units = if computed.is_empty() {
            &self.units
        } else {
            &computed
        };
        if units.is_empty() {
            return None;
        }
        let rune = self.cursor_runes();
        let mut at = 0usize;
        let mut chosen: Option<usize> = None;
        for (index, unit) in units.iter().enumerate() {
            let width = unit.surface.chars().count();
            if rune < at + width {
                chosen = Some(index);
                break;
            }
            at += width;
        }
        let index = chosen.unwrap_or(units.len().saturating_sub(1));
        let unit = units.get(index)?;
        if unit.lang != Lang::Ja || unit.meta == DisplayUnitMeta::Rebuilt || unit.keys.is_empty() {
            return None;
        }
        let reading = unit.reading.clone().unwrap_or_else(|| unit.surface.clone());
        Some((index, unit.keys.clone(), reading))
    }

    /// 弱負向訊號：選了非學習候選時，對前面被跳過的學習詞記一次跳過。
    ///
    /// 選到的詞若是學過的，等同使用者把它選回來，清掉跳過計數（自我修復）。
    /// 跳過只降權，不刪除；累積到 [`crate::personal::SKIP_LIMIT`] 次才不再
    /// 自動排第一。
    pub(super) fn note_candidate_skips(&mut self, index: usize, chosen: &str) {
        self.personal.clear_skip(chosen);
        if self.personal.is_learned(chosen) {
            return;
        }
        let skipped: Vec<String> = self
            .candidates
            .iter()
            .take(index)
            .filter(|candidate| self.personal.is_learned(&candidate.surface))
            .map(|candidate| candidate.surface.clone())
            .collect();
        for word in skipped {
            self.personal.note_skip(&word);
        }
    }

    /// 依共用的日文學習資料重排 N-best；學習關閉時維持統計順序。
    ///
    /// 排序之後套用弱負向訊號：被反覆跳過的整句不再自動排第一，但仍在候選
    /// 清單裡。加上 [`crate::personal::SKIP_LIMIT`] 的判定在個人資料層，這裡
    /// 只負責把統計排序的第一名往後移一格。
    pub(super) fn rank_ja_learning(&mut self, results: &mut [JaResult], left: &str) {
        if !self.config.learning {
            return;
        }
        let learning = ja_personal::UnifiedLearning::new(&self.personal);
        learning.rank_results(results, left);
        if results.len() > 1 {
            let top = results[0].surface().to_string();
            if self.personal.skip_count(&top) >= crate::personal::SKIP_LIMIT {
                results.swap(0, 1);
            }
        }
    }

    /// 逐字変換開啟時的日文重建：把讀音送進控制器，依決定畫出結果。
    pub(super) fn rebuild_ja_live(&mut self, units: &[Unit]) {
        let reading: String = units.iter().map(Unit::as_str).collect();
        // 先讓 `Composition` 判定這次編輯保留了哪些 User 片段，再推給控制器；
        // 控制器的清單只是快取，不自己決定所有權。
        let previous = self.composition.reading(Lang::Ja);
        let common = super::composition::common_prefix_units(&previous, &reading);
        self.composition.retain_units_through(Lang::Ja, common);
        // 刪除後剩下的可見字面先固定成 User 片段，逐字変換才不會把 `わし`
        // 重新轉成 `はし`。只凍結刪除後的畫面，不重設整段組字。
        if let Some(surface) = self.ja_delete_surface.take() {
            if !units.is_empty() && !surface.is_empty() {
                self.composition
                    .mark_user_units(Lang::Ja, 0, units.len(), &reading, &surface);
            }
        }
        self.sync_ja_users();
        // 逐字変換只轉換尚未鎖定的尾端，但跨句文脈仍要跟 sentence 路徑一樣
        // 看到已送出的左文；鎖定的前綴由 `Live::convert_context()` 另外補上。
        let ctx = JaContext {
            left: self.committed.clone(),
            right: String::new(),
        };
        let plan = match &mut self.live {
            Some(live) => live.input(units, &ctx, self.epoch),
            None => return,
        };
        let reading_changed = previous != reading;
        self.apply_live_plan(&plan, units, &reading);
        if reading_changed {
            self.set_ja_byte(self.base.len());
        }
    }

    /// 這次 plan 是否等同「沒有重繪結果」。
    ///
    /// 只有同時滿足「畫面上已有字」、「目前沒有讀音」、「沒有可顯示的結果」
    /// 才算；任何一項有內容時都照原本流程更新畫面。
    fn live_plan_is_blank(&self, plan: &LivePlan, reading: &str) -> bool {
        if self.base.is_empty() || !reading.is_empty() {
            return false;
        }
        plan.result
            .as_ref()
            .is_none_or(|result| result.surface().is_empty())
    }

    /// 套用逐字変換的決定。
    ///
    /// 有新結果時整段換成新轉換；只有 draft 時顯示前次結果再加上尚未轉換的
    /// かな，讓畫面不會先退回かな。debounce 等待中的新かな因此仍可看見。
    pub(super) fn apply_live_plan(&mut self, plan: &LivePlan, units: &[Unit], reading: &str) {
        // 停頓重繪沒有結果（模型失敗、逾時、空 plan）時不能把畫面換成空字串。
        // 正常清空組字走 `commit`／`cancel`，不會經過這裡；因此「目前有字、
        // 這次沒有讀音也沒有結果」只可能是重繪失敗，保留原本的 units 與畫面。
        if self.live_plan_is_blank(plan, reading) {
            return;
        }
        self.live_plan = Some(plan.clone());
        // 只有讀音真的改變（打字、倒退）才把游標移到結尾；單純左右移動觸發
        // 的重畫要保留游標，否則片段選字永遠選到最後一段。
        let mut base = String::new();
        let mut segments = Vec::new();
        let mut display = reading.to_string();
        if let Some(result) = &plan.result {
            base.push_str(&result.surface());
            segments = result.conversion().segments;
            let covered: usize = result
                .clauses
                .iter()
                .map(|clause| clause.reading.chars().count())
                .sum();
            if covered < units.len() {
                let tail: String = units[covered..].iter().map(Unit::as_str).collect();
                let start = base.len();
                base.push_str(&tail);
                segments.push(Segment::new(start, base.len(), Lang::Ja, Script::Kana));
            }
            display = base.clone();
        } else {
            base = reading.to_string();
        }
        self.base = base;
        self.segments = segments;
        // `rebuild()` 已先清空 `base`；保留 canonical rune，只夾到新字串長度。
        if self.cursor_rune != Self::MIXED_CURSOR_END {
            self.cursor_rune = self.cursor_rune.min(self.rune_count());
        }

        let mut candidates = Vec::new();
        let mut results = Vec::new();
        if plan.convert {
            if let Some(decoder) = self.config.ja.clone() {
                let chars: Vec<char> = reading.chars().collect();
                // 與 `rebuild_ja_live` 送進控制器的左文一致；鎖定前綴只由
                // `Live::convert_context()` 補，這裡不能重複加。
                let ctx = JaContext {
                    left: self.committed.clone(),
                    right: String::new(),
                };
                results = decoder.results(&chars, &ctx, self.max_candidates());
                let left = self.committed.clone();
                let before = results.first().map(|result| result.surface());
                self.rank_ja_learning(&mut results, &left);
                // 學習真的翻掉第一名時，改用學習後的首選；否則保留這次
                // 逐字／神經轉換的結果，不要被統計順序蓋掉。
                if results.first().map(|result| result.surface()) != before {
                    if let Some(best) = results.first() {
                        display = best.surface();
                    }
                }
                let pos_table = decoder.pos_table();
                let run_units = units.len();
                candidates = results
                    .iter()
                    .map(|result| {
                        let conversion = result.conversion();
                        let mut candidate = Candidate::new(
                            conversion.surface,
                            reading.to_string(),
                            conversion.cost,
                            CandidateSource::Lexicon,
                        )
                        // 逐字変換結果覆蓋整個 run。
                        .with_span(run_units)
                        .with_start(0)
                        .with_language(crate::candidate::LanguageId::Ja);
                        if let (Some(id), Some(table)) = (result.pos_id(), pos_table.clone()) {
                            candidate = candidate.with_pos(id, table);
                        }
                        candidate
                    })
                    .collect();
            }
        }
        // 單純重畫（例如左右移動游標）沒有重新轉換，保留上一次的候選清單；
        // 否則片段候選會在移動游標時被縮成一項，選不到第二個候選。
        // 剛用 Space 開好片段候選窗時也一樣，不能讓整句候選蓋掉片段候選。
        let keep_open_candidates = self.candidate_window && !self.candidates.is_empty();
        let mut insert_raw = false;
        if (plan.convert || self.candidates.is_empty()) && !keep_open_candidates {
            self.last_ja_results = results;
            // 畫面上顯示的是高亮候選；第一個候選必須與逐字変換的結果一致。
            if candidates
                .first()
                .map(|candidate| candidate.surface.as_str())
                != Some(display.as_str())
            {
                candidates.insert(
                    0,
                    Candidate::new(display, reading.to_string(), 0, CandidateSource::Lexicon)
                        // 顯示字就是整段結果。
                        .with_span(units.len())
                        .with_start(0)
                        .with_language(crate::candidate::LanguageId::Ja),
                );
            }
            self.candidates = candidates;
            insert_raw = true;
        }
        self.sync_composition_ja();
        if insert_raw {
            self.insert_ja_raw_candidate();
        }
    }

    /// 把解碼片段轉成輸出字串上的位元組範圍。
    pub(super) fn segments_of(
        segs: &[crate::decode::Seg],
        mode: Lang,
        script: Script,
    ) -> Vec<Segment> {
        let mut at = 0usize;
        segs.iter()
            .map(|seg| {
                let start = at;
                at += seg.word.len();
                Segment::new(start, at, mode, script)
            })
            .collect()
    }

    /// 把一整串讀音直接轉成最佳字面；給空白鍵提交與外部驅動使用。
    pub(super) fn convert_reading(&self, reading: &str) -> Option<String> {
        let syllables = crate::zh::syllable::parse_reading(reading);
        if syllables.is_empty() {
            return None;
        }
        let units: Vec<&str> = syllables.iter().map(|s| s.as_str()).collect();
        let lattice = Lattice::build(&units, &self.lexicon, &self.ctx).ok()?;
        let scorer = zh_scorer(&self.ctx, self.zh_lm.as_deref());
        let decoder = zh_decoder(&self.lexicon, &self.ctx, scorer.as_ref());
        let (segs, _) = decoder.best(&lattice, &Locks::new(), false);
        Some(decoder.conversion(&lattice, &segs, Lang::Zh).surface)
    }
}

/// 有 bigram 時建立內插評分器；`lm.bin` 沒有 bigram 時回傳 `None`，
/// 解碼完全走原本的 unigram 成本。
pub(super) fn zh_scorer<'a>(
    ctx: &'a ScoreContext,
    lm: Option<&'a crate::score::ZhLm>,
) -> Option<crate::score::LmScorer<'a>> {
    lm.filter(|lm| lm.bigrams() > 0)
        .map(|lm| crate::score::LmScorer::new(ctx, lm))
}

/// 建立注音解碼器；有 bigram 時接上評分器並套用 beam 上限。
pub(super) fn zh_decoder<'a>(
    lex: &'a InMemoryLexicon,
    ctx: &'a ScoreContext,
    scorer: Option<&'a crate::score::LmScorer<'a>>,
) -> Decoder<'a> {
    let mut decoder = match scorer {
        Some(scorer) => Decoder::new(lex, ctx).with_scorer(scorer),
        None => Decoder::new(lex, ctx),
    };
    if scorer.is_some() {
        decoder.beam = crate::decode::DEFAULT_BEAM;
    }
    decoder
}

/// 把整段候選的字面剝成游標片段的字面。
///
/// `prefix`／`suffix` 是游標片段前後已解碼的顯示字；候選字面必須同時帶有
/// 這兩段才算是同一個切分路徑。剝不準時回 `None`，呼叫端不把它放進局部清單。
fn strip_range_surface(surface: &str, prefix: &str, suffix: &str) -> Option<String> {
    let rest = if prefix.is_empty() {
        surface
    } else {
        surface.strip_prefix(prefix)?
    };
    let rest = if suffix.is_empty() {
        rest
    } else {
        rest.strip_suffix(suffix)?
    };
    Some(rest.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lattice::LexEntry;

    /// 基礎詞庫；另外補 12 個同讀音單字用來翻頁。
    fn lexicon() -> InMemoryLexicon {
        let mut lex = InMemoryLexicon::new();
        for (surface, reading) in [
            ("我", "ㄨㄛˇ"),
            ("想", "ㄒㄧㄤˇ"),
            ("吃", "ㄔ"),
            ("風", "ㄈㄥ"),
            ("景", "ㄐㄧㄥˇ"),
            ("風景", "ㄈㄥ ㄐㄧㄥˇ"),
            ("麻", "ㄇㄚˊ"),
            ("麻煩", "ㄇㄚˊ ㄈㄢˊ"),
            ("台", "ㄊㄞˊ"),
            ("北", "ㄅㄟˇ"),
            ("台北", "ㄊㄞˊ ㄅㄟˇ"),
        ] {
            lex.push(LexEntry::new(surface, reading, 0, 0));
        }
        for (index, surface) in [
            "甲", "乙", "丙", "丁", "戊", "己", "庚", "辛", "壬", "癸", "子", "丑",
        ]
        .iter()
        .enumerate()
        {
            lex.push(LexEntry::new(*surface, "ㄕˋ", index as i32, 0));
        }
        // 換字測試需要成本較高的同音字，排序才會固定在「想」後面。
        lex.push(LexEntry::new("像", "ㄒㄧㄤˇ", 20, 0));
        lex
    }

    fn session() -> Session {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        config.max_candidates = 20;
        Session::new(config)
    }

    /// 方向鍵連按 20 次不得重新解碼整個視窗：游標移動只重新修剪已解碼的清單。
    ///
    /// 計數器只記 `rebuild_zh` 的整段解碼；單音節候選的逐音節解碼有快取，
    /// 同一組讀音只算一次，方向鍵往返不重複解碼。
    #[test]
    fn arrow_moves_do_not_redecode() {
        let mut s = session();
        for ch in "ji3su3".chars() {
            s.press(Key::char(ch, false));
        }
        // 打字期間每鍵讀音都變，整段解碼照常；游標移動前先歸零。
        crate::engine::probe::reset();
        let preedit = s.snapshot().preedit;
        for _ in 0..10 {
            s.press(Key::new(crate::key::KeyCode::ArrowLeft, None, false));
            s.press(Key::new(crate::key::KeyCode::ArrowRight, None, false));
        }
        assert_eq!(
            crate::engine::probe::zh_decode_count(),
            0,
            "方向鍵不得重新解碼整個視窗（按需重建）"
        );
        assert_eq!(s.snapshot().preedit, preedit, "方向鍵不改組字");
    }

    /// 按 k 把反白移到指定字面；候選順序改變時測試不必硬寫索引。
    fn highlight_surface(session: &mut Session, surface: &str) -> Snapshot {
        let target = session
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == surface)
            .unwrap_or_else(|| panic!("找不到候選 {surface}"));
        while session.snapshot().highlighted < target {
            session.press(Key::char('k', false));
        }
        session.snapshot()
    }

    fn type_syllable(session: &mut Session, reading: &str) {
        let keyboard = crate::zh::keyboard::Keyboard::standard();
        for syllable in crate::zh::syllable::parse_reading(reading) {
            let keys = keyboard.keys(&syllable).expect("音節應該有對應按鍵");
            for ch in keys.chars() {
                session.press(Key::char(ch, false));
            }
        }
    }

    /// 舊的「選字只 commit 候選自己的 span」算法：有 `candidate_spans` 就用它，
    /// 否則依讀音反推（`insert_unit_span`）；`None` 代表整段送出。
    ///
    /// 座標與新欄位相同：注音 lane 的音節索引（`candidate_spans` 與
    /// `commit_zh_unit_range` 都用這個座標），其他 lane 是 unit 索引。
    /// 「整段」的長度因此也分 lane：注音用音節數，其餘用 unit 數。
    fn old_commit_range(session: &Session, index: usize) -> (usize, usize) {
        let range = match &session.candidate_spans {
            Some(spans) => spans.get(index).copied().flatten(),
            None => session.insert_unit_span(index),
        };
        // `None` 代表整段送出，長度是目前的 unit 數。
        let whole = session.units.len();
        range
            .map(|(start, end)| (start, end - start))
            .unwrap_or((0, whole))
    }

    fn assert_span_matches_old_commit(session: &Session, label: &str) {
        assert!(
            !session.candidates.is_empty(),
            "{label}：語料沒有候選，無法比對"
        );
        for index in 0..session.candidates.len() {
            let candidate = &session.candidates[index];
            let expected = old_commit_range(session, index);
            assert_eq!(
                (candidate.start, candidate.span),
                expected,
                "{label} 第 {index} 項 {:?}（reading {:?}）的新 span 與舊 commit 範圍不同",
                candidate.surface,
                candidate.reading
            );
        }
    }

    /// 硬性要求：候選新填的 `span`/`start` 必須等於舊程式實際 commit 的 unit
    /// 範圍。舊實作是 `insert_unit_span`（依讀音從尾端反推）或
    /// `candidate_spans`（建立清單時就記好）；兩者都在 `apply_insert` 決定
    /// 要移除幾個 unit。
    #[test]
    fn candidate_span_matches_old_commit_range() {
        // 注音：`ji3su3` 整段、`su3` 單音節。
        for input in ["ji3su3", "su3"] {
            let mut s = session();
            for ch in input.chars() {
                s.press(Key::char(ch, false));
            }
            assert_span_matches_old_commit(&s, input);
        }

        // 注音 + 標點 + 空白（`;528 <space>`）：空白只開候選窗，不改組字。
        let mut s = session();
        for ch in ";528".chars() {
            s.press(Key::char(ch, false));
        }
        s.press(Key::new(KeyCode::Space, None, false));
        assert_span_matches_old_commit(&s, ";528 <space>");

        // 模糊音：`ㄙˋ` 會多列 `ㄕˋ` 的詞（預設模糊音對包含ㄙ／ㄕ）。
        let mut s = session();
        type_syllable(&mut s, "ㄙˋ");
        assert!(
            s.candidates
                .iter()
                .any(|candidate| candidate.surface == "甲"),
            "模糊音語料要真的產生近音候選，實際 {:?}",
            s.candidates
                .iter()
                .map(|candidate| candidate.surface.as_str())
                .collect::<Vec<_>>()
        );
        assert_span_matches_old_commit(&s, "模糊音 ㄙˋ");

        // 日文：整段かな轉換。
        let mut s = session();
        for ch in "watashi".chars() {
            s.press(Key::char(ch, false));
        }
        assert_span_matches_old_commit(&s, "watashi");

        // 英數：整段待定詞的補完候選。
        let mut s = session();
        for ch in "hello".chars() {
            s.press(Key::char(ch, false));
        }
        assert_span_matches_old_commit(&s, "hello");
    }

    /// 模糊音變體固定走 pool；輸出必須與序列版逐項相同。
    #[test]
    fn test_fuzzy_pool_output_matches_serial_item_by_item() {
        let s = session();
        let readings = vec!["ㄕˋ".to_string(); 20];
        let variants = s.near_variants(&readings);
        let plain: Vec<Vec<String>> = variants
            .iter()
            .map(|(variant, _)| variant.clone())
            .collect();
        let original = readings.join(" ");
        let mut serial = s.decode_fuzzy_variants(&plain, &original);
        Session::apply_near_penalties(&mut serial, &variants);
        let serial = Session::finish_fuzzy(serial);
        let pooled = s.compute_fuzzy_candidates(&readings);
        assert!(!serial.is_empty(), "測試資料要產生模糊音候選");
        assert_eq!(pooled, serial, "pool 與序列候選必須逐項相同");
    }

    /// 對照 `TestDownEntersSelectionModeThenArrowsPage` 的第一段：
    /// 空白只顯示候選，下鍵才進入選取模式，第一下不移動反白。
    #[test]
    fn test_down_enters_selection_mode_without_moving() {
        let mut s = session();
        type_syllable(&mut s, "ㄕˋ");
        let shown = s.press(Key::new(KeyCode::Space, None, false));
        assert!(!shown.candidates.is_empty(), "空白應開候選窗");
        assert!(!shown.navigating, "空白只顯示候選，不進入選取模式");
        assert_eq!(shown.highlighted, 0);

        let down = s.press(Key::new(KeyCode::Down, None, false));
        assert!(down.navigating, "下鍵進入選取模式");
        assert_eq!(down.highlighted, 0, "第一下不移動反白");
        assert!(!down.candidates.is_empty(), "候選窗仍顯示");

        let next = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(next.highlighted, 1, "第二下換下一項");
        let back = s.press(Key::new(KeyCode::Up, None, false));
        assert_eq!(back.highlighted, 0, "上鍵換回上一項");
    }

    /// PageUp／PageDown 不再由核心換頁：組字中按下去只維持狀態，
    /// 由外殼先送出組字再交給應用程式。
    #[test]
    fn test_page_keys_are_not_handled_by_core() {
        let mut s = session();
        type_syllable(&mut s, "ㄕˋ");
        let before = s.snapshot();
        let down = s.press(Key::new(KeyCode::PageDown, None, false));
        assert_eq!(down.highlighted, before.highlighted);
        assert!(!down.navigating, "PageDown 不進入選取模式");
        let up = s.press(Key::new(KeyCode::PageUp, None, false));
        assert_eq!(up.highlighted, before.highlighted);
        assert!(!up.navigating, "PageUp 不進入選取模式");
        assert!(!s.candidate_window);
    }

    /// Home／End 沒有輸入法功能，直接交還應用程式；即使候選窗開著也不
    /// 移動反白或游標。
    #[test]
    fn test_home_end_are_passed_through() {
        let mut s = session();
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::new(KeyCode::Space, None, false));
        s.press(Key::new(KeyCode::Down, None, false));
        let before = s.snapshot();
        let home = s.press(Key::new(KeyCode::Home, None, false));
        assert!(!s.last_key_consumed(), "Home 要交還應用程式");
        assert_eq!(home.highlighted, before.highlighted);
        assert_eq!(home.cursor_rune, before.cursor_rune);
        let end = s.press(Key::new(KeyCode::End, None, false));
        assert!(!s.last_key_consumed(), "End 要交還應用程式");
        assert_eq!(end.highlighted, before.highlighted);
        assert_eq!(end.cursor_rune, before.cursor_rune);
    }

    /// 候選窗開著時 printable 一律不進組字；Esc 關窗後才恢復輸入。
    #[test]
    fn test_typing_is_blocked_until_selection_closes() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        s.press(Key::new(KeyCode::Down, None, false));
        assert!(s.snapshot().navigating);
        type_syllable(&mut s, "ㄈㄥ");
        let snap = s.snapshot();
        assert!(snap.navigating, "候選窗開著時打字不能關窗或插入");
        assert_eq!(snap.preedit, "我", "printable 不得插入");
        s.press(Key::new(KeyCode::Escape, None, false));
        type_syllable(&mut s, "ㄈㄥ");
        let snap = s.snapshot();
        assert!(!snap.navigating);
        assert_eq!(snap.preedit, "風我");
    }

    /// 對照 `TestEscLeavesSelectionMode`：Esc 關窗、保留組字。
    #[test]
    fn test_escape_closes_candidate_window_and_keeps_composition() {
        let mut s = session();
        type_syllable(&mut s, "ㄕˋ");
        s.press(Key::new(KeyCode::Down, None, false));
        let snap = s.press(Key::new(KeyCode::Escape, None, false));
        assert!(!snap.navigating, "Esc 離開選取模式");
        assert_eq!(snap.preedit, "甲", "Esc 保留已組好的字");
        // 關窗後數字鍵回到注音路徑，不再選字；游標已在字前。
        let typed = s.press(Key::char('2', false));
        assert_eq!(typed.preedit, "ㄉ甲", "關窗後數字是注音鍵");
    }

    /// Esc 先清未完成的注音，已完成的音節留著；再按一次才整段清掉。
    #[test]
    fn test_escape_clears_pending_syllable_before_composition() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        for ch in "vu".chars() {
            s.press(Key::char(ch, false));
        }
        assert_eq!(s.snapshot().preedit, "我ㄒㄧ");
        let first = s.press(Key::new(KeyCode::Escape, None, false));
        assert_eq!(first.preedit, "我", "第一次 Esc 只清未完成的注音");
        let second = s.press(Key::new(KeyCode::Escape, None, false));
        assert_eq!(second.preedit, "", "第二次 Esc 清掉整段組字");
    }

    /// 候選窗開著時退格刪游標前一個字；空組字才只關窗。
    #[test]
    fn test_backspace_deletes_before_cursor_and_closes_candidates() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        type_syllable(&mut s, "ㄔ");
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        s.press(Key::new(KeyCode::Down, None, false));
        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert!(!snap.navigating, "退格關閉候選");
        assert_eq!(snap.preedit, "吃", "退格刪掉游標前的我");
        let typed = s.press(Key::char('2', false));
        assert_eq!(typed.preedit, "ㄉ吃", "關窗後數字是注音鍵");
    }

    /// Delete 刪游標後一個字；游標在結尾時不動作。
    #[test]
    fn test_delete_removes_after_cursor_or_closes_candidates() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        type_syllable(&mut s, "ㄔ");
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        s.press(Key::new(KeyCode::Down, None, false));
        let snap = s.press(Key::new(KeyCode::Delete, None, false));
        assert!(!snap.navigating);
        assert_eq!(snap.preedit, "我", "Delete 刪掉游標後面的吃");
        let typed = s.press(Key::char('2', false));
        assert_eq!(typed.preedit, "我ㄉ", "關窗後數字是注音鍵");

        // 游標在結尾時 Delete 不刪字。
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        let snap = s.press(Key::new(KeyCode::Delete, None, false));
        assert_eq!(snap.preedit, "我");
    }

    /// 空白鍵只插入空格，不再開候選窗或選第一個。
    #[test]
    fn test_space_opens_candidates_after_complete_syllable() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        let snap = s.press(Key::new(KeyCode::Space, None, false));
        assert!(!snap.navigating, "空白不進入選取模式");
        assert_eq!(snap.preedit, "我 ", "空白只插入空格");
        let snap = s.press(Key::new(KeyCode::Space, None, false));
        assert_eq!(snap.preedit, "我  ", "再按一次也是空格");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "我  ");
    }

    /// 「空白只插空白」是唯一行為；舊設定讀到也一樣。
    #[test]
    fn test_space_inserts_space_keeps_literal_behavior() {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        config.style.space_inserts_space = true;
        let mut s = Session::new(config);
        type_syllable(&mut s, "ㄨㄛˇ");
        let snap = s.press(Key::new(KeyCode::Space, None, false));
        assert!(!snap.navigating, "不進入選取模式");
        assert_eq!(snap.preedit, "我 ", "空白插入空格");
    }

    /// 快照的 suggestion 是 Tab 會補上的尾綴。
    #[test]
    fn test_snapshot_suggestion_is_completion_tail() {
        let mut s = session();
        type_syllable(&mut s, "ㄇㄚˊ");
        let snap = s.snapshot();
        assert_eq!(snap.suggestion.as_deref(), Some("煩"), "{:?}", snap.preedit);
    }

    /// 個人詞彙的候選標上 `personal`，不影響排序。
    #[test]
    fn test_snapshot_label_marks_personal_vocab() {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lexicon()));
        config.personal.add_vocab("窩", "ㄨㄛˇ");
        let mut s = Session::new(config);
        type_syllable(&mut s, "ㄨㄛˇ");
        let at = s
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == "窩")
            .expect("自訂詞應在候選中");
        let snap = s.select(at);
        assert_eq!(snap.label.as_deref(), Some("personal"));
    }

    /// 沒有標示來源的一般候選不捏造 label。
    #[test]
    fn test_snapshot_label_is_none_without_evidence() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        assert_eq!(s.snapshot().label, None);
    }

    /// 關聯標示的左文只取尾巴的連續漢字；沒有 bigram 模型時不捏造 related。
    #[test]
    fn test_label_context_uses_trailing_han_only() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "我");
        assert_eq!(s.committed_context_word(), Some("我"));

        s.remember_committed("，");
        assert_eq!(s.committed_context_word(), None, "標點不是鄰詞");

        s.remember_committed("一二三四五六");
        assert_eq!(
            s.committed_context_word(),
            Some("三四五六"),
            "只取最後四個漢字"
        );

        type_syllable(&mut s, "ㄒㄧㄤˇ");
        assert_ne!(s.snapshot().label.as_deref(), Some("related"));
    }

    /// 片段必須覆蓋整個 preedit，不能留下缺口。
    fn assert_segments_cover(snap: &Snapshot) {
        let joined: String = snap
            .segments
            .iter()
            .map(|segment| &snap.preedit[segment.start..segment.end])
            .collect();
        assert_eq!(joined, snap.preedit, "片段要覆蓋整個組字字串");
    }

    /// 結尾有字面時 Backspace 刪游標左邊那一個可見字元（字面本身）。
    #[test]
    fn test_backspace_at_end_keeps_cursor_after_literal() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        s.push_literal("，");
        s.rebuild();
        let before = s.snapshot();
        assert_eq!(before.preedit, "我，");
        assert_eq!(before.cursor_rune, 2, "游標在字面之後");
        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "我");
        assert_eq!(snap.cursor_rune, 1, "刪掉游標前的字面，游標留在原位");
    }

    /// 游標移到中間插入新音節，結果與直接打完整字串相同。
    #[test]
    fn test_insert_syllable_at_cursor_matches_direct_typing() {
        let mut direct = session();
        type_syllable(&mut direct, "ㄊㄞˊㄨㄛˇㄅㄟˇ");
        let want = direct.snapshot().preedit;
        assert_eq!(want, "台我北");

        let mut edited = session();
        type_syllable(&mut edited, "ㄊㄞˊㄅㄟˇ");
        assert_eq!(edited.snapshot().preedit, "台北");
        let moved = edited.press(Key::new(KeyCode::ArrowLeft, None, false));
        assert_eq!(moved.cursor_rune, 1, "游標移到台與北之間");

        type_syllable(&mut edited, "ㄨㄛˇ");
        let snap = edited.snapshot();
        assert_eq!(snap.preedit, want, "插入後與直接打相同");
        assert_eq!(snap.cursor_rune, 2, "游標留在插入的音節後面");
        assert_segments_cover(&snap);

        edited.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(edited.commit(), want);
    }

    /// 長句逐鍵只重解尾巴視窗，不重跑整段。
    #[test]
    fn test_long_zh_rebuild_only_decodes_tail_window() {
        let mut s = session();
        for _ in 0..80 {
            type_syllable(&mut s, "ㄕˋ");
        }
        assert_eq!(s.snapshot().preedit.chars().count(), 80);
        assert_segments_cover(&s.snapshot());
        let state = s.zh_window.as_ref().expect("長句要有視窗狀態");
        assert!(state.span.0 > 0, "視窗不能從頭開始：{:?}", state.span);
        assert_eq!(state.span.1, 80, "視窗要涵蓋尾巴");
        assert!(
            state.span.1 - state.span.0 <= ZH_WINDOW_SYLLABLES + ZH_WINDOW_CONTEXT + 4,
            "每鍵只該解尾巴，實際範圍 {:?}",
            state.span
        );
    }

    /// 視窗 key：同一個音節的未完按鍵沿用快取，讀音或字面一變就重新解碼。
    #[test]
    fn test_zh_window_key_hit_and_miss() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        let hits = s.zh_window_hits;
        let misses = s.zh_window_misses;

        // 下一個音節只打了第一個鍵：已完成音節的讀音沒變，直接沿用視窗。
        let keys = crate::zh::keyboard::Keyboard::standard()
            .keys(&crate::zh::syllable::parse_reading("ㄕˋ")[0])
            .expect("音節應該有對應按鍵");
        let mut chars = keys.chars();
        s.press(Key::char(chars.next().expect("至少一鍵"), false));
        assert_eq!(s.zh_window_hits, hits + 1, "同讀音的未完按鍵要命中快取");
        assert_eq!(s.zh_window_misses, misses, "命中期間不得重新解碼");

        // 音節完成後讀音多了一個，key 不同，必須重新解碼。
        for ch in chars {
            s.press(Key::char(ch, false));
        }
        assert_eq!(s.zh_window_hits, hits + 1, "讀音變了不能再命中");
        assert_eq!(s.zh_window_misses, misses + 1, "讀音變了要重新解碼");

        // 字面不屬於已釘住的片段，也要讓快取失效。
        let hits = s.zh_window_hits;
        let misses = s.zh_window_misses;
        s.push_literal("，");
        s.rebuild();
        assert_eq!(s.zh_window_hits, hits, "有字面時不得沿用視窗");
        assert_eq!(s.zh_window_misses, misses + 1, "有字面時要重新解碼");
    }

    /// 游標移到中間選字：視窗跟著游標，前後鄰居的 surface／keys 不變，
    /// 候選清單與同一音節單獨輸入時相同。
    #[test]
    fn test_middle_selection_window_follows_cursor_and_keeps_neighbors() {
        let mut s = session();
        for _ in 0..40 {
            type_syllable(&mut s, "ㄕˋ");
        }
        let before_units = s.units().to_vec();
        assert_eq!(before_units.len(), 40);
        s.set_zh_cell(20);
        s.press(Key::new(KeyCode::Down, None, false));
        let opened = s.snapshot();
        assert!(
            opened.candidates.iter().any(|c| c.surface == "乙"),
            "候選要含同音字"
        );
        let target = s
            .mixed_target
            .as_ref()
            .map(|target| s.unit_index_at_rune(target.rune_start))
            .expect("↓ 要開單字 target");
        let index = opened
            .candidates
            .iter()
            .enumerate()
            .find(|(at, candidate)| {
                candidate.surface == "乙"
                    && s.mixed_choices.get(*at).is_some_and(|choice| {
                        choice
                            .as_ref()
                            .is_some_and(|choice| choice.syllable_edit.is_some())
                    })
            })
            .map(|(at, _)| at)
            .expect("乙 在候選中且走片段選字");
        s.choose_candidate(index).expect("選乙");
        let after = s.snapshot();
        assert_eq!(after.preedit.chars().count(), 40, "只換一個字");
        assert_eq!(s.units()[target].surface, "乙");
        for (at, (before, after)) in before_units.iter().zip(s.units()).enumerate() {
            if at == target {
                continue;
            }
            assert_eq!(
                before.surface, after.surface,
                "第 {at} 個 unit surface 被改"
            );
            assert_eq!(before.keys, after.keys, "第 {at} 個 unit keys 被改");
        }
        let state = s.zh_window.as_ref().expect("選字後仍有視窗狀態");
        assert!(
            state.span.0 <= 20 && 20 < state.span.1,
            "視窗要跟著游標：{:?}",
            state.span
        );

        // 同一個 target 的候選清單只由該音節的 keys 決定，與組字長度無關。
        let mut short = session();
        type_syllable(&mut short, "ㄕˋ");
        short.press(Key::new(KeyCode::Down, None, false));
        let long_list: Vec<&str> = opened
            .candidates
            .iter()
            .map(|c| c.surface.as_str())
            .collect();
        let short_list: Vec<&str> = short
            .candidates()
            .iter()
            .map(|c| c.surface.as_str())
            .collect();
        assert_eq!(long_list, short_list, "長短組字的 target 候選要一致");
    }

    /// 中間 Backspace 與 Delete 各自刪對位置，重建後片段仍連續。
    #[test]
    fn test_backspace_and_delete_in_middle_keep_segments_whole() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        type_syllable(&mut s, "ㄒㄧㄤˇ");
        type_syllable(&mut s, "ㄔ");
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        let snap = s.press(Key::new(KeyCode::ArrowLeft, None, false));
        assert_eq!(snap.cursor_rune, 1, "游標停在想之前");
        assert_eq!(snap.preedit, "我想吃");

        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "想吃", "Backspace 刪游標前的我");
        assert_segments_cover(&snap);

        let snap = s.press(Key::new(KeyCode::Delete, None, false));
        assert_eq!(snap.preedit, "吃", "Delete 刪游標後的想");
        assert_segments_cover(&snap);
    }

    /// 調整詞長後候選清單改變，片段仍覆蓋整個 preedit。
    #[test]
    fn test_resize_segment_changes_candidates_and_keeps_segments() {
        let mut s = session();
        type_syllable(&mut s, "ㄊㄞˊ");
        type_syllable(&mut s, "ㄅㄟˇ");
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        let whole = s.snapshot();
        assert_eq!(whole.preedit, "台北");
        assert_eq!(whole.segments.len(), 1, "兩音節合成一個片段");

        let shorter = s.press(Key::new(KeyCode::ArrowLeft, None, true));
        assert_eq!(shorter.preedit, "台北", "換詞長只換候選，不改整段顯示");
        assert_segments_cover(&shorter);
        let short_surfaces: Vec<String> = shorter
            .candidates
            .iter()
            .map(|candidate| candidate.surface.clone())
            .collect();
        assert!(short_surfaces.contains(&"台".to_string()));

        let longer = s.press(Key::new(KeyCode::ArrowRight, None, true));
        assert_segments_cover(&longer);
        let long_surfaces: Vec<String> = longer
            .candidates
            .iter()
            .map(|candidate| candidate.surface.clone())
            .collect();
        assert_ne!(short_surfaces, long_surfaces, "詞長改變候選清單");
        assert!(long_surfaces.contains(&"台北".to_string()));
    }

    /// j／k 只換游標所在片段，其他片段保持原樣。
    #[test]
    fn test_jk_changes_only_cursor_segment() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        type_syllable(&mut s, "ㄒㄧㄤˇ");
        type_syllable(&mut s, "ㄔ");
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        assert_eq!(s.snapshot().cursor_rune, 1);

        let opened = s.press(Key::new(KeyCode::Down, None, false));
        let target = opened
            .candidates
            .iter()
            .position(|candidate| candidate.surface == "像")
            .expect("像 應在候選中");
        let mut moved = opened;
        for _ in 0..target {
            moved = s.press(Key::char('k', false));
        }
        assert_eq!(moved.highlighted, target, "k 換下一個候選");
        assert_eq!(moved.candidates[target].surface, "像");

        let applied = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(applied.preedit, "我像吃", "只替換游標所在片段");
        assert_eq!(applied.preedit.chars().next(), Some('我'));
        assert_eq!(applied.preedit.chars().last(), Some('吃'));
    }

    /// Enter 換字後直接關窗；組字保留，下一次 Enter 才送出整段。
    #[test]
    fn test_keep_candidates_after_segment_change_until_escape() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        type_syllable(&mut s, "ㄒㄧㄤˇ");
        type_syllable(&mut s, "ㄔ");
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        s.press(Key::new(KeyCode::Down, None, false));
        highlight_surface(&mut s, "像");
        let changed = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(changed.preedit, "我像吃");
        assert!(!changed.navigating, "換字後候選窗關閉");

        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "我像吃");
    }

    /// 手選片段後繼續輸入，片段保持；在片段內刪字才退回 Auto。
    #[test]
    fn test_zh_user_segment_survives_more_input_and_demotes_on_edit() {
        use crate::composition::Owner;

        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        type_syllable(&mut s, "ㄒㄧㄤˇ");
        // 游標移到「想」的片段，換成同音字「像」。
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        s.press(Key::new(KeyCode::Down, None, false));
        highlight_surface(&mut s, "像");
        let changed = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(changed.preedit, "我像");
        assert_eq!(s.user_marks().len(), 1, "選字要留下 User 標記");
        assert_eq!(s.user_marks()[0].lang, Lang::Zh);
        assert!(
            changed.owners.contains(&Owner::User),
            "快照要標出 User 片段"
        );

        // Enter 已關掉候選窗，游標停在剛選的字後面；再插一個音節，片段保持。
        type_syllable(&mut s, "ㄔ");
        let kept = s.snapshot();
        assert!(
            kept.preedit.contains('像'),
            "重轉洗掉手選片段：{}",
            kept.preedit
        );
        assert_eq!(s.user_marks().len(), 1, "插入在後不影響 User 標記");
        assert_eq!(s.user_marks()[0].start, 1, "User 標記不因後面插入而移動");

        // 刪掉 User 片段本身的音節：該片段退回 Auto。
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        let demoted = s.press(Key::new(KeyCode::Delete, None, false));
        assert!(!demoted.preedit.contains('像'), "{:?}", demoted.preedit);
        assert!(s.user_marks().is_empty(), "片段內編輯要解除 User 標記");
    }

    /// `auto_runs` 在 User 片段前後切開，並帶完整的左右文脈。
    #[test]
    fn test_auto_runs_split_around_user_segment_with_context() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        type_syllable(&mut s, "ㄒㄧㄤˇ");
        type_syllable(&mut s, "ㄔ");
        assert!(s.lock_segment(0));
        let runs = s.auto_runs();
        assert_eq!(runs.len(), 1, "User 片段把前後 Auto 切開");
        assert_eq!(runs[0].reading, "ㄒㄧㄤˇ ㄔ");
        let ctx = s.composition().context_for(&runs[0]);
        assert_eq!(ctx.left, "我");
        assert_eq!(ctx.right, "");

        // 轉換只會送 Auto 區段，User 片段不在任何 run 裡。
        let sent = s.convert_auto_runs();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].1.is_ok(), "{:?}", sent[0].1);
    }

    /// 提交後再輸入，已提交的文字不變。
    #[test]
    fn test_committed_text_stays_after_more_input() {
        let mut s = session();
        type_syllable(&mut s, "ㄨㄛˇ");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "我");
        type_syllable(&mut s, "ㄒㄧㄤˇ");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "想");
        assert_eq!(s.committed(), "我想");
        assert!(s.user_marks().is_empty(), "提交後不得留下所有權狀態");
    }

    fn ja_kind_session(live_enabled: bool) -> Option<Session> {
        let decoder = crate::test_support::ja_decoder_copy()?.with_particle_rewrite(true);
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(std::sync::Arc::new(decoder));
        config.ja_only = true;
        config.ja_live = crate::ja::live::Config {
            enabled: live_enabled,
            idle_delay: std::time::Duration::ZERO,
            ..crate::ja::live::Config::default()
        };
        Some(Session::new(config))
    }

    fn kind_at(session: &Session, index: usize) -> ApplyKind {
        session
            .candidate_action(index)
            .unwrap_or_else(|| panic!("索引 {index} 沒有候選動作"))
            .kind
    }

    fn surface_index(session: &Session, surface: &str) -> usize {
        session
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == surface)
            .unwrap_or_else(|| panic!("找不到候選 {surface}"))
    }

    /// C-02：每一種套用分支都由 `candidate_action()` 決定 `kind`。
    ///
    /// 這是 `apply()` 分派的唯一來源；測試直接鎖住建立動作時的型別，避免
    /// 之後又從 `live`／`literal_tail`／lane 重推一次。
    #[test]
    fn test_candidate_action_kinds_cover_every_apply_branch() {
        // 注音目前值走片段編輯；原始輸入與其他候選換顯示字元 keys。
        let mut zh = session();
        type_syllable(&mut zh, "ㄨㄛˇ");
        zh.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(kind_at(&zh, 0), ApplyKind::Edit, "目前值是片段編輯");
        assert_eq!(
            kind_at(&zh, surface_index(&zh, "ji3")),
            ApplyKind::UnitReplace,
            "原始輸入換顯示字元 keys"
        );

        // 選單：插入即送出。
        let menu = zh.open_symbol_menu();
        assert!(!menu.candidates.is_empty());
        assert_eq!(kind_at(&zh, 0), ApplyKind::Menu);

        // 套用後 UI 直接指定高亮、沒有 mixed_choices：整段插入。
        let mut ins = session();
        type_syllable(&mut ins, "ㄨㄛˇ");
        ins.press(Key::new(KeyCode::Down, None, false));
        ins.choose_candidate(0).expect("選目前值");
        ins.select(0);
        assert_eq!(kind_at(&ins, 0), ApplyKind::Insert, "沒有 target 只做插入");

        // 英文 ↓ 有逐字 target：改寫 typed()。
        let mut typed = Session::new(SessionConfig::new(Mode::Mixed));
        for ch in "hello".chars() {
            typed.press(Key::char(ch, false));
        }
        typed.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(kind_at(&typed, 0), ApplyKind::TypedReplace);

        // 外殼直接選整段英文 pending：Run 也在同一條 typed 路徑。
        let mut run = Session::new(SessionConfig::new(Mode::Mixed));
        for ch in "hello".chars() {
            run.press(Key::char(ch, false));
        }
        run.select(0);
        assert_eq!(kind_at(&run, 0), ApplyKind::Run);

        // 字面羅馬字尾巴：只換 literal_tail 上的字元。
        let mut literal = Session::new(SessionConfig::new(Mode::Mixed));
        literal.literal("kyo");
        for _ in 0..3 {
            literal.press(Key::new(KeyCode::ArrowLeft, None, false));
        }
        literal.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(kind_at(&literal, 0), ApplyKind::LiteralToken);

        // 日文：live 關閉直接換顯示範圍，live 開啟由控制器修 unit。
        if let Some(mut ja) = ja_kind_session(false) {
            for ch in "watashi".chars() {
                ja.press(Key::char(ch, false));
            }
            ja.press(Key::new(KeyCode::Down, None, false));
            assert_eq!(kind_at(&ja, 0), ApplyKind::JaLiteralUnit);
        }
        if let Some(mut ja) = ja_kind_session(true) {
            for ch in "watashi".chars() {
                ja.press(Key::char(ch, false));
            }
            ja.press(Key::new(KeyCode::Down, None, false));
            assert_eq!(kind_at(&ja, 0), ApplyKind::JaUnitFix);
        }
    }
}
