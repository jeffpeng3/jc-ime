//! 混合輸入的待定按鍵推斷：英數按鍵在聲調或空白時決定是注音還是英文。
//!
//! 對照前身 `core/session/mixed.go` 的 `pendingKeys`、`mixedText`、
//! `finishMixedTone` 與 `mixedBoundary`。

use super::candidate_set::{AssemblyOptions, CandidateSet, SurfaceMatch};
use super::*;
use crate::composition::{CompSegment, Owner};
use crate::lang::Lang;
use crate::lattice::Lexicon;
use crate::mixed::{default_english, prototype, English};
use crate::zh::keyboard::Keyboard;
use crate::zh::syllable::{class_of, parse_reading, Class, Composer, Syllable, TONE1};

/// 待定按鍵的一種解讀結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AsciiPiece {
    /// 用聲調鍵完成的注音音節。
    Zh(Syllable),
    /// 照字面留下的英文、數字或標點。
    Literal(String),
}

/// 查注音讀音是否能用目前的詞典解釋。
///
/// 對照前身 `mixedReachable` 與 `readingContinues`：音節本身有詞條或詞頭，
/// 或接在前一個中文音節後面能成詞。
fn reading_reachable(reading: &str, pieces: &[AsciiPiece], lexicon: &dyn Lexicon) -> bool {
    if !lexicon.lookup(reading).is_empty() || !lexicon.prefix(reading).is_empty() {
        return true;
    }
    let Some(AsciiPiece::Zh(previous)) = pieces.last() else {
        return false;
    };
    let sequence = format!("{} {reading}", previous.as_str());
    !lexicon.lookup(&sequence).is_empty() || !lexicon.prefix(&sequence).is_empty()
}

/// 用實體按鍵組成組音器。
///
/// 與 [`crate::zh::input::ZhInput`] 的差別：這裡是英數混打的待定按鍵，同一
/// 類別重複出現時整串不算注音（`hello` 的 h／e 都是聲母），不做同類別覆蓋。
pub(super) fn compose_keys(raw: &str) -> Option<Composer> {
    let keyboard = Keyboard::standard();
    let mut composer = Composer::new();
    let mut seen = [false; 3];
    for key in raw.chars() {
        let symbol = keyboard.symbol(key)?;
        let class = class_of(symbol);
        let index = match class {
            Class::Initial => 0,
            Class::Medial => 1,
            Class::Final => 2,
            _ => return None,
        };
        if seen[index] {
            return None;
        }
        seen[index] = true;
        composer.add(symbol);
    }
    if composer.empty() {
        None
    } else {
        Some(composer)
    }
}

/// 後段按鍵是否照聲母、介音、韻母的順序打。
fn keys_in_syllable_order(keys: &str) -> bool {
    let keyboard = Keyboard::standard();
    let mut last = Class::None;
    for key in keys.chars() {
        let Some(symbol) = keyboard.symbol(key) else {
            return false;
        };
        let class = class_of(symbol);
        if class == Class::None || class <= last {
            return false;
        }
        last = class;
    }
    !keys.is_empty()
}

fn ascii_letters(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|ch| ch.is_ascii_alphabetic())
}

/// 連續可列印 ASCII run 達到這個長度就只規劃尾巴。
///
/// 24 比一般英文詞長，也遠低於最長英文單字（45），足以讓長英文詞整段字面，
/// 不被切分器誤判成かな。純小寫、英數與標點混雜的長 run 共用這個門檻；
/// 已完成的注音音節另由 `zh_chain_start` 整條拉回尾巴，不受門檻影響。
const LONG_LITERAL_RUN: usize = 24;
/// 長 run 每次重新規劃的尾巴長度（rune）。
///
/// 尾巴只需要容納「一個注音音節＋一點英文詞邊界」，不需要整個英文詞窗口：
/// 大千鍵盤的注音音節最多 4 鍵（聲母、介音、韻母、聲調），完整音節的偵測另由
/// [`long_run_zh_boundary`] 在全串上處理，切點會退到音節開頭。16 是 4 鍵音節
/// 的四倍，足夠覆蓋 `z…zsu3` 這類尾巴，也遠小於 45 字母的最長英文單字；
/// 前段已凍結成字面，尾巴不需要再判整串英文詞邊界。
const PLAN_TAIL_CHARS: usize = 16;
/// 尾巴注音音節最多幾個按鍵。
const ZH_SUFFIX_KEYS: usize = 8;

/// 連續可列印 ASCII（不含空白）；長到超過門檻就整段視為字面。
fn printable_ascii_run(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_graphic())
}

/// 是否需要跳過英文補全與注音前綴的昂貴查詢。
///
/// 純小寫長 run 是原本的快速路徑；英數、標點或大小寫混雜的長 run 同樣不會
/// 因為每鍵重跑 DP 而變慢，也避免 `; ' , .` 被當成注音韻母。
fn long_literal_keys(text: &str) -> bool {
    text.len() >= LONG_LITERAL_RUN && printable_ascii_run(text)
}

/// `raw` 加上任何一個聲調是否組得成詞典解釋得了的音節。
fn mixed_reachable(raw: &str, pieces: &[AsciiPiece], lexicon: &dyn Lexicon) -> bool {
    [TONE1, 'ˊ', 'ˇ', 'ˋ', '˙']
        .into_iter()
        .any(|tone| mixed_reading(raw, tone, pieces, lexicon).is_some())
}

/// `raw` 加上 `tone` 是否能組成詞典解釋得了的音節。
fn mixed_reading(
    raw: &str,
    tone: char,
    pieces: &[AsciiPiece],
    lexicon: &dyn Lexicon,
) -> Option<Syllable> {
    let mut composer = compose_keys(raw)?;
    let syllable = composer.add(tone)?;
    reading_reachable(syllable.as_str(), pieces, lexicon).then_some(syllable)
}

/// 最後一段長到需要凍結的可列印 ASCII run（起點, 終點）。
fn last_long_printable_run(text: &str) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut found = None;
    let mut index = 0;
    while index < bytes.len() {
        if !bytes[index].is_ascii_graphic() {
            index += 1;
            continue;
        }
        let start = index;
        while index < bytes.len() && bytes[index].is_ascii_graphic() {
            index += 1;
        }
        if index - start >= LONG_LITERAL_RUN && !looks_like_zh_run(&text[start..index]) {
            found = Some((start, index));
        }
    }
    found
}

/// 長按鍵 run 是否其實是注音鍵序。
///
/// 完成一個注音音節一定要按聲調鍵（`3`／`4`／`6`／`7`，或空白的一聲）。
/// 含聲調鍵的長 run 交給完整規劃，不能當成長英文凍結成字面；`bj4u.3g6`
/// 這類十幾個字的注音串才不會在空白後被整段打回原始按鍵（R14）。
fn looks_like_zh_run(run: &str) -> bool {
    let keyboard = Keyboard::standard();
    let mut has_tone = false;
    let mut tones = 0usize;
    let mut alpha_run = 0usize;
    let mut max_alpha_run = 0usize;
    for ch in run.chars() {
        if ch.is_ascii_alphabetic() {
            alpha_run += 1;
            max_alpha_run = max_alpha_run.max(alpha_run);
        } else {
            alpha_run = 0;
        }
        let Some(symbol) = keyboard.symbol(ch) else {
            // 不是注音鍵的圖形字元（`'`、`@` 等）讓上層照原規則處理。
            return false;
        };
        if class_of(symbol) == Class::Tone {
            has_tone = true;
            tones += 1;
        }
    }
    // 長英文 run 尾端剛好有 `ji3su3` 這類注音鏈時，仍要讓前段凍結成
    // 字面（`z…zji3su3`）；只有整串真的像注音詞（多個聲調、沒有長字母
    // 前綴）才跳過長 run 凍結。
    has_tone && tones >= 2 && max_alpha_run < LONG_LITERAL_RUN / 2
}

/// 位置 `at` 所屬的可列印 ASCII run。
fn printable_run_at(text: &str, at: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    if at >= bytes.len() || !bytes[at].is_ascii_graphic() {
        return None;
    }
    let mut start = at;
    while start > 0 && bytes[start - 1].is_ascii_graphic() {
        start -= 1;
    }
    let mut end = at;
    while end < bytes.len() && bytes[end].is_ascii_graphic() {
        end += 1;
    }
    Some((start, end))
}

/// 長小寫 run 的凍結片段：整段照字面輸出英文。
fn literal_en_plan(start: usize, end: usize) -> crate::mixed::Plan {
    crate::mixed::Plan {
        start,
        end,
        mode: Lang::En,
        script: crate::segment::Script::Latin,
        kana: String::new(),
        kana_ok: false,
        verbatim: false,
        zh: None,
        zh_done: Vec::new(),
    }
}

/// 把相鄰的英文字面片段併回一個，維持「一個英文 run 就是一個片段」。
fn merge_adjacent_en_plans(plans: &mut Vec<crate::mixed::Plan>) {
    let mut merged: Vec<crate::mixed::Plan> = Vec::with_capacity(plans.len());
    for plan in plans.drain(..) {
        if let Some(last) = merged.last_mut() {
            if last.mode == Lang::En
                && last.script == crate::segment::Script::Latin
                && plan.mode == Lang::En
                && plan.script == crate::segment::Script::Latin
                && last.end == plan.start
            {
                last.end = plan.end;
                continue;
            }
        }
        merged.push(plan);
    }
    *plans = merged;
}

/// 把多音節的注音片段拆成一個音節一個片段。
///
/// 尾巴的注音鏈如果整條交給解碼器一起算，每多一個音節就會重跑一次大詞格；
/// 實測三個音節要 3ms。拆成單音節後每個片段各自轉字，成本固定且已顯示的
/// 漢字不會因為下一個音節而重算。
fn split_zh_plans_by_syllable(
    plans: Vec<crate::mixed::Plan>,
    text: &str,
) -> Vec<crate::mixed::Plan> {
    let mut out = Vec::with_capacity(plans.len());
    for plan in plans {
        let Some(reading) = plan.zh.as_deref() else {
            out.push(plan);
            continue;
        };
        let readings: Vec<&str> = reading.split_whitespace().collect();
        let Some(literal) = text.get(plan.start..plan.end) else {
            out.push(plan);
            continue;
        };
        let keys = zh_key_syllable_spans(literal);
        if readings.len() <= 1 || readings.len() != keys.len() {
            out.push(plan);
            continue;
        }
        for (index, (reading, (start, end))) in readings.iter().zip(keys.iter()).enumerate() {
            out.push(crate::mixed::Plan {
                start: plan.start + start,
                end: plan.start + end,
                mode: plan.mode,
                script: plan.script,
                kana: plan.kana.clone(),
                kana_ok: plan.kana_ok,
                verbatim: plan.verbatim,
                zh: Some((*reading).to_string()),
                zh_done: vec![plan.zh_completed(index)],
            });
        }
    }
    out
}

/// 取計畫在 `text[from..to]` 範圍內的注音讀音；非注音片段跨界時回傳 `None`。
fn plan_readings(
    plans: &[crate::mixed::Plan],
    text: &str,
    from: usize,
    to: usize,
) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for plan in plans {
        if plan.end <= from {
            continue;
        }
        if plan.start >= to {
            break;
        }
        if let Some(reading) = plan.zh.as_deref() {
            let readings: Vec<&str> = reading.split_whitespace().collect();
            if plan.start >= from && plan.end <= to {
                out.extend(readings.into_iter().map(str::to_string));
                continue;
            }
            // 片段跨過邊界時只有注音可以按音節切。
            if plan.mode != Lang::Zh {
                return None;
            }
            let literal = text.get(plan.start..plan.end)?;
            let keys = zh_key_syllable_spans(literal);
            if keys.len() != readings.len() {
                return None;
            }
            let local_from = from.saturating_sub(plan.start);
            let local_to = (to - plan.start).min(plan.end - plan.start);
            for (reading, (start, end)) in readings.iter().zip(keys.iter()) {
                if *start >= local_from && *end <= local_to {
                    out.push((*reading).to_string());
                }
            }
        } else if plan.start < from || plan.end > to {
            return None;
        }
    }
    Some(out)
}

/// 一起規劃的結果是否完整保留注音鏈的讀音。
///
/// `together` 是「注音鏈＋尾碼」的計畫，`chain` 是只規劃注音鏈的計畫；
/// 兩者在 `chain_len` 之前的讀音必須相同，否則尾碼已經把注音鏈重切成
/// 別的語言（`ji3s` 會被看成整串英文）。
fn plans_keep_chain(
    together: &[crate::mixed::Plan],
    chain: &[crate::mixed::Plan],
    text: &str,
    chain_len: usize,
) -> bool {
    let Some(chain_readings) = plan_readings(chain, text, 0, chain_len) else {
        return false;
    };
    if chain_readings.is_empty() {
        return false;
    }
    plan_readings(together, text, 0, chain_len).is_some_and(|readings| readings == chain_readings)
}

/// 長小寫 run 尾巴接一個完整注音音節時的切點（前段字元數, 音節）。
///
/// `text` 要含聲調鍵或一聲空白。前段必須是超過門檻的純小寫字面英文，
/// 這樣凍結前段不會把注音、日文或標點鎖成英文；尾巴最多
/// [`ZH_SUFFIX_KEYS`] 個按鍵。
fn long_run_zh_boundary(
    text: &str,
    pieces: &[AsciiPiece],
    lexicon: &dyn Lexicon,
) -> Option<(usize, Syllable)> {
    let tone_key = text.chars().next_back()?;
    let (body_end, symbol) = if tone_key.is_whitespace() {
        (text.len() - tone_key.len_utf8(), TONE1)
    } else {
        let symbol = Keyboard::standard().symbol(tone_key)?;
        if class_of(symbol) != Class::Tone {
            return None;
        }
        (text.len() - tone_key.len_utf8(), symbol)
    };
    let low = body_end.saturating_sub(ZH_SUFFIX_KEYS);
    for start in low..body_end {
        let prefix = &text[..start];
        if prefix.len() < LONG_LITERAL_RUN || !prefix.bytes().all(|byte| byte.is_ascii_lowercase())
        {
            continue;
        }
        let body = &text[start..body_end];
        if body.is_empty() || !body.bytes().all(|byte| byte.is_ascii_lowercase()) {
            continue;
        }
        if let Some(syllable) = mixed_reading(body, symbol, pieces, lexicon) {
            return Some((start, syllable));
        }
    }
    None
}

/// 尾巴以一個完成的注音音節結尾時，回傳它的起點（`end` 不含）。
///
/// 結尾可以是聲調鍵，或當一聲用的空白；空白也可能只是音節之間的隔點，
/// 這時往左跳過空白再看前一個音節。
fn completed_syllable_start(
    text: &str,
    end: usize,
    pieces: &[AsciiPiece],
    lexicon: &dyn Lexicon,
) -> Option<usize> {
    if end == 0 {
        return None;
    }
    let last = text.as_bytes()[end - 1] as char;
    if last == ' ' {
        if let Some(start) = zh_syllable_start(text, end - 1, TONE1, pieces, lexicon) {
            return Some(start);
        }
        return completed_syllable_start(text, end - 1, pieces, lexicon);
    }
    let symbol = Keyboard::standard().symbol(last)?;
    if class_of(symbol) != Class::Tone {
        return None;
    }
    zh_syllable_start(text, end - 1, symbol, pieces, lexicon)
}

/// `text[..body_end]` 結尾、加上 `tone` 後能成音節的起點。
///
/// 同一串按鍵可能有多種合法切法（`xji3` 可以是 `x`＋我或裸）。先找成本最低
/// 的讀音，再從「成本不超過最低成本 1.5 倍」的候選裡取最長音節：這樣
/// `ji3`（我）會贏過 `xji3`（裸），不會把前面的英文 `x` 吃掉。鏈內實際
/// 切法仍交給 `plan_input`。
fn zh_syllable_start(
    text: &str,
    body_end: usize,
    tone: char,
    pieces: &[AsciiPiece],
    lexicon: &dyn Lexicon,
) -> Option<usize> {
    let low = body_end.saturating_sub(ZH_SUFFIX_KEYS);
    let mut candidates: Vec<(usize, i32)> = Vec::new();
    for start in low..body_end {
        let body = &text[start..body_end];
        if body.is_empty() || !body.bytes().all(|byte| byte.is_ascii_lowercase()) {
            continue;
        }
        let Some(syllable) = mixed_reading(body, tone, pieces, lexicon) else {
            continue;
        };
        let cost = lexicon
            .lookup(syllable.as_str())
            .iter()
            .map(|entry| entry.cost)
            .min()
            .unwrap_or(i32::MAX / 2);
        candidates.push((start, cost));
    }
    let cheapest = candidates.iter().map(|(_, cost)| *cost).min()?;
    candidates
        .into_iter()
        .filter(|(_, cost)| {
            let cost = i64::from(*cost);
            cost * 2 <= i64::from(cheapest) * 3
        })
        .map(|(start, _)| start)
        .min()
}

/// 尾巴連續已完成注音音節的（起點, 終點）。
///
/// 從字尾往回找最近的一個完成音節，再往左吃相鄰音節。字尾可以還帶著下一個
/// 未完成的音節或英文詞，那段會單獨規劃，不會把已顯示的漢字打回原始按鍵：
/// `z…zji3` 打完 `s`、`su` 時 `ji3` 仍在鏈裡。
fn zh_chain_span(
    text: &str,
    pieces: &[AsciiPiece],
    lexicon: &dyn Lexicon,
) -> Option<(usize, usize)> {
    let mut chain_end = None;
    for end in (1..=text.len()).rev() {
        if completed_syllable_start(text, end, pieces, lexicon).is_some() {
            chain_end = Some(end);
            break;
        }
    }
    let chain_end = chain_end?;
    let mut start = completed_syllable_start(text, chain_end, pieces, lexicon)?;
    // 再往左吃相鄰的完成音節（`ji3su3`、`ji3 su3`），直到接不上為止。
    while let Some(prev) = completed_syllable_start(text, start, pieces, lexicon) {
        if prev >= start {
            break;
        }
        start = prev;
    }
    Some((start, chain_end))
}

/// 英數混打的待定按鍵：累積原始按鍵，聲調或空白才決定是注音還是英文。
///
/// 對應前身 `core/session/mixed.go` 的 `pendingKeys`、`mixedText`、
/// `finishMixedTone` 與 `mixedBoundary` 的核心規則：
///
/// - 整串按鍵先試著組成注音音節，接聲調或空白後能成詞就當中文；
/// - 組不成時從最長的英文前段切開，前段照字面、後段接聲調當中文
///   （`helloji3` → `hello我`、`ji3hellot ` → `我hello吃`）；
/// - 完整英文詞接空白時保留空白（`hello `）；
/// - 都不是時整串照字面留下。
#[derive(Debug, Clone, Default)]
pub struct AsciiInput {
    pending: String,
    /// 與 `pending` 等長：`1` 表示這一鍵按著 Caps Lock。路由仍用 `pending`
    /// 的基礎字元，只有最後留下字面時才套用大小寫。
    pending_caps: String,
    pieces: Vec<AsciiPiece>,
    /// 這次組字實際按過的按鍵流（含空白與聲調）。統一管線用它重算片段。
    typed: String,
    /// 與 `typed` 等長：Caps Lock 位元，輸出英文字面時套用大小寫。
    typed_caps: String,
    /// 這個輸入層使用的英文詞表；`None` 時用行程共用的詞表。
    english: Option<std::sync::Arc<English>>,
    /// 待定按鍵已被使用者固定成字面；統一管線不得再改寫成假名。
    literalized: bool,
}

/// 聲調鍵套用後的結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToneOutcome {
    /// 這一鍵不是聲調鍵，或沒有待定按鍵；狀態不變。
    Ignored,
    /// 待定按鍵已補成注音音節。
    Completed,
    /// 組不成音節，聲調鍵照字面留在待定按鍵。
    Literal,
}

impl AsciiInput {
    /// 依 Caps Lock 位元把字面字母轉成大寫；其他字元原樣。
    fn cased(text: &str, caps: &str) -> String {
        text.chars()
            .zip(caps.chars())
            .map(|(ch, bit)| {
                if bit == '1' && ch.is_ascii_alphabetic() {
                    ch.to_ascii_uppercase()
                } else {
                    ch
                }
            })
            .collect()
    }

    /// 取走待定按鍵，回傳（原始按鍵, 套用 Caps 後的字面）。
    fn take_pending(&mut self) -> (String, String) {
        let raw = std::mem::take(&mut self.pending);
        let caps = std::mem::take(&mut self.pending_caps);
        let cased = Self::cased(&raw, &caps);
        (raw, cased)
    }

    /// 建立空狀態。
    pub fn new() -> Self {
        Self::default()
    }

    /// 指定英文詞表；引擎載入資料根目錄的 `english/` 後用它帶進來。
    pub fn with_english(mut self, english: Option<std::sync::Arc<English>>) -> Self {
        self.english = english;
        self
    }

    /// 實際使用的英文詞表。
    fn english(&self) -> &English {
        match &self.english {
            Some(english) => english,
            None => default_english(),
        }
    }

    /// 目前的原始按鍵。
    pub fn pending(&self) -> &str {
        &self.pending
    }

    /// 這次組字按過的完整按鍵流。
    pub fn typed(&self) -> &str {
        &self.typed
    }

    /// 把 `typed` 中從 `start` 開始的字面套用 Caps Lock 大小寫。
    ///
    /// `start` 是位元組位移；`typed_caps` 以字元對齊，所以先換算字元位置。
    pub(super) fn cased_typed(&self, start: usize, text: &str) -> String {
        let before = self
            .typed
            .get(..start)
            .map_or(0, |head| head.chars().count());
        let caps: String = self
            .typed_caps
            .chars()
            .skip(before)
            .take(text.chars().count())
            .collect();
        Self::cased(text, &caps)
    }

    /// 已完成的片段。
    pub fn pieces(&self) -> &[AsciiPiece] {
        &self.pieces
    }

    /// 是否沒有任何內容。
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty() && self.pieces.is_empty() && self.typed.is_empty()
    }

    /// 清空。
    pub fn reset(&mut self) {
        self.literalized = false;
        self.pending.clear();
        self.pending_caps.clear();
        self.pieces.clear();
        self.typed.clear();
        self.typed_caps.clear();
    }

    /// 已完成的注音音節，依序。
    #[allow(dead_code)] // 對外診斷用；session 目前只讀 pieces。
    pub fn syllables(&self) -> Vec<Syllable> {
        self.pieces
            .iter()
            .filter_map(|piece| match piece {
                AsciiPiece::Zh(syllable) => Some(syllable.clone()),
                AsciiPiece::Literal(_) => None,
            })
            .collect()
    }

    /// 加一個按鍵；空白與聲調鍵交給 [`AsciiInput::space`]／
    /// [`AsciiInput::tone`]。
    pub fn press(&mut self, ch: char) {
        self.press_caps(ch, false);
    }

    /// 加一個按鍵，並記下這一鍵是否按著 Caps Lock。
    pub(super) fn press_caps(&mut self, ch: char, caps: bool) {
        self.literalized = false;
        self.pending.push(ch);
        self.pending_caps.push(if caps { '1' } else { '0' });
        self.typed.push(ch);
        self.typed_caps.push(if caps { '1' } else { '0' });
    }

    /// 把目前的待定按鍵固定成字面。
    ///
    /// 使用者從候選清單選回原始按鍵時，即使那一串剛好也能解成羅馬字，也要
    /// 保留字面，不能再被下一次重建改寫成假名。
    pub fn force_literal(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let raw = std::mem::take(&mut self.pending);
        let caps = std::mem::take(&mut self.pending_caps);
        self.push_literal(&Self::cased(&raw, &caps));
        self.literalized = true;
    }

    /// 把一段已定案的字面放進按鍵流；不進待定按鍵。
    ///
    /// 混打推斷完日文片段後改走別的語言時，已顯示的日文要先變成固定前綴，
    /// 否則下一次重建會從按鍵流重算而消失。
    pub(super) fn seed_literal(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.push_literal(text);
        self.typed.push_str(text);
        self.typed_caps
            .extend(std::iter::repeat_n('0', text.chars().count()));
    }

    /// 用新的按鍵流重建待定按鍵與片段。
    ///
    /// 刪除整個片段時按鍵流中間會少一段，待定按鍵與片段必須跟著重算；重播
    /// 規則與 [`Session::press_char`] 相同：空白、聲調鍵、其餘按鍵。非 ASCII
    /// 的固定字面直接放回片段，不進待定按鍵。
    pub(super) fn replay(&mut self, keys: &str, lexicon: &dyn Lexicon) {
        self.replay_caps(keys, false, lexicon);
    }

    /// 用新的按鍵流重建；`caps` 為真時，這一串字母都記成 Caps Lock 字面。
    pub(super) fn replay_caps(&mut self, keys: &str, caps: bool, lexicon: &dyn Lexicon) {
        self.reset();
        for ch in keys.chars() {
            if !ch.is_ascii() {
                // 非 ASCII 是已定案的字面，會打斷前面的待定按鍵；先收尾，
                // 否則片段順序會變成「字面 + 尚未完成的按鍵」。
                self.flush();
                self.seed_literal(&ch.to_string());
            } else if ch == ' ' {
                self.space(lexicon);
            } else if !self.tone(ch, lexicon) {
                if caps {
                    self.press_caps(ch, true);
                } else {
                    self.press(ch);
                }
            }
        }
    }

    /// 空白：完成待定按鍵。
    ///
    /// 先試一聲讀音，再試英→中切點，最後照字面留下。照字面留下的按鍵後面
    /// 補一個空白（`5pm `、`2026 `）；顯示成注音但組不成字時保留注音，
    /// 空白當一聲吃掉（`c ` → `ㄏ`）。
    pub fn space(&mut self, lexicon: &dyn Lexicon) {
        self.typed.push(' ');
        self.typed_caps.push('0');
        if self.pending.is_empty() {
            self.push_literal(" ");
            return;
        }
        // 長小寫 run 的空白只有兩種結果：尾巴是完成注音時當一聲，否則整串
        // 照字面留下。兩者都不需要為整串跑完整規劃。
        if long_literal_keys(&self.pending) {
            let with_space = format!("{} ", self.pending);
            if let Some((at, syllable)) = long_run_zh_boundary(&with_space, &self.pieces, lexicon) {
                self.split_literal(at);
                self.push_zh(syllable);
                return;
            }
            let (_raw, cased) = self.take_pending();
            self.push_literal(&format!("{cased} "));
            return;
        }
        // R2：前一個英數 run 加上這個空白可以被注音完整解析，而且最後一個
        // 音節原本沒有聲調鍵時，空白是一聲。保留原按鍵，交給統一管線切分。
        let adapter = crate::mixed_latin::LexiconAdapter {
            zh: Some(lexicon),
            english: Some(self.english()),
            ..Default::default()
        };
        let with_space = format!("{} ", self.pending);
        // 切分器把尾巴判成已完成的注音音節時，照它的切點把前段留成字面，
        // 尾巴當注音。`rishireej/ ` 因此是 `rishire`＋`ㄍㄨㄥ`，不是整串
        // 字面；空白是否為一聲完全交給同一條管線決定。
        if let Some((at, syllable)) = self.planned_boundary(&with_space, lexicon) {
            self.split_literal(at);
            self.push_zh(syllable);
            return;
        }
        if crate::mixed_latin::space_is_first_tone(
            &with_space,
            &crate::mixed_latin::Options::default(),
            &adapter,
        ) {
            let (_raw, cased) = self.take_pending();
            self.push_literal(&format!("{cased} "));
            return;
        }
        if let Some(syllable) = mixed_reading(&self.pending, TONE1, &self.pieces, lexicon) {
            self.push_zh(syllable);
            return;
        }
        if let Some((at, syllable)) = self.boundary(TONE1, lexicon) {
            self.split_literal(at);
            self.push_zh(syllable);
            return;
        }
        let display = self.pending_display(lexicon);
        let composer = compose_keys(&self.pending);
        let (_raw, cased) = self.take_pending();
        if let Some(mut composer) = composer {
            if display == composer.string() {
                if let Some(syllable) = composer.add(TONE1) {
                    self.push_literal(syllable.as_str());
                    return;
                }
            }
        }
        self.push_literal(&format!("{cased} "));
    }

    /// 聲調鍵：完成待定按鍵，或照字面留下。
    ///
    /// 回傳 `true` 表示按鍵已被待定按鍵吸收。
    pub fn tone(&mut self, key: char, lexicon: &dyn Lexicon) -> bool {
        self.apply_tone(key, lexicon) != ToneOutcome::Ignored
    }

    /// 聲調鍵的唯一判定：套用之後回報是完成音節、照字面吸收，或不是聲調鍵。
    ///
    /// [`AsciiInput::tone`] 與 [`AsciiInput::tone_completes`] 都只看這一份
    /// 規則；不要另外重寫「哪些按鍵／切點會完成音節」。
    fn apply_tone(&mut self, key: char, lexicon: &dyn Lexicon) -> ToneOutcome {
        let Some(symbol) = Keyboard::standard().symbol(key) else {
            return ToneOutcome::Ignored;
        };
        if class_of(symbol) != Class::Tone {
            return ToneOutcome::Ignored;
        }
        if self.pending.is_empty() {
            return ToneOutcome::Ignored;
        }
        self.typed.push(key);
        self.typed_caps.push('0');
        if let Some(syllable) = mixed_reading(&self.pending, symbol, &self.pieces, lexicon) {
            self.push_zh(syllable);
            return ToneOutcome::Completed;
        }
        // 批次管線會把英數前段和尾巴的注音音節分開（`savul3` 是 `sa`＋
        // `vul3`），聲調鍵完成的是尾巴那一個音節；照同一份規劃切點拆開，
        // 增量狀態才不會整串留在 pending。
        let with_tone = format!("{}{key}", self.pending);
        // 長字面 run 不跑整串規劃：尾巴的注音音節直接切開，前段留在字面。
        if let Some((at, syllable)) = long_run_zh_boundary(&with_tone, &self.pieces, lexicon) {
            self.split_literal(at);
            self.push_zh(syllable);
            return ToneOutcome::Completed;
        }
        // 長小寫 run 沒有可切出的注音音節時，聲調鍵照字面留在 pending，
        // 不必再為整串跑一次完整規劃。
        if long_literal_keys(&self.pending) {
            self.pending.push(key);
            self.pending_caps.push('0');
            return ToneOutcome::Literal;
        }
        if let Some((at, syllable)) = self.planned_boundary(&with_tone, lexicon) {
            self.split_literal(at);
            self.push_zh(syllable);
            return ToneOutcome::Completed;
        }
        if let Some((at, syllable)) = self.boundary(symbol, lexicon) {
            self.split_literal(at);
            self.push_zh(syllable);
            return ToneOutcome::Completed;
        }
        self.pending.push(key);
        self.pending_caps.push('0');
        ToneOutcome::Literal
    }

    /// 聲調鍵是否會把待定按鍵補成一個注音音節。
    ///
    /// [`AsciiInput::tone`] 在組不出音節時會把聲調鍵照字面留進 pending，那種
    /// 情況仍要交給數字選字鍵處理；這裡只回報真正完成音節的狀況。判斷直接
    /// 用同一份 [`AsciiInput::apply_tone`]，不再另寫一套切點規則。
    pub(super) fn tone_completes(&self, key: char, lexicon: &dyn Lexicon) -> bool {
        let mut probe = self.clone();
        probe.apply_tone(key, lexicon) == ToneOutcome::Completed
    }

    /// 送出前把剩下的待定按鍵照字面留下。
    pub fn flush(&mut self) {
        if !self.pending.is_empty() {
            let (_raw, cased) = self.take_pending();
            self.push_literal(&cased);
        }
    }

    /// 英文自動補字建議：只做前綴補完。
    ///
    /// 拼字修正延到 Tab 開候選窗才計算，按鍵與快照路徑不得掃詞表。
    pub fn suggestion(&self) -> Option<String> {
        let raw = &self.pending;
        // 長字面 run 的英文補全沒有意義，前綴查詢只會隨按鍵數變慢。
        if long_literal_keys(raw) {
            return None;
        }
        let english = self.english();
        if raw.len() < 2 || !ascii_letters(raw) || english.has(raw) {
            return None;
        }
        let dict = english.dictionary();
        for suggestion in dict.prefix(raw, 5) {
            // 只補一個字母也是有效的行內提示；拼字修正不再走這條路。
            if suggestion.text.chars().count() > raw.chars().count() {
                return Some(suggestion.text);
            }
        }
        None
    }

    /// 找統一管線判定的英→中切點：回傳（前段字元數, 尾巴的注音音節）。
    ///
    /// 只接受最後一個輸出片段是注音、且尾巴只剩空白的情況；前段是 `text`
    /// 的位元組位移換算成字元數。這是增量版的 `plan_input`，與批次使用同一套
    /// 詞典與計分，切點不會因為「英文詞前綴」的舊規則而不同。
    fn planned_boundary(&self, text: &str, lexicon: &dyn Lexicon) -> Option<(usize, Syllable)> {
        let english = self.english();
        let adapter = crate::mixed_latin::LexiconAdapter {
            zh: Some(lexicon),
            english: Some(english),
            ..Default::default()
        };
        let cfg = crate::mixed::Config::default();
        let plans = crate::mixed::plan_input(
            text,
            english as &dyn crate::mixed::WordLookup,
            &cfg,
            Some(&adapter),
        );
        let plans = crate::mixed::visible_plans(plans, text);
        let plan = plans.last()?;
        if plan.mode != Lang::Zh || plan.start == 0 {
            return None;
        }
        // 前段要是純英文字母的 run；`3.5 ` 這種數字與標點混排仍照字面，
        // 不因為尾巴剛好組得成注音就被拆開。
        let prefix = &text[..plan.start];
        if !ascii_letters(prefix) {
            return None;
        }
        if !text[plan.end..].chars().all(char::is_whitespace) {
            return None;
        }
        let syllable = plan.zh.as_deref()?.split_whitespace().next_back()?;
        Some((
            text[..plan.start].chars().count(),
            Syllable::from_raw(syllable),
        ))
    }

    /// 找英→中切點：回傳（前段長度, 後段音節）。
    fn boundary(&self, tone: char, lexicon: &dyn Lexicon) -> Option<(usize, Syllable)> {
        let raw = &self.pending;
        let chars: Vec<char> = raw.chars().collect();
        for at in (1..chars.len()).rev() {
            let prefix: String = chars[..at].iter().collect();
            let rest: String = chars[at..].iter().collect();
            if !ascii_letters(&prefix) || !prototype().has(&prefix) {
                continue;
            }
            if !keys_in_syllable_order(&rest) {
                continue;
            }
            if let Some(syllable) = mixed_reading(&rest, tone, &self.pieces, lexicon) {
                return Some((prefix.len(), syllable));
            }
        }
        None
    }

    fn split_literal(&mut self, at: usize) {
        let prefix: String = self.pending.chars().take(at).collect();
        let prefix_caps: String = self.pending_caps.chars().take(at).collect();
        self.pending = self.pending.chars().skip(at).collect();
        self.pending_caps = self.pending_caps.chars().skip(at).collect();
        if !prefix.is_empty() {
            self.push_literal(&Self::cased(&prefix, &prefix_caps));
        }
    }

    fn push_zh(&mut self, syllable: Syllable) {
        self.pending.clear();
        self.pending_caps.clear();
        self.pieces.push(AsciiPiece::Zh(syllable));
    }

    /// 把字面放進已完成片段。
    ///
    /// 一個顯示字元一個 piece：字面的最小可分割單位是字元，後續的 unit
    /// provenance 也是逐字元。相鄰字面不在這裡合併，讀音組合改由候選的
    /// span 決定。
    fn push_literal(&mut self, text: &str) {
        for ch in text.chars() {
            self.pieces.push(AsciiPiece::Literal(ch.to_string()));
        }
    }

    /// 組字區顯示：已完成的片段加上待定按鍵。
    #[allow(dead_code)] // 對外診斷用；session 走 mixed_surface。
    pub fn display(&self, lexicon: &dyn Lexicon) -> String {
        let mut out = String::new();
        for piece in &self.pieces {
            match piece {
                AsciiPiece::Zh(syllable) => out.push_str(syllable.as_str()),
                AsciiPiece::Literal(text) => out.push_str(text),
            }
        }
        out.push_str(&self.pending_display(lexicon));
        out
    }

    /// 待定按鍵除了原按鍵之外的注音候選。
    ///
    /// 對照 `openMixedCandidates`：整串組得成注音時列注音本身；結尾是聲調鍵
    /// 但整串照字面時（`co6`）另列帶聲調的注音（ㄏㄟˊ）。
    pub fn reading_candidate(&self, raw: &str, lexicon: &dyn Lexicon) -> Option<String> {
        if raw.len() > 1 {
            let (last_at, key) = raw.char_indices().next_back()?;
            let body = &raw[..last_at];
            if let Some(symbol) = Keyboard::standard().symbol(key) {
                if class_of(symbol) == Class::Tone {
                    if let Some(mut composer) = compose_keys(body) {
                        if let Some(syllable) = composer.add(symbol) {
                            return Some(syllable.as_str().to_string());
                        }
                    }
                }
            }
        }
        let display = self.pending_display(lexicon);
        if display != raw {
            return Some(display);
        }
        compose_keys(raw).map(|composer| composer.string())
    }

    /// 待定按鍵的顯示字串。
    pub fn display_pending(&self, lexicon: &dyn Lexicon) -> String {
        self.pending_display(lexicon)
    }

    /// 用指定的英文查詢層顯示待定按鍵；讓測試不必依賴系統上的英文資料包。
    #[cfg(test)]
    fn display_pending_with(&self, lexicon: &dyn Lexicon, english: &English) -> String {
        self.pending_display_with(lexicon, english)
    }

    /// 待定按鍵的顯示：能組成注音時顯示注音，英文或打不成注音時照字面。
    ///
    /// 對照 `mixedText`：只有數字與標點、英數反序、或是英文詞／英文詞前綴
    /// 的按鍵照字面，其餘能組音時顯示注音。英文前綴若同時是一聲讀音
    ///（`up` 是 ㄧㄣ），仍顯示注音。
    fn pending_display(&self, lexicon: &dyn Lexicon) -> String {
        self.pending_display_with(lexicon, self.english())
    }

    fn pending_display_with(&self, lexicon: &dyn Lexicon, english: &English) -> String {
        let raw = &self.pending;
        if raw.is_empty() {
            return String::new();
        }
        let shown = Self::cased(raw, &self.pending_caps);
        // 長小寫 run 一律照字面顯示：DP 在同一種 run 上也是字面英文，
        // 不必每次按鍵都重跑 prototype／英文詞表查詢。
        if long_literal_keys(raw) {
            return shown;
        }
        if prototype().has(raw) {
            return shown;
        }
        if !raw.chars().any(char::is_alphabetic) {
            return shown;
        }
        // 數字與字母混在一起、任何聲調都組不成音節（5pm、3d）照字面。
        if raw.chars().any(|ch| ch.is_ascii_digit()) && !mixed_reachable(raw, &self.pieces, lexicon)
        {
            return shown;
        }
        if reversed_alnum(raw) {
            return shown;
        }
        let composer = compose_keys(raw);
        let english_prior =
            raw.chars().count() >= 2 && !english.dictionary().prefix(raw, 1).is_empty();
        if composer.is_some()
            && english_prior
            && mixed_reading(raw, TONE1, &self.pieces, lexicon).is_none()
        {
            return shown;
        }
        match composer {
            Some(composer) => composer.string(),
            None => shown,
        }
    }
}

