//! 長 ASCII run 尾巴接多位元組字元時的 panic 回歸。
//!
//! `long_run_zh_boundary` 與 `zh_syllable_start` 以前把 `low..body_end`
//! 當成 byte 位移逐一切片，尾巴 8 bytes 內出現全形字、注音、かな、漢字或
//! 日文標點就會踩到非字元邊界而 abort。這裡走真實 `Session::press`，只要求
//! 不 panic，字面內容仍留在組字裡。

use std::sync::Arc;

use jc_core::key::Key;
use jc_core::lattice::{InMemoryLexicon, LexEntry};
use jc_core::session::{Session, SessionConfig};
use jc_core::{KeyCode, Mode};

fn session() -> Session {
    let mut lexicon = InMemoryLexicon::new();
    for (surface, reading) in [
        ("你", "ㄋㄧˇ"),
        ("我", "ㄨㄛˇ"),
        ("是", "ㄕˋ"),
        ("台", "ㄊㄞˊ"),
        ("灣", "ㄨㄢˊ"),
    ] {
        lexicon.push(LexEntry::new(surface, reading, 0, 0));
    }
    let mut config = SessionConfig::new(Mode::Mixed);
    config.zh_lexicon = Some(Arc::new(lexicon));
    Session::new(config)
}

fn press_keys(session: &mut Session, keys: &str) -> String {
    let mut preedit = String::new();
    for ch in keys.chars() {
        preedit = session.press(Key::char(ch, false)).preedit;
    }
    preedit
}

fn assert_utf8_tail_survives(tail: &str) {
    let mut session = session();
    let keys = format!("{}{}su3", "z".repeat(30), tail);
    let preedit = press_keys(&mut session, &keys);
    assert!(
        !preedit.is_empty(),
        "尾巴 {tail:?} 讓整個組字消失：{preedit:?}"
    );
    assert!(
        preedit.contains(&"z".repeat(30)),
        "尾巴 {tail:?} 把長 run 的字面弄丟：{preedit:?}"
    );
}

#[test]
fn fullwidth_tail_after_long_ascii_run_does_not_panic() {
    for tail in ["０", "ｔ", "９"] {
        assert_utf8_tail_survives(tail);
    }
}

#[test]
fn bopomofo_and_kana_tail_after_long_ascii_run_does_not_panic() {
    for tail in ["ˇ", "ㄝ", "、", "かな", "漢字"] {
        assert_utf8_tail_survives(tail);
    }
}

#[test]
fn multibyte_tail_with_enter_does_not_panic() {
    for tail in ["０", "ˇ", "、", "かな", "漢字"] {
        let mut session = session();
        let keys = format!("{}{}su3", "z".repeat(30), tail);
        press_keys(&mut session, &keys);
        session.press(Key::new(KeyCode::Enter, None, false));
    }
}

#[test]
fn fuzz_long_run_with_multibyte_keys_never_panics() {
    const ALPHABET: &[char] = &[
        '０', 'ｔ', '９', '、', 'ˇ', 'ㄝ', 'か', 'な', '漢', '字', 'z', 'a', 's', 'u', '3', '4',
        '6', '7', ' ', '\'', '/', ';', 'm',
    ];
    let mut state = 0x1234_5678_u64;
    let mut next = || {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        (state >> 33) as usize
    };
    for _ in 0..250 {
        let mut session = session();
        let len = 4 + next() % 36;
        for index in 0..len {
            if index % 13 == 12 {
                session.press(Key::new(KeyCode::Enter, None, false));
                continue;
            }
            let ch = ALPHABET[next() % ALPHABET.len()];
            session.press(Key::char(ch, false));
        }
    }
}
