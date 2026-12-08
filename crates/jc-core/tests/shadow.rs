//! Phase 4 安全網的公開介面：`SessionConfig::shadow_hypotheses` 與
//! `Session::shadow_diffs()`。
//!
//! 這支只走 crate 外看得到的 API（不碰 `pub(crate) mod engine`），證明
//! 外殼與 eval 也能開 shadow、讀差異。逐鍵比對的內部細節在
//! `src/session/shadow.rs` 的單元測試裡。

use std::sync::Arc;

use jc_core::ja::decode::{JaDecoder, JaWordMatch, JaWordSource};
use jc_core::ja::lexicon::JaEntry;
use jc_core::key::Key;
use jc_core::lattice::{InMemoryLexicon, LexEntry};
use jc_core::session::{Session, SessionConfig};
use jc_core::{KeyCode, Mode};

/// 語料：注音、混打、日文羅馬字與純英文各一輪。
const CORPUS: [&str; 7] = [
    "ji3su3", "su3", ";528 ", "nihon", "washi", "hello", "我hello",
];

fn lexicon() -> InMemoryLexicon {
    let mut lex = InMemoryLexicon::new();
    for (surface, reading, cost) in [
        ("我", "ㄨㄛˇ", 0),
        ("你", "ㄋㄧˇ", 0),
        ("蘇", "ㄙㄨ", 0),
        ("好", "ㄏㄠˇ", 0),
    ] {
        lex.push(LexEntry::new(surface, reading, cost, 0));
    }
    lex
}

/// 空詞源的日文解碼器：只做かな原樣輸出，足夠讓日文 lane 成立。
struct EmptyJaSource;

impl JaWordSource for EmptyJaSource {
    fn longest_reading_units(&self) -> usize {
        0
    }

    fn matches<'a>(
        &'a self,
        _reading: &[char],
        _start: usize,
        _out: &mut dyn FnMut(JaWordMatch<'a>),
    ) {
    }

    fn exact<'a>(&'a self, _reading: &[char]) -> Vec<JaEntry<'a>> {
        Vec::new()
    }

    fn prefixed<'a>(&'a self, _reading: &[char]) -> Vec<JaEntry<'a>> {
        Vec::new()
    }
}

fn config(shadow: bool) -> SessionConfig {
    let mut config = SessionConfig::new(Mode::Mixed);
    config.zh_lexicon = Some(Arc::new(lexicon()));
    config.ja = Some(Arc::new(JaDecoder::new(Arc::new(EmptyJaSource))));
    config.shadow_hypotheses = shadow;
    config
}

fn type_into(session: &mut Session, input: &str) {
    for ch in input.chars() {
        let key = if ch == ' ' {
            Key::new(KeyCode::Space, None, false)
        } else {
            Key::char(ch, false)
        };
        session.press(key);
    }
}

#[test]
fn shadow_defaults_off() {
    assert!(!SessionConfig::default().shadow_hypotheses);
}

#[test]
fn corpus_has_no_shadow_diffs() {
    for input in CORPUS {
        let mut session = Session::new(config(true));
        type_into(&mut session, input);
        let diffs = session.shadow_diffs();
        assert!(
            diffs.is_empty(),
            "{input:?} 有 {} 筆 shadow 差異：{diffs:?}",
            diffs.len()
        );
    }
}

#[test]
fn shadow_off_changes_nothing() {
    for input in CORPUS {
        let mut off = Session::new(config(false));
        type_into(&mut off, input);
        assert!(off.shadow_diffs().is_empty());
        assert_eq!(off.shadow_compared(), 0, "關閉時不得比對任何按鍵");

        let mut on = Session::new(config(true));
        type_into(&mut on, input);
        assert_eq!(off.preedit(), on.preedit(), "{input:?} 的 preedit 不同");
        assert_eq!(off.commit(), on.commit(), "{input:?} 的 commit 不同");
    }
}