/// 字母與數字混打、組得成音節但按鍵順序顛倒（`u2` 的 ㄧㄉ、`o1` 的 ㄟㄅ）。
fn reversed_alnum(raw: &str) -> bool {
    let letters = raw.chars().any(char::is_alphabetic);
    let digits = raw.chars().any(|ch| ch.is_ascii_digit());
    if !letters || !digits || keys_in_syllable_order(raw) || swapped_vowels(raw) {
        return false;
    }
    compose_keys(raw).is_some()
}

/// 快打時一個音節的按鍵只有相鄰兩鍵順序顛倒：介音晚韻母一鍵
///（`2/u` 是 ㄉㄥㄧ）、或聲母晚介音一鍵（`u2/` 是 ㄧㄉㄥ）。
fn swapped_vowels(raw: &str) -> bool {
    let keyboard = Keyboard::standard();
    let mut classes = Vec::new();
    for key in raw.chars() {
        let Some(symbol) = keyboard.symbol(key) else {
            return false;
        };
        classes.push(class_of(symbol));
    }
    matches!(
        classes.as_slice(),
        [Class::Medial, Class::Initial, Class::Final]
    ) || matches!(
        classes.as_slice(),
        [Class::Initial, Class::Final, Class::Medial] | [Class::Final, Class::Medial]
    )
}

impl Session {
    /// 把一次混打送出記進分語言學習（`language_learning.go`）。
    ///
    /// 注音片段記成中文，挑出詞面與讀音；照字面的英數片段記成英文。
    /// 只在送出時呼叫，關閉學習時不寫入。注音片段的讀音短於
    /// [`SessionConfig::min_trigger_len`] 時只記詞面證據。
    pub(super) fn learn_mixed_languages(&mut self) {
        if !self.config.learning || self.private {
            return;
        }
        let at = super::core::now_seconds();
        let left = self.committed.clone();
        let pieces = self.ascii.pieces().to_vec();
        // 字面 piece 是逐字元的；英文學習要先把相鄰字面接回同一個 run，
        // 否則 `hello` 會被當成五個單字母 token。
        let mut literal_run = String::new();
        for piece in pieces {
            match piece {
                AsciiPiece::Zh(syllable) => {
                    self.learn_literal_run(&mut literal_run, &left, at);
                    let surface = self.decode_syllable(&syllable);
                    if surface.is_empty() {
                        continue;
                    }
                    if crate::learn_guard::is_sensitive(&surface) {
                        log::debug!("學習守門：混打注音片段像敏感資料，跳過寫入");
                        continue;
                    }
                    let reading = syllable.as_str();
                    if crate::personal::reading_len(reading) < self.config.min_trigger_len {
                        self.personal.note_language_surface(
                            crate::personal::LanguageId::Zh,
                            &surface,
                            1,
                            at,
                        );
                        continue;
                    }
                    self.personal.note_language(
                        crate::personal::LanguageId::Zh,
                        reading,
                        &surface,
                        &left,
                        at,
                    );
                }
                AsciiPiece::Literal(text) => literal_run.push_str(&text),
            }
        }
        self.learn_literal_run(&mut literal_run, &left, at);
    }

    /// 一段連續字面的英文學習；逐字元 piece 先接回完整 token。
    fn learn_literal_run(&mut self, run: &mut String, left: &str, at: i64) {
        if run.trim().is_empty() {
            run.clear();
            return;
        }
        for token in run.split_whitespace() {
            if !crate::personal::english_token(token) || crate::learn_guard::is_sensitive(token) {
                continue;
            }
            self.personal
                .note_language(crate::personal::LanguageId::En, "", token, left, at);
        }
        run.clear();
    }

    /// Mixed 的純注音片段記錄語言證據。
    ///
    /// 混打管線的 `learn_mixed_languages` 讀 `ascii.pieces()`；純注音組字走
    /// 注音狀態機，沒有那條按鍵流，改由已完成的音節解碼出詞面。
    pub(super) fn learn_zh_lane_languages(&mut self) {
        if !self.config.learning || self.private {
            return;
        }
        let at = super::core::now_seconds();
        let left = self.committed.clone();
        let syllables = self.syllables.clone();
        for syllable in syllables {
            let surface = self.decode_syllable(&syllable);
            if surface.is_empty() || crate::learn_guard::is_sensitive(&surface) {
                continue;
            }
            let reading = syllable.as_str();
            if crate::personal::reading_len(reading) < self.config.min_trigger_len {
                self.personal.note_language_surface(
                    crate::personal::LanguageId::Zh,
                    &surface,
                    1,
                    at,
                );
            } else {
                self.personal.note_language(
                    crate::personal::LanguageId::Zh,
                    reading,
                    &surface,
                    &left,
                    at,
                );
            }
        }
    }

    /// 尾巴是否已經是顯示中的英文字面 run。
    ///
    /// `prefix` 是目前待定按鍵扣掉剛按下的字母。長 run 超過詞表窗口後由
    /// 統一管線固定成英文字面；後續字母只能接在同一個字面片段後面。
    fn trailing_literal_english(&self, prefix: &str) -> bool {
        let Some(last) = self.segments.last() else {
            return false;
        };
        if last.mode != Lang::En || last.script != Script::Latin {
            return false;
        }
        let Some(text) = self.base.get(last.start..last.end) else {
            return false;
        };
        !text.is_empty() && text.chars().all(|ch| ch.is_ascii_lowercase()) && prefix.ends_with(text)
    }

    /// 依按鍵推斷日文片段（`ja_mixed.go` 的 `maybeJapanese`）。
    ///
    /// 只在設定有日文解碼器時啟用。待定按鍵必須是兩個以上小寫 ASCII 字母、
    /// 組不成注音、不是英文詞或英文詞前綴，且能完整組成合法羅馬字；符合時
    /// 整段交給日文路徑，送出或取消後回到原本的模式。
    pub(super) fn try_japanese_run(&mut self) -> bool {
        if self.ja_run || self.config.ja.is_none() || !self.ascii.pieces().is_empty() {
            return false;
        }
        let raw = self.ascii.pending().to_string();
        if raw.len() < 2 || !raw.chars().all(|ch| ch.is_ascii_lowercase()) {
            return false;
        }
        if compose_keys(&raw).is_some() {
            return false;
        }
        let english = self.english();
        if !english.dictionary().prefix(&raw, 1).is_empty() {
            return false;
        }
        let config = crate::mixed::Config::default();
        let Some((kana, pending)) = crate::mixed::kana_for(&raw, &config, Some(english)) else {
            return false;
        };
        if kana.is_empty() || !pending.is_empty() {
            return false;
        }
        // 已經字面化的長英文 run 只能續接字面。日文可以從 run 開頭接手，
        // 但不能在使用者看到一整串英文字面後，才把前面幾鍵改寫成假名。
        if raw.len() > crate::mixed_latin::MAX_ENGLISH_CHARS
            && self.trailing_literal_english(&raw[..raw.len() - 1])
        {
            return false;
        }
        self.ascii.reset();
        self.romaji.reset();
        self.ja_run_keys = raw.clone();
        for ch in raw.chars() {
            self.romaji.press(Key::char(ch, false));
        }
        self.ja_run = true;
        true
    }

    /// 日文推斷的片段退格到空時回到原本的模式。
    pub(super) fn leave_empty_japanese_run(&mut self) {
        if !self.ja_run {
            return;
        }
        if !self.romaji.units().is_empty() || !self.romaji.pending().is_empty() {
            return;
        }
        self.ja_run = false;
        self.ja_run_keys.clear();
    }

    /// 目前顯示片段對應的按鍵流範圍（位元組）。
    ///
    /// 顯示一律走統一管線，因此用同一份 `plan_input` 重算；回傳長度與
    /// [`Session::segments`] 對不上時表示目前是舊路徑，呼叫端不要依索引刪除。
    pub(super) fn mixed_typed_spans(&self) -> Vec<(usize, usize)> {
        let Some(text) = self.latin_run_text() else {
            return Vec::new();
        };
        let Some(plans) = self.incremental_latin_split_for(text) else {
            return Vec::new();
        };
        let rendered = self.render_latin_plans(text, &plans);
        plans
            .iter()
            .zip(rendered)
            .filter(|(_, item)| !item.surface.is_empty())
            .map(|(plan, _)| (plan.start, plan.end))
            .collect()
    }

    /// 游標所在注音音節在按鍵流中的範圍；沒有時回傳 `None`。
    ///
    /// 候選與選字都只處理游標所在的那一個音節：游標在結尾時是尾端最後一個
    /// 注音（尾端開候選窗的空白不算）；游標停在片段邊界時，取游標左側片段
    /// 的最後一個注音音節。回傳（起點, 終點, 音節），範圍是 `typed` 的位元組
    /// 位移。
    fn mixed_zh_syllable(&self) -> Option<(usize, usize, Syllable)> {
        let text = self.latin_run_text()?;
        let at = self.mixed_rune().min(self.segments.len());
        let end = if at < self.segments.len() {
            // 游標在片段邊界：游標左側那個片段的最後一個音節。
            if at == 0 {
                return None;
            }
            self.mixed_typed_spans().get(at - 1)?.1
        } else {
            // 游標在結尾：先試整串按鍵流；尾端只是開候選窗的空白時再省略。
            let mut whole = self.ascii_input();
            whole.replay(text, &self.lexicon);
            let complete = whole.pending().is_empty()
                && matches!(whole.pieces().last(), Some(AsciiPiece::Zh(_)));
            if complete {
                text.len()
            } else {
                text.trim_end().len()
            }
        };
        if end == 0 || end > text.len() || !text.is_char_boundary(end) {
            return None;
        }
        // 重播到目標結尾：最後一個片段必須是注音音節，前面片段是它的前綴。
        let mut before = self.ascii_input();
        before.replay(&text[..end], &self.lexicon);
        if !before.pending().is_empty() {
            return None;
        }
        let pieces = before.pieces();
        let Some(AsciiPiece::Zh(expected)) = pieces.last() else {
            return None;
        };
        let expected = expected.clone();
        let prefix_pieces = &pieces[..pieces.len() - 1];
        // 從尾端往回掃切點：後段重播後只能有這一個注音音節，前段重播要
        // 重現前面的片段，這樣才不會切在音節按鍵中間。
        let starts: Vec<usize> = text[..end].char_indices().map(|(start, _)| start).collect();
        for start in starts.into_iter().rev() {
            let mut suffix = self.ascii_input();
            suffix.replay(&text[start..end], &self.lexicon);
            if !suffix.pending().is_empty() || suffix.pieces().len() != 1 {
                continue;
            }
            match &suffix.pieces()[0] {
                AsciiPiece::Zh(syllable) if syllable == &expected => {}
                _ => continue,
            }
            let mut prefix = self.ascii_input();
            prefix.replay(&text[..start], &self.lexicon);
            if prefix.pending().is_empty() && prefix.pieces() == prefix_pieces {
                return Some((start, end, expected));
            }
        }
        None
    }

    /// 游標右側 rune 所屬的片段索引。
    /// 字串中第 `rune` 個字元的位元組位移；超出長度時夾在結尾。
    fn rune_byte(text: &str, rune: usize) -> usize {
        text.char_indices()
            .nth(rune)
            .map(|(byte, _)| byte)
            .unwrap_or(text.len())
    }

    /// 游標右側那一個顯示字元的候選目標。
    ///
    /// 單位就是一個顯示字元；游標在結尾時由呼叫端先左移一格。目標只取
    /// 游標所在的那一個 unit，往右只延伸同一組注音符號，沒有整段字面
    /// 或整段組字的特例。
    pub(super) fn mixed_target_at_cursor(&self) -> Option<MixedTarget> {
        let units = &self.units;
        let count = units.len();
        if count == 0 {
            return None;
        }
        // 游標是 rune 座標；候選 target 是 unit。先換成 unit index，結尾
        // 或超出時落回最後一個 unit。空白不是可轉換 target，往回找。
        let mut start = self.unit_index_at_rune(self.mixed_rune()).min(count - 1);
        while start > 0 && units[start].surface.chars().all(char::is_whitespace) {
            start -= 1;
        }
        let mut end = start + 1;
        // 注音只往右組合相鄰的注音符号（`ㄛ|ˇ`）；漢字、かな與詞典詞都
        // 只作用在自己的 unit。
        let zhuyin =
            |unit: &DisplayUnit| unit.lang == Lang::Zh && unit.meta == DisplayUnitMeta::Zhuyin;
        let mut zh_reading: Option<String> = None;
        if zhuyin(&units[start]) {
            while end < count && zhuyin(&units[end]) {
                end += 1;
            }
        } else if literal_ascii_unit(&units[start]) {
            // 字面字母：往右聚成一個可組合的羅馬字音節（kyo、kka），
            // 不是把整個英文詞當 target。`hello` 不是單一音節，維持一格。
            let mut run_start = start;
            while run_start > 0 && literal_key_unit(&units[run_start - 1]) {
                run_start -= 1;
            }
            let mut run_end = end;
            while run_end < count && literal_key_unit(&units[run_end]) {
                run_end += 1;
            }
            // 游標停在整個字面 run 的起點時，target 就是這串原始按鍵：
            // `|ji3` 要能解回「我」，`|hello` 的第一項要是 `hello`。
            // 延伸上限與候選往後看一致（unit 數與 keys 位元組），不會退回
            // 整句重解。
            let at_run_start = self.mixed_rune() == self.unit_start_rune(run_start);
            if run_end > start {
                let keys: String = units[run_start..run_end]
                    .iter()
                    .map(|unit| unit.keys.as_str())
                    .collect();
                if at_run_start && keys.chars().all(|ch| ch.is_ascii_alphabetic()) {
                    let capped = run_end.min(run_start.saturating_add(Self::MAX_FORWARD_UNITS));
                    let span_keys: String = units[run_start..capped]
                        .iter()
                        .map(|unit| unit.keys.as_str())
                        .collect();
                    if capped > start && span_keys.len() <= Self::MAX_FORWARD_KEYS {
                        start = run_start;
                        end = capped;
                    }
                } else if at_run_start {
                    // 含數字或符號的 run 只在起點整串解讀；游標在聲調鍵
                    // 上時仍保留原本只作用於那一個字元的行為。
                    if let Some(reading) = Self::zh_reading_from_keys(&keys) {
                        zh_reading = Some(reading);
                        start = run_start;
                        end = run_end;
                    }
                }
            }
        }
        let raw = units[start..end]
            .iter()
            .map(|unit| unit.keys.as_str())
            .collect::<String>();
        let reading = zh_reading.or_else(|| {
            units[start..end]
                .iter()
                .map(|unit| unit.reading.as_deref())
                .collect::<Option<Vec<&str>>>()
                .map(|parts| parts.concat())
        });
        let rune_start = self.unit_start_rune(start);
        let rune_len: usize = units[start..end]
            .iter()
            .map(|unit| unit.surface.chars().count())
            .sum();
        let typed = match (self.unit_spans.get(start), self.unit_spans.get(end - 1)) {
            (Some(first), Some(last)) if first.0 < last.1 => (first.0, last.1),
            _ => (0, 0),
        };
        let (toneless, tone) = split_tone_key(&raw);
        Some(MixedTarget {
            typed,
            raw,
            raw_toneless: toneless,
            tone_key: tone,
            rune_start,
            rune_len,
            syllable: None,
            reading,
            ja: units[start].lang == Lang::Ja && units[start].meta != DisplayUnitMeta::Literal,
            zhuyin: units[start..end].iter().all(zhuyin),
        })
    }

    /// 目前候選窗鎖定的 target：顯示字元起點、長度與正規化 keys。
    ///
    /// 只給診斷紀錄使用；沒有候選窗時回 `None`。
    pub fn candidate_target(&self) -> Option<(usize, usize, String)> {
        self.mixed_target
            .as_ref()
            .map(|target| (target.rune_start, target.rune_len, target.raw.clone()))
    }

    /// 候選窗要作用在游標右側的字元；結尾先左移一格。
    ///
    /// 只有按 ↓ 會走到這裡。回傳是否有可開的候選。
    pub(super) fn open_mixed_cursor_candidates(&mut self) -> bool {
        self.open_mixed_candidates(false)
    }

    /// 混合英文補全的候選窗：Tab 用。
    ///
    /// 作用範圍是游標所在的整段英文待定詞，即使前面已經有注音轉換
    /// （`ji3hellp` 的 `hellp`），也不只換最後一個字元。
    pub(super) fn open_mixed_english_completion(&mut self) -> bool {
        // 按鍵路徑只準備前綴補完；Tab 真的開窗前才用同一份候選 builder
        // 把拼字修正補進清單，不改組字或重新切分。
        let raw = self.ascii.pending().to_string();
        if raw.is_empty() {
            return false;
        }
        let limit = self.max_candidates();
        self.candidates = self.mixed_raw_candidates(&raw, limit, true);
        // 沒有真正的英文補全或修正時 Tab 要交還應用程式，不能落進 ↓ 的
        // 逐字母 target 路徑。注音字面與全形變體不算英文候選。
        let has_english = self
            .candidates
            .iter()
            .skip(1)
            .any(|candidate| candidate.surface.chars().all(|ch| ch.is_ascii_alphabetic()));
        if !has_english {
            return false;
        }
        let is_word = self.english().has(&raw);
        if !self.open_mixed_candidates(true) {
            return false;
        }
        // 完整詞的字面已經是可送出的結果，高亮留在第一項，Tab＋Enter 不會
        // 換成別的詞。不是完整詞時直接高亮第一個非字面建議，Tab＋Enter
        // 就是修正結果，不必先按 ↓。
        if !is_word {
            if let Some(index) = self
                .candidates
                .iter()
                .position(|candidate| candidate.surface != raw)
            {
                self.highlighted = index;
            }
        }
        true
    }

    fn open_mixed_candidates(&mut self, whole_pending: bool) -> bool {
        self.sync_units();
        let text = self.composed_text();
        let runes = text.chars().count();
        if runes == 0 {
            return false;
        }
        // 整段都是英文待定詞時，候選是整串的拼字建議與補全，不是單一字母；
        // 套用時替換整個詞，游標留在結尾。Tab 允許前段已有注音（`ji3hellp`），
        // 只要 `typed` 以 `pending` 結尾就作用在整段待定詞；↓ 沿用舊行為，
        // 只有純英文 run 才整段開窗。
        let typed = self.ascii.typed().to_string();
        let pending = self.ascii.pending().to_string();
        // 整段英文補全只由 Tab 明確開啟，而且是一個獨立的「英文 run 補全」
        // 動作，不是一般候選 target。↓ 一律只對游標所在的那一個字母，
        // 不因為待定詞剛好等於整串 typed 就換掉整段。
        let whole = whole_pending && !pending.is_empty() && typed.ends_with(&pending);
        // 只有已經有英文補全／拼字建議時才走整串英文候選。注音與かな
        // 符號本身沒有這種清單，候選要留在游標右側的那一個字元。
        let english_pending = self.candidates.len() > 1
            && self
                .candidates
                .first()
                .is_some_and(|candidate| candidate.surface.is_ascii());
        if !self.in_zh_lane()
            && !self.in_ja_lane()
            && whole
            && english_pending
            && self.literal_spans.is_empty()
            && !self.candidates.is_empty()
        {
            let typed_start = typed.len().saturating_sub(pending.len());
            let pending_runes = pending.chars().count();
            let rune_start = runes.saturating_sub(pending_runes);
            let choices: Vec<Option<CandidateAction>> = self
                .candidates
                .iter()
                .map(|candidate| {
                    Some(CandidateAction {
                        insert: candidate.surface.clone(),
                        leftover: String::new(),
                        force_literal: true,
                        cursor: ChoiceCursor::TokenEnd,
                        syllable_edit: None,
                        ..CandidateAction::default()
                    })
                })
                .collect();
            self.mixed_choices = choices;
            self.mixed_target = Some(MixedTarget {
                typed: (typed_start, typed.len()),
                raw: pending.clone(),
                raw_toneless: pending,
                tone_key: None,
                rune_start,
                rune_len: pending_runes,
                syllable: None,
                reading: None,
                ja: false,
                zhuyin: false,
            });
            self.clear_candidate_highlight();
            self.candidate_window = true;
            // 開窗一律從單欄開始；導覽與 keep 由開窗路徑設定。
            self.candidate_expanded = false;
            self.navigating = true;
            self.keep_candidates = true;
            self.sync_units();
            return true;
        }
        if self.unit_index_at_rune(self.mixed_rune()) >= self.units.len() {
            // 結尾取最後一個 unit；尾巴是字面空白時往回找，空格不是
            // 可轉換的 target。
            let mut at = self.units.len().saturating_sub(1);
            while at > 0
                && self
                    .units
                    .get(at)
                    .is_some_and(|unit| unit.surface.chars().all(char::is_whitespace))
            {
                at -= 1;
            }
            self.set_mixed_rune(self.unit_start_rune(at));
        }
        let Some(target) = self.mixed_target_at_cursor() else {
            return false;
        };
        let (candidates, choices) = self.mixed_candidates_for(&target);
        if candidates.is_empty() {
            return false;
        }
        self.candidates = candidates;
        self.mixed_choices = choices;
        self.mixed_target = Some(target);
        self.clear_candidate_highlight();
        self.candidate_window = true;
        // 開窗一律從單欄開始；導覽與 keep 由開窗路徑設定。
        self.candidate_expanded = false;
        self.navigating = true;
        self.keep_candidates = true;
        self.sync_units();
        true
    }

    /// 最長的完整羅馬字前綴與剩下的原始字母。
    ///
    /// `hellp` 整段不合法，但 `he` 可以完整還原成 `へ`；候選用這個前綴
    /// 提供日文解讀，剩下的 `llp` 原樣保留。回傳 `None` 表示連第一個音節
    /// 都解析不出來。
    fn ja_kana_prefix(keys: &str) -> Option<(String, String)> {
        for split in (1..keys.len()).rev() {
            if !keys.is_char_boundary(split) || !keys[..split].is_ascii() {
                continue;
            }
            if let Some(kana) = Self::ja_keys_kana(&keys[..split]) {
                if split < keys.len() {
                    return Some((kana, keys[split..].to_string()));
                }
            }
        }
        None
    }

    /// 把羅馬字 keys 還原成かな；按鍵還沒打完時回 `None`。
    pub(super) fn ja_keys_kana(keys: &str) -> Option<String> {
        if keys.is_empty() || !keys.chars().all(|ch| ch.is_ascii_alphabetic()) {
            return None;
        }
        let mut input = RomajiInput::new();
        for ch in keys.chars() {
            input.press(Key::char(ch, false));
        }
        if !input.pending().is_empty() {
            return None;
        }
        let kana: String = input.units().iter().map(Unit::as_str).collect();
        (!kana.is_empty()).then_some(kana)
    }

    /// 日文 target 的解碼器讀音。
    ///
    /// 一律以 unit 的 keys 還原出的かな為準，確保同一個 unit 不論在哪個
    /// lane、畫面是平假名還是片假名都拿到同一組候選。小書きかな（`ょ` 的
    /// keys 是 `yo`）還原後字形不同時，才用 unit 的讀音修正。
    fn ja_decoder_reading(target: &MixedTarget) -> Option<String> {
        let derived = Self::ja_keys_kana(&target.raw);
        match (derived, target.reading.clone()) {
            (Some(keys_kana), Some(reading)) => {
                if keys_kana == crate::ja::rewrite::to_hiragana(&reading) {
                    Some(keys_kana)
                } else {
                    Some(reading)
                }
            }
            (Some(keys_kana), None) => Some(keys_kana),
            (_, reading) => reading,
        }
    }

    /// 注音 keys 還原成注音讀音；有非注音鍵時回 `None`。
    fn zh_reading_from_keys(keys: &str) -> Option<String> {
        let keyboard = Keyboard::standard();
        let mut reading = String::new();
        for key in keys.chars() {
            reading.push(keyboard.symbol(key)?);
        }
        (!reading.is_empty() && !parse_reading(&reading).is_empty()).then_some(reading)
    }

