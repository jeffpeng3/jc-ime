//! `prepare()`：把個人資料折成一次排序用的 [`LearningHint`]。
//!
//! hint 只放「這次真的可能命中的鍵」，不是整個 store：
//!
//! * **surface**：這次可能出現的詞面，權重來自該詞面自己的選取次數。
//! * **reading**：上述詞面的讀音，權重來自「讀音＋詞面」的次數。
//! * **context**（注音、英文等）／**clause**（日文）：左文尾端的聚合次數。
//! * **blocked**：使用者學過「不要」的詞面。分語言的看
//!   [`crate::personal::Store::language_tombstones`]，舊版不分語言的全域
//!   `tombstones` 另外標成 [`LanguageId::Und`]（只讀不寫）。
//! * **lane_bias**：跨語言弱偏好，由 `cross_language` 的 primary 與
//!   transitions 換算成 `f32`。
//! * **depth**：建議引擎吐幾筆；目前是常數 [`HINT_DEPTH`]。
//!
//! **單位**：surface／reading／context／clause 的權重都是**毫成本**，與
//! [`crate::personal::Store::rank_key`] 的 lift 同一個尺度：次數乘上
//! [`BOOST_UNIT`]，上限 [`BOOST_LIFT_CAP`]。接線時直接 `cost - boost`，不需要
//! 再換算。
//!
//! 「這次可能出現」有兩條路：
//!
//! 1. 按鍵緩衝解出來的讀音。注音用 [`ZhInput`]（production 的組音器）、
//!    日文用 [`RomajiInput`]（production 的羅馬字組字器），所以解出來的讀音
//!    與 session 走同一條路。store 裡的讀音是「這個詞自己的讀音」，在整串
//!    緩衝裡只會是尾端的一段，因此比對用後綴。
//! 2. 左文尾端。左文表存的是「這個前文之後選過什麼」，所以尾端相同的詞面
//!    都算可能出現。左文是**已送出的 `committed` 文字**，尾端用 [`text_tail`]
//!    算；寫入端存鍵時也用 [`text_tail`]，兩邊同一個函式才對得上。
//!
//! 兩條路都拿不到時（例如緩衝不是單純的注音、左文又是空的）hint 就是空的，
//! 不會退回「把整個 store 倒進去」。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::candidate::{BoostKey, BoostKind, LanguageId, LearningHint, RankTables};
use crate::ja::input::{RomajiEvent, RomajiInput};
use crate::key::Key;
use crate::zh::input::{ZhInput, ZhInputEvent};
use crate::zh::keyboard::Keyboard;
use crate::zh::syllable::Syllable;

use crate::personal::PersonalStore;

use super::events::PendingRecord;
use super::store::cut;

/// 建議引擎吐幾筆候選。
///
/// 先給常數；P8 接線時換成 `display_cap`（一欄的選字量）。
pub const HINT_DEPTH: usize = 10;

/// 一次命中折抵多少成本（毫成本）。
///
/// 直接對齊現行 ranker：[`crate::personal::HIT_LIFT`] 就是
/// [`crate::personal::Store::rank_key`] 把 `uni` 換成毫成本的那個 1000
/// （`lift = uni * HIT_LIFT`）。兩邊是同一個常數，改 ranker 這裡會跟著改。
pub const BOOST_UNIT: i32 = crate::personal::HIT_LIFT;

/// boost 的上限（毫成本）。
///
/// 對齊 ranker 的 [`crate::personal::LIFT_CAP`]：`rank_key` 的 lift 上限就是
/// 它，所以 hint 的 boost 不會超過一次排序能折抵的量。
pub const BOOST_LIFT_CAP: i32 = crate::personal::LIFT_CAP;

/// boost **總量**的上限（毫成本）：surface＋reading＋context／clause 的加總。
///
/// 每一類證據各自頂多 [`BOOST_LIFT_CAP`]；這裡擋的是多類疊加：總量最多兩份
/// 滿額，第三類疊不進去。這讓 boost 層維持在 rank 層（lift 上限同樣是
/// [`crate::personal::LIFT_CAP`]）的同一個量級，不會用證據堆疊壓過排序鍵的
/// 語意——`rank.group` 仍是主排序鍵，被跳過達 [`crate::personal::SKIP_LIMIT`]
/// 次的詞（group 2）不會因為 boost 回到較高群組。
pub const BOOST_TOTAL_CAP: i32 = 2 * BOOST_LIFT_CAP;

/// `cross_language.primary` 的每一次選取換算成多少 lane_bias。
pub const PRIMARY_BIAS: f32 = 0.01;

