//! `mixed-diff` 與 `corpus-diff` 共用的比對與分類。
//!
//! 兩個子命令用同一組 [`Case`]、[`Bucket`] 與 [`classify`]：A 是離線 DP
//! （[`ht_core::mixed_latin::split`]），B 是正式路由。輸出格式仍由各自的
//! 模組負責，這裡只放比對結果與分類訊號。

use ht_core::mixed::{English, MixedResult};
use ht_core::mixed_latin::{Split, SplitLang};
use ht_core::Script;

/// 正規化後的語言標籤。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lang {
    Ja,
    Zh,
    En,
    Sym,
}

/// 兩邊共用的片段表示。
#[derive(Debug, Clone)]
pub(crate) struct Span {
    pub(crate) lang: Lang,
    pub(crate) start: usize,
    pub(crate) end: usize,
    /// A 的讀音。
    pub(crate) reading: Option<String>,
    /// B 的輸出字面。
    pub(crate) surface: Option<String>,
}

impl Span {
    pub(crate) fn text<'a>(&self, input: &'a str) -> &'a str {
        input.get(self.start..self.end).unwrap_or_default()
    }

    pub(crate) fn overlaps(&self, other: &Self) -> bool {
        self.start < other.end && other.start < self.end
    }
}

/// B 的結果。
#[derive(Debug, Clone)]
pub(crate) enum BOutcome {
    Ok(MixedResult),
    Err(String),
}

impl BOutcome {
    pub(crate) fn as_ref_result(&self) -> Option<&MixedResult> {
        match self {
            Self::Ok(result) => Some(result),
            Self::Err(_) => None,
        }
    }
}

/// 一個輸入的完整量測結果。
pub(crate) struct Case {
    pub(crate) input: String,
    pub(crate) a: Option<Split>,
    pub(crate) b: BOutcome,
    /// 命中的分類訊號；第一個是主分類，空的時候代表一致。
    pub(crate) signals: Vec<Bucket>,
}

impl Case {
    pub(crate) fn bucket(&self) -> Option<Bucket> {
        self.signals.first().copied()
    }