    /// target 若是純注音 lane 的一般單字元音節，回傳它在 `syllables` 的索引。
    ///
    /// 這個索引只拿來套用既有的片段選字（保留 User 標記），範圍仍由
    /// target 的 rune 決定；多字音節或注音符号 target 不回傳。
    fn target_edit_window(&self, target: &MixedTarget) -> Option<usize> {
        if !self.in_zh_lane()
            || target.rune_len != 1
            || self.zh_segment_is_multi_char(target.rune_start)
        {
            return None;
        }
        let index_at = self.unit_index_at_rune(target.rune_start);
        let unit = self.units.get(index_at)?;
        if unit.lang != Lang::Zh
            || matches!(
                unit.meta,
                DisplayUnitMeta::Literal | DisplayUnitMeta::Unknown | DisplayUnitMeta::Zhuyin
            )
        {
            return None;
        }
        let index = self
            .units
            .iter()
            .take(index_at)
            .filter(|unit| {
                unit.lang == Lang::Zh
                    && !matches!(
                        unit.meta,
                        DisplayUnitMeta::Literal
                            | DisplayUnitMeta::Unknown
                            | DisplayUnitMeta::Zhuyin
                    )
            })
            .count();
        (index < self.syllables.len()).then_some(index)
    }

    /// 游標所在字面字母的整個連續 run（向左延伸到 run 開頭）。
    ///
    /// ↓ 的 target 仍是最後一個字母（既有契約）；英文／完整羅馬字的另一種
    /// 解讀用這個 run 當候選動作的範圍，選了才一次換整段。
    fn literal_run_target(&self, target: &MixedTarget) -> Option<MixedTarget> {
        let at = self.unit_index_at_rune(target.rune_start);
        if !self.units.get(at).is_some_and(literal_ascii_unit) {
            return None;
        }
        let mut start = at;
        while start > 0 && literal_ascii_unit(&self.units[start - 1]) {
            start -= 1;
        }
        let mut end = at + 1;
        while end < self.units.len() && literal_ascii_unit(&self.units[end]) {
            end += 1;
        }
        if end.saturating_sub(start) < 2 {
            return None;
        }
        let raw: String = self.units[start..end]
            .iter()
            .map(|unit| unit.keys.as_str())
            .collect();
        let rune_start = self.unit_start_rune(start);
        let rune_len: usize = self.units[start..end]
            .iter()
            .map(|unit| unit.surface.chars().count())
            .sum();
        let typed = match (self.unit_spans.get(start), self.unit_spans.get(end - 1)) {
            (Some(first), Some(last)) if first.0 < last.1 => (first.0, last.1),
            _ => (0, 0),
        };
        Some(MixedTarget {
            typed,
            raw_toneless: raw.clone(),
            raw,
            tone_key: None,
            rune_start,
            rune_len,
            syllable: None,
            reading: None,
            ja: false,
            zhuyin: false,
        })
    }

    /// 游標位置往後看的最大 unit 數。
    ///
    /// 候選是「游標之後 1..=N 個 unit 的 keys 串接」，不是整句重解；16 個
    /// unit 足以覆蓋 `たちばな`（4）與一般英文詞（`tachibana` 9），也讓每個
    /// span 的解碼成本有明確上限。keys 另外限制在
    /// [`Self::MAX_FORWARD_KEYS`] 個 ASCII 位元組。
    const MAX_FORWARD_UNITS: usize = 16;
    /// 往後看的 keys 長度上限（ASCII 位元組）。
    const MAX_FORWARD_KEYS: usize = 32;

    /// 為游標所在 target 產生候選；每個候選都記住自己的 span。
    ///
    /// 第一項是游標那一段的原字面（`ca` 的 `ca`、`ji3` 的 `ji3`）；
    /// 之後把游標之後相鄰 unit 的 keys 串成 1..=N 個 unit 的 span，越長的
    /// span 越優先。選了只替換該 span，前後 unit 不動。
    fn mixed_candidates_for(
        &self,
        target: &MixedTarget,
    ) -> (Vec<Candidate>, Vec<Option<CandidateAction>>) {
        let anchor = self.unit_index_at_rune(target.rune_start);
        let base_end = self
            .unit_index_at_rune(target.rune_start.saturating_add(target.rune_len))
            .max(anchor.saturating_add(1))
            .min(self.units.len());
        let base_units = base_end.saturating_sub(anchor).max(1);
        let mut out: Vec<(Candidate, CandidateAction)> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let push = |out: &mut Vec<(Candidate, CandidateAction)>,
                    seen: &mut std::collections::HashSet<String>,
                    candidate: Candidate,
                    mut action: CandidateAction| {
            if !seen.insert(candidate.surface.clone()) {
                return;
            }
            action.target.get_or_insert_with(|| target.clone());
            if action.typed_span.is_none() {
                action.typed_span = Some(
                    action
                        .target
                        .as_ref()
                        .map(|span| span.typed)
                        .unwrap_or(target.typed),
                );
            }
            if action.rune_span.is_none() {
                action.rune_span = action
                    .target
                    .as_ref()
                    .map(|span| (span.rune_start, span.rune_len));
            }
            out.push((candidate, action));
        };

        // 第一項：游標所在那一段的原字面。沒有現成候選字時（空的注音符號
        // 等）仍保留這個 fallback，讓使用者能選回原樣。
        let mut base_candidates = self.span_candidates(target);
        if let Some((_, action)) = base_candidates.first_mut() {
            action.target.get_or_insert_with(|| target.clone());
        }
        let mut base_iter = base_candidates.drain(..);
        if let Some((candidate, action)) = base_iter.next() {
            push(&mut out, &mut seen, candidate, action);
        }
        let base_rest: Vec<(Candidate, CandidateAction)> = base_iter.collect();
        // 游標那一段自己的候選（`た` 的 `ta`、`他`…）先排完，再往後看更長的
        // span。既有契約要求第二項是游標那個字的按鍵；`たちばな` 的 `橘`
        // 仍會排在第一批候選內。
        for (candidate, action) in base_rest {
            push(&mut out, &mut seen, candidate, action);
        }

        // 往後看：長 span 先，同字面去重；原字面等於目前畫面時不重複列。
        let max_units = (self.units.len().saturating_sub(anchor)).min(Self::MAX_FORWARD_UNITS);
        let mut len = max_units;
        while len >= 1 {
            if len != base_units {
                if let Some(span) = self.forward_span(anchor, len) {
                    let span_text = self.target_surface(&span);
                    for (candidate, mut action) in self.span_candidates(&span) {
                        if candidate.surface == span_text {
                            continue;
                        }
                        action.target.get_or_insert_with(|| span.clone());
                        push(&mut out, &mut seen, candidate, action);
                    }
                }
            }
            len -= 1;
        }
        split_choices(out)
    }

    /// 游標之後第 `start` 個 unit 起、`len` 個 unit 的候選 span。
    ///
    /// 只有同一種來源的相鄰 unit 才串成一個讀音：字面 ASCII、かな、注音
    /// 符號。混合來源（かな＋漢字、字面＋注音）回 `None`，避免把已完成
    /// 的內容重新解讀。
    fn forward_span(&self, start: usize, len: usize) -> Option<MixedTarget> {
        let units = self.units.get(start..start.checked_add(len)?)?;
        if units.is_empty() {
            return None;
        }
        // 已釘住（`Owner::User`）的 unit 不能被 span 吞掉。anchor 自己可以
        // 是 User：游標停在釘住的字上時，使用者明確在重讀那一段，可以沿著
        // 同一個釘住 run 往後選（`わtaし` → `私`）。但從未釘住的內容往後
        // 延伸時，遇到 User 就停，避免把剛固定的字還原成原始按鍵。
        if units[0].owner != crate::composition::Owner::User
            && units
                .iter()
                .skip(1)
                .any(|unit| unit.owner == crate::composition::Owner::User)
        {
            return None;
        }
        let keys: String = units.iter().map(|unit| unit.keys.as_str()).collect();
        if keys.len() > Self::MAX_FORWARD_KEYS {
            return None;
        }
        let literals = units.iter().all(literal_key_unit);
        let kana = units
            .iter()
            .all(|unit| unit.lang == Lang::Ja && unit.meta == DisplayUnitMeta::Kana);
        let zhuyin = units
            .iter()
            .all(|unit| unit.meta == DisplayUnitMeta::Zhuyin);
        let single = units.len() == 1;
        if !(literals || kana || zhuyin || single) {
            return None;
        }
        let reading = units
            .iter()
            .map(|unit| unit.reading.as_deref())
            .collect::<Option<Vec<&str>>>()
            .map(|parts| parts.concat());
        let rune_start = self.unit_start_rune(start);
        let rune_len: usize = units.iter().map(|unit| unit.surface.chars().count()).sum();
        let typed = match (
            self.unit_spans.get(start),
            self.unit_spans.get(start + units.len() - 1),
        ) {
            (Some(first), Some(last)) if first.0 < last.1 => (first.0, last.1),
            _ => (0, 0),
        };
        let (toneless, tone) = split_tone_key(&keys);
        Some(MixedTarget {
            typed,
            raw_toneless: toneless,
            raw: keys,
            tone_key: tone,
            rune_start,
            rune_len,
            syllable: None,
            reading,
            ja: kana,
            zhuyin,
        })
    }

    /// target 在目前畫面上的字面。
    fn target_surface(&self, target: &MixedTarget) -> String {
        let text = self.composed_text();
        let start = Self::rune_byte(&text, target.rune_start);
        let end = text[start..]
            .chars()
            .take(target.rune_len)
            .map(char::len_utf8)
            .sum::<usize>()
            + start;
        text[start..end].to_string()
    }

    /// 為一個字元目標產生候選與套用動作。
    ///
    /// 範圍只由 `target`（顯示字元與 keys）決定；這裡不讀 lane 狀態或文節。
    /// 語言只在選解碼器時用到，而解碼器輸入也從同一組 keys 還原。
    fn span_candidates(&self, target: &MixedTarget) -> Vec<(Candidate, CandidateAction)> {
        let text = self.composed_text();
        let start = Self::rune_byte(&text, target.rune_start);
        let end = text[start..]
            .chars()
            .take(target.rune_len)
            .map(char::len_utf8)
            .sum::<usize>()
            + start;
        let surface = text[start..end].to_string();
        let mut out: Vec<(Candidate, CandidateAction)> = Vec::new();
        // 字面字母聚成的羅馬字音節（游標在 k 的 kyo）：候選要含かな與
        // 詞典詞，選了之後才由 `convert_unit` 固定成一個 unit。這是
        // target 的 keys 決定，不是整串英文補全。
        let literal_romaji = target.reading.is_none()
            && !target.ja
            && target.rune_len > 1
            && target.raw.chars().all(|ch| ch.is_ascii_alphabetic());
        if literal_romaji {
            if let Some(kana) = Self::ja_keys_kana(&target.raw) {
                let mut push = |text: String, cost: i32, source: CandidateSource| {
                    if out.iter().any(|(candidate, _)| candidate.surface == text) {
                        return;
                    }
                    out.push((
                        Candidate::new(text.clone(), target.raw.clone(), cost, source),
                        CandidateAction {
                            insert: text,
                            leftover: String::new(),
                            force_literal: false,
                            cursor: ChoiceCursor::AfterInsert,
                            syllable_edit: None,
                            ..CandidateAction::default()
                        },
                    ));
                };
                push(surface.clone(), 0, CandidateSource::Literal);
                push(kana.clone(), 1, CandidateSource::Literal);
                if target.raw != surface && target.raw != kana {
                    push(target.raw.clone(), i32::MAX, CandidateSource::Literal);
                }
                for transform in [
                    crate::ja::live::KanaTransform::Katakana,
                    crate::ja::live::KanaTransform::HalfwidthKana,
                ] {
                    let text = transform.apply(&kana);
                    if !text.is_empty() && text != kana {
                        push(text, i32::MAX / 2, CandidateSource::Literal);
                    }
                }
                if let Some(decoder) = self.config.ja.clone() {
                    let chars: Vec<char> = kana.chars().collect();
                    for result in
                        decoder.results(&chars, &JaContext::default(), self.max_candidates().max(1))
                    {
                        let conversion = result.conversion();
                        push(
                            conversion.surface,
                            conversion.cost,
                            CandidateSource::Lexicon,
                        );
                    }
                }
                return out;
            }
            // 整段不是完整羅馬字（`hellp`）：先列目前字面，再列最長
            // 完整前綴的日文解讀，剩下的字母原樣接回。
            out.push((
                Candidate::new(
                    surface.clone(),
                    target.raw.clone(),
                    0,
                    CandidateSource::Literal,
                ),
                CandidateAction {
                    insert: surface.clone(),
                    leftover: String::new(),
                    force_literal: false,
                    cursor: ChoiceCursor::AfterInsert,
                    syllable_edit: None,
                    ..CandidateAction::default()
                },
            ));
            if let Some((kana, leftover)) = Self::ja_kana_prefix(&target.raw) {
                let text = format!("{kana}{leftover}");
                if text != surface {
                    out.push((
                        Candidate::new(
                            text,
                            target.raw.clone(),
                            i32::MAX / 3,
                            CandidateSource::Literal,
                        ),
                        CandidateAction {
                            insert: kana,
                            leftover,
                            force_literal: false,
                            cursor: ChoiceCursor::AfterInsert,
                            syllable_edit: None,
                            ..CandidateAction::default()
                        },
                    ));
                }
            }
            return out;
        }
        // 字面片段：只列這一個字元（英文 `hello` 的 `o`），不往左組詞。
        if target.reading.is_none() && !target.ja {
            out.push((
                Candidate::new(
                    surface.clone(),
                    surface.clone(),
                    0,
                    CandidateSource::Literal,
                ),
                CandidateAction {
                    insert: surface.clone(),
                    leftover: String::new(),
                    force_literal: false,
                    cursor: ChoiceCursor::AfterInsert,
                    syllable_edit: None,
                    ..CandidateAction::default()
                },
            ));
            if let Some(full) = crate::symbols::width_variant(&surface) {
                if full != surface {
                    out.push((
                        Candidate::new(full.clone(), surface.clone(), 1, CandidateSource::Literal),
                        CandidateAction {
                            insert: full,
                            leftover: String::new(),
                            force_literal: false,
                            cursor: ChoiceCursor::AfterInsert,
                            syllable_edit: None,
                            ..CandidateAction::default()
                        },
                    ));
                }
            }
            // 反引號前導的多變體符號：候選是同一組的其他寫法。
            if let Some(variants) = crate::engine::prefix_variants_for_surface(&surface) {
                for variant in variants {
                    if *variant == surface
                        || out
                            .iter()
                            .any(|(candidate, _)| candidate.surface == *variant)
                    {
                        continue;
                    }
                    out.push((
                        Candidate::new(
                            (*variant).to_string(),
                            surface.clone(),
                            1,
                            CandidateSource::Literal,
                        ),
                        CandidateAction {
                            insert: (*variant).to_string(),
                            leftover: String::new(),
                            force_literal: false,
                            cursor: ChoiceCursor::AfterInsert,
                            syllable_edit: None,
                            ..CandidateAction::default()
                        },
                    ));
                }
            }
            // 同一個字面 run 的另一種語言解讀：顯示英文時給完整羅馬字
            // （`case` → かせ、`hellp` → へllp）；顯示かな時原始輸入已在
            // 上面的清單裡。範圍由 action 自己帶，套用只換這一段 run。
            if let Some(run) = self.literal_run_target(target) {
                if run.raw != target.raw {
                    if let Some(kana) = Self::ja_keys_kana(&run.raw) {
                        if kana != surface {
                            let action = CandidateAction {
                                insert: kana.clone(),
                                leftover: String::new(),
                                force_literal: false,
                                cursor: ChoiceCursor::AfterInsert,
                                syllable_edit: None,
                                typed_span: Some(run.typed),
                                rune_span: Some((run.rune_start, run.rune_len)),
                                target: Some(run.clone()),
                                ..CandidateAction::default()
                            };
                            out.push((
                                Candidate::new(
                                    kana,
                                    run.raw.clone(),
                                    i32::MAX,
                                    CandidateSource::Literal,
                                ),
                                action,
                            ));
                        }
                    } else if let Some((kana, leftover)) = Self::ja_kana_prefix(&run.raw) {
                        let text = format!("{kana}{leftover}");
                        if text != surface {
                            let action = CandidateAction {
                                insert: kana,
                                leftover,
                                force_literal: false,
                                cursor: ChoiceCursor::AfterInsert,
                                syllable_edit: None,
                                typed_span: Some(run.typed),
                                rune_span: Some((run.rune_start, run.rune_len)),
                                target: Some(run.clone()),
                                ..CandidateAction::default()
                            };
                            out.push((
                                Candidate::new(
                                    text,
                                    run.raw.clone(),
                                    i32::MAX,
                                    CandidateSource::Literal,
                                ),
                                action,
                            ));
                        }
                    }
                }
            }
            return out;
        }
        if target.ja {
            let kana = Self::ja_decoder_reading(target);
            if let Some(kana) = kana.as_deref() {
                let mut ranked: Vec<(Candidate, CandidateAction)> = Vec::new();
                if let Some(decoder) = self.config.ja.clone() {
                    let chars: Vec<char> = kana.chars().collect();
                    let results = decoder.results(
                        &chars,
                        &JaContext::default(),
                        self.max_candidates().max(1),
                    );
                    for result in results {
                        let conversion = result.conversion();
                        let text = conversion.surface.clone();
                        if ranked
                            .iter()
                            .any(|(candidate, _)| candidate.surface == text)
                        {
                            continue;
                        }
                        ranked.push((
                            Candidate::new(
                                text.clone(),
                                kana.to_string(),
                                conversion.cost,
                                CandidateSource::Lexicon,
                            ),
                            CandidateAction {
                                insert: text.clone(),
                                leftover: String::new(),
                                force_literal: false,
                                cursor: if text.chars().count() > 1 && text.chars().all(is_kana) {
                                    ChoiceCursor::AfterFirst
                                } else {
                                    ChoiceCursor::AfterInsert
                                },
                                syllable_edit: None,
                                ..CandidateAction::default()
                            },
                        ));
                    }
                }
                if !kana.is_empty()
                    && !ranked
                        .iter()
                        .any(|(candidate, _)| candidate.surface == kana)
                {
                    ranked.push((
                        Candidate::new(
                            kana.to_string(),
                            kana.to_string(),
                            0,
                            CandidateSource::Literal,
                        ),
                        CandidateAction {
                            insert: kana.to_string(),
                            leftover: String::new(),
                            force_literal: false,
                            cursor: ChoiceCursor::AfterFirst,
                            syllable_edit: None,
                            ..CandidateAction::default()
                        },
                    ));
                }
                // 同一個 target 的かな變體；只看 keys 還原出的かな，不讀文節。
                for transform in [
                    crate::ja::live::KanaTransform::Katakana,
                    crate::ja::live::KanaTransform::HalfwidthKana,
                ] {
                    let text = transform.apply(kana);
                    if text.is_empty()
                        || text == kana
                        || ranked
                            .iter()
                            .any(|(candidate, _)| candidate.surface == text)
                    {
                        continue;
                    }
                    ranked.push((
                        Candidate::new(
                            text.clone(),
                            kana.to_string(),
                            i32::MAX / 2,
                            CandidateSource::Literal,
                        ),
                        CandidateAction {
                            insert: text.clone(),
                            leftover: String::new(),
                            force_literal: false,
                            cursor: if text.chars().count() > 1 && text.chars().all(is_kana) {
                                ChoiceCursor::AfterFirst
                            } else {
                                ChoiceCursor::AfterInsert
                            },
                            syllable_edit: None,
                            ..CandidateAction::default()
                        },
                    ));
                }
                // [0] 目前值。[1] 原始羅馬字；選回它時固定在起點，再開候選
                // 仍是同一個整段目標。
                if !surface.is_empty() {
                    let is_raw = surface == target.raw;
                    out.push((
                        Candidate::new(
                            surface.clone(),
                            kana.to_string(),
                            0,
                            CandidateSource::Lexicon,
                        ),
                        CandidateAction {
                            insert: surface.clone(),
                            leftover: String::new(),
                            force_literal: is_raw,
                            cursor: if is_raw {
                                ChoiceCursor::Start
                            } else {
                                ChoiceCursor::AfterInsert
                            },
                            syllable_edit: None,
                            ..CandidateAction::default()
                        },
                    ));
                }
                if !target.raw.is_empty() && target.raw != surface {
                    out.push((
                        Candidate::new(
                            target.raw.clone(),
                            kana.to_string(),
                            i32::MAX,
                            CandidateSource::Literal,
                        ),
                        CandidateAction {
                            insert: target.raw.clone(),
                            leftover: String::new(),
                            force_literal: true,
                            cursor: ChoiceCursor::Start,
                            syllable_edit: None,
                            ..CandidateAction::default()
                        },
                    ));
                }
                out.extend(ranked);
            }
            return out;
        }
        // 注音音節：目前值、原始按鍵，再來才是詞典與其他解讀。
        if let Some(reading) = target.reading.as_deref() {
            // 讀音由 target 的 keys 還原；還原結果和 provenance 對不上時
            // 才退回 unit 記下的讀音（例如回放後只得到半個音節）。
            let reading = Self::zh_reading_from_keys(&target.raw)
                .filter(|derived| derived == reading)
                .unwrap_or_else(|| reading.to_string());
            let syllable = target.syllable.or_else(|| self.target_edit_window(target));
            let (candidates, choices) = self.zh_choice_candidates(
                &reading,
                &target.raw,
                &surface,
                syllable.map(|start| EditWindow { start, len: 1 }),
            );
            return candidates
                .into_iter()
                .zip(choices)
                .filter_map(|(candidate, action)| action.map(|action| (candidate, action)))
                .collect();
        }
        out
    }

    /// 一個注音讀音的詞典候選；不改動工作階段。
    fn zh_syllable_candidates(&self, reading: &str) -> Vec<Candidate> {
        let units = [reading];
        let Ok(lattice) = Lattice::build(&units, &self.lexicon, &self.ctx) else {
            return Vec::new();
        };
        let scorer = super::core::zh_scorer(&self.ctx, self.zh_lm.as_deref());
        let decoder = super::core::zh_decoder(&self.lexicon, &self.ctx, scorer.as_ref());
        let (hypotheses, _) = decoder.nbest(&lattice, &Locks::new(), false, self.max_candidates());
        let hypotheses = self.rank_zh_hypotheses(hypotheses, reading);
        let literal = reading.to_string();
        let mut out: Vec<Candidate> = Vec::new();
        for hypothesis in hypotheses {
            if hypothesis.text == literal {
                continue;
            }
            if out
                .iter()
                .any(|candidate| candidate.surface == hypothesis.text)
            {
                continue;
            }
            out.push(Candidate::new(
                hypothesis.text,
                reading.to_string(),
                hypothesis.cost,
                CandidateSource::Lexicon,
            ));
        }
        out.truncate(self.max_candidates().max(1));
        out
    }

    /// 注音候選的固定順序：目前值、原始輸入、其餘推薦排序。
    ///
    /// `current` 是組字區已經顯示的字，`raw` 是打出這個讀音的按鍵（選了
    /// `ㄨㄛˇ` 這種注音字面時會由讀音還原成 `ji3`）。第一項永遠是使用者
    /// 現在看到的字，第二項是原始輸入；英文被誤判成注音、或注音被誤判成
    /// 其他語言時，直接按 `2` 就能選回原樣。第三項起才接詞典、學習與
    /// rerank 的推薦結果。
    pub(super) fn zh_choice_candidates(
        &self,
        reading: &str,
        raw: &str,
        current: &str,
        syllable_edit: Option<EditWindow>,
    ) -> (Vec<Candidate>, Vec<Option<CandidateAction>>) {
        let raw = zh_raw_keys(reading, raw);
        let mut out: Vec<(Candidate, CandidateAction)> = Vec::new();
        if !current.is_empty() {
            let literal = current == reading || current == raw || current.is_ascii();
            out.push((
                Candidate::new(
                    current.to_string(),
                    reading.to_string(),
                    0,
                    if literal {
                        CandidateSource::Literal
                    } else {
                        CandidateSource::Lexicon
                    },
                ),
                CandidateAction {
                    insert: current.to_string(),
                    leftover: String::new(),
                    force_literal: literal,
                    // 字面候選（含注音字面）整段凍結成同一個可拆回的單位，
                    // 游標留在字面尾端，Backspace 才能像舊版一樣刪聲調。
                    cursor: ChoiceCursor::AfterInsert,
                    syllable_edit: if literal { None } else { syllable_edit },
                    ..CandidateAction::default()
                },
            ));
        }
        if !raw.is_empty() && raw != current {
            out.push((
                Candidate::new(
                    raw.clone(),
                    reading.to_string(),
                    0,
                    CandidateSource::Literal,
                ),
                CandidateAction {
                    insert: raw.clone(),
                    leftover: String::new(),
                    force_literal: true,
                    // 原始輸入整段凍結；游標留在尾端。
                    cursor: ChoiceCursor::AfterInsert,
                    syllable_edit: None,
                    ..CandidateAction::default()
                },
            ));
        }
        // 模糊音跟未開窗的清單一致：目前值、原始輸入之後接推薦。逐字元
        // 候選窗過去只跑主讀音解碼，↓ 改成逐字元 target 後近音候選消失；
        // 這裡補回來，位置與未開窗清單相同。
        let syllable_candidates = self.zh_syllable_candidates(reading);
        let readings: Vec<String> = reading.split_whitespace().map(str::to_string).collect();
        for candidate in self.fuzzy_candidates(&readings) {
            if candidate.surface == current
                || candidate.surface == raw
                || syllable_candidates
                    .iter()
                    .any(|item| item.surface == candidate.surface)
                || out
                    .iter()
                    .any(|(item, _)| item.surface == candidate.surface)
            {
                continue;
            }
            let insert_keys = zh_keys_from_reading(&candidate.reading);
            out.push((
                candidate.clone(),
                CandidateAction {
                    insert: candidate.surface.clone(),
                    // 模糊音候選有詞典讀音時，套用要換成它自己的 ASCII
                    // 按鍵（`遭` → `yl4`），不能把字面塞進按鍵流讓 keys
                    // 變成非 ASCII。沒有讀音時才退回原本的字面凍結。
                    force_literal: insert_keys.is_none(),
                    insert_keys,
                    leftover: String::new(),
                    cursor: ChoiceCursor::AfterInsert,
                    syllable_edit: None,
                    ..CandidateAction::default()
                },
            ));
        }
        for candidate in syllable_candidates {
            // [0] 目前值與 [1] 原始輸入已經佔用前兩項；推薦段不再重複
            // 這兩個字面，但其餘重複（包含中間位置）保持原樣。
            if candidate.surface == current || candidate.surface == raw {
                continue;
            }
            out.push((
                candidate.clone(),
                CandidateAction {
                    insert: candidate.surface.clone(),
                    leftover: String::new(),
                    force_literal: false,
                    cursor: ChoiceCursor::AfterInsert,
                    syllable_edit,
                    ..CandidateAction::default()
                },
            ));
        }
        // 注音本身、無聲調按鍵與日文解讀接在推薦排序後面。
        let (toneless, tone_key) = split_tone_key(&raw);
        push_decomposition(&mut out, reading, &raw, &toneless, tone_key);
        let (mut candidates, mut choices) = split_choices(out);
        // 實機回報：尾端偶爾又出現一次與 [1] 相同的拆解候選。只移除最後
        // 那一項，不做全域去重；其他位置的重複仍由既有來源規則處理。
        trim_duplicate_tail(&mut candidates, &mut choices);
        // 目前值與原始輸入一定保留；硬上限是 200，只砍尾端推薦。
        // `max_candidates()` 決定解碼深度，較小的設定不改變「深度＋目前值＋
        // 原始輸入」的既有清單長度。
        candidates.truncate(super::DEFAULT_MAX_CANDIDATES);
        choices.truncate(candidates.len());
        (candidates, choices)
    }

    /// 把按鍵流 `text` 的前 `at` 個位元組換成目前顯示的轉換結果。
    ///
    /// 只處理切點落在照字面輸出的片段內的情況；注音或日文片段中間需要
    /// 音節邊界才切得準，遇到時回傳 `None` 讓呼叫端維持原本的重播路徑。
    /// 回傳字串是 `typed[..at]` 在畫面上的樣子，空白等不顯示的片段會被
    /// 略過，因此前段可以整段凍結成字面，不必再被切分器重新解讀。
    fn rendered_typed_prefix(&self, text: &str, at: usize) -> Option<String> {
        let plans = self.plan_latin_text(text);
        let rendered = self.render_latin_plans(text, &plans);
        let mut out = String::new();
        let mut done = 0usize;
        for (plan, item) in plans.iter().zip(rendered) {
            if plan.end <= at {
                out.push_str(&item.surface);
                done = done.max(plan.end);
                continue;
            }
            if plan.start >= at {
                break;
            }
            let literal = text.get(plan.start..plan.end)?;
            if item.surface != literal {
                return None;
            }
            out.push_str(text.get(plan.start..at)?);
            done = at;
            break;
        }
        // 切點前的按鍵都要有著落；中間只允許被 `visible_plans` 吃掉的不顯示空白。
        (done == at
            || text
                .get(done..at)
                .is_some_and(|rest| rest.chars().all(char::is_whitespace)))
        .then_some(out)
    }

    /// 把混打候選的套用動作寫進按鍵流；回傳是否真的套用。
    pub(super) fn apply_typed_action(&mut self, action: &CandidateAction) -> bool {
        let Some(target) = action.target.clone() else {
            return false;
        };
        // 整段英文補全（Tab）仍然學習拼字修正；單字母 target 不冒充整詞，
        // 所以只有 target 長度等於整段待定詞時才記一次。
        let english_raw = if !target.ja && !target.zhuyin && target.reading.is_none() {
            self.ascii.pending().to_string()
        } else {
            String::new()
        };
        let learn_whole_english =
            target.rune_len == english_raw.chars().count() && !english_raw.is_empty();
        let typed = self.ascii.typed().to_string();
        let (start, end) = action.typed_span.unwrap_or(target.typed);
        if start > end || end > typed.len() || !typed.is_char_boundary(start) {
            return false;
        }
        // 字面候選只換掉被取代的那一個字元；前段已經轉換好的注音、日文與
        // 英文照目前顯示留下，不再跟著原始按鍵整串重播（`ji3hello` 選全形
        // `ｏ` 不能讓前面的「我」退回 `ji3`）。
        let prefix = if target.zhuyin {
            // 注音符號的按鍵切點可能落在音節中間（`ji3` 的 `3`）；左側
            // 照畫面已顯示的符號留下，不要重播半個音節。
            self.composed_text()
                .chars()
                .take(target.rune_start)
                .collect()
        } else if target.reading.is_none() && !target.ja {
            self.rendered_typed_prefix(&typed, start)
                .unwrap_or_else(|| typed[..start].to_string())
        } else {
            typed[..start].to_string()
        };
        // 前段真的被轉換過才需要凍結；純英文字面照原按鍵重播結果相同。
        let prefix_converted = prefix != typed[..start];
        let mut next =
            String::with_capacity(typed.len() + action.insert.len() + action.leftover.len());
        next.push_str(&prefix);
        let insert_start = next.len();
        next.push_str(&action.insert);
        next.push_str(&action.leftover);
        next.push_str(&typed[end..]);
        let literal_target = target.reading.is_none() && !target.ja && !target.zhuyin;
        let kept_spans = literal_target.then(|| self.mixed_literal_spans_after(start, end));
        self.ascii.replay(&next, &self.lexicon);
        self.literal_spans.clear();
        if let Some(spans) = kept_spans {
            self.literal_spans = spans;
        }
        if insert_start > 0 && prefix_converted {
            self.literal_spans.push(LiteralSpan::new(0, insert_start));
        }
        if action.force_literal || literal_target {
            let span = (insert_start, next.len().saturating_sub(typed[end..].len()));
            match target.reading.as_deref() {
                Some(reading) => self
                    .literal_spans
                    .push(LiteralSpan::with_reading(span.0, span.1, reading)),
                None => self.literal_spans.push(LiteralSpan::new(span.0, span.1)),
            }
        }
        self.mixed_target = None;
        self.mixed_choices.clear();
        self.close_candidate_ui();
        self.rebuild();
        let rune_start = target.rune_start.min(self.composed_text().chars().count());
        let cursor = match action.cursor {
            ChoiceCursor::Start => rune_start,
            ChoiceCursor::AfterFirst => rune_start + 1,
            ChoiceCursor::AfterInsert => rune_start + action.insert.chars().count(),
            ChoiceCursor::TokenEnd => self.composed_text().chars().count(),
        };
        self.set_mixed_rune(cursor.min(self.composed_text().chars().count()));
        // 選回原始羅馬字（`た` → `ta`）後，把插入範圍固定成一個字面
        // unit：surface 是 `ta`、keys 保留原羅馬字、meta 是 Literal。
        // 之後 ↓ 才能把 `ta` 當一個完整 target，右側かな也不會被重解。
        if action.insert.chars().all(|ch| ch.is_ascii_alphabetic())
            && target.raw.chars().all(|ch| ch.is_ascii_alphabetic())
            && action.leftover.is_empty()
        {
            self.freeze_ascii_literal(
                rune_start,
                action.insert.chars().count(),
                &action.insert,
                &target.raw,
            );
        }
        // 字面羅馬字音節選了かな／詞典詞：保留原始 keys，把 target 固定成
        // 一個 unit，之後重建不會再拆回字母。
        if target.reading.is_none()
            && !target.ja
            && !target.zhuyin
            && target.rune_len > 1
            && target.raw.chars().all(|ch| ch.is_ascii_alphabetic())
        {
            self.sync_units();
            let index = self.unit_index_at_rune(rune_start);
            let meta = if action.insert.chars().any(is_han) {
                DisplayUnitMeta::Han
            } else {
                DisplayUnitMeta::Kana
            };
            self.convert_unit(
                index,
                action.insert.clone(),
                target.raw.clone(),
                Lang::Ja,
                meta,
            );
        }
        if action.learn && learn_whole_english {
            self.learn_english_choice(&english_raw, &action.insert);
        }
        true
    }