/// `cross_language.transitions` 的每一次轉換換算成多少 lane_bias。
pub const TRANSITION_BIAS: f32 = 0.005;

/// lane_bias 上限。
pub const LANE_BIAS_CAP: f32 = 1.0;

/// 左文尾端：取最後幾個字元。
///
/// * 中文：最後 2 個字元（約等於最後 2 個 unit）；
/// * 日文：最後 1 個字元（還沒有文節切分器，先取最後 1 字；P8 接文節時換掉）；
/// * 其他：最後 8 個字元。
///
/// 尾端一律用**字串**定義，因為 [`crate::candidate::LearnEvent::Committed`]
/// 只帶 `left: String`；紀錄與查詢兩邊套同一個規則才對得上。寫入端
/// （`Session::learn_*_languages`）存的就是 [`text_tail`]`(committed)`，
/// 查詢端（[`populate_boost`]）查的也是同一個函式算出的尾端。
pub fn text_tail(language: LanguageId, text: &str) -> String {
    let keep = match language {
        LanguageId::Zh => 2,
        LanguageId::Ja => 1,
        _ => 8,
    };
    let mut chars: Vec<char> = text.chars().collect();
    if chars.len() > keep {
        chars.drain(..chars.len() - keep);
    }
    chars.into_iter().collect()
}

/// 按鍵緩衝解出來的讀音；不是該語言的單純按鍵時回 `None`。
///
/// 注音走 [`ZhInput::standard`]，日文走 [`RomajiInput`]，兩者都是 session
/// 用的同一條路；其他語言目前沒有讀音可比對。還沒打聲調的暫存音節照原樣
/// 留在讀音尾端（沒有聲調），所以它不會等於 store 裡有聲調的讀音。
pub fn buffer_reading(language: LanguageId, keys: &str) -> Option<String> {
    match language {
        LanguageId::Zh => zh_buffer_reading(keys),
        LanguageId::Ja => ja_buffer_reading(keys),
        _ => None,
    }
}

fn zh_buffer_reading(keys: &str) -> Option<String> {
    if keys.is_empty() {
        return None;
    }
    let mut input = ZhInput::standard();
    for ch in keys.chars() {
        match input.press(Key::char(ch, false)) {
            ZhInputEvent::Consumed | ZhInputEvent::SyllableComplete(_) => {}
            // 空白在等待聲調時是一聲鍵、其餘是字面空白；其他鍵不是注音：
            // 都不再是單一讀音區段。
            _ => return None,
        }
    }
    if !zh_keys_match(&input, keys) {
        return None;
    }
    let mut reading = input.reading();
    let pending = input.pending();
    if !pending.is_empty() {
        if !reading.is_empty() {
            reading.push(' ');
        }
        reading.push_str(&pending);
    }
    if reading.is_empty() {
        None
    } else {
        Some(reading)
    }
}

/// 整串按鍵是否剛好就是這台組音器吃掉的注音鍵。
///
/// `ZhInput` 對「同一類別重複」只會忽略後面的符號（混打的 `hello` 也會被吃掉
/// 一部分），所以把音節反推回按鍵再比一次：反推的結果與原字串不同就不是單純
/// 的注音區段，這次不縮小範圍。反推用 production 的 [`Keyboard::keys`]，規則
/// 與 session 一致。
fn zh_keys_match(input: &ZhInput, keys: &str) -> bool {
    let keyboard = Keyboard::standard();
    let mut expected = String::new();
    for syllable in input.syllables() {
        let Ok(part) = keyboard.keys(syllable) else {
            return false;
        };
        expected.push_str(&part);
    }
    let pending = input.pending();
    if !pending.is_empty() {
        let Ok(part) = keyboard.keys(&Syllable::from_raw(pending)) else {
            return false;
        };
        // 還沒打聲調的暫存音節沒有聲調鍵；`keys()` 會補一聲鍵。
        expected.push_str(part.trim_end());
    }
    expected == keys
}

fn ja_buffer_reading(keys: &str) -> Option<String> {
    if keys.is_empty() {
        return None;
    }
    let mut input = RomajiInput::new();
    for ch in keys.chars() {
        if input.press(Key::char(ch, false)) == RomajiEvent::Rejected {
            return None;
        }
    }
    let reading: String = input
        .units()
        .iter()
        .map(|unit| unit.as_str())
        .collect::<Vec<_>>()
        .join("");
    if reading.is_empty() {
        None
    } else {
        Some(reading)
    }
}

