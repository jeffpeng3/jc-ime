//! 注音讀音容錯規則的出貨行為：三聲變調、輕聲、模糊音與只打聲母的前綴
//! 候選。全部走引擎實際路徑（`load_engine_data` → `Session::press`），用
//! 真實詞庫鎖住使用者看得到的候選順序。

use jc_core::session::Session;
use jc_core::{Key, Mode};

mod support;

fn session(data: &jc_engine::loader::EngineData) -> Session {
    Session::new(data.session_config(Mode::Mixed))
}

fn type_reading(session: &mut Session, reading: &str) {
    let keyboard = jc_core::zh::keyboard::Keyboard::standard();
    for syllable in jc_core::zh::syllable::parse_reading(reading) {
        let keys = keyboard.keys(&syllable).expect("音節應該有對應按鍵");
        for ch in keys.chars() {
            session.press(Key::char(ch, false));
        }
    }
}

fn surfaces(session: &Session) -> Vec<String> {
    session
        .candidates()
        .iter()
        .map(|candidate| candidate.surface.clone())
        .collect()
}

/// 打出完整讀音，回傳候選字面；缺資料時回 `None` 讓呼叫端跳過。
fn candidates_for(reading: &str) -> Option<(Vec<String>, String)> {
    let data = support::data().or_else(|| {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        None
    })?;
    let mut session = session(data);
    type_reading(&mut session, reading);
    Some((surfaces(&session), session.preedit().to_string()))
}

fn position(reading: &str, want: &str) -> Option<usize> {
    let (candidates, preedit) = candidates_for(reading)?;
    let at = candidates.iter().position(|surface| surface == want);
    assert!(
        at.is_some(),
        "打 {reading:?} 應能選到 {want:?}：preedit={preedit:?} 前10={:?}",
        &candidates[..candidates.len().min(10)]
    );
    at
}

/// 三聲變調：使用者照念法打 `ㄓㄚˊ ㄧㄢˇ`，詞庫讀音是 `ㄓㄚˇ ㄧㄢˇ`。
#[test]
fn tone3_sandhi_finds_the_word() {
    for (typed, want) in [
        ("ㄓㄚˊ ㄧㄢˇ", "眨眼"),
        ("ㄒㄧㄠˊ ㄐㄧㄝ˙", "小姐"),
        ("ㄓㄢˊ ㄌㄢˊ ㄍㄨㄢˇ", "展覽館"),
    ] {
        let Some(at) = position(typed, want) else {
            return;
        };
        assert!(at <= 2, "變調候選 {want:?} 應排在前三名，實際第 {at} 名");
    }
}

/// 本調不能被變調回推擠掉：計算機、朋友、知道都應維持原本第一名。
#[test]
fn exact_tone_readings_stay_first() {
    for typed in [
        "ㄐㄧˋ ㄙㄨㄢˋ ㄐㄧ",
        "ㄆㄥˊ ㄧㄡˇ",
        "ㄆㄥˊ ㄧㄡ˙",
        "ㄓ ㄉㄠˋ",
    ] {
        let Some((candidates, preedit)) = candidates_for(typed) else {
            return;
        };
        assert_eq!(
            candidates.first().map(String::as_str),
            Some(preedit.as_str()),
            "打 {typed:?} 的顯示字必須是第一候選"
        );
    }
    // 具體字面：計算機、朋友、知道各自排第一。
    for (typed, want) in [
        ("ㄐㄧˋ ㄙㄨㄢˋ ㄐㄧ", "計算機"),
        ("ㄆㄥˊ ㄧㄡˇ", "朋友"),
        ("ㄆㄥˊ ㄧㄡ˙", "朋友"),
        ("ㄓ ㄉㄠˋ", "知道"),
    ] {
        let Some(at) = position(typed, want) else {
            return;
        };
        assert_eq!(at, 0, "本調 {want:?} 應排第一，實際第 {at} 名");
    }
}

/// 輕聲回推：詞庫只有 `知道 ㄓ ㄉㄠˋ`，打輕聲尾仍要能選到。
#[test]
fn neutral_tone_finds_the_word() {
    let Some(at) = position("ㄓ ㄉㄠ˙", "知道") else {
        return;
    };
    assert!(at <= 2, "輕聲候選 知道 應排在前三名，實際第 {at} 名");
}

/// 一／不的變調候選要排在前面。
#[test]
fn yi_bu_sandhi_candidates_rank_front() {
    for typed in ["ㄧ ㄉㄧㄢˋ", "ㄧˊ ㄉㄧㄢˋ", "ㄧˋ ㄉㄧㄢˋ"] {
        let Some(at) = position(typed, "一店") else {
            return;
        };
        assert!(at <= 4, "打 {typed:?} 的 一店 應排在前五名，實際第 {at} 名");
    }
    // 不：詞庫本來就有 ㄅㄨˊ／ㄅㄨˋ 兩種讀音，變調候選都要能選到。
    for typed in ["ㄅㄨˊ ㄕˋ", "ㄅㄨˋ ㄕˋ"] {
        let Some(at) = position(typed, "不是") else {
            return;
        };
        assert!(at <= 4, "打 {typed:?} 的 不是 應排在前五名，實際第 {at} 名");
    }
}

/// 模糊音：`ㄓㄨㄥ` 打成 `ㄗㄨㄥ` 仍要能選到「中」，且排在前三名。
#[test]
fn fuzzy_typo_finds_the_word() {
    let Some(at) = position("ㄗㄨㄥ", "中") else {
        return;
    };
    assert!(at <= 2, "模糊音候選 中 應排在前三名，實際第 {at} 名");
}

/// 只打聲母：直接給前綴相容候選，不是預測列。
#[test]
fn bare_initial_gives_prefix_candidates() {
    let Some((candidates, _)) = candidates_for("ㄓ") else {
        return;
    };
    assert!(
        candidates.iter().any(|surface| surface == "之"),
        "只打 ㄓ 應有前綴相容候選 之，實際前10={:?}",
        &candidates[..candidates.len().min(10)]
    );
    // 預測列是 BopoMola 的概念；jc 這裡只有一般候選，第一項應是漢字。
    assert!(
        candidates
            .first()
            .is_some_and(|surface| surface.chars().all(|ch| !ch.is_ascii())),
        "前綴候選第一項應是漢字，實際 {:?}",
        candidates.first()
    );
}