    /// target 對應的注音音節格，只回一個音節的編輯視窗。
    ///
    /// 顯示 unit 起點可能落在多字詞中間；R19 要求編輯範圍最多一個詞，
    /// 只換目標音節一定在詞內，詞外由視窗固定的前後片段保留。
    fn unit_target_syllable_window(&self, target: &MixedTarget) -> Option<EditWindow> {
        let unit = self.unit_index_at_rune(target.rune_start);
        let mut syllable = 0usize;
        for item in self.units.iter().take(unit) {
            if item.lang == Lang::Zh
                && !matches!(
                    item.meta,
                    DisplayUnitMeta::Literal | DisplayUnitMeta::Unknown | DisplayUnitMeta::Zhuyin
                )
            {
                syllable += 1;
            }
        }
        (syllable < self.syllables.len()).then_some(EditWindow {
            start: syllable,
            len: 1,
        })
    }

    /// 把一段 ASCII 字母固定成單一 Literal unit。
    ///
    /// `rune_start` 是插入後的顯示起點；`len` 是插入字面的 rune 數。
    /// keys 保留原始羅馬字，reading 清空，之後候選只讀 keys。
    fn freeze_ascii_literal(&mut self, rune_start: usize, len: usize, surface: &str, keys: &str) {
        self.sync_units();
        let start_unit = self.unit_index_at_rune(rune_start);
        let end_unit = self.unit_index_at_rune(rune_start.saturating_add(len));
        if start_unit >= end_unit || end_unit > self.units.len() {
            return;
        }
        // 字面一律一個顯示字元一個 unit：`ca` 是 c／a，`hello` 是五格。
        // 使用者要能在字元之間停游標、只刪掉其中一個；讀音則由相鄰 unit
        // 的 keys 往前串接。
        let surface_chars: Vec<char> = surface.chars().collect();
        let key_chars: Vec<char> = keys.chars().collect();
        if surface_chars.len() != key_chars.len() || surface_chars.is_empty() {
            return;
        }
        let units: Vec<DisplayUnit> = surface_chars
            .into_iter()
            .zip(key_chars)
            .map(|(ch, key)| DisplayUnit {
                surface: ch.to_string(),
                keys: key.to_string(),
                reading: None,
                lang: Lang::Ja,
                owner: crate::composition::Owner::Auto,
                meta: DisplayUnitMeta::Literal,
            })
            .collect();
        let mut next = self.units.clone();
        next.splice(start_unit..end_unit, units);
        self.override_units(next);
    }

    /// 純注音 lane 的顯示字元 target：只換 target 的 keys 範圍。
    ///
    /// 按鍵流由 `compute_units()` 的 `keys` 串接而成，因此套用範圍就是
    /// action 帶來的 `typed_span`；不再用 `syllables[index]` 或音節格換算。
    pub(super) fn apply_units_action(&mut self, action: &CandidateAction) -> bool {
        let model_pinned = self.ja_model_active();
        let Some(target) = action.target.clone() else {
            return false;
        };
        let target = &target;
        // 注音的已完成音節：只換游標所在的那一個音節，範圍不跨詞。
        // 其餘 unit 用待套用快照固定，詞外的 surface／keys 不會被整句
        // 重播成 raw 或換語言（R19）。
        if self.in_zh_lane()
            && !target.zhuyin
            && action.insert_keys.is_none()
            && action.syllable_edit.is_none()
            && action.insert.is_ascii()
            && (action.insert == target.raw || action.insert.chars().any(|ch| ch.is_ascii_digit()))
        {
            if let Some(edit) = self.unit_target_syllable_window(target) {
                if edit.len == 1 {
                    if let Some(keys) = self.zh_syllable_keys.get_mut(edit.start) {
                        *keys = action.insert.clone();
                    }
                }
                let before = self.units.clone();
                let start = self.unit_index_at_rune(target.rune_start);
                let end =
                    self.unit_index_at_rune(target.rune_start.saturating_add(target.rune_len));
                if start < end && end <= before.len() {
                    let meta = if action.insert.chars().any(is_han) {
                        DisplayUnitMeta::Han
                    } else if action.insert.is_ascii() {
                        DisplayUnitMeta::Literal
                    } else {
                        DisplayUnitMeta::Zh
                    };
                    let mut desired = before;
                    if action.insert.chars().count() > 1 && action.insert.is_ascii() {
                        // 原始輸入照舊一個字元一個 unit（`ji3` → j／i／3），
                        // ↓ 與 Backspace 才能只作用在最後一個字元。
                        let units: Vec<DisplayUnit> = action
                            .insert
                            .chars()
                            .map(|ch| DisplayUnit {
                                surface: ch.to_string(),
                                keys: ch.to_string(),
                                reading: None,
                                lang: Lang::Mixed,
                                owner: crate::composition::Owner::Auto,
                                meta: DisplayUnitMeta::Literal,
                            })
                            .collect();
                        desired.splice(start..end, units);
                    } else {
                        desired.splice(
                            start..end,
                            [DisplayUnit {
                                surface: action.insert.clone(),
                                keys: target.raw.clone(),
                                reading: target.reading.clone(),
                                lang: Lang::Zh,
                                owner: crate::composition::Owner::Auto,
                                meta,
                            }],
                        );
                    }
                    let spans = super::units::key_spans(&desired);
                    self.set_pending_unit_override(desired, spans);
                    self.rebuild();
                    let cursor = target.rune_start + action.insert.chars().count();
                    self.pending_choice_cursor = Some(cursor);
                    return true;
                }
            }
        }
        let (units, _) = self.compute_units();
        let keys: String = units.iter().map(|unit| unit.keys.as_str()).collect();
        let (start, end) = action.typed_span.unwrap_or(target.typed);
        if start > end
            || end > keys.len()
            || !keys.is_char_boundary(start)
            || !keys.is_char_boundary(end)
        {
            return false;
        }
        // target 的 span 必須真的指向這組 keys；對不上代表 provenance 已
        // 變動，寧可拒絕也不要換錯字。
        if keys.get(start..end) != Some(target.raw.as_str()) {
            return false;
        }
        let insert_text = action.insert_keys.as_deref().unwrap_or(&action.insert);
        let mut next = String::with_capacity(keys.len() + insert_text.len());
        next.push_str(&keys[..start]);
        next.push_str(insert_text);
        next.push_str(&action.leftover);
        next.push_str(&keys[end..]);
        let rune_start = target.rune_start;
        let reading = if action.insert_keys.is_some() {
            self.candidates
                .get(action.index)
                .map(|candidate| candidate.reading.clone())
                .or_else(|| target.reading.clone())
        } else {
            target.reading.clone()
        };
        let insert_end = start + insert_text.len() + action.leftover.len();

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
        self.close_candidate_ui();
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
        self.cursor_rune = Self::MIXED_CURSOR_END;
        // 日文 span 換成非かな字面（`わtaし` 選 `私`）時，舊的 live draft
        // 會在下一次 rebuild 把畫面蓋回原本的讀音；先結束 ja lane，讓重建
        // 使用剛 replay 的結果。選回かな（`ワ` → `わ`）仍走原本的讀音流。
        if (self.in_ja_lane() || target.ja)
            && !action.insert.chars().any(is_kana)
            && !(model_pinned && !action.insert.is_ascii())
        {
            self.ja_run = false;
            self.ja_run_keys.clear();
            self.romaji.reset();
            if let Some(live) = self.live.as_mut() {
                live.invalidate_for_edit();
            }
        }
        self.ascii.replay(&next, &self.lexicon);
        self.literal_spans.clear();
        if action.force_literal {
            match reading.as_deref() {
                Some(reading) => self
                    .literal_spans
                    .push(LiteralSpan::with_reading(start, insert_end, reading)),
                None => self.literal_spans.push(LiteralSpan::new(start, insert_end)),
            }
        }
        self.rebuild();
        // 模糊音候選用候選字自己的讀音按鍵重播；解碼器可能挑到同音的另
        // 一個字，這裡把 target 固定回使用者選的字面，keys 仍是那串
        // ASCII 讀音，下一次 ↓ 才有同音字可選。
        if action.insert_keys.is_some() {
            let index = self.unit_index_at_rune(rune_start);
            let mut units = self.units.clone();
            if let Some(unit) = units.get_mut(index) {
                if unit.surface.chars().count() == action.insert.chars().count() {
                    unit.surface = action.insert.clone();
                    unit.keys = insert_text.to_string();
                    unit.reading = reading.clone();
                    unit.lang = Lang::Zh;
                    unit.owner = crate::composition::Owner::User;
                    unit.meta = if action.insert.chars().any(is_han) {
                        DisplayUnitMeta::Han
                    } else {
                        DisplayUnitMeta::Zh
                    };
                    self.override_units(units);
                }
            }
        } else if !action.insert.is_ascii() {
            // 字面或注音 unit 換成另一種解讀（`ta` → `た`、raw `ji3` → `我`）：
            // 把選過的 unit 標成 `User`，後續重建沿用同一個字面，不會被
            // 重推蓋回原始按鍵。選回 ASCII 原始輸入仍走既有逐字元路徑。
            let index = self.unit_index_at_rune(rune_start);
            let mut units = self.units.clone();
            if let Some(unit) = units.get_mut(index) {
                if unit.surface.chars().count() == action.insert.chars().count() {
                    unit.surface = action.insert.clone();
                    unit.keys = target.raw.clone();
                    unit.reading = reading.clone();
                    unit.lang = if action.insert.chars().any(is_kana) {
                        Lang::Ja
                    } else {
                        Lang::Zh
                    };
                    unit.owner = crate::composition::Owner::User;
                    unit.meta = if action.insert.chars().any(is_han) {
                        DisplayUnitMeta::Han
                    } else if action.insert.chars().any(is_kana) {
                        DisplayUnitMeta::Kana
                    } else {
                        DisplayUnitMeta::Literal
                    };
                    self.override_units(units);
                }
            }
        }
        let len = self.composed_text().chars().count();
        // 日文候選套用後游標一律停在插入字面的結尾；其他 lane 維持原動作
        // 指定的游標（注音在音節結尾、英文補全在整段結尾）。
        let cursor = if target.ja || self.in_ja_lane() {
            rune_start + action.insert.chars().count() + action.leftover.chars().count()
        } else {
            match action.cursor {
                ChoiceCursor::Start => rune_start,
                ChoiceCursor::AfterFirst => rune_start + 1,
                ChoiceCursor::AfterInsert => rune_start + action.insert.chars().count(),
                ChoiceCursor::TokenEnd => len,
            }
        };
        let cursor = cursor.min(len);
        self.set_mixed_rune(cursor);
        if target.ja || self.in_ja_lane() {
            self.pending_choice_cursor = Some(cursor);
        }
        true
    }

    /// 把日文 unit 候選套進 live 狀態；其他顯示字元保持原樣。
    ///
    /// 每當前顯示字元都變成固定的 `UserSegment`，只有 target 換成候選詞面；
    /// 這樣 `わた|し` 選 `死` 只會得到 `わた死`，前面的 `わた` 不會被重轉。
    pub(super) fn apply_unit_fix(&mut self, action: &CandidateAction) -> bool {
        let Some(target) = action.target.clone() else {
            return false;
        };
        let target = &target;
        let chosen = self.candidates.get(action.index).cloned();
        // 候選窗開著時 `displayed_base()` 會換成高亮候選，不能拿它重算
        // units；開窗時同步好的 provenance 才是實際畫面。
        let units = self.units.clone();
        let target_start = self.unit_index_at_rune(target.rune_start);
        let target_end = self.unit_index_at_rune(target.rune_start.saturating_add(target.rune_len));
        // 讀音單位以畫面 provenance 為準；`romaji` 可能在 live 轉換後已
        // 清空（單一かな `ca`、候選套用後的 `わtaし`），不能因此拒絕套用。
        // 每個 unit 的 reading 就是它在 `live` 讀音序列裡佔的單位。
        let mut display_reading: Vec<String> = Vec::new();
        for unit in &units {
            if let Some(reading) = &unit.reading {
                display_reading.extend(reading.chars().map(|ch| ch.to_string()));
            }
        }
        let romaji: Vec<String> = if self.romaji.units().is_empty() {
            display_reading
        } else {
            self.romaji
                .units()
                .iter()
                .map(|unit| unit.as_str().to_string())
                .collect()
        };
        let mut segments = Vec::with_capacity(units.len());
        let mut index = 0usize;
        while index < units.len() {
            if index == target_start && target_end > target_start {
                // 選中的 span 可能包含多個日文單位（`たちばな` → 橘）：
                // 讀音整段當一個 UserSegment，換成一個詞面；span 內其余
                // unit 不再各別產生片段。
                let Some((start, _)) = self.ja_units_at_unit(target_start) else {
                    return false;
                };
                let mut count = 0usize;
                for at in target_start..target_end {
                    let Some((_, width)) = self.ja_units_at_unit(at) else {
                        return false;
                    };
                    count = count.saturating_add(width);
                }
                let Some(reading) = romaji
                    .get(start..start + count)
                    .map(|parts| parts.concat())
                    .filter(|reading| !reading.is_empty())
                else {
                    return false;
                };
                segments.push(crate::ja::live::UserSegment {
                    start,
                    units: count,
                    reading,
                    surface: action.insert.clone(),
                });
                index = target_end;
                continue;
            }
            if index > target_start && index < target_end {
                index += 1;
                continue;
            }
            // 字面尾巴不屬於日文讀音流；它會在套用後原樣接回畫面。
            let Some((start, count)) = self.ja_units_at_unit(index) else {
                index += 1;
                continue;
            };
            let Some(reading) = romaji
                .get(start..start + count)
                .map(|parts| parts.concat())
                .filter(|reading| !reading.is_empty())
            else {
                return false;
            };
            let surface = units[index].surface.clone();
            segments.push(crate::ja::live::UserSegment {
                start,
                units: count,
                reading,
                surface,
            });
            index += 1;
        }
        let reading: String = romaji.concat();
        let romaji_units = self.romaji.units().to_vec();
        let Some(live) = self.live.as_mut() else {
            return false;
        };
        // provenance 已由畫面重建，但控制器可能還沒收到讀音（例如
        // `ca` 由混打推斷成日文片段）。補送同一串讀音，候選才能固定在
        // 目標範圍；控制器已有讀音時不重送，避免覆蓋既有轉換。
        if live.is_empty() && !romaji.is_empty() {
            let units: Vec<crate::reading::Unit> = romaji
                .iter()
                .map(|unit| crate::reading::Unit::new(unit.clone()))
                .collect();
            let _ = live.input(&units, &crate::ja::decode::JaContext::default());
        }
        let Some(plan) = live.fix_display(segments) else {
            return false;
        };
        self.capture_ja_users();
        self.apply_live_plan(&plan, &romaji_units, &reading);
        // 選字後的顯示就是新的 units 真相；舊快照（`私`）不能留下來
        // 當 pinned 前綴，否則下一次重建會把選好的 `わたし` 蓋回去。
        // 關掉候選預覽再同步：displayed_base 還在高亮舊候選時會把
        // `わたし` 換成 `私たし`，units 就跟著錯。
        self.close_candidate_window();
        self.clear_candidate_highlight();
        // 不要留下 User 快照：F7 的 `clear_user_fix_for_script()` 會先
        // 重建一次，live 片段反而轉不動。
        self.clear_applied_unit_override();
        self.sync_units();
        // 候選只換目標片段；finish_choice 的重建不能再讓 live 舊 draft
        // 把選定的片假名蓋回平假名。
        self.ja_manual_display = true;
        // 選回原始羅馬字（`た` → `ta`）時，live 只負責畫面；provenance 要
        // 固定成一個 Literal unit，之後 ↓ 才把 `ta` 當完整 target。
        if action.insert.chars().all(|ch| ch.is_ascii_alphabetic())
            && target.raw.chars().all(|ch| ch.is_ascii_alphabetic())
            && action.leftover.is_empty()
        {
            self.freeze_ascii_literal(
                target.rune_start,
                action.insert.chars().count(),
                &action.insert,
                &target.raw,
            );
        }
        if action.learn {
            if let Some(candidate) = chosen {
                self.learn_ja_choice(action.index, &candidate, true);
            }
        }
        self.mixed_target = None;
        self.mixed_choices.clear();
        self.candidates.clear();
        self.close_candidate_ui();
        let rune_start = target.rune_start.min(self.composed_text().chars().count());
        // 候選套用後游標一律停在插入字面的結尾；選回 raw 羅馬字也一樣，
        // 想再轉換同一段要自己把游標移回去。
        let cursor = rune_start + action.insert.chars().count() + action.leftover.chars().count();
        let cursor = cursor.min(self.composed_text().chars().count());
        self.set_mixed_rune(cursor);
        self.pending_choice_cursor = Some(cursor);
        true
    }

    /// 候選窗是空白打開的時候，按鍵流尾巴會留一個空白；送出前拿掉。
    ///
    /// 只處理 Mixed 且候選窗開著的情況；英文待定詞真正的結尾空白不會走到
    /// 這裡（那時候沒有中文候選）。
    pub(super) fn trim_mixed_candidate_space(&mut self) {
        if !self.candidate_window {
            return;
        }
        let typed = self.ascii.typed().to_string();
        let trimmed = typed.trim_end_matches(' ');
        if trimmed.len() == typed.len() {
            return;
        }
        self.ascii.replay(trimmed, &self.lexicon);
    }

    /// 混打推斷的日文片段遇到接不上的按鍵時，結束推斷並改走混打。
    ///
    /// 推斷期間吃掉的原始羅馬字按鍵全部重播回混合模式的按鍵流，再把這個
    /// 按鍵交給混打。直接固定已顯示的かな會讓增量結果和批次規劃不一致：
    /// `rishire` 先推斷成日文、多打一個 `e` 後遇到 `j` 時，若把 `りしれえ`
    /// 整段固定，後面的 `j/` 就只能切成 `ㄨㄥ`；用原按鍵重播則批次會把
    /// `e` 還給 `ej/`，得到 `りしれ`＋`供`。`watashiwaw96j0` 也走同一條路徑，
    /// 前面的 `watashiwa` 仍切成日文，`w96` 接成注音。
    pub(super) fn leave_ja_run_for_mixed(&mut self, ch: char, caps: bool) -> bool {
        if !self.ja_run {
            return false;
        }
        let keys = std::mem::take(&mut self.ja_run_keys);
        self.romaji.reset();
        if let Some(live) = self.live.as_mut() {
            live.reset();
        }
        self.ja_run = false;
        self.ascii.replay_caps(&keys, caps, &self.lexicon);
        if !self.ascii.tone(ch, &self.lexicon) {
            self.ascii.press_caps(ch, caps);
        }
        self.cursor_rune = Self::MIXED_CURSOR_END;
        true
    }

    pub(super) fn rebuild_mixed(&mut self) {
        // 已經開著的英文補全窗要保留拼字修正，否則 UI 指定高亮時重建會把
        // 清單縮回只有前綴補完，數字鍵就選不到原本看到的項目。
        let include_corrections = self.english_completion_window_open();
        self.rebuild_mixed_with(include_corrections);
    }

    /// 目前開著的候選窗是否是英文 run 的補全／修正清單。
    fn english_completion_window_open(&self) -> bool {
        if !self.candidate_window {
            return false;
        }
        let Some(target) = self.mixed_target.as_ref() else {
            return false;
        };
        target.raw.len() >= 3
            && target.raw.chars().all(|ch| ch.is_ascii_alphabetic())
            && self
                .candidates
                .first()
                .is_some_and(|candidate| candidate.surface == target.raw)
    }

    /// 重建混合畫面；`include_corrections` 只在 Tab 真的開英文候選窗時為真。
    ///
    /// 一般按鍵路徑不掃拼字修正：`hellp` 這種不在詞表的 run 每打一鍵都跑
    /// 全詞表只為了準備一個還沒開啟的候選窗。補完仍照常算，拼字修正延到
    /// [`Session::open_mixed_english_completion`]。
    fn rebuild_mixed_with(&mut self, include_corrections: bool) {
        if self.ascii.is_empty() {
            self.composition.clear();
            return;
        }
        let mut split: Option<(Vec<crate::mixed::Plan>, String)> = None;
        if let Some((plans, text)) = self.incremental_latin_split() {
            self.apply_latin_split(&plans, &text);
            split = Some((plans, text));
        } else {
            self.rebuild_mixed_legacy();
        }
        self.rebuild_mixed_candidates(
            split
                .as_ref()
                .map(|(plans, text)| (plans.as_slice(), text.as_str())),
            include_corrections,
        );
    }

    /// 沒有啟用拉丁切分時的原路徑：照原本的片段推斷組字。
    fn rebuild_mixed_legacy(&mut self) {
        self.base = self.mixed_surface_legacy();
        let mut at = 0usize;
        self.segments = self
            .ascii
            .pieces()
            .iter()
            .map(|piece| {
                let (text, mode, script) = match piece {
                    AsciiPiece::Zh(syllable) => {
                        (self.decode_syllable(syllable), Lang::Zh, Script::Bopomofo)
                    }
                    AsciiPiece::Literal(text) => (text.clone(), Lang::En, Script::Latin),
                };
                let start = at;
                at += text.len();
                Segment::new(start, at, mode, script)
            })
            .collect();
        if !self.ascii.pending().is_empty() {
            let text = self.ascii.display_pending(&self.lexicon);
            let start = at;
            at += text.len();
            let (mode, script) = if text == self.ascii.pending() {
                (Lang::En, Script::Latin)
            } else {
                (Lang::Zh, Script::Bopomofo)
            };
            self.segments.push(Segment::new(start, at, mode, script));
        }
        self.sync_composition_mixed();
    }

    /// 混合模式的候選：原按鍵、注音本身與英文前綴補完。
    fn rebuild_mixed_candidates(
        &mut self,
        split: Option<(&[crate::mixed::Plan], &str)>,
        include_corrections: bool,
    ) {
        // 待定按鍵是英文詞時，候選先放原按鍵，再放注音顯示與英文前綴補完。
        // 同一個拼法有學過的修正時，修正直接排第一，原按鍵留在第二項。
        let raw = self.ascii.pending().to_string();
        if raw.is_empty() {
            // 注音音節打完後，待定按鍵是空的，但已完成的注音片段仍有候選；
            // 少了這段，Mixed 按 ↓ 或空白永遠開不了候選窗。
            self.rebuild_mixed_zh_candidates(split);
            return;
        }
        // 待定按鍵還沒清空，但統一管線已經把尾巴判成完成的注音音節
        // （`savul3` 是 `sa`＋`vul3`）。候選要列那個音節的詞，不能只列
        // 原始按鍵；`cands=1` 的字面候選會讓使用者永遠選不到「小」。
        if let Some(reading) =
            split.and_then(|(plans, text)| Self::planned_trailing_zh_reading(plans, text))
        {
            if self.mixed_rune().min(self.segments.len()) == self.segments.len() {
                let current = self.decode_reading(&reading);
                let (mut candidates, choices) =
                    self.zh_choice_candidates(&reading, &raw, &current, None);
                trim_candidate_tail(&mut candidates);
                candidates.truncate(super::DEFAULT_MAX_CANDIDATES);
                self.candidates = candidates;
                self.mixed_choices = choices;
                self.mixed_choices.truncate(self.candidates.len());
                return;
            }
        }
        let limit = self.max_candidates();
        self.candidates = self.mixed_raw_candidates(&raw, limit, include_corrections);
    }

    /// 待定英數字的候選：字面、學過的修正、前綴補完、拼字修正、全形與注音。
    ///
    /// 只讀目前狀態，不改組字或切分；Tab 開窗可以直接用同一份 builder
    /// 補進拼字修正，不必重跑整條規劃。
    fn mixed_raw_candidates(
        &self,
        raw: &str,
        limit: usize,
        include_corrections: bool,
    ) -> Vec<Candidate> {
        // 混打的英文字面去重不分大小寫；字面一律排第一，Tab 開窗時
        // `[0]` 就是使用者目前打的字，補全與修正接在後面。
        let mut set = CandidateSet::new(String::new(), limit, SurfaceMatch::AsciiLower);
        set.push(Candidate::new(
            raw.to_string(),
            raw.to_string(),
            0,
            CandidateSource::Literal,
        ));
        // 長小寫 run 是字面英文，學過的英文修正與注音候選都不會改變它。
        let long_literal = long_literal_keys(raw);
        if !long_literal {
            if let Some(learned) = self.personal.english_correction(raw) {
                set.push_unique(Candidate::new(
                    learned.to_string(),
                    raw.to_string(),
                    0,
                    CandidateSource::Personal,
                ));
            }
        }
        // pending 顯示成注音代表它還是未完成的注音前綴（例如 su 是 ㄋㄧ）。
        // 這時英文補全只留在 Snapshot.suggestion 提示，不進候選讓數字鍵選到，
        // 避免組字區被補全取代而鎖死語言。hello、sug 等照字面顯示的前綴
        // 維持原本的英文補全流程。
        let is_zhuyin_prefix = !long_literal && self.ascii.display_pending(&self.lexicon) != raw;
        if !is_zhuyin_prefix && !long_literal {
            for candidate in english_candidates(
                &self.personal,
                self.english(),
                raw,
                limit,
                include_corrections,
            ) {
                set.push_unique(candidate);
            }
        }
        // 半形英數與數字提供全形變體；舊英文直出模式的等價候選路徑。
        // 英文待定詞的候選只放字面與補全，全形變體會變成逐字拆解的外觀
        // （`ｈｅｌｌｐ`），不能進清單。
        if !raw.chars().all(|ch| ch.is_ascii_alphabetic()) {
            if let Some(full) = crate::symbols::width_variant(raw) {
                if full != raw {
                    set.push(Candidate::new(
                        full,
                        raw.to_string(),
                        1,
                        CandidateSource::Literal,
                    ));
                }
            }
        }
        // 整串可以組成注音時，原按鍵之外另列注音本身（`co6` 的 ㄏㄟˊ）。
        if !long_literal {
            if let Some(text) = self.ascii.reading_candidate(raw, &self.lexicon) {
                set.push_unique(Candidate::new(
                    text,
                    raw.to_string(),
                    1,
                    CandidateSource::Literal,
                ));
            }
        }
        set.assemble(AssemblyOptions {
            display_first: false,
        })
        .into_candidates()
    }

    /// 游標所在注音音節的候選。
    ///
    /// 顯示仍由統一管線決定；候選只取游標所在的那一個音節，不列整串詞，
    /// 也不跨過英文片段去猜前面中文的詞。沒有注音音節時不產生候選。
    fn rebuild_mixed_zh_candidates(&mut self, split: Option<(&[crate::mixed::Plan], &str)>) {
        // 游標在結尾時直接問統一管線：已完成注音的尾巴就是最後一個注音
        // 片段。這條路不依賴 `AsciiInput` 的 pending 狀態，`ej/ ` 這種
        // 空白當一聲、或前段是 ja 的混合 run 才不會只剩字面候選。
        if self.mixed_rune().min(self.segments.len()) == self.segments.len() {
            if let Some(reading) =
                split.and_then(|(plans, text)| Self::planned_trailing_zh_reading(plans, text))
            {
                self.fill_zh_candidates(reading);
                return;
            }
        }
        let Some((_, _, syllable)) = self.mixed_zh_syllable() else {
            return;
        };
        self.fill_zh_candidates(syllable.as_str().to_string());
    }

    /// 最後一個輸出片段是完成的注音時，回傳尾巴那個音節的讀音。
    ///
    /// 只認結尾是聲調鍵或空白（一聲）的注音片段；打在音節中間的前綴仍走
    /// 原本的英文／注音前綴候選邏輯。
    fn planned_trailing_zh_reading(plans: &[crate::mixed::Plan], text: &str) -> Option<String> {
        let plan = plans.last()?;
        if plan.mode != Lang::Zh {
            return None;
        }
        let literal = &text[plan.start..plan.end];
        let last = literal.chars().last()?;
        let completed = last.is_whitespace()
            || Keyboard::standard()
                .symbol(last)
                .is_some_and(|symbol| class_of(symbol) == Class::Tone);
        if !completed {
            return None;
        }
        plan.zh
            .as_deref()?
            .split_whitespace()
            .next_back()
            .map(str::to_string)
    }

    /// 用一個注音讀音重建候選：目前值、原始按鍵，再來才是詞典推薦。
    fn fill_zh_candidates(&mut self, reading: String) {
        // 顯示值取同一段讀音的最佳解；原始按鍵由讀音反查，兩者都交給
        // 共用的 `zh_choice_candidates()`，和其他注音候選走同一份順序。
        let current = self.decode_reading(&reading);
        let (mut candidates, choices) =
            self.zh_choice_candidates(&reading, &reading, &current, None);
        trim_candidate_tail(&mut candidates);
        candidates.truncate(super::DEFAULT_MAX_CANDIDATES);
        self.candidates = candidates;
        self.mixed_choices = choices;
        self.mixed_choices.truncate(self.candidates.len());
    }

    /// 已完成的注音音節轉成字面。
    pub(super) fn decode_syllable(&self, syllable: &Syllable) -> String {
        self.decode_reading(syllable.as_str())
    }

    /// 沒有啟用拉丁切分時的字面組合。
    fn mixed_surface_legacy(&self) -> String {
        let mut out = String::new();
        let mut run: Vec<String> = Vec::new();
        let flush = |run: &mut Vec<String>, out: &mut String| {
            if run.is_empty() {
                return;
            }
            let units: Vec<&str> = run.iter().map(String::as_str).collect();
            match Lattice::build(&units, &self.lexicon, &self.ctx) {
                Ok(lattice) => {
                    let decoder = Decoder::new(&self.lexicon, &self.ctx);
                    let (segs, _) = decoder.best(&lattice, &Locks::new(), false);
                    out.push_str(&decoder.conversion(&lattice, &segs, Lang::Zh).surface);
                }
                Err(_) => {
                    for unit in run.iter() {
                        out.push_str(unit);
                    }
                }
            }
            run.clear();
        };
        for piece in self.ascii.pieces() {
            match piece {
                AsciiPiece::Zh(syllable) => run.push(syllable.as_str().to_string()),
                AsciiPiece::Literal(text) => {
                    flush(&mut run, &mut out);
                    out.push_str(text);
                }
            }
        }
        flush(&mut run, &mut out);
        out.push_str(&self.ascii.display_pending(&self.lexicon));
        out
    }

