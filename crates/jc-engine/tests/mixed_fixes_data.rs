//! R21 用出貨詞典鎖住英文／羅馬字判定。
//!
//! 合成詞典只看得到測試自己放的詞；這裡用 `load_engine_data` 的真實
//! `english/words.bin`，確保 `case` 不會被 `ca`＋`se` 的かな切分贏過。

use jc_core::key::Key;
use jc_core::session::Session;
use jc_core::{KeyCode, Mode};

mod support;

fn key(code: KeyCode) -> Key {
    Key::new(code, None, false)
}

fn type_text(session: &mut Session, text: &str) {
    for ch in text.chars() {
        session.press(Key::char(ch, false));
    }
}

#[test]
fn r21_real_dictionary_word_resolution() {
    let Some(data) = support::data() else {
        jc_testdata::report_missing("缺少測試資料：JC_TESTDATA");
        return;
    };
    for (input, want) in [
        ("case", "case"),
        ("hello", "hello"),
        ("ca", "か"),
        ("se", "せ"),
        ("hellp", "hellp"),
    ] {
        let mut session = Session::new(data.session_config(Mode::Mixed));
        type_text(&mut session, input);
        assert_eq!(session.preedit(), want, "{input} 的顯示");
        let opened = session.press(key(KeyCode::Down));
        let list: Vec<&str> = opened
            .candidates
            .iter()
            .map(|candidate| candidate.surface.as_str())
            .collect();
        eprintln!(
            "R21 real {input}: preedit={:?} candidates={list:?}",
            opened.preedit
        );
        if input == "case" {
            assert!(list.contains(&"かせ"), "case 候選要能選日文：{list:?}");
        }
        if input == "ca" {
            assert!(list.contains(&"ca"), "ca 候選要能選回原始輸入：{list:?}");
        }
        if input == "hellp" {
            assert!(
                list.iter().any(|surface| surface
                    .chars()
                    .any(|ch| ('\u{3040}'..='\u{30ff}').contains(&ch))),
                "hellp 候選要能選日文解析：{list:?}"
            );
        }
    }
}