/// store 的讀音是否可能是 `buffer` 這個緩衝裡的一段。
///
/// 注音以音節（空白分隔）比對後綴；日文是一串かな，直接比字元後綴；其他
/// 語言只接受完全相等。
pub fn reading_matches(language: LanguageId, stored: &str, buffer: &str) -> bool {
    if stored.is_empty() || buffer.is_empty() {
        return false;
    }
    match language {
        LanguageId::Zh => {
            let stored: Vec<&str> = stored.split(' ').collect();
            let buffer: Vec<&str> = buffer.split(' ').collect();
            stored.len() <= buffer.len() && buffer[buffer.len() - stored.len()..] == stored[..]
        }
        LanguageId::Ja => buffer.ends_with(stored),
        _ => stored == buffer,
    }
}

/// 次數換成 boost 權重（毫成本）。
///
/// 與 `Store::rank_key` 同一個形狀：`min(count * HIT_LIFT, LIFT_CAP)`。語言
/// 命名空間的次數就是 `uni` 的整數版本（每次選取 +1），所以一次命中是一千
/// 毫成本，兩次以上就頂到 [`BOOST_LIFT_CAP`]。
fn boost(count: u32) -> i32 {
    i32::try_from(count)
        .unwrap_or(i32::MAX)
        .saturating_mul(BOOST_UNIT)
        .min(BOOST_LIFT_CAP)
}

/// 跨語言弱偏好換算成 lane_bias。
pub(crate) fn lane_bias(store: &PersonalStore, language: LanguageId) -> f32 {
    if language == LanguageId::Und {
        return 0.0;
    }
    let primary = store
        .cross_language
        .primary
        .get(language.as_str())
        .copied()
        .unwrap_or(0) as f32;
    let transitions = store
        .cross_language
        .transitions
        .iter()
        .filter(|(key, _)| {
            key.rsplit_once('\t')
                .is_some_and(|(_, to)| to == language.as_str())
        })
        .fold(0u32, |sum, (_, count)| sum.saturating_add(*count)) as f32;
    (primary * PRIMARY_BIAS + transitions * TRANSITION_BIAS).min(LANE_BIAS_CAP)
}

/// 把 store 的 rank 相關鍵折進 hint 的 rank 表（P8a）。
///
/// 演算法與 [`crate::personal::Store::rank_key`] 一致，**共用同一組常數**
/// （[`crate::personal::HIT_LIFT`]／[`crate::personal::LIFT_CAP`]／
/// [`crate::personal::SKIP_LIMIT`]／[`crate::personal::SKIP_PENALTY`]），不抄
/// 數字。只放「會被 [`LearningHint::rank`] 查到、且有紀錄」的鍵，不放整個
/// store：
///
/// * `uni`／`skips` 的詞面：`lift`（uni 換毫成本、扣跳過懲罰、clamp）與
///   `group` 的跳過懲罰（達 [`crate::personal::SKIP_LIMIT`] 次標成 demoted）。
/// * `vocab`：詞面 → 讀音，重現 `vocab_has_reading` 的釘選。
/// * `picked`：讀音（單音節）→ 詞面，重現 `is_picked` 的釘選。
///
/// 沒有紀錄的鍵由 `rank` 回 [`crate::candidate::RankBoost::default`]，與
/// `rank_key` 對未知詞的 `(group = 1, lift = 0)` 相同，所以引擎改讀 hint
/// 之後排序逐位元相同。
fn populate_rank(hint: &mut LearningHint, personal: &PersonalStore) {
    let mut tables = RankTables::default();
    let mut surfaces: BTreeSet<&str> = BTreeSet::new();
    for text in personal.uni.keys() {
        surfaces.insert(text.as_str());
    }
    for text in personal.skips.keys() {
        surfaces.insert(text.as_str());
    }
    for text in surfaces {
        let uni = personal.uni.get(text).copied().unwrap_or(0.0);
        // 與 rank_key 相同：uni 換成毫成本、扣掉跳過懲罰、clamp、不為負。
        let lift_base = (uni * f64::from(crate::personal::HIT_LIFT)).round() as i32;
        let skips = personal.skip_count(text).min(crate::personal::SKIP_LIMIT);
        let penalty = i32::try_from(skips).unwrap_or(0) * crate::personal::SKIP_PENALTY;
        let lift = (lift_base.min(crate::personal::LIFT_CAP) - penalty).max(0);
        tables.lift.insert(text.to_string(), lift);
        if skips >= crate::personal::SKIP_LIMIT {
            tables.demoted.insert(text.to_string());
        }
    }
    for (text, readings) in &personal.vocab {
        tables
            .vocab
            .entry(text.clone())
            .or_default()
            .extend(readings.iter().cloned());
    }
    for (reading, words) in &personal.picked {
        tables
            .picked
            .entry(reading.clone())
            .or_default()
            .extend(words.iter().cloned());
    }
    hint.rank = Arc::new(tables);
}