    /// 統一管線的輸入文字：這次組字實際按過的完整按鍵流。
    ///
    /// 含已完成的注音、照字面的英數、空白與聲調；顯示與送出一律用同一條
    /// 管線重算，不再區分「已完成片段」與「待定按鍵」。
    fn latin_run_text(&self) -> Option<&str> {
        if self.ascii.literalized {
            return None;
        }
        let text = self.ascii.typed();
        if text.is_empty() {
            return None;
        }
        Some(text)
    }

    /// 逐鍵增量：用與 [`crate::mixed::Router::convert`] 相同的管線重算片段。
    fn incremental_latin_split(&self) -> Option<(Vec<crate::mixed::Plan>, String)> {
        // 文字必須活過 `apply_latin_split` 的可變借用，這裡只複製一次；
        // 其他讀取路徑都直接借用 `AsciiInput::typed`。
        let text = self.latin_run_text()?.to_string();
        let plans = self.plan_latin_text(&text);
        (!plans.is_empty()).then_some((plans, text))
    }

    /// 統一管線的規劃；長字面 run 只規劃尾巴。
    ///
    /// 組字裡出現長度 ≥ [`LONG_LITERAL_RUN`] 的可列印 ASCII run 時，前段一律
    /// 凍結成字面，只把最後 [`PLAN_TAIL_CHARS`] 個字元交給 `plan_input`。
    /// 沒有「短於某個上限就整串重算」的雙模式；每鍵成本固定為視窗大小。
    /// 尾巴若接完成的注音音節，切點退到音節開頭，聲調鍵才能把
    /// `200 個 z + su3` 切成字面英文加「你」。
    fn plan_latin_text(&self, text: &str) -> Vec<crate::mixed::Plan> {
        let english = self.english();
        let adapter = crate::mixed_latin::LexiconAdapter {
            zh: Some(&self.lexicon),
            english: Some(english),
            ..Default::default()
        };
        let cfg = crate::mixed::Config::default();
        let lookup = english as &dyn crate::mixed::WordLookup;
        let split_lex = &adapter as &dyn crate::mixed_latin::SplitLexicon;

        // 長字面 run 一律只規劃尾巴；短組字維持原本的完整規劃。
        if last_long_printable_run(text).is_some() {
            // 已完成的注音鏈優先：整條留在尾巴，後面的未完成按鍵分開規劃。
            if let Some((chain_start, chain_end)) =
                zh_chain_span(text, self.ascii.pieces(), &self.lexicon)
            {
                // 音節後面還接著一長串同一個 token（`z100+su3+z100`）時，那是
                // run 中間的音節，不是尾巴，整段維持字面。容忍一個英文詞的
                // 長度，`z100+ji3+pneumono…` 的「我」才不會被後面的詞打回按鍵。
                let suffix = &text[chain_end..];
                let continues_run = suffix.len() > crate::mixed_latin::MAX_ENGLISH_CHARS
                    && suffix
                        .chars()
                        .next()
                        .is_some_and(|ch| ch.is_ascii_alphanumeric());
                if !continues_run {
                    if chain_start > 0 && chain_start < text.len() {
                        return self.chain_prefix_plans(
                            text,
                            chain_start,
                            chain_end,
                            lookup,
                            &cfg,
                            split_lex,
                        );
                    }
                    // 整串都是注音鏈，沒有可凍結的前段；交給完整規劃。
                    let plans = crate::mixed::plan_input(text, lookup, &cfg, Some(split_lex));
                    let plans = crate::mixed::visible_plans(plans, text);
                    return self.apply_literal_spans(plans);
                }
            }
            if let Some(tail_start) = self.long_run_tail_start(text) {
                return self.frozen_prefix_plans(text, tail_start, lookup, &cfg, split_lex);
            }
        }
        // 撇號不是任何注音鍵，含撇號的英數 run 一定是字面（`abc;def'ghi`）。
        // 不交給切分器拆，才不會把中間的 `;` `,` `.` 當成韻母。
        if text.is_ascii() && text.contains('\'') {
            return self.frozen_prefix_plans(text, text.len(), lookup, &cfg, split_lex);
        }
        let plans = crate::mixed::plan_input(text, lookup, &cfg, Some(split_lex));
        let plans = crate::mixed::visible_plans(plans, text);
        // R23：尾巴的 ASCII run 還沒成詞時，切分器會把整串判成字面，
        // 連前面已完成的注音鏈一起變成原始按鍵（`5k4ek4cas`）。注音鏈
        // 已經有完成音節，就不該被後面還沒成詞的英文字母拖下水：把鏈
        // 留給注音、尾巴單獨照字面，下一鍵成詞時再走一般切分。
        if plans.len() == 1
            && plans[0].start == 0
            && plans[0].end == text.len()
            && plans[0].mode == Lang::En
        {
            if let Some((end, mut zh_plans)) =
                self.completed_zh_prefix_plans(text, lookup, &cfg, split_lex)
            {
                if end < text.len() {
                    zh_plans.push(literal_en_plan(end, text.len()));
                    let mut plans = crate::mixed::visible_plans(zh_plans, text);
                    merge_adjacent_en_plans(&mut plans);
                    return self.apply_literal_spans(plans);
                }
            }
        }
        self.apply_literal_spans(plans)
    }

    /// 尾端 ASCII 尚未成詞時，保留前面已完成的注音鏈。
    ///
    /// 切分器把 `5k4ek4cas` 整串判成英文，是因為 `cas` 還不是詞；但前面的
    /// `5k4ek4` 已經有聲調、完成兩個音節。這裡以最後一個聲調鍵為界，前段
    /// 再跑一次規劃，全部都是注音片段才採用，讓後面的字母只影響自己。
    fn completed_zh_prefix_plans(
        &self,
        text: &str,
        lookup: &dyn crate::mixed::WordLookup,
        cfg: &crate::mixed::Config,
        split_lex: &dyn crate::mixed_latin::SplitLexicon,
    ) -> Option<(usize, Vec<crate::mixed::Plan>)> {
        let keyboard = Keyboard::standard();
        let mut boundary = None;
        for (index, ch) in text.char_indices() {
            let Some(symbol) = keyboard.symbol(ch) else {
                continue;
            };
            if class_of(symbol) != Class::Tone {
                continue;
            }
            let end = index + ch.len_utf8();
            if end < text.len()
                && text[end..]
                    .chars()
                    .next()
                    .is_some_and(|next| next.is_ascii_alphanumeric())
            {
                boundary = Some(end);
            }
        }
        let end = boundary?;
        let prefix = &text[..end];
        let plans = crate::mixed::plan_input(prefix, lookup, cfg, Some(split_lex));
        if plans.is_empty()
            || plans.first().is_none_or(|plan| plan.start != 0)
            || plans.last().is_none_or(|plan| plan.end != prefix.len())
            || !plans.iter().all(|plan| plan.mode == Lang::Zh)
        {
            return None;
        }
        Some((end, plans))
    }

    /// 前段凍結成字面、只規劃尾巴的計畫。
    fn frozen_prefix_plans(
        &self,
        text: &str,
        tail_start: usize,
        lookup: &dyn crate::mixed::WordLookup,
        cfg: &crate::mixed::Config,
        split_lex: &dyn crate::mixed_latin::SplitLexicon,
    ) -> Vec<crate::mixed::Plan> {
        let mut plans = Vec::new();
        plans.push(literal_en_plan(0, tail_start));
        for mut plan in crate::mixed::plan_input(&text[tail_start..], lookup, cfg, Some(split_lex))
        {
            plan.start += tail_start;
            plan.end += tail_start;
            plans.push(plan);
        }
        let mut plans = crate::mixed::visible_plans(plans, text);
        merge_adjacent_en_plans(&mut plans);
        self.apply_literal_spans(plans)
    }

    /// 前段凍結、已完成注音鏈照舊轉字，鏈後面的內容單獨規劃。
    ///
    /// 鏈後面的未完成音節或英文詞不再和注音鏈一起進 DP，`ji3s` 不會因為
    /// 尾巴多一個 `s` 就整串退回字面。鏈後面若是超過門檻的長英文詞，直接
    /// 凍結字面，避免被誤判成かな。
    fn chain_prefix_plans(
        &self,
        text: &str,
        chain_start: usize,
        chain_end: usize,
        lookup: &dyn crate::mixed::WordLookup,
        cfg: &crate::mixed::Config,
        split_lex: &dyn crate::mixed_latin::SplitLexicon,
    ) -> Vec<crate::mixed::Plan> {
        let mut plans = vec![literal_en_plan(0, chain_start)];
        let add = |plans: &mut Vec<crate::mixed::Plan>, from: usize, to: usize| {
            for mut plan in crate::mixed::plan_input(&text[from..to], lookup, cfg, Some(split_lex))
            {
                plan.start += from;
                plan.end += from;
                plans.push(plan);
            }
        };
        let chain_len = chain_end - chain_start;
        let chain_plans =
            crate::mixed::plan_input(&text[chain_start..chain_end], lookup, cfg, Some(split_lex));
        let suffix = &text[chain_end..];
        if suffix.is_empty() {
            add(&mut plans, chain_start, chain_end);
        } else if suffix.len() > LONG_LITERAL_RUN && suffix.is_ascii() {
            // 長英文詞直接凍結，不讓它被切分器誤判成かな。
            add(&mut plans, chain_start, chain_end);
            plans.push(literal_en_plan(chain_end, text.len()));
        } else {
            // 尾碼和注音鏈一起規劃時，注音鏈的切點必須原樣保留；保留不了
            // （`ji3s` 會整串變英文）就退回「鏈＋尾碼分開規劃」。
            let together =
                crate::mixed::plan_input(&text[chain_start..], lookup, cfg, Some(split_lex));
            if plans_keep_chain(&together, &chain_plans, &text[chain_start..], chain_len) {
                for mut plan in together {
                    plan.start += chain_start;
                    plan.end += chain_start;
                    plans.push(plan);
                }
            } else {
                add(&mut plans, chain_start, chain_end);
                add(&mut plans, chain_end, text.len());
            }
        }
        let plans = split_zh_plans_by_syllable(plans, text);
        let mut plans = crate::mixed::visible_plans(plans, text);
        merge_adjacent_en_plans(&mut plans);
        self.apply_literal_spans(plans)
    }

    /// 把使用者固定成字面的按鍵範圍強制轉成英文字面片段。
    ///
    /// 選回原始按鍵（`ji3`）、無聲調按鍵（`ji`），或游標離開未完成的注音
    /// 時，管線不能再把它解成注音或日文。範圍以 `AsciiInput::typed` 的
    /// 位元組位移表示；注音片段若只有尾巴落在字面範圍，會在音節邊界切開，
    /// 前面的已完成音節仍照常轉字。
    fn apply_literal_spans(&self, plans: Vec<crate::mixed::Plan>) -> Vec<crate::mixed::Plan> {
        if self.literal_spans.is_empty() {
            return plans;
        }
        let spans: Vec<(usize, usize)> = self
            .literal_spans
            .iter()
            .filter(|literal| literal.start < literal.end)
            .map(|literal| (literal.start, literal.end))
            .collect();
        if spans.is_empty() {
            return plans;
        }
        let text = self.ascii.typed();
        let mut out = Vec::with_capacity(plans.len());
        for plan in plans {
            let hits: Vec<(usize, usize)> = spans
                .iter()
                .copied()
                .filter(|(start, end)| *start < plan.end && plan.start < *end)
                .collect();
            if hits.is_empty() {
                out.push(plan);
                continue;
            }
            match self.split_zh_plan_for_literals(&plan, &hits, text) {
                Some(parts) => out.extend(parts),
                None => out.push(Self::literal_plan(plan.start, plan.end)),
            }
        }
        // `visible_plans` 可能把字面空白（或整個字面尾巴）當成片段之間的停頓
        // 吃掉；使用者明確按下的字面仍要輸出，缺的範圍補一個字面計畫。
        let mut inserted = false;
        for &(start, end) in &spans {
            let covered = out.iter().any(|plan| plan.start < end && start < plan.end);
            if covered {
                continue;
            }
            out.push(Self::literal_plan(start, end));
            inserted = true;
        }
        if inserted {
            out.sort_by_key(|plan| plan.start);
        }
        out
    }

    /// 只有尾巴被固定成字面的注音片段：依音節邊界切成「注音＋字面」。
    ///
    /// 切點對不上音節邊界時回傳 `None`，呼叫端維持整段字面的舊行為。
    fn split_zh_plan_for_literals(
        &self,
        plan: &crate::mixed::Plan,
        hits: &[(usize, usize)],
        text: &str,
    ) -> Option<Vec<crate::mixed::Plan>> {
        let literal = text.get(plan.start..plan.end)?;
        let readings: Vec<&str> = plan.zh.as_deref()?.split_whitespace().collect();
        let keys = zh_key_syllable_spans(literal);
        if readings.is_empty() || readings.len() != keys.len() {
            return None;
        }
        let mut cuts = vec![plan.start, plan.end];
        for (start, end) in hits {
            cuts.push((*start).max(plan.start));
            cuts.push((*end).min(plan.end));
        }
        cuts.sort_unstable();
        cuts.dedup();
        let mut out = Vec::new();
        for pair in cuts.windows(2) {
            let (start, end) = (pair[0], pair[1]);
            if start >= end {
                continue;
            }
            let indices: Vec<usize> = keys
                .iter()
                .enumerate()
                .filter(|(_, (ks, ke))| plan.start + ks >= start && plan.start + ke <= end)
                .map(|(index, _)| index)
                .collect();
            let (Some(first), Some(last)) = (indices.first(), indices.last()) else {
                return None;
            };
            if plan.start + keys[*first].0 != start || plan.start + keys[*last].1 != end {
                return None;
            }
            let literal_hit = hits
                .iter()
                .any(|(hit_start, hit_end)| *hit_start <= start && end <= *hit_end);
            if literal_hit {
                out.push(Self::literal_plan(start, end));
            } else {
                out.push(crate::mixed::Plan {
                    start,
                    end,
                    mode: plan.mode,
                    script: plan.script,
                    kana: plan.kana.clone(),
                    kana_ok: plan.kana_ok,
                    verbatim: plan.verbatim,
                    zh: Some(
                        indices
                            .iter()
                            .map(|index| readings[*index])
                            .collect::<Vec<_>>()
                            .join(" "),
                    ),
                    zh_done: indices
                        .iter()
                        .map(|index| plan.zh_completed(*index))
                        .collect(),
                });
            }
        }
        (!out.is_empty()).then_some(out)
    }

    /// 一段照字面輸出的計畫。
    fn literal_plan(start: usize, end: usize) -> crate::mixed::Plan {
        crate::mixed::Plan {
            start,
            end,
            mode: Lang::En,
            script: Script::Latin,
            kana: String::new(),
            kana_ok: false,
            verbatim: true,
            zh: None,
            zh_done: Vec::new(),
        }
    }

    /// 長字面 run 的尾巴切點；沒有需要凍結的前段時回傳 `None`。
    ///
    /// 一律從 [`PLAN_TAIL_CHARS`] 的視窗開始，再往左退到安全邊界：
    /// - 視窗切在長 run 內時，整個 run 都是字面，只規劃 run 之後的尾碼。
    ///   把長英文詞的尾巴交給切分器會被誤判成かな（`…coniosis` → `…こにおsis`）。
    /// - 尾碼本身也是超過視窗的 run 時，同樣整段字面。
    /// - 完成的注音音節被切開時，切點退到音節開頭（`z…zsu3` 的 `su3`）。
    fn long_run_tail_start(&self, text: &str) -> Option<usize> {
        if !text.is_ascii() {
            return None;
        }
        let (run_start, run_end) = last_long_printable_run(text)?;
        let mut tail_start = text.len().saturating_sub(PLAN_TAIL_CHARS);
        if tail_start > run_start && tail_start < run_end {
            tail_start = run_end;
        } else if let Some((start, end)) = printable_run_at(text, tail_start) {
            if end - start > PLAN_TAIL_CHARS {
                tail_start = end;
            }
        }
        // UTF-8 邊界保險；目前呼叫端都是 ASCII，仍不讓切點落在字元中間。
        while tail_start > 0 && !text.is_char_boundary(tail_start) {
            tail_start -= 1;
        }
        (tail_start > 0).then_some(tail_start)
    }

    /// 不修改狀態的統一管線版本，給診斷路徑用。
    fn incremental_latin_split_for(&self, text: &str) -> Option<Vec<crate::mixed::Plan>> {
        let plans = self.plan_latin_text(text);
        (!plans.is_empty()).then_some(plans)
    }

    /// 把統一管線的片段轉成顯示字面與讀音。
    fn render_latin_plans(&self, text: &str, plans: &[crate::mixed::Plan]) -> Vec<RenderedPiece> {
        plans
            .iter()
            .map(|plan| {
                let literal = &text[plan.start..plan.end];
                let cased = self.ascii.cased_typed(plan.start, literal);
                // 符號片段照字面輸出，與路由的 convert_plan 一致。
                if plan.script == Script::Symbol {
                    return RenderedPiece {
                        surface: literal.to_string(),
                        mode: plan.mode,
                        reading: String::new(),
                        units: 0,
                    };
                }
                match plan.mode {
                    Lang::Ja => {
                        if !plan.kana_ok || plan.kana.is_empty() {
                            RenderedPiece {
                                surface: cased,
                                mode: Lang::Ja,
                                reading: String::new(),
                                units: 0,
                            }
                        } else {
                            RenderedPiece {
                                surface: self.decode_kana(&plan.kana),
                                mode: Lang::Ja,
                                reading: plan.kana.clone(),
                                units: plan.kana.chars().count(),
                            }
                        }
                    }
                    Lang::Zh => {
                        let (reading, surface) = self.zh_plan_surface(plan, literal);
                        let units = reading.split_whitespace().count();
                        RenderedPiece {
                            surface,
                            mode: Lang::Zh,
                            reading,
                            units,
                        }
                    }
                    _ => RenderedPiece {
                        surface: cased,
                        mode: Lang::En,
                        reading: String::new(),
                        units: 0,
                    },
                }
            })
            .collect()
    }

    /// 把一個注音片段轉成（讀音, 顯示字面）。
    ///
    /// 沒有聲調鍵、也還沒按空白的音節還沒完成，照原始注音顯示；已完成的
    /// 連續音節照詞典一起轉換，尾巴與中間的未完成音節都不提早變成字。
    fn zh_plan_surface(&self, plan: &crate::mixed::Plan, literal: &str) -> (String, String) {
        let Some(reading) = plan.zh.as_deref() else {
            let reading = literal.to_string();
            let surface = self.decode_reading(&reading);
            return (reading, surface);
        };
        let mut surface = String::new();
        let mut out_reading: Vec<String> = Vec::new();
        let mut group: Vec<&str> = Vec::new();
        for (index, syllable) in reading.split_whitespace().enumerate() {
            if plan.zh_completed(index) {
                group.push(syllable);
                continue;
            }
            self.flush_zh_group(&mut group, &mut surface, &mut out_reading);
            surface.push_str(syllable);
            out_reading.push(syllable.to_string());
        }
        self.flush_zh_group(&mut group, &mut surface, &mut out_reading);
        (out_reading.join(" "), surface)
    }

    /// 轉換一整段已完成的注音音節並寫進顯示字面。
    fn flush_zh_group(
        &self,
        group: &mut Vec<&str>,
        surface: &mut String,
        out_reading: &mut Vec<String>,
    ) {
        if group.is_empty() {
            return;
        }
        let reading = group.join(" ");
        let toned = crate::mixed_latin::toned_syllables(&reading, &self.lexicon);
        surface.push_str(&self.decode_reading(&toned.join(" ")));
        out_reading.extend(toned);
        group.clear();
    }

    /// 把切分結果寫進 `base`、`segments` 與 [`Composition`]。
    ///
    /// 片段是 [`Owner::Auto`]，之後的轉換可以整段重算；日文與注音各自是
    /// 一個連續讀音區段。
    fn apply_latin_split(&mut self, plans: &[crate::mixed::Plan], text_input: &str) {
        let rendered = self.render_latin_plans(text_input, plans);
        let mut text = String::new();
        let mut segments = Vec::new();
        let mut pieces = Vec::new();
        for item in rendered {
            if item.surface.is_empty() {
                continue;
            }
            let start = text.len();
            text.push_str(&item.surface);
            let end = text.len();
            segments.push(Segment::new(start, end, item.mode, Script::Latin));
            let rune_start = crate::output::rune_len(&text[..start]);
            let rune_end = crate::output::rune_len(&text[..end]);
            pieces.push(CompSegment::from_lang(
                rune_start..rune_end,
                item.reading,
                item.units,
                item.mode,
                Owner::Auto,
            ));
        }
        let cursor = crate::output::rune_len(&text);
        self.composition
            .replace_segments(text.clone(), cursor, pieces);
        self.base = text;
        self.segments = segments;
    }

    /// 切分器產生的かな照原樣輸出。
    ///
    /// かな漢字変換留給後續候選；自動轉換會把非詞彙的組字（`りしれ`）誤轉成
    /// 單字（`里`），原型先不套用。
    fn decode_kana(&self, kana: &str) -> String {
        kana.to_string()
    }

    /// 已完成的注音讀音轉成字面；`reading` 以空白分隔音節。
    pub(super) fn decode_reading(&self, reading: &str) -> String {
        let units: Vec<&str> = reading.split_whitespace().collect();
        if units.is_empty() {
            return reading.to_string();
        }
        match Lattice::build(&units, &self.lexicon, &self.ctx) {
            Ok(lattice) => {
                let decoder = Decoder::new(&self.lexicon, &self.ctx);
                let (segs, _) = decoder.best(&lattice, &Locks::new(), false);
                let surface = decoder.conversion(&lattice, &segs, Lang::Zh).surface;
                // 詞典詞的成本可能高於未知詞，最佳路徑會停在讀音字面。
                // 有真字時改顯示那條路徑，`ㄨㄢ` 才會是「彎」。
                let literal: String = units.concat();
                if surface != literal {
                    return surface;
                }
                let (hypotheses, _) =
                    decoder.nbest(&lattice, &Locks::new(), false, self.max_candidates().max(1));
                hypotheses
                    .into_iter()
                    .find(|hypothesis| {
                        hypothesis.text != literal && hypothesis.text.chars().any(is_han)
                    })
                    .map(|hypothesis| hypothesis.text)
                    .unwrap_or(surface)
            }
            Err(_) => reading.to_string(),
        }
    }
}

/// 一個切分片段轉成顯示字面後的結果。
struct RenderedPiece {
    surface: String,
    mode: Lang,
    reading: String,
    units: usize,
}

/// 英文片段的候選：學過的修正先排，前綴補完次之，拼字建議接在後面。
///
/// 對照前身 `core/session/english_autocomplete.go` 的
/// `refreshEnglishCandidates` 與 `core/session/mixed.go` 的
/// `openMixedCandidates`：先用內建詞表算出前綴補完與拼字建議，再問
/// [`crate::personal::Store`] 有沒有學過的修正；學過的排在內建候選前面。
/// 最多保留 3 個拼字建議，剩下的名額才給前綴補完，這樣補完不會把拼字建議
/// 擠掉。打對的完整單字不會有建議，建議保留查詢時的大小寫。
pub(super) fn english_candidates(
    personal: &crate::personal::Store,
    english: &English,
    raw: &str,
    limit: usize,
    include_corrections: bool,
) -> Vec<Candidate> {
    if limit == 0 || raw.chars().count() < 2 || !raw.chars().all(|c| c.is_ascii_alphabetic()) {
        return Vec::new();
    }
    let mut seen = vec![raw.to_lowercase()];
    let mut corrections: Vec<Candidate> = Vec::new();
    // 拼字修正會掃詞表分桶，只在 Tab 開窗時算；一般按鍵只準備前綴補完。
    if include_corrections {
        for candidate in english.spelling_candidates(raw, limit.saturating_add(3)) {
            let key = candidate.surface.to_lowercase();
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            corrections.push(candidate);
            if corrections.len() == 3 {
                break;
            }
        }
    }
    let prefix_limit = limit.saturating_sub(corrections.len());
    let mut out: Vec<Candidate> = Vec::new();
    for candidate in english.completion_candidates(raw, limit.saturating_add(corrections.len())) {
        if out.len() == prefix_limit {
            break;
        }
        let key = candidate.surface.to_lowercase();
        if seen.contains(&key) || candidate.surface.chars().count() <= raw.chars().count() {
            continue;
        }
        seen.push(key);
        out.push(candidate);
    }
    out.extend(corrections);
    // 學過的修正優先；同一批候選內依權重排序，被跳過的仍然保留。
    let mut learned: Vec<Candidate> = Vec::new();
    for candidate in personal.english_candidates(raw) {
        let key = candidate.text.to_lowercase();
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        learned.push(Candidate::new(
            candidate.text.clone(),
            candidate.text,
            0,
            CandidateSource::Personal,
        ));
    }
    learned.extend(out);
    learned.truncate(limit);
    learned
}

/// 把（候選, 動作）清單拆成候選與平行動作；不做全域去重。
fn split_choices(
    out: Vec<(Candidate, CandidateAction)>,
) -> (Vec<Candidate>, Vec<Option<CandidateAction>>) {
    let mut set = CandidateSet::new(String::new(), usize::MAX, SurfaceMatch::Exact);
    for (candidate, action) in out {
        set.push_with_action(candidate, Some(action));
    }
    let assembled = set.assemble(AssemblyOptions {
        display_first: false,
    });
    (assembled.candidates, assembled.actions)
}

/// 移除尾端那一個與第二項相同的候選。
///
/// 實機回報候選清單最後一項又出現一次 `[1]` 的拆解（原始輸入／注音字面）。
/// 只處理最後一項，不動中間或前面的重複：那些由來源與 `split_choices` 的
/// 規則決定，不能在這裡做全域去重。
fn trim_duplicate_tail(
    candidates: &mut Vec<Candidate>,
    choices: &mut Vec<Option<CandidateAction>>,
) {
    let last = candidates.len().saturating_sub(1);
    if candidates.len() > 2 && candidates[last].surface == candidates[1].surface {
        candidates.pop();
        choices.pop();
    }
}

/// 候選清單版本：只移除尾端與第二項相同的候選。
fn trim_candidate_tail(candidates: &mut Vec<Candidate>) {
    let last = candidates.len().saturating_sub(1);
    if candidates.len() > 2 && candidates[last].surface == candidates[1].surface {
        candidates.pop();
    }
}

/// 把注音讀音、原始按鍵、無聲調按鍵與日文解讀排進候選。
fn push_decomposition(
    out: &mut Vec<(Candidate, CandidateAction)>,
    reading: &str,
    raw: &str,
    raw_toneless: &str,
    tone_key: Option<char>,
) {
    let push =
        |out: &mut Vec<(Candidate, CandidateAction)>, surface: String, choice: CandidateAction| {
            if surface.is_empty() {
                return;
            }
            if out
                .iter()
                .any(|(candidate, _)| candidate.surface == surface)
            {
                return;
            }
            out.push((
                Candidate::new(surface, reading.to_string(), 0, CandidateSource::Literal),
                choice,
            ));
        };
    push(
        out,
        reading.to_string(),
        CandidateAction {
            insert: reading.to_string(),
            leftover: String::new(),
            force_literal: true,
            // 注音字面整段凍結；游標留在尾端，Backspace 可刪聲調。
            cursor: ChoiceCursor::AfterInsert,
            syllable_edit: None,
            ..CandidateAction::default()
        },
    );
    if !raw.is_empty() {
        push(
            out,
            raw.to_string(),
            CandidateAction {
                insert: raw.to_string(),
                leftover: String::new(),
                force_literal: true,
                cursor: ChoiceCursor::AfterInsert,
                syllable_edit: None,
                ..CandidateAction::default()
            },
        );
    }
    if !raw_toneless.is_empty() && raw_toneless != raw {
        push(
            out,
            raw_toneless.to_string(),
            CandidateAction {
                insert: raw_toneless.to_string(),
                leftover: tone_key.map(|key| key.to_string()).unwrap_or_default(),
                force_literal: true,
                cursor: ChoiceCursor::AfterInsert,
                syllable_edit: None,
                ..CandidateAction::default()
            },
        );
    }
    // 同一串按鍵在日文解讀下成立的かな；聲調鍵原樣留在後面。
    if !raw_toneless.is_empty() {
        let config = crate::mixed::Config::default();
        if let Some((kana, pending)) = crate::mixed::kana_for(raw_toneless, &config, None) {
            if !kana.is_empty() && pending.is_empty() {
                let surface = format!(
                    "{}{}",
                    kana,
                    tone_key.map(|key| key.to_string()).unwrap_or_default()
                );
                push(
                    out,
                    surface.clone(),
                    CandidateAction {
                        insert: surface,
                        leftover: String::new(),
                        // かな分解也是凍結字面：選了之後按鍵流只剩かな，
                        // 要靠 `literal_spans` 記下的讀音才拆得回原音節。
                        force_literal: true,
                        cursor: ChoiceCursor::AfterInsert,
                        syllable_edit: None,
                        ..CandidateAction::default()
                    },
                );
            }
        }
    }
}

/// 把注音讀音還原成原始按鍵。
///
/// 讀音必須全是注音符號；模糊音候選要換成自己的 ASCII 按鍵。
fn zh_keys_from_reading(reading: &str) -> Option<String> {
    if reading.is_empty()
        || !reading
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .all(|ch| class_of(ch) != Class::None)
    {
        return None;
    }
    let mut keys = String::new();
    for syllable in parse_reading(reading) {
        keys.push_str(&Keyboard::standard().keys(&syllable).ok()?);
    }
    (!keys.is_empty() && keys.is_ascii()).then_some(keys)
}

/// 把注音字面還原成原始按鍵。
///
/// 已經是按鍵或英數字面時原樣保留；注音字面（`ㄨㄛˇ`）或かな則由讀音
/// 反查按鍵。多音節讀音會串成整段按鍵。
fn zh_raw_keys(reading: &str, raw: &str) -> String {
    if raw.is_empty() || raw.is_ascii() {
        return raw.to_string();
    }
    let mut keys = String::new();
    for syllable in parse_reading(reading) {
        match Keyboard::standard().keys(&syllable) {
            Ok(syllable_keys) => keys.push_str(&syllable_keys),
            Err(_) => return raw.to_string(),
        }
    }
    if keys.is_empty() {
        raw.to_string()
    } else {
        keys
    }
}

/// 一個字面 ASCII 字母 unit；只有這種 unit 可以往右聚成羅馬字音節。
fn literal_ascii_unit(unit: &DisplayUnit) -> bool {
    unit.meta == DisplayUnitMeta::Literal
        && !unit.keys.is_empty()
        && unit.keys.chars().all(|ch| ch.is_ascii_alphabetic())
        && unit.surface.chars().all(|ch| ch.is_ascii_alphabetic())
}

/// 字面 run 的 unit：按鍵與顯示都是 ASCII，含數字與符號。
///
/// `ji3` 的聲調鍵 `3` 不屬於羅馬字音節，但仍是同一串原始輸入；游標停在
/// run 起點時要一起解回「我」。
fn literal_key_unit(unit: &DisplayUnit) -> bool {
    unit.meta == DisplayUnitMeta::Literal
        && !unit.keys.is_empty()
        && unit.keys.is_ascii()
        && unit.surface.is_ascii()
        && !unit.keys.chars().all(char::is_whitespace)
        && !unit.surface.chars().all(char::is_whitespace)
}

/// 把原始按鍵拆成無聲調按鍵與聲調鍵。
fn split_tone_key(raw: &str) -> (String, Option<char>) {
    let Some(last) = raw.chars().last() else {
        return (String::new(), None);
    };
    let is_tone = Keyboard::standard()
        .symbol(last)
        .is_some_and(|symbol| class_of(symbol) == Class::Tone);
    if !is_tone {
        return (raw.to_string(), None);
    }
    let toneless: String = raw.chars().take(raw.chars().count() - 1).collect();
    (toneless, Some(last))
}

