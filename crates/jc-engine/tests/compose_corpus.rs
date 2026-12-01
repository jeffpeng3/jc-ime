//! `tests/corpus/compose.txt` 的結構檢查。
//!
//! 語料是 compose-* 系列的共同驗收輸入；這裡只鎖住格式與必要覆蓋，不執行
//! 引擎。真正的行為比對由 `scripts/behavior-diff.sh` 跑兩顆引擎完成。

use std::collections::BTreeSet;

const CORPUS: &str = include_str!("corpus/compose.txt");

fn cases() -> Vec<(&'static str, &'static str)> {
    CORPUS
        .lines()
        .filter_map(|raw| {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (name, keys) = line.split_once('|')?;
            Some((name.trim(), keys.trim()))
        })
        .collect()
}

fn keys_of(name: &str) -> Option<&'static str> {
    cases()
        .into_iter()
        .find_map(|(case, keys)| (case == name).then_some(keys))
}

fn known_token(token: &str) -> bool {
    if !(token.starts_with('<') && token.ends_with('>')) {
        return !token.is_empty();
    }
    let name = token[1..token.len() - 1].to_ascii_lowercase();
    if matches!(
        name.as_str(),
        "left"
            | "right"
            | "up"
            | "down"
            | "home"
            | "end"
            | "pgup"
            | "pageup"
            | "pgdn"
            | "pagedown"
            | "tab"
            | "shift-tab"
            | "shifttab"
            | "backtab"
            | "enter"
            | "return"
            | "esc"
            | "escape"
            | "bs"
            | "backspace"
            | "del"
            | "delete"
            | "space"
            | "convert"
            | "nonconvert"
            | "idle"
            | "commit"
    ) {
        return true;
    }
    if let Some(rest) = name.strip_prefix("select:") {
        return rest.parse::<usize>().is_ok();
    }
    if let Some(rest) = name.strip_prefix("left-ratio:") {
        let Some((numerator, denominator)) = rest.split_once('/') else {
            return false;
        };
        return numerator.parse::<u64>().is_ok()
            && denominator.parse::<u64>().is_ok_and(|value| value > 0);
    }
    if let Some(rest) = name.strip_prefix("left-tail:") {
        return rest.parse::<u64>().is_ok();
    }
    if let Some(rest) = name.strip_prefix('f') {
        return rest
            .parse::<u8>()
            .is_ok_and(|number| (1..=24).contains(&number));
    }
    false
}

#[test]
fn corpus_has_enough_cases_and_every_line_has_keys() {
    let cases = cases();
    assert!(
        cases.len() >= 177,
        "語料只剩 {} 條，低於交付的 177 條",
        cases.len()
    );
    assert!(cases
        .iter()
        .all(|(name, keys)| !name.is_empty() && !keys.is_empty()));
}

#[test]
fn case_names_are_unique() {
    let mut seen = BTreeSet::new();
    for (name, _) in cases() {
        assert!(seen.insert(name), "案例名稱重複：{name}");
    }
}

#[test]
fn every_token_uses_the_documented_syntax() {
    for (name, keys) in cases() {
        for token in keys.split_whitespace() {
            assert!(known_token(token), "{name} 有不認得的 token：{token:?}");
        }
    }
}

#[test]
fn required_japanese_phrases_are_present() {
    for phrase in [
        "watashi",
        "kyouhaiitenki",
        "tachibana",
        "gakkou",
        "shinbun",
        "kitte",
        "ryokou",
    ] {
        let name = format!("ja-basic-{phrase}");
        assert_eq!(keys_of(&name), Some(phrase), "缺少 {name}");
    }
}

#[test]
fn japanese_insert_cases_cover_ratio_tail_and_start_positions() {
    let cases = cases();
    let count = cases
        .iter()
        .filter(|(name, _)| name.starts_with("ja-insert-"))
        .count();
    assert_eq!(count, 70, "插入案例應為 7 句 x (3 位置 x 3 字串 + 開頭)");
    for (name, keys) in cases {
        if !name.starts_with("ja-insert-") {
            continue;
        }
        let position = if name.contains("-p33-") {
            "<left-ratio:1/3>"
        } else if name.contains("-p50-") {
            "<left-ratio:1/2>"
        } else if name.contains("-ptail-") {
            "<left-tail:1>"
        } else if name.contains("-start-") {
            "<left-ratio:0/1>"
        } else {
            panic!("{name} 沒有可辨認的位置")
        };
        assert!(
            keys.contains(position),
            "{name} 沒有用 {position} 移動游標：{keys}"
        );
    }
}

#[test]
fn japanese_delete_cases_cover_one_to_three_backspaces() {
    let cases = cases();
    let deletes = cases
        .iter()
        .filter(|(name, _)| name.starts_with("ja-delete-"))
        .collect::<Vec<_>>();
    assert_eq!(deletes.len(), 63, "刪除案例應為 7 句 x 3 位置 x 1..3 次");
    for (name, keys) in deletes {
        let count = keys.matches("<bs>").count();
        assert!(
            (1..=3).contains(&count),
            "{name} 的 Backspace 次數是 {count}：{keys}"
        );
    }
}

#[test]
fn selection_cases_cover_first_second_and_after_actions() {
    assert_eq!(
        keys_of("ja-select-first"),
        Some("watashi <down> <select:0>")
    );
    assert_eq!(
        keys_of("ja-select-second"),
        Some("watashi <down> <select:1>")
    );
    for name in [
        "ja-select-type-after",
        "ja-select-bs-after",
        "ja-select-consecutive",
        "ja-select-enter",
        "ja-select-enter-twice",
        "zh-select-first",
        "zh-select-second",
        "zh-select-type-after",
        "zh-select-bs-after",
        "zh-select-consecutive",
    ] {
        assert!(keys_of(name).is_some(), "缺少選字案例 {name}");
    }
}

#[test]
fn zh_and_mixed_cases_cover_required_sequences() {
    assert_eq!(keys_of("zh-5k4ek4"), Some("5k4ek4"));
    assert_eq!(keys_of("zh-ji3"), Some("ji3"));
    assert_eq!(keys_of("zh-su3"), Some("su3"));
    assert_eq!(keys_of("zh-5k4ek4-insert-ji3"), Some("5k ji3 4ek4"));
    assert_eq!(keys_of("zh-5k4ek4-insert-ji3-mid2"), Some("5k4 ji3 ek4"));
    assert_eq!(keys_of("zh-ji394su3"), Some("ji394su3"));
    assert_eq!(keys_of("mixed-zh-en"), Some("ji3 hello"));
    assert_eq!(keys_of("mixed-zh-ja"), Some("ji3 watashi"));
}

#[test]
fn english_and_special_keys_are_present() {
    for (name, keys) in [
        ("en-hello", "hello"),
        ("en-this", "this"),
        ("en-case", "case"),
        ("en-hellp", "hellp"),
    ] {
        assert_eq!(keys_of(name), Some(keys), "缺少 {name}");
    }
    let all = cases()
        .iter()
        .map(|(_, keys)| *keys)
        .collect::<Vec<_>>()
        .join(" ");
    for token in [
        "<convert>",
        "<f6>",
        "<f7>",
        "<f8>",
        "<esc>",
        "<enter>",
        "<right>",
        "<down>",
        "<left-ratio:1/3>",
        "<left-ratio:1/2>",
        "<left-tail:1>",
        "<left-ratio:0/1>",
    ] {
        assert!(all.contains(token), "語料沒有用到 {token}");
    }
}