/// 把 keys／left 折進 hint 的 boost 與尾端（P8c 讀取端）。
///
/// 只動 boost 相關的部分：`tail`、pending 的詞面暫時證據、surface／reading／
/// context／clause。`rank`、`blocked`、`lane_bias`、`depth`、`revision` 都只
/// 跟 revision 有關，這裡不碰；[`prepare`](self::prepare) 與
/// [`LearningEngine::refresh_boost`](super::LearningEngine::refresh_boost)
/// 共用這一段，同一組輸入折出來的 boost 逐筆相同。
///
/// `left` 是**已送出的左文文字**（Session 的 `committed`），尾端用
/// [`text_tail`] 算——與寫入端存鍵時同一個函式、同一個來源，兩邊才對得上。
/// 組字中的 units 不是左文：那是正在打的字（顯示的是首選字），拿它的尾巴
/// 當左文鍵永遠對不到任何寫入鍵。
///
/// **先清後折**：開頭把舊 boost 全部清掉再重折。`prepare` 的起點是空 hint
/// （clear 是 no-op）；`refresh_boost` 重用舊 hint 的外殼，而 Session 每鍵都
/// 呼叫它——不清的話，上一鍵的 Surface／Reading 鍵會跨按鍵累積，直到學習
/// 寫入 bump revision 才沒掉。清掉重折後，兩條路徑對同一組輸入等價，與起始
/// hint 有沒有 boost 無關。
pub(super) fn populate_boost(
    hint: &mut LearningHint,
    store: &PersonalStore,
    pending: &[PendingRecord],
    language: LanguageId,
    keys: &str,
    left: &str,
) {
    hint.clear_boosts();
    hint.blocked_language = language;
    let tail = text_tail(language, left);
    hint.tail = tail.clone();
    for record in pending {
        if record.language != language {
            continue;
        }
        hint.add_boost(
            BoostKey::new(BoostKind::Surface, record.surface.as_str()),
            super::events::PENDING_BOOST,
        );
    }
    let Some(ns) = store.languages.get(language.as_str()) else {
        return;
    };

    // 這次可能出現的詞面。
    let buffer = buffer_reading(language, keys);
    let mut surfaces: BTreeSet<&str> = BTreeSet::new();
    if let Some(buffer) = buffer.as_deref() {
        for key in ns.readings.keys() {
            let (reading, surface) = cut(key);
            if reading_matches(language, reading, buffer) {
                surfaces.insert(surface);
            }
        }
    }
    if !tail.is_empty() {
        for key in ns.contexts.keys() {
            let (context, surface) = cut(key);
            if context == tail {
                surfaces.insert(surface);
            }
        }
    }
    // 忘記過的詞不得再靠命名空間的詞面／讀音證據被拉前：tombstone 是使用者
    // 的明確訊號，要蓋過舊的 surface／reading 紀錄（rank 層的資料已在 forget
    // 移除，這裡補上 boost 層）。詞面在 `LearningHint::surface()` 查詢端歸零，
    // 不必每鍵掃整張詞面表；讀音只由未被封鎖的詞面建立，這裡仍是 O(1) 的
    // 封鎖查詢，不會為整張表配置 `BoostKey`。context 是左文尾端的聚合，不屬於
    // 單一詞面，不在這裡過濾。

    let mut readings: BTreeMap<&str, u32> = BTreeMap::new();
    for (key, entry) in &ns.readings {
        let (reading, surface) = cut(key);
        if !surfaces.contains(surface) {
            continue;
        }
        if hint.is_blocked_surface(language, surface) {
            continue;
        }
        if let Some(buffer) = buffer.as_deref() {
            if !reading_matches(language, reading, buffer) {
                continue;
            }
        }
        let slot = readings.entry(reading).or_default();
        *slot = (*slot).max(entry.count);
    }
    for surface in &surfaces {
        let count = ns.surfaces.get(*surface).map_or(0, |entry| entry.count);
        if count == 0 {
            continue;
        }
        hint.add_boost(BoostKey::new(BoostKind::Surface, *surface), boost(count));
    }
    for (reading, count) in readings {
        hint.add_boost(BoostKey::new(BoostKind::Reading, reading), boost(count));
    }

    // 左文：日文的尾端是一個文節，用 clause；其他語言用 context。
    if !tail.is_empty() {
        let total = ns
            .contexts
            .iter()
            .filter(|(key, _)| cut(key).0 == tail)
            .fold(0u32, |sum, (_, entry)| sum.saturating_add(entry.count));
        if total > 0 {
            let kind = if language == LanguageId::Ja {
                BoostKind::Clause
            } else {
                BoostKind::Context
            };
            hint.add_boost(BoostKey::new(kind, tail.as_str()), boost(total));
        }
    }
}