/// 去掉注音讀音結尾的聲調記號（一聲不標）。
///
/// 選了かな分解後又 Backspace 刪聲調時，剩下かな無法反推回注音，只能用
/// 原本記下的讀音去掉最後一個聲調。
/// 一段注音按鍵裡每個音節的位元組範圍。
///
/// 類別回到開頭（或遇到聲調鍵、空白）時開始下一個音節。長度對不上時整段
/// 當成一個音節，呼叫端仍可運作。
fn zh_key_syllable_spans(raw: &str) -> Vec<(usize, usize)> {
    let keyboard = Keyboard::standard();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut last = Class::None;
    let mut tone_seen = false;
    for (index, ch) in raw.char_indices() {
        let next = index + ch.len_utf8();
        if ch.is_whitespace() {
            if start < index {
                out.push((start, index));
            }
            start = next;
            last = Class::None;
            tone_seen = false;
            continue;
        }
        let Some(symbol) = keyboard.symbol(ch) else {
            // 非注音鍵把前一段收掉，自己不算音節。
            if start < index {
                out.push((start, index));
            }
            start = next;
            last = Class::None;
            tone_seen = false;
            continue;
        };
        let class = class_of(symbol);
        if class == Class::Tone {
            if start < next {
                out.push((start, next));
            }
            start = next;
            last = Class::None;
            tone_seen = true;
            continue;
        }
        if class <= last && start < index {
            out.push((start, index));
            start = index;
        }
        last = class;
        tone_seen = false;
    }
    let _ = tone_seen;
    if start < raw.len() {
        out.push((start, raw.len()));
    }
    if out.is_empty() && !raw.is_empty() {
        out.push((0, raw.len()));
    }
    out
}