    pub(crate) fn a_spans(&self) -> Vec<Span> {
        self.a
            .as_ref()
            .map(|split| {
                split
                    .pieces
                    .iter()
                    .map(|piece| Span {
                        lang: match piece.lang {
                            SplitLang::Ja => Lang::Ja,
                            SplitLang::Zh => Lang::Zh,
                            SplitLang::En => Lang::En,
                        },
                        start: piece.start,
                        end: piece.end,
                        reading: Some(piece.reading.clone()),
                        surface: None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) fn b_spans(&self) -> Vec<Span> {
        self.b
            .as_ref_result()
            .map(|result| {
                result
                    .segments
                    .iter()
                    .filter_map(|segment| {
                        let text = self
                            .input
                            .get(segment.input_start..segment.input_end)
                            .unwrap_or_default();
                        if segment.script == Script::Symbol && text.chars().all(char::is_whitespace)
                        {
                            return None;
                        }
                        let lang = if segment.script == Script::Symbol {
                            Lang::Sym
                        } else {
                            match segment.mode {
                                ht_core::Lang::Ja => Lang::Ja,
                                ht_core::Lang::Zh => Lang::Zh,
                                ht_core::Lang::En | ht_core::Lang::Mixed => Lang::En,
                            }
                        };
                        Some(Span {
                            lang,
                            start: segment.input_start,
                            end: segment.input_end,
                            reading: None,
                            surface: Some(segment.surface.clone()),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 兩邊是否一致。
    pub(crate) fn agrees(&self) -> bool {
        let a_spans = self.a_spans();
        let b_spans = self.b_spans();
        match (&self.a, &self.b) {
            (None, BOutcome::Ok(_)) => b_spans.is_empty(),
            (None, BOutcome::Err(_)) => true,
            (Some(_), BOutcome::Err(_)) => false,
            (Some(_), BOutcome::Ok(_)) => {
                if a_spans.len() != b_spans.len() {
                    return false;
                }
                a_spans.iter().zip(&b_spans).all(|(a, b)| {
                    a.lang == b.lang && a.start == b.start && a.end == b.end && literals_agree(a, b)
                })
            }
        }
    }
}

/// 語言與邊界相同時，再比對兩邊實際輸出的字面。
///
/// A 只產生讀音（かな、注音符號、英文照字面），B 會把讀音送進解碼器，因此
/// 只有英文片段的字面可以直接比；日文與注音的差異是轉換層的職責。
fn literals_agree(a: &Span, b: &Span) -> bool {
    if a.lang != Lang::En {
        return true;
    }
    match (&a.reading, &b.surface) {
        (Some(reading), Some(surface)) => reading == surface,
        _ => true,
    }
}

// ---------------------------------------------------------------------------
// 分類
// ---------------------------------------------------------------------------

/// 不一致的主分類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Bucket {
    /// 大寫或全角讓 B 走不同分支。
    AtomUppercaseFullwidth,
    /// A 把 run 尾端的 `.`、`,`、`;` 當韻母，B 當標點。
    TrailingPunctStripped,
    /// A 把 run 開頭的 `.`、`,`、`;`、`/`、`-` 當韻母，B 當標點。
    LeadingPunct,
    /// 空白在一邊是一聲、在另一邊是分隔。
    SpaceToneVsSeparator,
    /// A 用英文詞表判成英文，B 沒有。
    EnWordMissing,
    /// B 用英文詞表判成英文，A 沒有。
    EnWordExtra,
    /// 1–2 個字母的英文。
    ShortEn,
    /// 羅馬字與注音互搶同一段。
    JaVsZh,
    /// 羅馬字與英文互搶同一段。
    JaVsEn,
    /// B 在 run 中間因標點或符號斷開。
    MidRunSymbol,
    /// B 把空白兩側的同語言片段併成一個片段，A 仍分成兩段。
    SpaceMergedSegments,
    /// A 無法完整解析。
    ANone,
    /// A 有結果，B 沒有任何片段。
    BEmpty,
    /// B 轉換失敗。
    BError,
    /// 以上都不是。
    Other,
}

impl Bucket {
    pub(crate) const ALL: [Bucket; 15] = [
        Bucket::AtomUppercaseFullwidth,
        Bucket::TrailingPunctStripped,
        Bucket::LeadingPunct,
        Bucket::SpaceToneVsSeparator,
        Bucket::EnWordMissing,
        Bucket::EnWordExtra,
        Bucket::ShortEn,
        Bucket::JaVsZh,
        Bucket::JaVsEn,
        Bucket::MidRunSymbol,
        Bucket::SpaceMergedSegments,
        Bucket::ANone,
        Bucket::BEmpty,
        Bucket::BError,
        Bucket::Other,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::AtomUppercaseFullwidth => "atom-uppercase-fullwidth",
            Self::TrailingPunctStripped => "trailing-punct-stripped",
            Self::LeadingPunct => "leading-punct",
            Self::SpaceToneVsSeparator => "space-tone-vs-separator",
            Self::EnWordMissing => "en-word-missing",
            Self::EnWordExtra => "en-word-extra",
            Self::ShortEn => "short-en",
            Self::JaVsZh => "ja-vs-zh",
            Self::JaVsEn => "ja-vs-en",
            Self::MidRunSymbol => "mid-run-symbol",
            Self::SpaceMergedSegments => "space-merged-segments",
            Self::ANone => "a-none",
            Self::BEmpty => "b-empty",
            Self::BError => "b-error",
            Self::Other => "other",
        }
    }
}

/// 找出一個不一致案例命中的所有分類，依優先序排列。
pub(crate) fn classify(case: &Case, english: &English) -> Vec<Bucket> {
    let input = case.input.as_str();
    let a_spans = case.a_spans();
    let b_spans = case.b_spans();
    let mut signals = Vec::new();

    if matches!(case.b, BOutcome::Err(_)) {
        signals.push(Bucket::BError);
    }
    if has_upper_or_fullwidth(input) {
        signals.push(Bucket::AtomUppercaseFullwidth);
    }
    if trailing_punct_eaten(input, &a_spans, &b_spans) {
        signals.push(Bucket::TrailingPunctStripped);
    }
    if leading_punct_eaten(input, &a_spans, &b_spans) {
        signals.push(Bucket::LeadingPunct);
    }
    if space_as_tone(input, &a_spans) {
        signals.push(Bucket::SpaceToneVsSeparator);
    }
    if lang_conflict(&a_spans, &b_spans, Lang::Ja, Lang::Zh) {
        signals.push(Bucket::JaVsZh);
    }
    if en_word_missing(&a_spans, &b_spans) {
        signals.push(Bucket::EnWordMissing);
    }
    if en_word_extra(input, english, &a_spans, &b_spans) {
        signals.push(Bucket::EnWordExtra);
    }
    if short_en_mismatch(input, english, &a_spans, &b_spans) {
        signals.push(Bucket::ShortEn);
    }
    if lang_conflict(&a_spans, &b_spans, Lang::Ja, Lang::En) {
        signals.push(Bucket::JaVsEn);
    }
    if has_mid_symbol(input, &b_spans) {
        signals.push(Bucket::MidRunSymbol);
    }
    if case.a.is_none() {
        signals.push(Bucket::ANone);
    }
    if merges_across_space(input, &b_spans) {
        signals.push(Bucket::SpaceMergedSegments);
    }
    if case.a.is_some() && b_spans.is_empty() {
        signals.push(Bucket::BEmpty);
    }
    signals
}

/// 輸入是否含 ASCII 大寫或全角英數字。
fn has_upper_or_fullwidth(input: &str) -> bool {
    input
        .chars()
        .any(|ch| ch.is_ascii_uppercase() || ht_core::mixed::is_fullwidth_alnum(ch))
}

/// 拉丁 run 的尾端標點是否被 A 當成韻母。
fn trailing_punct_eaten(input: &str, a_spans: &[Span], b_spans: &[Span]) -> bool {
    for symbol in b_spans {
        if symbol.lang != Lang::Sym {
            continue;
        }
        let text = symbol.text(input);
        if text.is_empty() || !text.chars().all(|ch| ".,;".contains(ch)) {
            continue;
        }
        let covered = a_spans.iter().any(|span| {
            span.lang == Lang::Zh && span.start <= symbol.start && span.end >= symbol.end
        });
        if !covered {
            continue;
        }
        // 這個標點是不是該 run 的最後一個字元。
        let next_is_token = input
            .get(symbol.end..)
            .and_then(|rest| rest.chars().next())
            .is_some_and(is_token_rune);
        if !next_is_token {
            return true;
        }
    }
    false
}

/// A 是否把空白當成注音的一聲。
///
/// 空白被吃掉後，兩側的注音片段在輸入上連續，`mixed_latin::split` 會把它們
/// 併成一段，所以判斷條件是「注音片段裡面含空白」，不只結尾。
fn space_as_tone(input: &str, a_spans: &[Span]) -> bool {
    a_spans.iter().any(|span| {
        span.lang == Lang::Zh
            && span.end > span.start
            && input
                .get(span.start..span.end)
                .is_some_and(|text| text.chars().any(char::is_whitespace))
    })
}

/// A 把 run 開頭的標點當成韻母。
fn leading_punct_eaten(input: &str, a_spans: &[Span], b_spans: &[Span]) -> bool {
    for symbol in b_spans {
        if symbol.lang != Lang::Sym {
            continue;
        }
        let text = symbol.text(input);
        if text.is_empty() {
            continue;
        }
        let trimmed = text.trim();
        if trimmed.is_empty() || !trimmed.chars().all(|ch| ".,;/-".contains(ch)) {
            continue;
        }
        let start = symbol.start + (text.len() - text.trim_start().len());
        let at_run_head = input
            .get(..start)
            .and_then(|left| left.chars().next_back())
            .is_none_or(|ch| !is_run_char(ch));
        if !at_run_head {
            continue;
        }
        let attached = a_spans.iter().any(|span| {
            span.lang == Lang::Zh && span.start <= symbol.start && span.end > symbol.end
        });
        if attached {
            return true;
        }
    }
    false
}

/// A 判成英文，但 B 沒有覆蓋同一段的英文片段。
fn en_word_missing(a_spans: &[Span], b_spans: &[Span]) -> bool {
    a_spans
        .iter()
        .filter(|span| span.lang == Lang::En)
        .any(|span| {
            !b_spans
                .iter()
                .any(|b| b.lang == Lang::En && b.start <= span.start && b.end >= span.end)
        })
}

/// B 判成英文，但 A 沒有覆蓋同一段的英文片段。
fn en_word_extra(input: &str, english: &English, a_spans: &[Span], b_spans: &[Span]) -> bool {
    if a_spans.is_empty() {
        return false;
    }
    b_spans
        .iter()
        .filter(|span| span.lang == Lang::En)
        .any(|span| {
            let text = span.text(input);
            text.chars().count() >= 3
                && text.chars().all(|ch| ch.is_ascii_lowercase())
                && english.has(text)
                && !a_spans
                    .iter()
                    .any(|a| a.lang == Lang::En && a.start <= span.start && a.end >= span.end)
        })
}

/// B 把 1–2 個字母的英文詞當成英文，A 沒有。
///
/// 只看英文詞表認得的詞，避免把 `ka` 這類羅馬字誤判成短英文。
fn short_en_mismatch(input: &str, english: &English, a_spans: &[Span], b_spans: &[Span]) -> bool {
    if a_spans.is_empty() {
        return false;
    }
    for (start, end) in ascii_word_spans(input) {
        let word = &input[start..end];
        if word.chars().count() > 2 || !english.has(word) {
            continue;
        }
        let b_en = b_spans
            .iter()
            .any(|span| span.lang == Lang::En && span.start <= start && span.end >= end);
        let a_en = a_spans
            .iter()
            .any(|span| span.lang == Lang::En && span.start <= start && span.end >= end);
        if b_en && !a_en {
            return true;
        }
    }
    false
}

/// 掃出連續 ASCII 字母的範圍。
fn ascii_word_spans(input: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    let mut end = 0usize;
    for (index, ch) in input.char_indices() {
        if ch.is_ascii_alphabetic() {
            start.get_or_insert(index);
            end = index + ch.len_utf8();
        } else if let Some(begin) = start.take() {
            out.push((begin, end));
        }
    }
    if let Some(begin) = start {
        out.push((begin, end));
    }
    out
}

/// B 是否有片段跨過空白（把空白兩側的同語言內容併成一段）。
fn merges_across_space(input: &str, b_spans: &[Span]) -> bool {
    b_spans
        .iter()
        .any(|span| span.text(input).chars().any(char::is_whitespace))
}

/// 兩邊是否在同一段上分別判成 `left` 與 `right`。
fn lang_conflict(a_spans: &[Span], b_spans: &[Span], left: Lang, right: Lang) -> bool {
    a_spans.iter().any(|a| {
        b_spans.iter().any(|b| {
            a.overlaps(b)
                && ((a.lang == left && b.lang == right) || (a.lang == right && b.lang == left))
        })
    })
}

/// B 是否在英數 run 中間插入非空白的符號片段。
fn has_mid_symbol(input: &str, b_spans: &[Span]) -> bool {
    b_spans.iter().any(|span| {
        if span.lang != Lang::Sym {
            return false;
        }
        let text = span.text(input);
        if text.is_empty() || text.chars().all(char::is_whitespace) {
            return false;
        }
        // 符號片段可能把後面的空白一起吃掉（例如 `": "`）；判斷 run 邊界時
        // 只看非空白的部分。
        let start = span.start + (text.len() - text.trim_start().len());
        let end = span.end - (text.len() - text.trim_end().len());
        let previous = input
            .get(..start)
            .and_then(|left| left.chars().next_back())
            .map(is_run_char);
        let next = input
            .get(end..)
            .and_then(|right| right.chars().next())
            .map(is_run_char);
        previous == Some(true) && next == Some(true)
    })
}

/// 英數 run 的字元判定，與 `mixed::is_token_rune` 相同。
fn is_token_rune(ch: char) -> bool {
    ch.is_ascii_alphanumeric()
        || ht_core::mixed::is_fullwidth_alnum(ch)
        || "._~:/?#[]@!$&'()*+,;=%\\-|{}".contains(ch)
}

/// run 內的字母或數字，用來判斷符號是否夾在 run 中間。
fn is_run_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ht_core::mixed::is_fullwidth_alnum(ch)
}