/// 產生一次 hint。
pub(crate) fn prepare(
    store: &PersonalStore,
    pending: &[PendingRecord],
    language: LanguageId,
    keys: &str,
    left: &str,
    revision: u64,
) -> LearningHint {
    let mut hint = LearningHint::none()
        .with_lane_bias(lane_bias(store, language))
        .with_depth(HINT_DEPTH);
    hint.revision = revision;
    // rank 是全域的（對齊 rank_key 讀的 uni／skips／vocab／picked），與語言
    // namespace 無關；在任何 early return 之前折好，引擎一定查得到。
    populate_rank(&mut hint, store);
    for surface in store
        .language_tombstones
        .get(language.as_str())
        .into_iter()
        .flat_map(|words| words.iter().map(String::as_str))
    {
        hint = hint.with_blocked(language, BoostKey::new(BoostKind::Surface, surface));
    }
    for surface in store.tombstones.iter().map(String::as_str) {
        // 舊版全域 tombstone 沒有語言：讀取時對所有語言生效（只讀不寫）。
        hint = hint.with_blocked(LanguageId::Und, BoostKey::new(BoostKind::Surface, surface));
    }
    populate_boost(&mut hint, store, pending, language, keys, left);
    hint
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::personal::PersonalStore;

    #[test]
    fn text_tail_keeps_per_language_lengths() {
        assert_eq!(text_tail(LanguageId::Zh, "我們今天"), "今天");
        assert_eq!(text_tail(LanguageId::Zh, "我"), "我");
        assert_eq!(text_tail(LanguageId::Ja, "きょうは"), "は");
        assert_eq!(text_tail(LanguageId::En, "abcdefghijkl"), "efghijkl");
        assert_eq!(text_tail(LanguageId::Und, "abc"), "abc");
    }

    #[test]
    fn zh_buffer_reading_uses_production_composer() {
        // 大千排列：j＝ㄨ、i＝ㄛ、3＝ˇ；s＝ㄋ、u＝ㄧ。
        assert_eq!(
            buffer_reading(LanguageId::Zh, "ji3"),
            Some("ㄨㄛˇ".to_string())
        );
        assert_eq!(
            buffer_reading(LanguageId::Zh, "ji3su3"),
            Some("ㄨㄛˇ ㄋㄧˇ".to_string())
        );
        // 還沒打完的音節也算讀音的一部分；暫存音節還沒有聲調。
        assert_eq!(
            buffer_reading(LanguageId::Zh, "ji3su"),
            Some("ㄨㄛˇ ㄋㄧ".to_string())
        );
        // 不是單純的注音鍵就不猜。
        assert_eq!(buffer_reading(LanguageId::Zh, "hello"), None);
        assert_eq!(buffer_reading(LanguageId::Zh, "ji3 su3"), None);
        assert_eq!(buffer_reading(LanguageId::Zh, ""), None);
    }

    #[test]
    fn ja_buffer_reading_uses_romaji_composer() {
        assert_eq!(
            buffer_reading(LanguageId::Ja, "kyou"),
            Some("きょう".to_string())
        );
        assert_eq!(
            buffer_reading(LanguageId::Ja, "watasi"),
            Some("わたし".to_string())
        );
        assert_eq!(buffer_reading(LanguageId::Ja, ""), None);
    }

    #[test]
    fn reading_matches_is_suffix_aware() {
        assert!(reading_matches(LanguageId::Zh, "ㄙㄨ", "ㄐㄧˇ ㄙㄨ"));
        assert!(reading_matches(LanguageId::Zh, "ㄐㄧˇ ㄙㄨ", "ㄐㄧˇ ㄙㄨ"));
        assert!(!reading_matches(LanguageId::Zh, "ㄐㄧˇ", "ㄐㄧˇ ㄙㄨ"));
        assert!(reading_matches(LanguageId::Ja, "う", "きょう"));
        assert!(!reading_matches(LanguageId::Ja, "きょ", "きょうは"));
        assert!(reading_matches(LanguageId::En, "abc", "abc"));
        assert!(!reading_matches(LanguageId::En, "abc", "xabc"));
    }

    #[test]
    fn prepare_only_carries_matching_keys() {
        let mut store = PersonalStore::new();
        store.note_language_weighted(LanguageId::Zh, "ㄨㄛˇ", "我", "去", 2, 0);
        store.note_language_weighted(LanguageId::Zh, "ㄋㄧˇ", "你", "去", 1, 0);
        let hint = prepare(&store, &[], LanguageId::Zh, "su3", "去", 0);
        assert_eq!(hint.surface("你"), BOOST_UNIT, "一次命中一千毫成本");
        assert_eq!(
            hint.surface("我"),
            BOOST_LIFT_CAP,
            "左文命中就算可能出現；兩次以上頂到上限"
        );
        assert_eq!(hint.reading("ㄋㄧˇ"), BOOST_UNIT);
        assert_eq!(hint.context("去"), BOOST_LIFT_CAP, "三次命中頂到上限");

        // 換一個左文、換一個緩衝：只留讀音命中的那一個。
        let hint = prepare(&store, &[], LanguageId::Zh, "su3", "你", 0);
        assert_eq!(hint.surface("你"), BOOST_UNIT);
        assert_eq!(hint.surface("我"), 0);
        assert_eq!(hint.context("你"), 0);
    }

    /// boost 的單位與上限都必須跟現行 ranker 相同。
    ///
    /// 這裡同時釘常數與行為：`rank_key` 把 `uni = 1` 折成 [`BOOST_UNIT`]、把
    /// 很大的 `uni` 折成 [`BOOST_LIFT_CAP`]。之後改 ranker 的公式或常數，這個
    /// 測試就會紅。
    #[test]
    fn boost_matches_the_ranker_milli_cost() {
        assert_eq!(BOOST_UNIT, crate::personal::HIT_LIFT);
        assert_eq!(BOOST_LIFT_CAP, crate::personal::LIFT_CAP);

        let mut store = PersonalStore::new();
        store.uni.insert("我".to_string(), 1.0);
        let (_, cost) = store.rank_key("我", "ㄨㄛˇ", 5000);
        assert_eq!(5000 - cost, BOOST_UNIT, "一次命中的 lift");
        store.uni.insert("我".to_string(), 9.0);
        let (_, cost) = store.rank_key("我", "ㄨㄛˇ", 5000);
        assert_eq!(5000 - cost, BOOST_LIFT_CAP, "上限相同");

        assert_eq!(boost(1), BOOST_UNIT);
        assert_eq!(boost(2), BOOST_LIFT_CAP);
        assert_eq!(boost(u32::MAX), BOOST_LIFT_CAP, "不會溢位");
    }

    #[test]
    fn lane_bias_follows_cross_language_counts() {
        let mut store = PersonalStore::new();
        store.cross_language.primary.insert("ja".to_string(), 5);
        store
            .cross_language
            .transitions
            .insert("zh\tja".to_string(), 4);
        store
            .cross_language
            .transitions
            .insert("ja\tzh".to_string(), 9);
        assert!((lane_bias(&store, LanguageId::Ja) - 0.07).abs() < 1e-6);
        assert!((lane_bias(&store, LanguageId::Zh) - 0.045).abs() < 1e-6);
        assert_eq!(lane_bias(&store, LanguageId::En), 0.0);
        assert_eq!(lane_bias(&store, LanguageId::Und), 0.0);
    }

    /// 驗收 4：分語言的 tombstone 只擋自己的語言；legacy 全域擋所有語言。
    #[test]
    fn blocked_is_per_language_with_legacy_global() {
        let mut store = PersonalStore::new();
        store
            .language_tombstones
            .entry(LanguageId::Zh.as_str().to_string())
            .or_default()
            .insert("不要我".to_string());
        let hint = prepare(&store, &[], LanguageId::Zh, "ji3", "", 0);
        let key = BoostKey::new(BoostKind::Surface, "不要我");
        assert!(hint.is_blocked(LanguageId::Zh, &key), "zh 的「不要」擋 zh");
        assert!(
            !hint.is_blocked(LanguageId::Ja, &key),
            "zh 的「不要」不擋 ja"
        );

        let mut store = PersonalStore::new();
        store.tombstones.insert("壞".to_string());
        let hint = prepare(&store, &[], LanguageId::Zh, "ji3", "", 0);
        let key = BoostKey::new(BoostKind::Surface, "壞");
        assert!(hint.is_blocked(LanguageId::Zh, &key));
        assert!(
            hint.is_blocked(LanguageId::Ja, &key),
            "legacy 全域擋所有語言"
        );
        assert!(!hint.is_blocked(LanguageId::Zh, &BoostKey::new(BoostKind::Surface, "好")));
        assert_eq!(hint.revision, 0);
        assert_eq!(hint.depth, HINT_DEPTH);
    }

    /// 乙層等價驗證：固定一份 store，`LearningHint::rank` 與
    /// `personal::Store::rank_key` 的 `(group, lift)` 必須逐項相同。
    ///
    /// 涵蓋釘住（手選 picked、自訂 vocab）、跳過 0/1/3 次、uni 0/0.5/1/9，
    /// 單音節與多音節讀音；至少 200 組。`rank_key` 回 `(group, cost - lift)`，
    /// 所以 `lift = cost - rank_key.1`（cost 選在不會飽和的範圍）。
    #[test]
    fn rank_matches_rank_key() {
        let mut store = PersonalStore::new();
        // uni 0/0.5/1/9 × skips 0/1/3 的詞面。
        let uni_values = [0.0, 0.5, 1.0, 9.0];
        let skip_values = [0u32, 1, 3];
        let mut surfaces: Vec<String> = Vec::new();
        for (ui, uni) in uni_values.iter().enumerate() {
            for (si, skips) in skip_values.iter().enumerate() {
                let surface = format!("詞{ui}_{si}");
                if *uni > 0.0 {
                    store.note_seed(&surface, *uni);
                }
                for _ in 0..*skips {
                    store.note_skip(&surface);
                }
                surfaces.push(surface);
            }
        }
        // 釘住：手選（picked，單音節 ㄋㄧˇ）與自訂詞（vocab，同一讀音）。
        store.note_manual("釘手選", "ㄋㄧˇ", 1);
        store.add_vocab("釘自訂", "ㄋㄧˇ");
        surfaces.push("釘手選".to_string());
        surfaces.push("釘自訂".to_string());

        // 讀音：單音節、多音節、與釘選讀音相同／不同。
        let readings = [
            "ㄋㄧˇ",
            "ㄌㄧˊ",
            "ㄋㄧˇ ㄌㄧˊ",
            "ㄌㄧˊ ㄗㄨㄛˇ ㄚ",
            "ㄗㄨㄛˇ",
        ];
        let costs = [0i32, 7, 1000];

        // rank 是全域的（與 keys／left 無關），空緩衝即可折進所有 rank 鍵。
        let hint = prepare(&store, &[], LanguageId::Zh, "", "", 0);

        let mut compared = 0;
        for surface in &surfaces {
            for reading in readings {
                for cost in costs {
                    let boost = hint.rank(surface, reading);
                    let want = store.rank_key(surface, reading, cost);
                    assert_eq!(
                        boost.group, want.0,
                        "group 不同：surface={surface} reading={reading} cost={cost}"
                    );
                    // want.1 = cost - lift（不飽和），所以 lift = cost - want.1。
                    assert_eq!(
                        boost.lift,
                        cost - want.1,
                        "lift 不同：surface={surface} reading={reading} cost={cost}"
                    );
                    compared += 1;
                }
            }
        }
        assert!(compared >= 200, "至少 200 組，實際 {compared}");
    }

    /// 沒有學習紀錄的鍵：`rank` 回預設 `(group = 1, lift = 0)`，與 `rank_key`
    /// 對未知詞相同。
    #[test]
    fn rank_defaults_match_unknown_word() {
        let store = PersonalStore::new();
        let hint = prepare(&store, &[], LanguageId::Zh, "", "", 0);
        let boost = hint.rank("沒學過", "ㄋㄧˇ");
        assert_eq!(boost.group, 1);
        assert_eq!(boost.lift, 0);
        let want = PersonalStore::new().rank_key("沒學過", "ㄋㄧˇ", 500);
        assert_eq!(boost.group, want.0);
        assert_eq!(boost.lift, 500 - want.1);
    }

    /// P8c：`prepare` 把左文尾端折進 hint（`tail`），boost 掛在這個尾端上；
    /// 空左文的尾端是空字串，context／clause 查不到東西。
    #[test]
    fn prepare_records_the_left_tail() {
        let mut store = PersonalStore::new();
        store.note_language_weighted(LanguageId::Zh, "ㄨㄛˇ", "我", "去", 2, 0);
        let hint = prepare(&store, &[], LanguageId::Zh, "ji3", "去", 0);
        assert_eq!(hint.tail, "去");
        // 尾端命中：context boost 掛在「去」上，boost_lift 讀得到。
        assert_eq!(hint.context("去"), BOOST_LIFT_CAP);
        assert!(hint.boost_lift("我", "ㄨㄛˇ") >= hint.surface("我"));

        let empty = prepare(&store, &[], LanguageId::Zh, "ji3", "", 0);
        assert_eq!(empty.tail, "");
        assert_eq!(empty.context(""), 0, "空尾端不得對到任何 context 鍵");
    }

    /// P8c：`BOOST_TOTAL_CAP` 是兩份單類上限；`boost_lift` 的總量 clamp 在它。
    #[test]
    fn boost_total_cap_bounds_the_sum() {
        assert_eq!(BOOST_TOTAL_CAP, 2 * BOOST_LIFT_CAP);
        let mut store = PersonalStore::new();
        // 左文三次命中：context 頂到單類上限；詞面＋讀音也頂到。
        store.note_language_weighted(LanguageId::Zh, "ㄨㄛˇ", "我", "去", 3, 0);
        let hint = prepare(&store, &[], LanguageId::Zh, "ji3", "去", 0);
        assert_eq!(hint.surface("我"), BOOST_LIFT_CAP);
        assert_eq!(hint.context("去"), BOOST_LIFT_CAP);
        // 三類滿額 = 4500，clamp 到 3000。
        assert_eq!(hint.boost_lift("我", "ㄨㄛˇ"), BOOST_TOTAL_CAP);
    }

    /// P8c：日文的左文尾端是一個字元，boost 掛成 clause（不是 context）；
    /// 尾端相同才命中，換尾端不誤觸。
    ///
    /// 這只驗 `prepare` 算得出 clause；ja 引擎的排序目前不讀 hint（ja 的學習
    /// 排序走 `ja::personal::UnifiedLearning`），接線不改變 ja 順序。
    #[test]
    fn ja_tail_is_one_char_and_uses_clause() {
        let mut store = PersonalStore::new();
        store.note_language_weighted(LanguageId::Ja, "き ょ う", "京", "は", 2, 0);

        let hint = prepare(&store, &[], LanguageId::Ja, "kyou", "は", 0);
        assert_eq!(hint.tail, "は", "日文尾端取最後 1 個字元");
        assert_eq!(hint.clause("は"), BOOST_LIFT_CAP, "尾端命中折成 clause");
        assert_eq!(hint.context("は"), 0, "ja 不折 context");
        // 詞面命中（左文路）：surface boost 照樣有。
        assert_eq!(hint.surface("京"), BOOST_LIFT_CAP);

        // 換尾端：clause 鍵不同，不誤觸。
        let other = prepare(&store, &[], LanguageId::Ja, "kyou", "きょ", 0);
        assert_eq!(other.tail, "ょ", "日文尾端只取最後 1 個字元");
        assert_eq!(other.clause("は"), 0, "不同尾端不得命中");
        assert_eq!(other.clause("ょ"), 0, "尾端沒有紀錄");
    }

    /// 忘記過的詞不能再靠命名空間的詞面／讀音證據拿 boost。
    ///
    /// `forget` 只清 rank 層；命名空間的 surface／reading 還在時，若不看
    /// tombstone 就會把忘記的詞又拉回第一群。context 鍵是左文尾端的聚合，
    /// 不屬於單一詞面，這裡不動它（同一個尾端對所有候選一視同仁）。
    #[test]
    fn forgotten_surface_gets_no_namespace_surface_or_reading_boost() {
        let mut store = PersonalStore::new();
        store.note_language_weighted(LanguageId::Zh, "ㄋㄧˇ", "泥", "去", 2, 0);
        let before = prepare(&store, &[], LanguageId::Zh, "su3", "去", 0);
        assert_eq!(before.surface("泥"), BOOST_LIFT_CAP);
        assert_eq!(before.boost_lift("泥", "ㄋㄧˇ"), BOOST_TOTAL_CAP);

        assert!(store.forget_in(LanguageId::Zh, "泥"));
        let after = prepare(&store, &[], LanguageId::Zh, "su3", "去", 0);
        assert_eq!(after.surface("泥"), 0, "忘記後詞面 boost 必須歸零");
        assert_eq!(after.reading("ㄋㄧˇ"), 0, "忘記後讀音 boost 必須歸零");
        assert_eq!(
            after.context("去"),
            BOOST_LIFT_CAP,
            "context 是尾端聚合，不變"
        );
        assert_eq!(
            after.boost_lift("泥", "ㄋㄧˇ"),
            BOOST_LIFT_CAP,
            "只剩所有候選共用的 context"
        );
    }
}