/// 平假名、片假名與半形片假名。
fn is_kana(ch: char) -> bool {
    matches!(ch as u32, 0x3040..=0x30ff | 0xff66..=0xff9d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lattice::{InMemoryLexicon, LexEntry};
    use crate::mixed::Router;

    fn typed(keys: &str) -> AsciiInput {
        let mut input = AsciiInput::new();
        for ch in keys.chars() {
            input.press(ch);
        }
        input
    }

    /// 測試用英文查詢層：原型詞加上指定詞，不讀系統上的英文資料包。
    fn test_english(extra: &[&str]) -> English {
        let mut words = prototype().words().to_vec();
        words.extend(extra.iter().map(|word| crate::mixed::Word::new(*word, 1.0)));
        English::new(Some(crate::mixed::Dictionary::new(words)))
    }

    /// 對照 `TestMixedTextKeepsLiteralAlnum`：只有數字與標點、英數反序、
    /// 英文詞前綴照字面；一般按鍵顯示注音。
    #[test]
    fn test_mixed_text_display_rules() {
        let lex = InMemoryLexicon::new();
        let english = test_english(&["hi"]);
        for (keys, want) in [
            ("123", "123"),
            ("2.", "2."),
            ("u2", "u2"),
            ("o1", "o1"),
            ("up", "up"),
            ("t", "ㄔ"),
            ("hi", "hi"),
        ] {
            assert_eq!(
                typed(keys).display_pending_with(&lex, &english),
                want,
                "display_pending({keys:?})"
            );
        }
        // 介音晚韻母一鍵是快打，照位置組字，不當英數寫法。
        assert!(swapped_vowels("2/u"));
    }

    struct TestJaSource(Vec<crate::ja::lexicon::JaEntry<'static>>);

    impl crate::ja::decode::JaWordSource for TestJaSource {
        fn longest_reading_units(&self) -> usize {
            self.0.iter().map(|entry| entry.units()).max().unwrap_or(0)
        }

        fn matches<'a>(
            &'a self,
            reading: &[char],
            start: usize,
            out: &mut dyn FnMut(crate::ja::decode::JaWordMatch<'a>),
        ) {
            for entry in &self.0 {
                let units: Vec<char> = entry.reading.chars().collect();
                let end = start + units.len();
                if end > reading.len() || reading[start..end] != units[..] {
                    continue;
                }
                out(crate::ja::decode::JaWordMatch {
                    end,
                    entry: entry.clone(),
                    left_id: None,
                    right_id: None,
                });
            }
        }

        fn exact<'a>(&'a self, reading: &[char]) -> Vec<crate::ja::lexicon::JaEntry<'a>> {
            self.0
                .iter()
                .filter(|entry| entry.reading.chars().eq(reading.iter().copied()))
                .cloned()
                .collect()
        }

        fn prefixed<'a>(&'a self, reading: &[char]) -> Vec<crate::ja::lexicon::JaEntry<'a>> {
            self.0
                .iter()
                .filter(|entry| {
                    entry
                        .reading
                        .chars()
                        .take(reading.len())
                        .eq(reading.iter().copied())
                })
                .cloned()
                .collect()
        }
    }

    /// 對照 `TestJapaneseRomajiComposesKanaWithoutModeSwitch`：設定有日文
    /// 解碼器時，完整羅馬字自動走日文，送出後回到混合模式。
    #[test]
    fn test_japanese_run_infers_from_romaji() {
        use std::sync::Arc;

        let entry = crate::ja::lexicon::JaEntry {
            surface: "今日".into(),
            reading: "きょう".into(),
            pos: "名詞,普通名詞,一般,*".into(),
            conj_type: "*".into(),
            conj_form: "*".into(),
            cost: 0,
            split: crate::ja::lexicon::Split::C,
        };
        let decoder = crate::ja::decode::JaDecoder::new(Arc::new(TestJaSource(vec![entry])));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(decoder));
        let mut s = Session::new(config);

        for ch in "hello".chars() {
            s.press(Key::char(ch, false));
        }
        assert_eq!(s.mode(), Mode::Mixed, "英文詞不轉日文");
        assert_eq!(s.snapshot().preedit, "hello");

        let mut s = Session::new({
            let mut config = SessionConfig::new(Mode::Mixed);
            let entry = crate::ja::lexicon::JaEntry {
                surface: "私".into(),
                reading: "わたし".into(),
                pos: "名詞,普通名詞,一般,*".into(),
                conj_type: "*".into(),
                conj_form: "*".into(),
                cost: 0,
                split: crate::ja::lexicon::Split::C,
            };
            config.ja = Some(Arc::new(crate::ja::decode::JaDecoder::new(Arc::new(
                TestJaSource(vec![entry]),
            ))));
            config
        });
        for ch in "watashi".chars() {
            s.press(Key::char(ch, false));
        }
        // 日文片段沿用延遲整句：停頓後才顯示轉換結果。
        s.ja_live_idle();
        assert_eq!(s.mode(), Mode::Mixed, "日文片段不再切換輸入模式");
        assert_eq!(s.snapshot().preedit, "私");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "私");
        assert_eq!(s.mode(), Mode::Mixed);
    }

    /// `Mode::Mixed` 下 `watashi` 走羅馬字路徑出假名，空白與後續按鍵仍可
    /// 繼續輸入；拉丁鍵被切成注音是混打路由的設計，不是 bug。
    #[test]
    fn test_watashi_continues_in_mixed_mode() {
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        for ch in "watashi".chars() {
            s.press(Key::char(ch, false));
        }
        assert_eq!(s.mode(), Mode::Mixed);
        assert_eq!(s.snapshot().preedit, "わたし");

        s.press(Key::new(KeyCode::Space, None, false));
        assert_eq!(s.snapshot().preedit, "わたし ");
        for ch in "desu".chars() {
            s.press(Key::char(ch, false));
        }
        assert_eq!(s.snapshot().preedit, "わたしです");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "わたしです");
    }

    /// 混合模式的按鍵輸入；空白走 `Space`，其餘照字元。
    fn mixed_type(session: &mut Session, keys: &str) {
        for ch in keys.chars() {
            let key = if ch == ' ' {
                Key::new(KeyCode::Space, None, false)
            } else {
                Key::char(ch, false)
            };
            session.press(key);
        }
    }

    /// 注音片段已經轉成詞（`台`）時，Backspace 刪掉整個片段而不是退回
    /// 注音。使用者看到什麼就刪什麼；退回 `ㄊㄞ` 會讓畫面多出沒看過的字。
    #[test]
    fn test_mixed_backspace_deletes_converted_syllable() {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("台", "ㄊㄞˊ", 0, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        let mut s = Session::new(config);
        mixed_type(&mut s, "w96");
        assert_eq!(s.snapshot().preedit, "台");

        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "", "整個已轉換的片段被刪掉");
    }

    /// 英文字面片段逐 rune 退格，不是整段刪。
    #[test]
    fn test_mixed_backspace_deletes_one_english_rune() {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("我", "ㄨㄛˇ", 0, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        // 詞表要明確給：預設詞表依機器上有沒有英文資料包而不同，
        // `hell` 不在內建原型裡，靠外部詞表才會過。
        config.english = Some(std::sync::Arc::new(test_english(&["hello", "hell"])));
        let mut s = Session::new(config);
        mixed_type(&mut s, "ji3hello");
        assert_eq!(s.snapshot().preedit, "我hello");

        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "我hell", "退格只刪游標前一個 rune");
    }

    /// 長串小寫字母不能停在詞表窗口；每個按鍵都要反映在 preedit。
    #[test]
    fn test_mixed_long_lowercase_run_keeps_every_key() {
        for len in [70usize, 200] {
            let mut s = Session::new(SessionConfig::new(Mode::Mixed));
            mixed_type(&mut s, &"a".repeat(len));
            let preedit = s.snapshot().preedit;
            assert_eq!(preedit.chars().count(), len, "{len} 個 a 要完整顯示");
            assert!(
                preedit.chars().all(|ch| ch == 'a'),
                "{len} 個 a：{preedit:?}"
            );
        }

        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        mixed_type(&mut s, &"z".repeat(70));
        assert_eq!(s.snapshot().preedit, "z".repeat(70), "z 的長 run 也要完整");
    }

    /// 長串英文後面再打字母要繼續變長，不能卡在窗口尾端。
    #[test]
    fn test_mixed_long_lowercase_run_accepts_more_letters() {
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        mixed_type(&mut s, &"a".repeat(70));
        mixed_type(&mut s, "b");
        let preedit = s.snapshot().preedit;
        assert_eq!(preedit.chars().count(), 71);
        assert_eq!(preedit, "a".repeat(70) + "b");

        // 使用者原始回報：按住 z，之後打 a、b 都要接在後面。
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        mixed_type(&mut s, &"z".repeat(70));
        mixed_type(&mut s, "ab");
        assert_eq!(s.snapshot().preedit.chars().count(), 72);
        assert_eq!(s.snapshot().preedit, "z".repeat(70) + "ab");

        // 標點走符號片段；標點後面的字母仍要能接上。
        for ch in ['z', 'a'] {
            let mut s = Session::new(SessionConfig::new(Mode::Mixed));
            mixed_type(&mut s, &ch.to_string().repeat(70));
            mixed_type(&mut s, ".a");
            assert_eq!(
                s.snapshot().preedit,
                ch.to_string().repeat(70) + ".a",
                "{ch} 長 run 後的標點與字母"
            );
        }
    }

    /// 長串英數裡的 `; ' , .` 照字面，不得被當成注音韻母。
    #[test]
    fn test_long_ascii_run_keeps_punctuation_literal() {
        fn assert_literal(keys: &str) {
            let mut s = Session::new(SessionConfig::new(Mode::Mixed));
            mixed_type(&mut s, keys);
            let preedit = s.snapshot().preedit;
            assert_eq!(preedit, keys, "長串英數要原樣字面：{keys:?}");
            assert!(
                !preedit
                    .chars()
                    .any(|ch| ('\u{3100}'..='\u{312f}').contains(&ch)),
                "不得出現注音字元：{preedit:?}"
            );
        }

        assert_literal("abc;def'ghi,jkl.mno");
        // 超過長 run 門檻後仍要整段字面。
        let long: String = "abc;def'ghi,jkl.mno/".repeat(6);
        assert_literal(&long[..long.len() - 5]);
    }

    /// 長串尾巴退格一次只掉一個字元。
    #[test]
    fn test_long_run_backspace_still_removes_one_rune() {
        let keys = "abc;def'ghi,jkl.mno/".repeat(6);
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        mixed_type(&mut s, &keys);
        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, &keys[..keys.len() - 1]);
        assert_eq!(snap.preedit.chars().count(), keys.chars().count() - 1);
    }

    /// 長串尾測試用的最小詞典：你／我／是。
    fn long_run_zh_session() -> Session {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("你", "ㄋㄧˇ", 0, 0));
        lex.push(LexEntry::new("我", "ㄨㄛˇ", 0, 0));
        lex.push(LexEntry::new("是", "ㄕˋ", 0, 0));
        // `xji3` 的較長切法；成本高，切點應選 `ji3`（我）而不是裸。
        lex.push(LexEntry::new("裸", "ㄌㄨㄛˇ", 1000, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        Session::new(config)
    }

    /// 長串尾巴的常見注音音節仍要切出來。
    #[test]
    fn test_long_run_common_zh_suffixes_still_convert() {
        for (suffix, want) in [("su3", "你"), ("ji3", "我"), ("g4", "是")] {
            let mut s = long_run_zh_session();
            mixed_type(&mut s, &format!("{}{suffix}", "z".repeat(100)));
            assert_eq!(
                s.snapshot().preedit,
                format!("{}{want}", "z".repeat(100)),
                "尾巴 {suffix}"
            );
        }
    }

    /// 連續注音鏈不能因為尾巴繼續打字而退回原始按鍵。
    #[test]
    fn test_long_run_zh_chain_never_reverts() {
        let z = "z".repeat(100);
        let a = "a".repeat(100);
        for (keys, want) in [
            (format!("{z}ji3su3"), format!("{z}我你")),
            (format!("{z}ji3su3g4"), format!("{z}我你是")),
            (format!("{a}xji3su3"), format!("{a}x我你")),
            (format!("{z}ji3"), format!("{z}我")),
            (format!("{z}su3"), format!("{z}你")),
            // 下一個音節還沒打完時，已顯示的漢字不能消失。
            (format!("{z}ji3s"), format!("{z}我s")),
            (format!("{z}ji3su"), format!("{z}我ㄋㄧ")),
        ] {
            let mut s = long_run_zh_session();
            mixed_type(&mut s, &keys);
            assert_eq!(s.snapshot().preedit, want, "{keys:?}");
            assert!(
                !s.snapshot().preedit.contains("ji3"),
                "{keys:?} 退回原始按鍵：{:?}",
                s.snapshot().preedit
            );
        }
    }

    /// 長串中間的音節不能因為尾巴視窗而被切出來。
    #[test]
    fn test_long_run_middle_syllable_stays_literal() {
        let keys = format!("{}su3{}", "z".repeat(100), "z".repeat(100));
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        mixed_type(&mut s, &keys);
        assert_eq!(s.snapshot().preedit, keys, "中間的 su3 要留字面");
    }

    /// 尾巴與前段交界退格只刪一個字元，前面不會整段重解讀。
    #[test]
    fn test_long_run_backspace_at_tail_boundary() {
        let prefix = "z".repeat(100);
        let mut s = long_run_zh_session();
        mixed_type(&mut s, &format!("{prefix}su3"));
        assert_eq!(s.snapshot().preedit, format!("{prefix}你"));

        // 游標移到尾巴前面（注音音節開頭），退格刪掉前段最後一個 z。
        for _ in 0..3 {
            s.press(Key::new(KeyCode::ArrowLeft, None, false));
        }
        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, format!("{}你", "z".repeat(99)));
        assert_eq!(snap.preedit.chars().count(), 100);
    }

    /// 游標移回凍結的前段仍能開候選，前段不會消失。
    #[test]
    fn test_long_run_cursor_into_frozen_prefix() {
        let keys = "z".repeat(80);
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        mixed_type(&mut s, &keys);
        for _ in 0..10 {
            s.press(Key::new(KeyCode::ArrowLeft, None, false));
        }
        assert_eq!(s.snapshot().cursor_rune, 70);
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(snap.preedit, keys, "開候選不能改動前段");
        assert!(!snap.candidates.is_empty(), "前段字元仍要能開候選");
    }

    /// 日文解碼器開啟時，已經字面化的長 run 不能因為下一個字母改寫成假名。
    #[test]
    fn test_mixed_long_literal_run_not_reinterpreted_as_japanese() {
        use std::sync::Arc;

        let decoder = crate::ja::decode::JaDecoder::new(Arc::new(TestJaSource(Vec::new())));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(decoder));
        let mut s = Session::new(config);

        mixed_type(&mut s, &"z".repeat(70));
        assert_eq!(s.snapshot().preedit, "z".repeat(70));
        mixed_type(&mut s, "a");
        assert_eq!(s.snapshot().preedit, "z".repeat(70) + "a");
        mixed_type(&mut s, "b");
        assert_eq!(s.snapshot().preedit, "z".repeat(70) + "ab");
    }

    /// 已有混打前綴時，後面的長小寫 run 仍要完整切分，不能吃掉尾巴。
    #[test]
    fn test_mixed_prefix_then_long_run_keeps_every_key() {
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        mixed_type(&mut s, "sa");
        mixed_type(&mut s, &"a".repeat(70));
        let preedit = s.snapshot().preedit;
        assert_eq!(preedit.chars().count(), 72);
        assert_eq!(preedit, "sa".to_string() + &"a".repeat(70));
    }

    /// 混合模式打完注音後要有中文候選；↓ 進入選取模式，空白開候選窗。
    #[test]
    fn test_mixed_candidates_open_on_down_and_space() {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("台", "ㄊㄞˊ", 0, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        let mut s = Session::new(config);
        mixed_type(&mut s, "w96");
        let snap = s.snapshot();
        assert_eq!(snap.preedit, "台");
        assert!(!snap.candidates.is_empty(), "已完成的注音要有候選");
        assert!(!s.candidate_window);

        let down = s.press(Key::new(KeyCode::Down, None, false));
        assert!(s.candidate_window, "↓ 開候選窗");
        assert!(down.navigating, "↓ 進入選取模式");
        assert_eq!(down.highlighted, 0, "第一下不移動反白");

        let mut s = Session::new({
            let mut config = SessionConfig::new(Mode::Mixed);
            let mut lex = InMemoryLexicon::new();
            lex.push(LexEntry::new("台", "ㄊㄞˊ", 0, 0));
            config.zh_lexicon = Some(std::sync::Arc::new(lex));
            config
        });
        mixed_type(&mut s, "w96");
        let space = s.press(Key::new(KeyCode::Space, None, false));
        assert!(!s.candidate_window, "空白不開候選窗");
        assert!(!space.navigating, "空白不進入選取模式");
        assert_eq!(space.preedit, "台 ", "空白只插入字面空白");
    }

    /// 混合模式選中文候選只換結尾的注音片段，前面已固定的內容保留。
    #[test]
    fn test_mixed_selects_zh_candidate_in_place() {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("台", "ㄊㄞˊ", 0, 0));
        lex.push(LexEntry::new("颱", "ㄊㄞˊ", 1, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        let mut s = Session::new(config);
        mixed_type(&mut s, "w96");
        s.press(Key::new(KeyCode::Down, None, false));
        let index = s
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == "颱")
            .expect("要有颱候選");
        assert!(index < PAGE_SIZE, "測試候選要在第一頁");
        let digit = char::from(b'1' + index as u8);
        s.press(Key::char(digit, false));
        let snap = s.snapshot();
        assert_eq!(snap.preedit, "颱", "選字只換結尾的注音片段");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "颱");
    }

    /// 日文片段卡在那裡；`watashiwaw96j0` 後面的注音與空白都要能繼續輸入。
    #[test]
    fn test_mixed_ja_run_falls_back_on_non_romaji_key() {
        use std::sync::Arc;

        let entry = crate::ja::lexicon::JaEntry {
            surface: "今日".into(),
            reading: "きょう".into(),
            pos: "名詞,普通名詞,一般,*".into(),
            conj_type: "*".into(),
            conj_form: "*".into(),
            cost: 0,
            split: crate::ja::lexicon::Split::C,
        };
        let decoder = crate::ja::decode::JaDecoder::new(Arc::new(TestJaSource(vec![entry])));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(decoder));
        let mut s = Session::new(config);
        mixed_type(&mut s, "watashiwaw96j0");
        let snap = s.snapshot();
        assert_eq!(s.mode(), Mode::Mixed, "數字鍵要結束日文推斷");
        assert!(
            snap.preedit.starts_with("わたしわ"),
            "已顯示的日文要保留：{}",
            snap.preedit
        );
        assert!(
            !snap.preedit.ends_with('w'),
            "不能停在未完成的羅馬字：{}",
            snap.preedit
        );
        assert!(
            snap.preedit.contains("ㄊㄞ"),
            "w96 要接成注音：{}",
            snap.preedit
        );

        let before = snap.preedit;
        mixed_type(&mut s, " bp6");
        let after = s.snapshot().preedit;
        assert_ne!(after, before, "後續按鍵仍要能輸入");
        assert!(after.contains("ㄖㄣ"), "bp6 要接成下一個音節：{after}");
    }

    /// 混合模式的方向鍵逐 rune 移動，跨過片段邊界也照樣一格一格走。
    #[test]
    fn test_mixed_arrows_move_between_segments() {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("我", "ㄨㄛˇ", 0, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        let mut s = Session::new(config);
        mixed_type(&mut s, "ji3hello");
        let typed = s.snapshot();
        assert_eq!(typed.preedit, "我hello");
        assert_eq!(typed.cursor_rune, 6);

        for (want, label) in [
            (5, "← 進到英文片段結尾"),
            (4, "← 逐字母"),
            (3, "← 逐字母"),
            (2, "← 逐字母"),
            (1, "← 移到英文片段開頭"),
            (0, "← 移到注音字"),
        ] {
            let left = s.press(Key::new(KeyCode::ArrowLeft, None, false));
            assert_eq!(left.cursor_rune, want, "{label}");
            assert_eq!(left.preedit, "我hello", "移動游標不改內容");
        }
        for (want, label) in [(1, "→ 回到英文片段開頭"), (2, "→ 逐字母")] {
            let right = s.press(Key::new(KeyCode::ArrowRight, None, false));
            assert_eq!(right.cursor_rune, want, "{label}");
        }
        for _ in 0..4 {
            s.press(Key::new(KeyCode::ArrowRight, None, false));
        }
        assert_eq!(s.snapshot().cursor_rune, 6, "→ 回到整段結尾");
    }

    /// 游標停在英文片段前時，Delete 只刪游標後那一個 rune。
    #[test]
    fn test_mixed_delete_forward_removes_segment_after_cursor() {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("我", "ㄨㄛˇ", 0, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        // 同 `test_mixed_backspace_deletes_one_english_rune`：詞表要明確給。
        config.english = Some(std::sync::Arc::new(test_english(&["hello", "hell"])));
        let mut s = Session::new(config);
        mixed_type(&mut s, "ji3hello");
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        assert_eq!(s.snapshot().cursor_rune, 5);

        let snap = s.press(Key::new(KeyCode::Delete, None, false));
        assert_eq!(snap.preedit, "我hell", "Delete 刪掉游標後的 o");
        assert_eq!(snap.cursor_rune, 5);
    }

    /// 對照 `language_learning.go`：混打送出時把注音片段記成中文、
    /// 照字面的英數片段記成英文。
    #[test]
    fn test_mixed_commit_records_language_selection() {
        use crate::personal::LanguageId;

        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("我", "ㄨㄛˇ", 0, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        let mut s = Session::new(config);
        for ch in "ji3".chars() {
            s.press(Key::char(ch, false));
        }
        s.press(Key::new(KeyCode::Enter, None, false));
        let text = s.commit();
        assert_eq!(text, "我");
        assert_eq!(s.personal().language_surface_count(LanguageId::Zh, "我"), 1);

        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        for ch in "hello".chars() {
            s.press(Key::char(ch, false));
        }
        s.press(Key::new(KeyCode::Space, None, false));
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "hello ");
        assert_eq!(
            s.personal().language_surface_count(LanguageId::En, "hello"),
            1
        );
    }

    /// 拉丁切分器開啟時，`rishireej/ savul3` 送出 `りしれ供さ小`。
    #[test]
    fn test_mixed_latin_split_commit() {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("供", "ㄍㄨㄥ", 0, 0));
        lex.push(LexEntry::new("小", "ㄒㄧㄠˇ", 0, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        let mut s = Session::new(config);
        for ch in "rishireej/".chars() {
            s.press(Key::char(ch, false));
        }
        s.press(Key::new(KeyCode::Space, None, false));
        for ch in "savul3".chars() {
            s.press(Key::char(ch, false));
        }
        assert_eq!(s.snapshot().preedit, "りしれ供さ小");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "りしれ供さ小");
    }

    /// 未完成的注音不能先轉成字；聲調或空白一聲才轉。
    ///
    /// 真實使用者的回報：`j`、`0` 停在 `ㄨㄢ`，空白補一聲後 preedit 與
    /// commit 都要是「彎」。空白不可以變成字面空格，也不可以只開候選窗。
    /// 詞典成本高於未知詞成本時仍然要選詞典的字，不能退回原始注音。
    #[test]
    fn test_mixed_untoned_zhuyin_converts_only_after_tone() {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("彎", "ㄨㄢ", 100_000, 0));
        lex.push(LexEntry::new("灣", "ㄨㄢ", 100_001, 0));
        lex.push(LexEntry::new("台", "ㄊㄞˊ", 0, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        let mut s = Session::new(config);

        mixed_type(&mut s, "j0");
        assert_eq!(s.snapshot().preedit, "ㄨㄢ", "沒有聲調鍵前只能顯示原始注音");
        assert!(!s.snapshot().preedit.contains('彎'));

        let snap = s.press(Key::new(KeyCode::Space, None, false));
        assert_eq!(snap.preedit, "彎", "空白是一聲，要轉成字");
        assert!(!s.candidate_window, "未完成注音補完時不開候選窗");
        assert_eq!(s.commit(), "彎", "commit 也要是轉換後的字");

        // 有聲調鍵的既有行為不變：`w96` 是 ㄊㄞˊ。
        let mut config = SessionConfig::new(Mode::Mixed);
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("台", "ㄊㄞˊ", 0, 0));
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        let mut s = Session::new(config);
        mixed_type(&mut s, "w96");
        assert_eq!(s.snapshot().preedit, "台");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "台");
    }

    /// 有競爭者的詞典：多個 ㄍㄨㄥ 詞、`りしれえ` 這類也合法的日文前綴。
    fn competitive_lexicon() -> InMemoryLexicon {
        let mut lex = InMemoryLexicon::new();
        for (surface, reading, cost) in [
            ("供", "ㄍㄨㄥ", 0),
            ("公", "ㄍㄨㄥ", 1),
            ("工", "ㄍㄨㄥ", 2),
            ("功", "ㄍㄨㄥ", 3),
            ("小", "ㄒㄧㄠˇ", 0),
            ("曉", "ㄒㄧㄠˇ", 1),
            ("翁", "ㄨㄥ", 0),
        ] {
            lex.push(LexEntry::new(surface, reading, cost, 0));
        }
        lex
    }

    /// 日文解碼器：真實機器一定載入；會讓 `rishire` 先走日文推斷，
    /// 再從 `rishiree` 退回混合模式，增量切分才走得到 bug。
    fn test_ja_decoder() -> std::sync::Arc<crate::ja::decode::JaDecoder> {
        let entry = crate::ja::lexicon::JaEntry {
            surface: "今日".into(),
            reading: "きょう".into(),
            pos: "名詞,普通名詞,一般,*".into(),
            conj_type: "*".into(),
            conj_form: "*".into(),
            cost: 0,
            split: crate::ja::lexicon::Split::C,
        };
        std::sync::Arc::new(crate::ja::decode::JaDecoder::new(std::sync::Arc::new(
            TestJaSource(vec![entry]),
        )))
    }

    #[test]
    fn test_mixed_latin_split_commit_with_competitors() {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(competitive_lexicon()));
        config.ja = Some(test_ja_decoder());
        let mut s = Session::new(config);
        for ch in "rishireej/".chars() {
            s.press(Key::char(ch, false));
        }
        assert_eq!(
            s.snapshot().preedit,
            "りしれㄍㄨㄥ",
            "`rishiree` 不能整段留在日文：e 要還給 ej/；沒有聲調鍵的 ㄍㄨㄥ 不提早轉字"
        );
        s.press(Key::new(KeyCode::Space, None, false));
        assert_eq!(s.snapshot().preedit, "りしれ供", "空白是一聲，不是分隔字面");
        let after_space = s.snapshot().candidates;
        assert!(
            after_space
                .iter()
                .any(|candidate| candidate.surface == "供"),
            "空白後ㄍㄨㄥ要有詞典候選：{:?}",
            after_space
                .iter()
                .map(|candidate| candidate.surface.clone())
                .collect::<Vec<_>>()
        );
        for ch in "savul3".chars() {
            s.press(Key::char(ch, false));
        }
        assert_eq!(s.snapshot().preedit, "りしれ供さ小");
        let candidates: Vec<String> = s
            .snapshot()
            .candidates
            .iter()
            .map(|candidate| candidate.surface.clone())
            .collect();
        assert!(candidates.iter().any(|text| text == "小"), "{candidates:?}");
        assert!(
            candidates.iter().any(|text| text == "曉"),
            "同音競爭者也要在候選裡：{candidates:?}"
        );
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "りしれ供さ小");
    }

    /// 第二例：`rishireej/ sasmall` 的逐鍵切分要與批次規劃一致。
    #[test]
    fn test_mixed_latin_split_sasmall_matches_batch() {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(competitive_lexicon()));
        config.ja = Some(test_ja_decoder());
        let mut s = Session::new(config);
        mixed_type(&mut s, "rishireej/ sasmall");
        let snap = s.snapshot();
        assert_eq!(snap.preedit, "りしれ供さsmall");
        let got: Vec<(Lang, String)> = s
            .segments()
            .iter()
            .map(|segment| {
                (
                    segment.mode,
                    snap.preedit[segment.start..segment.end].to_string(),
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                (Lang::Ja, "りしれ".to_string()),
                (Lang::Zh, "供".to_string()),
                (Lang::Ja, "さ".to_string()),
                (Lang::En, "small".to_string()),
            ],
            "批次規劃是 rishire｜ej/ ｜sa｜small"
        );
    }

    /// 混打路徑的未完成注音不能提早轉字。
    ///
    /// 真實使用者的回報：`saej/` 應該停在 `さㄍㄨㄥ`，不是 `さ供`。尾巴與
    /// 中間的注音音節都一樣，只有聲調鍵或空白一聲才轉成字。
    #[test]
    fn test_mixed_unfinished_zhuyin_stays_bopomofo() {
        fn session() -> Session {
            let mut lex = InMemoryLexicon::new();
            lex.push(LexEntry::new("家", "ㄍㄨ", 0, 0));
            lex.push(LexEntry::new("供", "ㄍㄨㄥ", 0, 0));
            let mut config = SessionConfig::new(Mode::Mixed);
            config.zh_lexicon = Some(std::sync::Arc::new(lex));
            Session::new(config)
        }

        let mut s = session();
        mixed_type(&mut s, "saej");
        assert_eq!(
            s.snapshot().preedit,
            "さㄍㄨ",
            "沒有聲調鍵的 ㄍㄨ 要留在注音"
        );

        let mut s = session();
        mixed_type(&mut s, "saej/");
        assert_eq!(
            s.snapshot().preedit,
            "さㄍㄨㄥ",
            "尾巴的 ㄍㄨㄥ 還沒完成，不能變成供"
        );
        assert_ne!(s.snapshot().preedit, "さ供");
        assert_eq!(s.commit(), "さㄍㄨㄥ", "空白前送出也不能提早轉字");

        let mut s = session();
        mixed_type(&mut s, "saej/");
        s.press(Key::new(KeyCode::Space, None, false));
        assert_eq!(s.snapshot().preedit, "さ供", "空白當一聲後才轉成詞典的字");
    }

    /// 真實引擎會載入日文解碼器：`saej` 可能停在 `さえj`，一樣不能先變漢字。
    ///
    /// 不論 `j` 之後停在原始羅馬字或混打重算的 `さㄍㄨ`，重點是 `/` 之後仍
    /// 是原始注音，只有空白才轉成「供」。
    #[test]
    fn test_mixed_unfinished_zhuyin_with_ja_decoder() {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("家", "ㄍㄨ", 0, 0));
        lex.push(LexEntry::new("供", "ㄍㄨㄥ", 0, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        config.ja = Some(test_ja_decoder());
        let mut s = Session::new(config);

        mixed_type(&mut s, "saej");
        let preedit = s.snapshot().preedit;
        assert!(
            preedit == "さえj" || preedit == "さㄍㄨ",
            "j 之後只能停在原始按鍵或注音：{preedit:?}"
        );
        assert!(
            !preedit.contains('家') && !preedit.contains('供'),
            "還沒按聲調或空白就變成漢字：{preedit:?}"
        );

        mixed_type(&mut s, "/");
        assert_eq!(
            s.snapshot().preedit,
            "さㄍㄨㄥ",
            "/ 只是韻母鍵，不能提早轉成供"
        );

        mixed_type(&mut s, " ");
        assert_eq!(s.snapshot().preedit, "さ供", "空白一聲才轉字");
    }

    /// 中間與尾巴的未完成注音都不轉字，已完成的前段仍照常轉換。
    #[test]
    fn test_mixed_unfinished_zhuyin_in_middle_stays_bopomofo() {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("台", "ㄊㄞˊ", 0, 0));
        lex.push(LexEntry::new("彎", "ㄨㄢ", 0, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        let mut s = Session::new(config);

        mixed_type(&mut s, "w96j0");
        assert_eq!(s.snapshot().preedit, "台ㄨㄢ", "完成的前段照常轉字");

        let mut s = Session::new({
            let mut lex = InMemoryLexicon::new();
            lex.push(LexEntry::new("台", "ㄊㄞˊ", 0, 0));
            lex.push(LexEntry::new("彎", "ㄨㄢ", 0, 0));
            let mut config = SessionConfig::new(Mode::Mixed);
            config.zh_lexicon = Some(std::sync::Arc::new(lex));
            config
        });
        mixed_type(&mut s, "j0w96");
        assert_eq!(
            s.snapshot().preedit,
            "ㄨㄢ台",
            "中間的 ㄨㄢ 沒有聲調，也不能先轉成彎"
        );
    }

    /// 對照 `openMixedCandidates`：原按鍵之外列注音本身與結尾聲調的注音。
    #[test]
    fn test_mixed_reading_candidates() {
        let lex = InMemoryLexicon::new();
        let co = typed("co");
        assert_eq!(co.reading_candidate("co", &lex).as_deref(), Some("ㄏㄟ"));
        let co6 = typed("co6");
        assert_eq!(co6.reading_candidate("co6", &lex).as_deref(), Some("ㄏㄟˊ"));
        let u2 = typed("u2");
        assert_eq!(
            u2.reading_candidate("u2", &lex),
            Some(compose_keys("u2").unwrap().string())
        );
        let hello = typed("hello");
        assert_eq!(hello.reading_candidate("hello", &lex), None);
    }

    /// 補字建議只做前綴補完；拼字修正延到 Tab 開窗。
    /// 詞表查詢有長度上限，但輸入本身不能因為上限丟掉按鍵。
    #[test]
    fn test_english_completion_limits() {
        assert_eq!(typed("hel").suggestion().as_deref(), Some("hello"));
        assert_eq!(typed("hellp").suggestion(), None, "拼字修正不在按鍵路徑算");
        assert_eq!(typed("hello").suggestion(), None);
        let long = "a".repeat(crate::mixed::MAX_WORD_BYTES + 8);
        let input = typed(&long);
        assert_eq!(
            input.pending().len(),
            long.len(),
            "超過詞表上限的按鍵仍要留在輸入裡"
        );
        assert_eq!(input.suggestion(), None, "超長 run 不做詞表補完");
    }

    /// 對照 `finishMixedTone` 接空白：照字面留下的按鍵補空白，顯示成注音的
    /// 單一按鍵保留注音，空白當一聲吃掉。
    #[test]
    fn test_mixed_space_keeps_literal_or_phonetic() {
        let lex = InMemoryLexicon::new();
        for (keys, want) in [
            ("5pm ", "5pm "),
            ("2026 ", "2026 "),
            ("3.5 ", "3.5 "),
            ("c ", "ㄏ"),
            ("hello ", "hello "),
        ] {
            let mut input = typed(keys.trim_end());
            input.space(&lex);
            assert_eq!(input.display(&lex), want, "space({keys:?})");
        }
    }

    /// 對照 `mixedText` 的一聲保護：`up` 同時是英文詞前綴與 ㄧㄣ 時，
    /// 有中文讀音就顯示注音。
    #[test]
    fn test_mixed_text_prefers_reachable_first_tone() {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("因", "ㄧㄣ", 0, 0));
        assert_eq!(typed("up").display_pending(&lex), "ㄧㄣ");
    }

    /// 三個音節的測試詞典：台灣人，另收同音的仁當第二個候選。
    fn taiwan_ren_lexicon() -> InMemoryLexicon {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("台", "ㄊㄞˊ", 0, 0));
        lex.push(LexEntry::new("灣", "ㄨㄢˊ", 0, 0));
        lex.push(LexEntry::new("人", "ㄖㄣˊ", 0, 0));
        lex.push(LexEntry::new("仁", "ㄖㄣˊ", 1, 0));
        lex
    }

    fn taiwan_ren_session(lex: InMemoryLexicon) -> Session {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        Session::new(config)
    }

    /// 游標在結尾按 ↓ 只列最後一個音節的候選，不再列整串詞候選。
    #[test]
    fn mixed_down_lists_only_the_last_syllable() {
        let mut s = taiwan_ren_session(taiwan_ren_lexicon());
        mixed_type(&mut s, "w96j06bp6");
        assert_eq!(s.snapshot().preedit, "台灣人");

        s.press(Key::new(KeyCode::Down, None, false));
        let snap = s.snapshot();
        assert!(s.candidate_window, "↓ 開候選窗");
        assert!(!snap.candidates.is_empty(), "最後一個音節要有候選");
        for candidate in &snap.candidates {
            assert_ne!(candidate.surface, "台灣人", "不再列整串詞候選");
            assert_ne!(candidate.surface, "臺灣人", "不再列整串詞候選");
            assert!(
                !candidate.surface.contains('台') && !candidate.surface.contains('灣'),
                "候選不能包含前面音節的字：{}",
                candidate.surface
            );
            assert_eq!(candidate.reading, "ㄖㄣˊ", "候選讀音是最後一個音節");
        }
        assert!(
            snap.candidates
                .iter()
                .any(|candidate| candidate.surface == "仁"),
            "要有最後一個音節的同音候選"
        );
    }

    /// 選字只換游標所在的那一個音節，前面已組好的字原樣保留。
    #[test]
    fn mixed_select_replaces_only_the_last_syllable() {
        let mut s = taiwan_ren_session(taiwan_ren_lexicon());
        mixed_type(&mut s, "w96j06bp6");
        assert_eq!(s.snapshot().preedit, "台灣人");

        s.press(Key::new(KeyCode::Down, None, false));
        let index = s
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == "仁")
            .expect("要有仁候選");
        assert!(index < PAGE_SIZE, "測試候選要在第一頁");
        let digit = char::from(b'1' + index as u8);
        s.press(Key::char(digit, false));
        let snap = s.snapshot();
        assert_eq!(snap.preedit, "台灣仁", "只換最後一個字");

        // 選字後游標在結尾：字面接在後面，Backspace 再刪掉它。停在開頭
        // 會得到 A台灣仁，刪除也會落到別的欄位。
        let snap = s.literal("A");
        assert_eq!(snap.preedit, "台灣仁A", "選字後游標在結尾");
        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "台灣仁", "Backspace 刪掉尾端字面");

        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "台灣仁");
    }

    /// 游標停在字元邊界時，候選取游標右側那一個字元。
    #[test]
    fn mixed_down_targets_rune_right_of_cursor() {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("我", "ㄨㄛˇ", 0, 0));
        lex.push(LexEntry::new("台", "ㄊㄞˊ", 0, 0));
        lex.push(LexEntry::new("颱", "ㄊㄞˊ", 1, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        let mut s = Session::new(config);
        mixed_type(&mut s, "ji3w96");
        assert_eq!(s.snapshot().preedit, "我台");

        // ← 停在「台」前面，候選要針對右側的台。
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        s.press(Key::new(KeyCode::Down, None, false));
        let snap = s.snapshot();
        assert!(!snap.candidates.is_empty(), "右側注音字要有候選");
        for candidate in &snap.candidates {
            assert_eq!(candidate.reading, "ㄊㄞˊ", "只取右側那一個字元的讀音");
        }

        let index = s
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == "颱")
            .expect("要有颱候選");
        assert!(index < PAGE_SIZE, "測試候選要在第一頁");
        let digit = char::from(b'1' + index as u8);
        s.press(Key::char(digit, false));
        let snap = s.snapshot();
        assert_eq!(snap.preedit, "我颱", "只換游標右側的字");
    }

    /// 統一管線的一致性：把注音讀音拆回大千按鍵流，逐鍵走 session 的增量
    /// 路徑，結果必須與 `Router::convert` 相同。
    #[test]
    fn test_incremental_matches_router() {
        use crate::score::ScoreContext;
        use crate::zh::keyboard::Keyboard;
        use crate::zh::syllable::Syllable;

        let mut lex = InMemoryLexicon::new();
        let readings = [
            "ㄓㄜˋ",
            "ㄉㄡ",
            "ㄕˋ",
            "ㄙㄢ",
            "ㄒㄧㄠˇ",
            "ㄅㄟ",
            "ㄘㄜ",
            "ㄨㄛˇ",
            "ㄇㄚ",
            "ㄌㄜ",
            "ㄒㄧ",
            "ㄨ",
            "ㄏㄠˇ",
            "ㄐㄧㄝˋ",
            "ㄅㄨˋ",
            "ㄊㄧㄢ",
        ];
        let mut keys = Vec::new();
        for reading in readings {
            let syllable = Syllable::from_raw(reading);
            keys.push(
                Keyboard::standard()
                    .keys(&syllable)
                    .unwrap_or_else(|_| panic!("{reading:?} 無法拆回按鍵")),
            );
            // 詞典收同一個讀音，讓注音轉換有真實輸出。
            lex.push(LexEntry::new("字", reading, 0, 0));
        }
        let ctx = ScoreContext::default();
        let router = Router::new().with_zh(&lex, &ctx);
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex.clone()));

        let mut inputs = Vec::new();
        for left in &keys {
            for right in &keys {
                inputs.push(format!("{left}{right}"));
            }
        }
        // 空白現在是字面空格；含空白的組合仍要與 Router 逐段一致。
        //
        // 例外：`Router::visible_plans` 仍會吃掉「兩個注音切分片段之間」的獨立
        // 空白（舊的空白＝音節分隔規則），`ji3 ji3` 在 router 是 `我我`、在
        // session 是 `我 我`。這組不可能逐段一致，改在空白兩側用英文字面，
        // 並由 `test_space_between_zh_syllables_is_literal` 單獨鎖住 session
        // 保留字面空白的行為。
        for input in [
            "hello world",
            "hello  world",
            "watashi desu",
            "abc def",
            "ABC DEF",
            "hello, world",
        ] {
            inputs.push(input.to_string());
        }
        // 全角與尾端標點。
        for suffix in [".", "ＡＢＣ", ",", "/"] {
            for left in &keys {
                inputs.push(format!("{left}{suffix}"));
            }
        }

        let mut checked = 0usize;
        for input in &inputs {
            let mut session = Session::new(config.clone());
            for ch in input.chars() {
                let key = if ch == ' ' {
                    Key::new(KeyCode::Space, None, false)
                } else {
                    Key::char(ch, false)
                };
                session.press(key);
            }
            let got_surface = session.snapshot().preedit;
            let want = router.convert(input).expect("轉換");
            assert_eq!(got_surface, want.surface, "{input:?} 字面");

            let got: Vec<(Lang, String)> = session
                .segments()
                .iter()
                .map(|seg| (seg.mode, got_surface[seg.start..seg.end].to_string()))
                .collect();
            let want_segments: Vec<(Lang, String)> = want
                .segments
                .iter()
                .map(|seg| (seg.mode, seg.surface.clone()))
                .collect();
            assert_eq!(got, want_segments, "{input:?} 片段");
            checked += 1;
        }
        // 這個測試的詞典把每個讀音都收成「字」；`w96` 的 ㄊㄞˊ 不在詞典裡，
        // 所以字面是原始注音。真正的「我」／「台」由 `pending_session` 測試鎖住。
        for (input, want) in [
            ("ji3 hello", "字 hello"),
            ("w96 hello", "ㄊㄞˊ hello"),
            ("ji3 hello world", "字 hello world"),
        ] {
            let mut session = Session::new(config.clone());
            for ch in input.chars() {
                let key = if ch == ' ' {
                    Key::new(KeyCode::Space, None, false)
                } else {
                    Key::char(ch, false)
                };
                session.press(key);
            }
            assert_eq!(session.snapshot().preedit, want, "{input:?} 字面");
            assert_eq!(
                router.convert(input).expect("轉換").surface,
                want,
                "{input:?} Router"
            );
        }
        assert!(checked >= 200, "property test 只跑了 {checked} 筆");
    }

    /// 沒有 Shift 的大寫接在已完成注音後：session 是增量，保留已轉換的
    /// 「字」再把大寫接成字面；Router 是批次，整段無空白英數（`5k4ABC`）
    /// 仍判成字面。這裡逐個 left 鎖住增量結果與 segments，再用 `ji3ABC`
    /// 單獨鎖住與 Router 的差異。
    #[test]
    fn test_incremental_uppercase_differs_from_batch_router() {
        use crate::score::ScoreContext;
        use crate::zh::keyboard::Keyboard;
        use crate::zh::syllable::Syllable;

        let mut lex = InMemoryLexicon::new();
        let readings = [
            "ㄓㄜˋ",
            "ㄉㄡ",
            "ㄕˋ",
            "ㄙㄢ",
            "ㄒㄧㄠˇ",
            "ㄅㄟ",
            "ㄘㄜ",
            "ㄨㄛˇ",
            "ㄇㄚ",
            "ㄌㄜ",
            "ㄒㄧ",
            "ㄨ",
            "ㄏㄠˇ",
            "ㄐㄧㄝˋ",
            "ㄅㄨˋ",
            "ㄊㄧㄢ",
        ];
        let mut keys = Vec::new();
        for reading in readings {
            let syllable = Syllable::from_raw(reading);
            keys.push(
                Keyboard::standard()
                    .keys(&syllable)
                    .unwrap_or_else(|_| panic!("{reading:?} 無法拆回按鍵")),
            );
            lex.push(LexEntry::new("字", reading, 0, 0));
        }
        let ctx = ScoreContext::default();
        let router = Router::new().with_zh(&lex, &ctx);
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex.clone()));

        for left in &keys {
            let input = format!("{left}ABC");
            let mut session = Session::new(config.clone());
            for ch in input.chars() {
                session.press(Key::char(ch, false));
            }
            let got_surface = session.snapshot().preedit;
            assert_eq!(got_surface, "字ABC", "{input:?} 增量：大寫不重播注音");

            let got: Vec<(Lang, String)> = session
                .segments()
                .iter()
                .map(|seg| (seg.mode, got_surface[seg.start..seg.end].to_string()))
                .collect();
            assert_eq!(
                got,
                vec![(Lang::Zh, "字".to_string()), (Lang::En, "ABC".to_string())],
                "{input:?} 增量片段"
            );
        }

        // 批次 Router 對無法切開的整段英數（`ji3ABC`）會照原樣留下；增量
        // session 已先完成 `ji3`，大寫只能接在「字」後面，兩者刻意不同。
        // 有些 left 的按鍵本身含標點（例如 ㄉㄡ 的 `2.`），Router 會先切成
        // 注音再接字面，結果剛好與增量相同；差異用 `ji3ABC` 單獨鎖住。
        let wo = keys
            .iter()
            .find(|keys| keys.as_str() == "ji3")
            .expect("ㄨㄛˇ 對應 ji3");
        let batch = router.convert(&format!("{wo}ABC")).expect("轉換");
        assert_eq!(batch.surface, format!("{wo}ABC"), "Router 批次整段字面");
        assert_ne!(batch.surface, "字ABC", "Router 不會保留已轉換的注音");
    }

    fn cursor_lexicon() -> InMemoryLexicon {
        let mut lex = InMemoryLexicon::new();
        for (surface, reading, cost) in [
            ("我", "ㄨㄛˇ", 0),
            ("窩", "ㄨㄛˇ", 8),
            ("台", "ㄊㄞˊ", 0),
            ("灣", "ㄨㄢˊ", 0),
            ("人", "ㄖㄣˊ", 0),
        ] {
            lex.push(LexEntry::new(surface, reading, cost, 0));
        }
        lex
    }

    fn cursor_session() -> Session {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(cursor_lexicon()));
        Session::new(config)
    }

    /// 真實機器會載入日文解碼器；游標移動時不能讓待定注音被判成日文。
    fn pending_session() -> Session {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(cursor_lexicon()));
        config.ja = Some(test_ja_decoder());
        Session::new(config)
    }

    #[test]
    fn test_pending_syllable_stays_zhuyin_on_cursor_move() {
        let mut s = pending_session();
        mixed_type(&mut s, "ji");
        assert_eq!(s.snapshot().preedit, "ㄨㄛ");
        let snap = s.press(Key::new(KeyCode::ArrowLeft, None, false));
        assert_eq!(snap.preedit, "ㄨㄛ", "游標進到待定音節不能退成原始按鍵");
        assert_eq!(snap.cursor_rune, 1, "游標停在 pending 的兩個 unit 之間");
        assert!(
            snap.segments.iter().all(|segment| segment.mode != Lang::Ja),
            "游標移動不能生出日文片段：{:?}",
            snap.segments
        );
    }

    #[test]
    fn test_pending_syllable_stays_zhuyin_for_su_on_cursor_move() {
        let mut s = pending_session();
        mixed_type(&mut s, "su");
        assert_eq!(s.snapshot().preedit, "ㄋㄧ");
        let snap = s.press(Key::new(KeyCode::ArrowLeft, None, false));
        assert_eq!(snap.preedit, "ㄋㄧ", "`su` 仍是注音，不退成原始按鍵");
        assert_eq!(snap.cursor_rune, 1, "游標停在 pending 的兩個 unit 之間");
        assert!(
            snap.segments.iter().all(|segment| segment.mode != Lang::Ja),
            "`su` 不能變成す：{:?}",
            snap.segments
        );
    }

    #[test]
    fn test_pending_tail_stays_after_completed_syllable_on_cursor_move() {
        let mut s = pending_session();
        mixed_type(&mut s, "w96j");
        assert_eq!(s.snapshot().preedit, "台ㄨ");
        let snap = s.press(Key::new(KeyCode::ArrowLeft, None, false));
        assert_eq!(snap.preedit, "台ㄨ", "已完成的台保留，尾巴仍是注音");
        assert_eq!(snap.cursor_rune, 1, "游標停在待定尾巴的左緣");
    }

    #[test]
    fn test_cursor_move_does_not_create_japanese_reading() {
        for (keys, want) in [("ji", "ㄨㄛ"), ("su", "ㄋㄧ")] {
            let mut s = pending_session();
            mixed_type(&mut s, keys);
            let snap = s.press(Key::new(KeyCode::ArrowLeft, None, false));
            assert_eq!(snap.preedit, want, "{keys}");
            assert!(
                !snap.segments.iter().any(|segment| segment.mode == Lang::Ja),
                "{keys} 移動游標後不該有日文片段：{:?}",
                snap.segments
            );
        }
    }

    #[test]
    fn test_cursor_moves_per_rune_for_zhuyin() {
        let mut s = cursor_session();
        mixed_type(&mut s, "w96j06bp6");
        assert_eq!(s.snapshot().preedit, "台灣人");
        assert_eq!(s.cursor(), 3);
        for want in [2, 1, 0] {
            let left = s.press(Key::new(KeyCode::ArrowLeft, None, false));
            assert_eq!(left.cursor_rune, want);
            assert_eq!(s.cursor(), want);
        }
        for want in [1, 2, 3] {
            let right = s.press(Key::new(KeyCode::ArrowRight, None, false));
            assert_eq!(right.cursor_rune, want);
        }
    }

    #[test]
    fn test_cursor_moves_per_kana_and_letter() {
        let mut s = cursor_session();
        mixed_type(&mut s, "watashiwa");
        assert_eq!(s.snapshot().preedit, "わたしわ");
        assert_eq!(s.snapshot().cursor_rune, 4);
        for want in [3, 2, 1, 0] {
            let left = s.press(Key::new(KeyCode::ArrowLeft, None, false));
            assert_eq!(left.cursor_rune, want);
        }
        let mut s = cursor_session();
        mixed_type(&mut s, "hello");
        assert_eq!(s.snapshot().preedit, "hello");
        for want in [4, 3, 2, 1, 0] {
            let left = s.press(Key::new(KeyCode::ArrowLeft, None, false));
            assert_eq!(left.cursor_rune, want);
        }
    }

    #[test]
    fn test_down_lists_decomposition_for_zh_syllable() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3");
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        let surfaces: Vec<&str> = snap
            .candidates
            .iter()
            .map(|candidate| candidate.surface.as_str())
            .collect();
        for want in ["我", "ㄨㄛˇ", "ji3"] {
            assert!(surfaces.contains(&want), "{want} 不在 {surfaces:?}");
        }
        assert_eq!(snap.highlighted, 0);
        assert_eq!(snap.candidates[0].surface, "我", "詞典候選仍是預設");
    }

    /// 選回原始輸入後，游標在字面尾端；↓ 只對最後一個字元 `3`。
    #[test]
    fn test_select_original_keys_then_targets_last_key() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3");
        s.press(Key::new(KeyCode::Down, None, false));
        let snap = choose_surface(&mut s, "ji3");
        assert_eq!(snap.preedit, "ji3");

        let snap = s.press(Key::new(KeyCode::Down, None, false));
        let surfaces: Vec<&str> = snap
            .candidates
            .iter()
            .map(|candidate| candidate.surface.as_str())
            .collect();
        assert_eq!(snap.candidates[0].surface, "3", "尾端只對 3");
        assert!(surfaces.contains(&"３"), "全形變體仍在 {surfaces:?}");
        for gone in ["我", "窩", "ji3", "じ3"] {
            assert!(!surfaces.contains(&gone), "{gone} 不該出現：{surfaces:?}");
        }
    }

    /// 依字面選候選；找不到時把整份清單印出來，方便修排序。
    fn choose_surface(session: &mut Session, surface: &str) -> Snapshot {
        let surfaces: Vec<String> = session
            .candidates()
            .iter()
            .map(|candidate| candidate.surface.clone())
            .collect();
        let index = session
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == surface)
            .unwrap_or_else(|| panic!("找不到候選 {surface}：{surfaces:?}"));
        session.choose_candidate(index).expect("套用候選")
    }

    fn surfaces(snap: &Snapshot) -> Vec<&str> {
        snap.candidates
            .iter()
            .map(|candidate| candidate.surface.as_str())
            .collect()
    }

    /// 注音候選第一項永遠是目前組字區顯示的值。
    #[test]
    fn test_first_candidate_is_current_display() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3");
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(snap.preedit, "我");
        assert_eq!(snap.candidates[0].surface, snap.preedit, "第一項是目前值");
    }

    /// 第二項是原始輸入，誤判成其他語言時可以直接選回來。
    #[test]
    fn test_second_candidate_is_raw_input() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3");
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(snap.candidates[1].surface, "ji3", "第二項是原始輸入");
    }

    /// 第三項起才是詞典／學習／rerank 的推薦排序。
    #[test]
    fn test_third_onward_is_ranked() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3");
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(snap.candidates[2].surface, "窩", "第三項起是推薦排序");
    }

    /// 選回原始輸入後，↓ 只對字面最後一個字元，不再重算整個字面。
    #[test]
    fn test_down_after_choosing_raw_input_targets_last_key() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3");
        s.press(Key::new(KeyCode::Down, None, false));
        let snap = choose_surface(&mut s, "ji3");
        assert_eq!(snap.preedit, "ji3");

        let snap = s.press(Key::new(KeyCode::Down, None, false));
        let list = surfaces(&snap);
        assert_eq!(snap.candidates[0].surface, "3", "目前值是最後一個字元");
        assert!(list.contains(&"３"), "全形變體仍在 {list:?}");
        for gone in ["我", "窩", "ㄨㄛˇ", "ji3"] {
            assert!(!list.contains(&gone), "{gone} 不該出現：{list:?}");
        }
    }

    /// 選回原始輸入後，候選套用仍是先換字、再送出。
    #[test]
    fn test_enter_after_choosing_raw_input_is_two_stage() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3");
        s.press(Key::new(KeyCode::Down, None, false));
        choose_surface(&mut s, "ji3");

        let snap = s.press(Key::new(KeyCode::Down, None, false));
        assert!(snap.navigating, "選原始輸入後仍可開候選");
        let index = s
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == "３")
            .expect("全形３候選");
        s.select(index);
        let applied = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(applied.preedit, "ji３", "第一次 Enter 只套用，不送出");
        assert!(!applied.navigating, "套用後關窗");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "ji３", "第二次 Enter 才送出");
    }

    /// 選了聲調鍵字面後，只保留那一個字元的候選。
    #[test]
    fn test_choosing_tone_literal_keeps_only_that_key() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3");
        s.press(Key::new(KeyCode::Down, None, false));
        choose_surface(&mut s, "ㄨㄛˇ");
        s.press(Key::new(KeyCode::Down, None, false));
        let snap = choose_surface(&mut s, "3");
        assert_eq!(snap.preedit, "ㄨㄛ3", "只把聲調符號拆成按鍵");

        let snap = s.press(Key::new(KeyCode::Down, None, false));
        let list = surfaces(&snap);
        assert_eq!(snap.candidates[0].surface, "3", "目前值是聲調鍵");
        assert!(list.contains(&"３"), "全形變體仍在 {list:?}");
        for gone in ["我", "窩", "ㄨㄛˇ", "ji3"] {
            assert!(!list.contains(&gone), "{gone} 不該出現：{list:?}");
        }

        let index = s
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == "３")
            .expect("全形３候選");
        s.select(index);
        let applied = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(applied.preedit, "ㄨㄛ３", "第一次 Enter 只套用");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "ㄨㄛ３", "第二次 Enter 才送出");
    }

    /// 注音符號字面：↓ 只取游標右側那一個符號，往右只組合相鄰符號。
    #[test]
    fn test_down_inside_raw_zhuyin_targets_right_symbol() {
        // 沒有詞典時純注音字面不會被轉成漢字，才能測每個符號的目標。
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        let lexicon = s.lexicon.clone();
        s.ascii.replay("ㄨㄛˇ", &lexicon);
        s.rebuild();
        assert_eq!(s.preedit(), "ㄨㄛˇ");

        // ㄨ|ㄛˇ：目標是 ㄛ，候選往右涵蓋 ˇ。
        s.set_mixed_rune(1);
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(snap.candidates[0].surface, "ㄛˇ", "目標 ㄛ 加右邊的 ˇ");
        assert!(
            !surfaces(&snap).contains(&"ㄨㄛˇ"),
            "不能再列整個音節：{:?}",
            surfaces(&snap)
        );

        // ㄨㄛ|ˇ：目標只有 ˇ，可以拆成按鍵 3。
        s.press(Key::new(KeyCode::Escape, None, false));
        s.set_mixed_rune(2);
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(snap.candidates[0].surface, "ˇ", "尾端目標是 ˇ");
        assert!(surfaces(&snap).contains(&"3"), "聲調鍵 3 要能選回");
        assert!(
            !surfaces(&snap).contains(&"ㄨㄛˇ"),
            "不能再列整個音節：{:?}",
            surfaces(&snap)
        );
    }

    /// 選了原始輸入後，游標在字面尾端，↓ 只對最後一個字元。
    #[test]
    fn test_down_at_literal_tail_targets_last_key() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3");
        s.press(Key::new(KeyCode::Down, None, false));
        let chosen = choose_surface(&mut s, "ji3");
        assert_eq!(chosen.preedit, "ji3");

        let snap = s.press(Key::new(KeyCode::Down, None, false));
        let list = surfaces(&snap);
        assert_eq!(snap.candidates[0].surface, "3", "目前值是最後一個字元");
        assert!(list.contains(&"３"), "全形變體仍在 {list:?}");
        assert!(!list.contains(&"我"), "推薦候選不該出現：{list:?}");
    }

    /// 把聲調符號拆成按鍵字面後，Backspace 只刪那一個字元。
    #[test]
    fn test_backspace_after_choosing_tone_literal_deletes_tone() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3");
        s.press(Key::new(KeyCode::Down, None, false));
        choose_surface(&mut s, "ㄨㄛˇ");
        s.press(Key::new(KeyCode::Down, None, false));
        let snap = choose_surface(&mut s, "3");
        assert_eq!(snap.preedit, "ㄨㄛ3");

        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "ㄨㄛ", "尾端 Backspace 刪掉聲調字元");
    }

    /// 選原始按鍵後，Backspace 也是一鍵一鍵刪，不會整段消失。
    #[test]
    fn test_backspace_after_choosing_raw_input_deletes_last_key() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3");
        s.press(Key::new(KeyCode::Down, None, false));
        let snap = choose_surface(&mut s, "ji3");
        assert_eq!(snap.preedit, "ji3");

        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "ji", "刪掉聲調鍵後保留剩下的字面");

        // 剩下的字面尾端是 `i`；重開候選只對這一個字元。
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        let list = surfaces(&snap);
        assert_eq!(snap.candidates[0].surface, "i", "尾端目標是 i");
        assert!(list.contains(&"ｉ"), "全形變體仍在 {list:?}");
        assert!(!list.contains(&"ㄨㄛ"), "不該回到整個音節：{list:?}");
    }

    /// 候選讀音一律由 unit.keys 還原，不是 unit 的顯示讀音。
    ///
    /// 畫面是 `ワタ` 時 unit reading 即使被帶成 `タ`，keys `ta` 仍要查
    /// `た` 的候選；平假名不能因為顯示字形而消失。
    #[test]
    fn test_ja_decoder_reading_comes_from_keys_not_display() {
        let target = MixedTarget {
            typed: (0, 2),
            raw: "ta".into(),
            raw_toneless: "ta".into(),
            tone_key: None,
            rune_start: 0,
            rune_len: 1,
            syllable: None,
            reading: Some("タ".into()),
            ja: true,
            zhuyin: false,
        };
        assert_eq!(
            Session::ja_decoder_reading(&target).as_deref(),
            Some("た"),
            "候選讀音要由 keys 的 ta 還原成 た"
        );

        // 小書きかなは keys 還原後字形不同，保留 unit 讀音。
        let small = MixedTarget {
            reading: Some("ょ".into()),
            raw: "yo".into(),
            raw_toneless: "yo".into(),
            ..target
        };
        assert_eq!(
            Session::ja_decoder_reading(&small).as_deref(),
            Some("ょ"),
            "小書きかな要用 unit 讀音修正"
        );
    }

    /// `わたし|`：↓ 只對最後一個かな，不列整串。
    #[test]
    fn test_down_targets_last_kana_only() {
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        mixed_type(&mut s, "watashi");
        assert_eq!(s.snapshot().preedit, "わたし");
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(snap.candidates[0].surface, "し", "目標是最後一個かな");
        assert_eq!(snap.candidates[1].surface, "shi", "第二項是該かな的按鍵");
        assert!(
            !surfaces(&snap).contains(&"watashi"),
            "不能列整串：{:?}",
            surfaces(&snap)
        );
    }

    /// 同一個 unit keys 放在日文 lane 與混打 lane，候選要完全相同。
    ///
    /// 候選來源只讀 target 的 keys；lane 名稱不能用來決定要不要列整段、
    /// 或去讀文節候選。
    #[test]
    fn test_unit_keys_produce_same_candidates_in_every_lane() {
        use std::sync::Arc;

        let entry = |surface: &'static str,
                     reading: &'static str|
         -> crate::ja::lexicon::JaEntry<'static> {
            crate::ja::lexicon::JaEntry {
                surface: surface.into(),
                reading: reading.into(),
                pos: "名詞,普通名詞,一般,*".into(),
                conj_type: "*".into(),
                conj_form: "*".into(),
                cost: 0,
                split: crate::ja::lexicon::Split::C,
            }
        };
        let decoder = crate::ja::decode::JaDecoder::new(Arc::new(TestJaSource(vec![
            entry("私", "わたし"),
            entry("氏", "し"),
            entry("市", "し"),
        ])));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(decoder));
        let mut s = Session::new(config);

        mixed_type(&mut s, "watashi");
        s.ja_live_idle();
        assert_eq!(s.preedit(), "私");
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        let kana = snap
            .candidates
            .iter()
            .position(|candidate| candidate.surface == "わたし")
            .expect("候選要有 わたし");
        s.choose_candidate(kana).expect("選 わたし");
        // 選字後游標在整段結尾；往左一格回到 し 前面。
        s.press(Key::new(KeyCode::ArrowLeft, None, false));

        let snap = s.press(Key::new(KeyCode::Down, None, false));
        let ja: Vec<String> = snap
            .candidates
            .iter()
            .map(|candidate| candidate.surface.clone())
            .collect();
        assert_eq!(ja.first().map(String::as_str), Some("し"));
        s.press(Key::new(KeyCode::Escape, None, false));

        // 同樣的顯示字元與 spans，換成混打 lane 的狀態。
        let units = s.units().to_vec();
        let spans = s.unit_spans.clone();
        s.ja_run = false;
        s.unit_override = Some(crate::session::units::UnitOverride::Applied((units, spans)));

        let snap = s.press(Key::new(KeyCode::Down, None, false));
        let mixed: Vec<String> = snap
            .candidates
            .iter()
            .map(|candidate| candidate.surface.clone())
            .collect();
        assert_eq!(mixed, ja, "lane 不該改變同一個 unit 的候選");
    }

    /// `わた|し`：游標在かな中間時，↓ 仍只對右側的 `し`。
    #[test]
    fn test_down_targets_kana_right_of_cursor() {
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        mixed_type(&mut s, "watashi");
        s.set_mixed_rune(2);
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(snap.candidates[0].surface, "し", "只對游標右側的かな");
        assert_eq!(snap.candidates[1].surface, "shi");
        assert!(
            !surfaces(&snap).contains(&"わたし"),
            "不能列整串：{:?}",
            surfaces(&snap)
        );
    }

    /// `su|3`：畫面是未轉換注音時，↓ 只對聲調符號，不列整排 ㄋㄧˇ。
    #[test]
    fn test_down_on_completed_zhuyin_targets_tone_symbol() {
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        mixed_type(&mut s, "su3");
        assert_eq!(s.snapshot().preedit, "ㄋㄧˇ");
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(snap.candidates[0].surface, "ˇ", "目標是聲調符號");
        assert!(surfaces(&snap).contains(&"3"), "聲調鍵 3 要能選回");
        assert!(
            !surfaces(&snap).contains(&"ㄋㄧˇ"),
            "不能再列整個音節：{:?}",
            surfaces(&snap)
        );
    }

    /// `kyo` → `きょ`；結尾 Backspace 刪 `ょ`，留下 `き`。
    #[test]
    fn test_backspace_deletes_kana_unit_keeps_prefix() {
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        mixed_type(&mut s, "kyo");
        assert_eq!(s.snapshot().preedit, "きょ");
        let surfaces: Vec<&str> = s.units().iter().map(|unit| unit.surface.as_str()).collect();
        assert_eq!(surfaces, ["きょ"], "拗音是一個 unit");
        let keys: Vec<&str> = s.units().iter().map(|unit| unit.keys.as_str()).collect();
        assert_eq!(keys, ["kyo"], "unit 帶完整拗音按鍵");

        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "", "Backspace 刪掉整個拗音 unit");
    }

    /// 尾端重複的拆解候選只移除最後一項，不做全域去重。
    #[test]
    fn test_trailing_decomposition_duplicate_is_removed() {
        let candidate =
            |surface: &str| Candidate::new(surface, "ㄨㄛˇ", 0, CandidateSource::Literal);
        let mut list = vec![
            candidate("我"),
            candidate("ji3"),
            candidate("窩"),
            candidate("ji3"),
        ];
        let mut choices = vec![None; list.len()];
        trim_duplicate_tail(&mut list, &mut choices);
        let surfaces: Vec<&str> = list.iter().map(|c| c.surface.as_str()).collect();
        assert_eq!(surfaces, ["我", "ji3", "窩"], "尾端重複的拆解要移除");
        assert_eq!(choices.len(), list.len(), "套用動作要跟著候選對齊");

        // 中間的重複不動：這裡只處理尾端那一項。
        let mut list = vec![
            candidate("我"),
            candidate("ji3"),
            candidate("我"),
            candidate("窩"),
        ];
        let mut choices = vec![None; list.len()];
        trim_duplicate_tail(&mut list, &mut choices);
        let surfaces: Vec<&str> = list.iter().map(|c| c.surface.as_str()).collect();
        assert_eq!(surfaces, ["我", "ji3", "我", "窩"], "不做全域去重");

        // 打字中的顯示清單（沒有套用動作）用同一個尾端規則。
        let mut list = vec![
            candidate("我"),
            candidate("ji3"),
            candidate("窩"),
            candidate("ji3"),
        ];
        trim_candidate_tail(&mut list);
        let surfaces: Vec<&str> = list.iter().map(|c| c.surface.as_str()).collect();
        assert_eq!(surfaces, ["我", "ji3", "窩"]);
    }

    /// 多音節時，第二項是游標所在音節的按鍵。
    #[test]
    fn test_raw_input_candidate_for_multi_syllable() {
        let mut s = cursor_session();
        mixed_type(&mut s, "w96j06bp6");
        assert_eq!(s.snapshot().preedit, "台灣人");
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(snap.preedit, "台灣人");
        assert_eq!(snap.candidates[0].surface, "人", "第一項是目前值");
        assert_eq!(snap.candidates[1].surface, "bp6", "第二項是該音節的按鍵");

        let snap = choose_surface(&mut s, "bp6");
        assert_eq!(snap.preedit, "台灣bp6");
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        let list = surfaces(&snap);
        assert_eq!(snap.candidates[0].surface, "6", "尾端只對按鍵 6");
        assert!(list.contains(&"６"), "全形變體仍在 {list:?}");
        assert!(!list.contains(&"人"), "不該回到整個音節：{list:?}");
        assert!(!list.contains(&"ㄖㄣˊ"), "不該回到整個讀音：{list:?}");
    }

    #[test]
    fn test_down_at_end_targets_last_character() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3hello");
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(snap.preedit, "我hello");
        assert_eq!(snap.cursor_rune, 5, "↓ 先把游標左移到 o");
        assert_eq!(snap.candidates[0].surface, "o", "候選是最後一個字元");
    }

    /// 選英文字面的全形變體時只換那一個字元，前面的注音維持轉換結果。
    #[test]
    fn test_literal_choice_keeps_earlier_zh_conversion() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3hello");
        assert_eq!(s.snapshot().preedit, "我hello");

        s.press(Key::new(KeyCode::Down, None, false));
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(snap.highlighted, 1, "第二項是全形 o");
        assert_eq!(snap.candidates[1].surface, "ｏ");
        let snap = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(snap.preedit, "我hellｏ", "前面的注音不能退回原始按鍵 ji3");
    }

    /// 多個已完成音節也要整段保留，不能因為尾巴選字面而全部重播成按鍵。
    #[test]
    fn test_literal_choice_keeps_earlier_zh_for_multiple_syllables() {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("我", "ㄨㄛˇ", 0, 0));
        lex.push(LexEntry::new("你", "ㄋㄧˇ", 0, 0));
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(lex));
        let mut s = Session::new(config);
        mixed_type(&mut s, "ji3su3hello");
        assert_eq!(s.snapshot().preedit, "我你hello");

        s.press(Key::new(KeyCode::Down, None, false));
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(snap.highlighted, 1, "第二項是全形 o");
        assert_eq!(snap.candidates[1].surface, "ｏ");
        let snap = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(
            snap.preedit, "我你hellｏ",
            "兩個注音音節都要留著，不能變回 ji3su3"
        );
    }

    /// 選字面候選後再按 Enter，送出的也是轉換後的字。
    #[test]
    fn test_literal_choice_then_commit_keeps_conversion() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3hello");
        s.press(Key::new(KeyCode::Down, None, false));
        s.press(Key::new(KeyCode::Down, None, false));
        let snap = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(snap.preedit, "我hellｏ");

        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "我hellｏ", "送出不能是原始按鍵 ji3hellｏ");
    }

    #[test]
    fn test_down_opens_japanese_kanji_and_kana_candidates() {
        use std::sync::Arc;
        let entry = crate::ja::lexicon::JaEntry {
            surface: "私".into(),
            reading: "わたし".into(),
            pos: "名詞,普通名詞,一般,*".into(),
            conj_type: "*".into(),
            conj_form: "*".into(),
            cost: 0,
            split: crate::ja::lexicon::Split::C,
        };
        let mut config = SessionConfig::new(Mode::Mixed);
        config.ja = Some(Arc::new(crate::ja::decode::JaDecoder::new(Arc::new(
            TestJaSource(vec![entry]),
        ))));
        let mut s = Session::new(config);
        for ch in "watashi".chars() {
            s.press(Key::char(ch, false));
        }
        s.ja_live_idle();
        assert_eq!(s.snapshot().preedit, "私");
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(snap.highlighted, 0);
        assert_eq!(snap.candidates[0].surface, "私", "漢字是預設");
        assert_eq!(
            snap.candidates[1].surface, "watashi",
            "整段候選第 2 項是整段原始羅馬字"
        );
        assert!(snap
            .candidates
            .iter()
            .any(|candidate| candidate.surface == "わたし"));
        let index = snap
            .candidates
            .iter()
            .position(|candidate| candidate.surface == "わたし")
            .expect("假名候選");
        let snap = s.choose_candidate(index).expect("選假名");
        assert_eq!(snap.preedit, "わたし");

        // 選字後游標在轉換段結尾：Backspace 必須刪掉最後的 し，停在開頭
        // 則會是 no-op。
        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "わた", "選字後游標必須在轉換段結尾");
    }

    #[test]
    fn test_space_only_inserts_space_in_mixed() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3");
        let snap = s.press(Key::new(KeyCode::Space, None, false));
        assert!(!snap.navigating, "空白不開候選");
        assert_eq!(snap.preedit, "我 ");
    }

    /// 兩個已完成的注音音節之間按空白，空白留字面，不吞成音節分隔。
    #[test]
    fn test_space_between_zh_syllables_is_literal() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3 ji3");
        assert_eq!(s.snapshot().preedit, "我 我");
    }

    /// 三個音節以上時，每個空白都要留下；混打路徑的空白也要記成字面。
    #[test]
    fn test_three_zh_syllables_keep_both_spaces() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3 ji3 ji3");
        assert_eq!(s.snapshot().preedit, "我 我 我");
    }

    #[test]
    fn test_four_zh_syllables_keep_all_spaces() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3 ji3 ji3 ji3");
        assert_eq!(s.snapshot().preedit, "我 我 我 我");
    }

    /// 英文詞後面的空白照原本管線走，不要硬標成字面。
    #[test]
    fn test_space_after_english_word_not_forced_literal() {
        let mut s = cursor_session();
        mixed_type(&mut s, "hello world");
        assert_eq!(s.snapshot().preedit, "hello world");
    }

    /// 注音 lane 裡按空白要結束注音 lane：後續拉丁字母不能再進注音解碼器。
    ///
    /// 修前 `ji3 hello` 會變成 `我he lぉ`、`ji3 hello world` 變成
    /// `我へㄠㄠ欸world`，提交出去就是這些字。
    #[test]
    fn test_space_after_zh_syllable_ends_zh_lane() {
        let mut s = pending_session();
        mixed_type(&mut s, "ji3 hello");
        let snap = s.snapshot();
        assert_eq!(snap.preedit, "我 hello");
        assert!(
            snap.segments.iter().all(|segment| segment.mode != Lang::Ja),
            "空白後的英文不能生出日文片段：{:?}",
            snap.segments
        );
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "我 hello");
    }

    #[test]
    fn test_space_after_zh_syllable_then_two_words() {
        let mut s = pending_session();
        mixed_type(&mut s, "ji3 hello world");
        assert_eq!(s.snapshot().preedit, "我 hello world");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "我 hello world");
    }

    #[test]
    fn test_space_after_completed_zh_then_english() {
        let mut s = pending_session();
        mixed_type(&mut s, "w96 hello");
        assert_eq!(s.snapshot().preedit, "台 hello");
        s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(s.commit(), "台 hello");
    }

    #[test]
    fn test_double_space_then_english() {
        let mut s = pending_session();
        mixed_type(&mut s, "ji3  hello");
        assert_eq!(s.snapshot().preedit, "我  hello");
    }

    /// 外殼把空白送成字元時，要與 `KeyCode::Space` 走同一套處理。
    #[test]
    fn test_char_space_matches_space_key() {
        let mut s = pending_session();
        for ch in "ji3 hello".chars() {
            let key = if ch == ' ' {
                Key::char(' ', false)
            } else {
                Key::char(ch, false)
            };
            s.press(key);
        }
        assert_eq!(s.snapshot().preedit, "我 hello");
    }

    /// 上面幾個情境都要真的打出英文字母，不能留下注音或日文假名。
    #[test]
    fn test_space_then_latin_no_japanese_segments() {
        for (keys, want) in [
            ("ji3 hello", "我 hello"),
            ("w96 hello", "台 hello"),
            ("ji3 xyz", "我 xyz"),
            ("ji3 hello world", "我 hello world"),
        ] {
            let mut s = pending_session();
            mixed_type(&mut s, keys);
            let snap = s.snapshot();
            assert_eq!(snap.preedit, want, "{keys:?}");
            assert!(
                snap.segments.iter().all(|segment| segment.mode != Lang::Ja),
                "{keys:?} 生出日文片段：{:?}",
                snap.segments
            );
            for ch in ['ぉ', 'へ', 'ㄠ', 'ㄟ', 'ㄘ'] {
                assert!(
                    !snap.preedit.contains(ch),
                    "{keys:?} 出現注音或假名字元 {ch}：{:?}",
                    snap.preedit
                );
            }
        }
    }

    fn display_lexicon() -> InMemoryLexicon {
        let mut lex = InMemoryLexicon::new();
        for (surface, reading, cost) in [
            ("我", "ㄨㄛˇ", 0),
            ("婐", "ㄨㄛˇ", 10),
            ("捰", "ㄨㄛˇ", 20),
            ("台", "ㄊㄞˊ", 10),
            ("灣", "ㄨㄢˊ", 10),
            ("台灣", "ㄊㄞˊ ㄨㄢˊ", 0),
        ] {
            lex.push(LexEntry::new(surface, reading, cost, 0));
        }
        lex
    }

    fn display_session(personal: bool) -> Session {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(display_lexicon()));
        if personal {
            config.personal.note_seed("捰", 1.0);
            config.personal.note_seed("台灣", 1.0);
        }
        Session::new(config)
    }

    /// 個人學習把「捰」排第一時，組字區與候選第一項要一起變成「捰」。
    #[test]
    fn test_display_matches_first_candidate_for_zh_syllable() {
        let mut s = display_session(true);
        mixed_type(&mut s, "ji3");
        let snap = s.snapshot();
        assert_eq!(snap.candidates[0].surface, "捰");
        assert_eq!(snap.preedit, "捰");

        let down = s.press(Key::new(KeyCode::Down, None, false));
        assert!(s.candidate_window, "↓ 開候選窗");
        assert_eq!(down.candidates[0].surface, "捰", "候選第一項不變");
        assert_eq!(down.preedit, "捰", "preedit 仍等於第一候選");
    }

    /// 沒有個人資料時，兩邊都回到詞典成本決定的「我」。
    #[test]
    fn test_display_matches_first_candidate_without_personal() {
        let mut s = display_session(false);
        mixed_type(&mut s, "ji3");
        let snap = s.snapshot();
        assert_eq!(snap.candidates[0].surface, "我");
        assert_eq!(snap.preedit, "我");
    }

    /// 多音節詞的顯示與候選第一項也要一致。
    #[test]
    fn test_display_matches_first_candidate_for_multi_syllable() {
        let mut s = display_session(false);
        mixed_type(&mut s, "w96j06");
        let snap = s.snapshot();
        assert_eq!(snap.candidates[0].surface, "台灣");
        assert_eq!(snap.preedit, "台灣");
    }

    /// Enter 在候選窗開著時只套用高亮候選、關窗，不送出整段。
    #[test]
    fn test_enter_in_candidate_window_applies_without_committing() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3");
        // ↓ 先用顯示字元 target 建好清單與套用動作，再由 UI 指定高亮項。
        let opened = s.press(Key::new(KeyCode::Down, None, false));
        assert!(opened.navigating, "↓ 開候選窗並進入選取模式");
        let at = s
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == "窩")
            .expect("窩 應在候選中");
        s.select(at);
        let expected = s.highlighted_text().expect("有高亮候選").to_string();
        assert_eq!(expected, "窩");

        let snap = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(snap.preedit, expected, "只換游標所在音節");
        assert!(!s.candidate_window, "Enter 後關窗");
        assert!(s.pending_commit.is_none(), "第一次 Enter 不能送出整段");

        // 套用後游標要停在套用音節的結尾：Backspace 必須刪掉剛套用的字，
        // 停在開頭則會是 no-op。
        let snap = s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(snap.preedit, "", "套用後游標必須在音節後面");
    }

    /// 候選窗關掉後再按 Enter，才送出整段組字。
    #[test]
    fn test_enter_twice_in_candidate_window_commits_second_time() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3");
        let opened = s.press(Key::new(KeyCode::Down, None, false));
        assert!(opened.navigating, "↓ 開候選窗並進入選取模式");
        let at = s
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == "窩")
            .expect("窩 應在候選中");
        s.select(at);
        let expected = s.highlighted_text().expect("有高亮候選").to_string();
        assert_eq!(expected, "窩");

        s.press(Key::new(KeyCode::Enter, None, false));
        assert!(s.pending_commit.is_none(), "第一次 Enter 不送出");

        let snap = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(snap.preedit, "", "第二次 Enter 清空組字");
        assert_eq!(s.commit(), expected, "第二次才送出整段");
    }

    /// 沒有候選窗時，Enter 維持直接送出整段。
    #[test]
    fn test_enter_without_candidate_window_commits() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3");
        assert!(!s.candidate_window);
        let snap = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(snap.preedit, "", "直接送出整段");
        assert_eq!(s.commit(), "我");
    }

    #[test]
    fn test_candidate_arrows_do_not_move_cursor() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3");
        let opened = s.press(Key::new(KeyCode::Down, None, false));
        let cursor = opened.cursor_rune;
        let right = s.press(Key::new(KeyCode::ArrowRight, None, false));
        assert_eq!(right.cursor_rune, cursor, "第一次 → 只展開");
        let left = s.press(Key::new(KeyCode::ArrowLeft, None, false));
        assert_eq!(left.cursor_rune, cursor, "← 仍在候選介面");
        let closed = s.press(Key::new(KeyCode::Escape, None, false));
        assert_eq!(closed.cursor_rune, cursor);
        assert!(!closed.navigating);
    }

    /// 英文補全候選窗的 Enter 只套用高亮項、關窗，組字要留著。
    #[test]
    fn test_enter_in_english_suggestion_keeps_composition() {
        let mut config = SessionConfig::new(Mode::Mixed);
        config.zh_lexicon = Some(std::sync::Arc::new(cursor_lexicon()));
        let mut s = Session::new(config);
        mixed_type(&mut s, "hellp");
        s.press(Key::new(KeyCode::Tab, None, false));
        let index = s
            .candidates()
            .iter()
            .position(|candidate| candidate.surface == "hello")
            .expect("hellp 要有 hello 補全");
        // UI 直接指定高亮時沒有 mixed_choices 快取；Enter 仍要走同一條
        // 套用路徑，不能把整段送出。
        s.select(index);
        assert!(s.candidate_window);

        let snap = s.press(Key::new(KeyCode::Enter, None, false));
        assert_eq!(snap.preedit, "hello", "套用高亮候選");
        assert!(!s.candidate_window, "Enter 後關窗");
        assert!(s.pending_commit.is_none(), "第一次 Enter 不能送出整段");
    }

    /// 候選窗開著時第一次按左右鍵就展開成四欄。
    #[test]
    fn test_candidate_columns_four_after_arrow_right() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3");
        let opened = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(opened.columns, 1, "預設直向");
        let expanded = s.press(Key::new(KeyCode::ArrowRight, None, false));
        assert_eq!(expanded.columns, 4, "→ 立刻改成四欄");
        assert_eq!(expanded.rows, 10, "列數不變");
    }

    /// R20：`わtaし` 的 `ta` 按 ↓ 要列 `た`／`ta`，選 `た` 後畫面回到
    /// `わたし`，右側 `し` 保留，而且仍在組字。
    #[test]
    fn test_r20_literal_ta_offers_kana_and_keeps_composition() {
        let mut s = pending_session();
        mixed_type(&mut s, "watashi");
        assert_eq!(s.snapshot().preedit, "わたし");

        // 把第二個音節選回原始按鍵，畫面成為 `わtaし`。
        s.set_mixed_rune(1);
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        assert_eq!(snap.candidates[0].surface, "た");
        let raw = snap
            .candidates
            .iter()
            .position(|candidate| candidate.surface == "ta")
            .expect("た 的候選要有 ta");
        s.choose_candidate(raw).expect("選 ta");
        assert_eq!(s.snapshot().preedit, "わtaし");

        // 選字後游標在 `ta` 之後；往左兩格回到 `ta` 再開候選。
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        s.press(Key::new(KeyCode::ArrowLeft, None, false));
        let snap = s.press(Key::new(KeyCode::Down, None, false));
        let list = surfaces(&snap);
        assert!(list.contains(&"た"), "候選缺 た：{list:?}");
        assert!(list.contains(&"ta"), "候選缺 ta：{list:?}");
        let kana = snap
            .candidates
            .iter()
            .position(|candidate| candidate.surface == "た")
            .expect("た 在候選裡");
        let applied = s.choose_candidate(kana).expect("選 た");
        assert_eq!(applied.preedit, "わたし", "右側的 し 要保留");
        assert!(applied.composing(), "選字後仍在組字");
        assert!(s.pending_commit.is_none());
    }

    /// 聲調鍵只有一個答案：`tone_completes` 必須與 `tone` 是否真的把待定
    /// 按鍵補成音節一致。
    ///
    /// 舊版 `tone_completes` 只試 `mixed_reading` 與 `boundary`，漏掉
    /// `long_run_zh_boundary` 與 `planned_boundary`：同一串按鍵
    /// `tone` 會完成音節，`tone_completes` 卻回 `false`，呼叫端於是把聲調
    /// 數字鍵當成候選選字。
    #[test]
    fn test_tone_completes_matches_tone() {
        let mut lex = InMemoryLexicon::new();
        for (surface, reading) in [
            ("你", "ㄋㄧˇ"),
            ("我", "ㄨㄛˇ"),
            ("是", "ㄕˋ"),
            ("因", "ㄧㄣ"),
            ("台", "ㄊㄞˊ"),
            ("灣", "ㄨㄢˊ"),
            ("人", "ㄖㄣˊ"),
        ] {
            lex.push(LexEntry::new(surface, reading, 0, 0));
        }
        let mut corpus: Vec<String> = Vec::new();
        let suffixes = [
            "su", "ji", "g", "vul", "up", "xji", "a", "u", "i", "k", "o", "e", "l", "n", "m",
            "ji3", "su4", "g4", "up6", "xji3",
        ];
        for suffix in suffixes {
            corpus.push(suffix.to_string());
            for prefix in [
                "sa", "hi", "hello", "test", "foo", "a", "z", "qq", "abc", "the", "small",
            ] {
                corpus.push(format!("{prefix}{suffix}"));
            }
            // 長字面 run 的尾巴：走 `long_run_zh_boundary`，不跑整串規劃。
            corpus.push(format!("{}{suffix}", "z".repeat(24)));
            corpus.push(format!("{}{suffix}", "a".repeat(30)));
        }
        let mut mismatches = Vec::new();
        for pending in &corpus {
            for key in ['3', '4', '6', '7'] {
                let input = typed(pending);
                if input.pending.is_empty() {
                    continue;
                }
                let mut after = input.clone();
                after.tone(key, &lex);
                let completes = after.pending.is_empty() && after.pieces.len() > input.pieces.len();
                let reported = input.tone_completes(key, &lex);
                if completes != reported {
                    mismatches.push(format!(
                        "{pending:?} + {key:?}: tone 完成={completes}, tone_completes={reported}"
                    ));
                }
            }
        }
        assert!(
            mismatches.is_empty(),
            "tone 與 tone_completes 對同一個輸入給不同答案：\n{}",
            mismatches.join("\n")
        );
    }

    /// 具體的漏判案例：英數前段＋尾巴音節、長字面 run 的尾巴音節，
    /// `tone` 都會完成，`tone_completes` 也必須說會完成。
    #[test]
    fn test_tone_completes_planned_and_long_run_boundary() {
        let mut lex = InMemoryLexicon::new();
        lex.push(LexEntry::new("你", "ㄋㄧˇ", 0, 0));
        lex.push(LexEntry::new("我", "ㄨㄛˇ", 0, 0));
        for pending in [
            "sasu".to_string(),
            "savul".to_string(),
            format!("{}su", "z".repeat(24)),
        ] {
            let input = typed(&pending);
            assert!(
                input.tone_completes('3', &lex),
                "{pending:?} + 3 應被 tone_completes 判成完成音節"
            );
            let mut after = input.clone();
            assert!(after.tone('3', &lex), "{pending:?} + 3 應被 tone 吸收");
            assert!(after.pending().is_empty(), "{pending:?} 要補成音節");
        }
    }

    /// 不會完成、只把聲調鍵照字面留在待定按鍵時，`tone_completes` 仍要回
    /// `false`：呼叫端才可以把數字鍵交給候選選字。
    #[test]
    fn test_tone_completes_rejects_literal_tone() {
        let lex = InMemoryLexicon::new();
        let input = typed("hello");
        assert!(!input.tone_completes('3', &lex));
        let mut after = input.clone();
        assert!(after.tone('3', &lex), "tone 仍會吸收這一鍵");
        assert_eq!(after.pending(), "hello3", "未完成時只把按鍵留在 pending");
    }

    /// 24 字元門檻的注音尾巴：剛好 24 個小寫字母後接完整音節仍要轉字。
    #[test]
    fn test_long_run_zh_suffix_at_threshold() {
        for (len, suffix, want) in [(24, "su3", "你"), (24, "ji3", "我"), (30, "g4", "是")] {
            let mut s = long_run_zh_session();
            mixed_type(&mut s, &format!("{}{suffix}", "z".repeat(len)));
            assert_eq!(
                s.snapshot().preedit,
                format!("{}{want}", "z".repeat(len)),
                "z×{len} + {suffix}"
            );
        }
    }

    /// 30 字元長 run 整段字面，後續字母接上仍不重解。
    #[test]
    fn test_thirty_char_long_run_stays_literal() {
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        mixed_type(&mut s, &"z".repeat(30));
        assert_eq!(s.snapshot().preedit, "z".repeat(30));
        mixed_type(&mut s, "abc");
        assert_eq!(s.snapshot().preedit, "z".repeat(30) + "abc");

        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        mixed_type(&mut s, &"a".repeat(30));
        assert_eq!(s.snapshot().preedit, "a".repeat(30));
    }

    /// 長 run 尾巴的聲調逐鍵完成音節，不必先按完整串。
    #[test]
    fn test_long_run_tail_tone_completes_syllable() {
        for (body, tone, want) in [("su", '3', "你"), ("ji", '3', "我"), ("g", '4', "是")] {
            let mut s = long_run_zh_session();
            mixed_type(&mut s, &format!("{}{body}", "z".repeat(100)));
            s.press(Key::char(tone, false));
            assert_eq!(
                s.snapshot().preedit,
                format!("{}{want}", "z".repeat(100)),
                "z×100 + {body} + {tone}"
            );
        }
    }

    /// 長 run 中間插入英文字母仍整段字面，不切成かな或注音。
    #[test]
    fn test_long_run_with_middle_letters_stays_literal() {
        for keys in [
            format!("{}abc{}", "z".repeat(30), "z".repeat(30)),
            format!("{}hello{}", "z".repeat(30), "z".repeat(30)),
        ] {
            let mut s = Session::new(SessionConfig::new(Mode::Mixed));
            mixed_type(&mut s, &keys);
            assert_eq!(s.snapshot().preedit, keys);
            assert!(
                !s.snapshot()
                    .preedit
                    .chars()
                    .any(|ch| ('\u{3100}'..='\u{312f}').contains(&ch)
                        || ('\u{3040}'..='\u{30ff}').contains(&ch)),
                "長 run 中間的字母被切成注音或かな：{:?}",
                s.snapshot().preedit
            );
        }
    }

    /// 長 run 後 Backspace 只刪一個字元；注音尾巴則刪掉整個已顯示音節。
    #[test]
    fn test_long_run_backspace_after_literal_and_zh_tail() {
        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        mixed_type(&mut s, &"z".repeat(30));
        s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(s.snapshot().preedit, "z".repeat(29));

        let mut s = Session::new(SessionConfig::new(Mode::Mixed));
        mixed_type(&mut s, &format!("{}abc", "z".repeat(30)));
        s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(s.snapshot().preedit, "z".repeat(30) + "ab");

        let mut s = long_run_zh_session();
        mixed_type(&mut s, &format!("{}su3", "z".repeat(100)));
        assert_eq!(s.snapshot().preedit, "z".repeat(100) + "你");
        s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(s.snapshot().preedit, "z".repeat(100));
    }

    /// 已顯示漢字穩定：凍結前段與已轉出的音節不因下一鍵重解。
    #[test]
    fn test_long_run_displayed_hanzi_stays_stable() {
        let prefix = "z".repeat(100);
        let mut s = long_run_zh_session();
        mixed_type(&mut s, &format!("{prefix}ji3"));
        assert_eq!(s.snapshot().preedit, format!("{prefix}我"));

        mixed_type(&mut s, "su");
        assert_eq!(s.snapshot().preedit, format!("{prefix}我ㄋㄧ"));
        s.press(Key::char('3', false));
        assert_eq!(s.snapshot().preedit, format!("{prefix}我你"));

        mixed_type(&mut s, "g");
        s.press(Key::char('4', false));
        assert_eq!(s.snapshot().preedit, format!("{prefix}我你是"));

        s.press(Key::new(KeyCode::Backspace, None, false));
        assert_eq!(
            s.snapshot().preedit,
            format!("{prefix}我你"),
            "退格只刪最後一個已顯示音節，前面的漢字不能重解"
        );
    }

    /// 切換欄數只改版面，高亮仍停在同一個候選。
    #[test]
    fn test_layout_switch_keeps_highlight_on_same_candidate() {
        let mut s = cursor_session();
        mixed_type(&mut s, "ji3");
        s.press(Key::new(KeyCode::Down, None, false));
        s.select(2);
        let before = s.highlighted();
        let switched = s.press(Key::new(KeyCode::ArrowRight, None, false));
        assert_eq!(switched.columns, 4);
        assert_eq!(switched.highlighted, before, "高亮索引不能因重排跳走");
        assert_eq!(s.highlighted(), before);
    }
}
