//! 長字面 run 的凍結與注音鏈重建。
//!
//! 這一組 helper 原本散在 `session::mixed` 各處，每個都各自決定一次
//! 「哪裡是前段、哪裡是尾巴、哪裡是字面」。集中在這裡之後，對外只有
//! [`Session::plan_latin_text`] 一個入口；長 run 的前段／尾巴／字面由
//! [`Session::plan_tail_with_frozen_prefix`] 單一決策點決定。
//!
//! 行為與抽出來之前逐字相同；這裡只收斂呼叫順序，不改任何邊界。

use super::*;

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
pub(super) fn long_run_zh_boundary(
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
    // 尾巴 8 bytes 內可能有多位元組字元；只走真正的字元邊界，不能把 byte
    // 位移直接拿去切片。
    for start in (low..body_end).filter(|start| text.is_char_boundary(*start)) {
        let Some(prefix) = text.get(..start) else {
            continue;
        };
        if prefix.len() < LONG_LITERAL_RUN || !prefix.bytes().all(|byte| byte.is_ascii_lowercase())
        {
            continue;
        }
        let Some(body) = text.get(start..body_end) else {
            continue;
        };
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
    // 同 [`long_run_zh_boundary`]：只走字元邊界，多位元組尾巴不能 abort。
    for start in (low..body_end).filter(|start| text.is_char_boundary(*start)) {
        let Some(body) = text.get(start..body_end) else {
            continue;
        };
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

impl Session {
    /// 統一管線的規劃；長字面 run 只規劃尾巴。
    ///
    /// 組字裡出現長度 ≥ [`LONG_LITERAL_RUN`] 的可列印 ASCII run 時，前段一律
    /// 凍結成字面，只把最後 [`PLAN_TAIL_CHARS`] 個字元交給 `plan_input`。
    /// 沒有「短於某個上限就整串重算」的雙模式；每鍵成本固定為視窗大小。
    /// 尾巴若接完成的注音音節，切點退到音節開頭，聲調鍵才能把
    /// `200 個 z + su3` 切成字面英文加「你」。
    pub(super) fn plan_latin_text(&self, text: &str) -> Vec<crate::mixed::Plan> {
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
        if let Some(plans) = self.plan_tail_with_frozen_prefix(text, lookup, &cfg, split_lex) {
            return plans;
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

    /// 長 run 的唯一決策點：前段凍結到哪裡、尾巴從哪裡開始。
    ///
    /// 回傳 `None` 表示沒有需要凍結的長 run，呼叫端走短組字的完整規劃。
    /// 這裡依序決定三種形狀，順序與抽出來之前完全相同：
    /// 1. 尾巴是已完成的注音鏈：前段凍結，鏈與尾碼分開規劃。
    /// 2. 尾巴有可切出的注音音節：前段凍結，只規劃尾巴。
    /// 3. 其餘長 run：整段字面，只規劃 run 之後的尾碼。
    fn plan_tail_with_frozen_prefix(
        &self,
        text: &str,
        lookup: &dyn crate::mixed::WordLookup,
        cfg: &crate::mixed::Config,
        split_lex: &dyn crate::mixed_latin::SplitLexicon,
    ) -> Option<Vec<crate::mixed::Plan>> {
        last_long_printable_run(text)?;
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
                    return Some(self.chain_prefix_plans(
                        text,
                        chain_start,
                        chain_end,
                        lookup,
                        cfg,
                        split_lex,
                    ));
                }
                // 整串都是注音鏈，沒有可凍結的前段；交給完整規劃。
                let plans = crate::mixed::plan_input(text, lookup, cfg, Some(split_lex));
                let plans = crate::mixed::visible_plans(plans, text);
                return Some(self.apply_literal_spans(plans));
            }
        }
        self.long_run_tail_start(text)
            .map(|tail_start| self.frozen_prefix_plans(text, tail_start, lookup, cfg, split_lex))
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
        let text = self.ascii.typed();
        // 放不進目前按鍵流的 span 描述的是已經不存在的按鍵（按鍵流被整段
        // 重播或縮短後 offsets 過期）；在產生端就不幫它們生成字面計畫，
        // 也不用它們切開既有計畫，否則 `render_latin_plans` 會切片越界。
        let spans: Vec<(usize, usize)> = self
            .literal_spans
            .iter()
            .filter(|literal| literal.start < literal.end)
            .map(|literal| (literal.start, literal.end))
            .filter(|(start, end)| {
                *end <= text.len() && text.is_char_boundary(*start) && text.is_char_boundary(*end)
            })
            .collect();
        if spans.is_empty() {
            return plans;
        }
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lattice::{InMemoryLexicon, LexEntry};

    fn zh_lexicon() -> InMemoryLexicon {
        let mut lexicon = InMemoryLexicon::new();
        lexicon.push(LexEntry::new("你", "ㄋㄧˇ", 0, 0));
        lexicon.push(LexEntry::new("我", "ㄨㄛˇ", 0, 0));
        lexicon
    }

    /// 尾巴含多位元組字元的長 run 語料：全形字、注音、かな、漢字、日文標點
    /// 各自放在長 ASCII run 前後，再接聲調鍵或空白。
    fn utf8_tail_corpus() -> Vec<String> {
        let prefixes = [
            String::new(),
            "z".repeat(LONG_LITERAL_RUN + 6),
            "a".repeat(LONG_LITERAL_RUN),
            "０".to_string(),
            "ｔ".to_string(),
            "ˇ".to_string(),
            "、".to_string(),
            "かな".to_string(),
            "漢字".to_string(),
            format!("{}{}", "z".repeat(LONG_LITERAL_RUN + 6), "０"),
            format!("{}{}", "z".repeat(LONG_LITERAL_RUN + 6), "、"),
        ];
        let bodies = [
            "", "su", "ji", "g", "vul", "up", "xji", "a", "u", "i", "k", "o", "e", "l", "n", "m",
            "ㄝ", "かな", "漢", "０", "ˇ",
        ];
        let mut corpus = Vec::new();
        for prefix in &prefixes {
            for body in bodies {
                for tone in ['3', '4', '6', '7', ' '] {
                    corpus.push(format!("{prefix}{body}{tone}"));
                }
            }
        }
        corpus
    }

    #[test]
    fn long_run_zh_boundary_utf8_tail_never_panics() {
        let lexicon = zh_lexicon();
        for text in utf8_tail_corpus() {
            // 舊碼把 low..body_end 的每個 byte 位移都拿去切片，尾巴 8 bytes
            // 內有全形字或注音時會 panic；這裡只要求不 abort。
            let _ = long_run_zh_boundary(&text, &[], &lexicon);
        }
    }

    #[test]
    fn zh_syllable_start_utf8_tail_never_panics() {
        let lexicon = zh_lexicon();
        let keyboard = Keyboard::standard();
        for text in utf8_tail_corpus() {
            let Some(last) = text.chars().next_back() else {
                continue;
            };
            let (body_end, tone) = if last.is_whitespace() {
                (text.len() - last.len_utf8(), TONE1)
            } else {
                let Some(symbol) = keyboard.symbol(last) else {
                    continue;
                };
                if class_of(symbol) != Class::Tone {
                    continue;
                }
                (text.len() - last.len_utf8(), symbol)
            };
            let _ = zh_syllable_start(&text, body_end, tone, &[], &lexicon);
        }
    }

    #[test]
    fn long_run_ascii_syllable_boundary_is_unchanged() {
        let lexicon = zh_lexicon();
        let text = format!("{}su3", "z".repeat(30));
        let (start, syllable) =
            long_run_zh_boundary(&text, &[], &lexicon).expect("長 run 尾巴的 su3 要切成音節");
        assert_eq!(start, 30);
        assert_eq!(syllable.as_str(), "ㄋㄧˇ");
    }
}
