//! Phase 4 安全網的公開介面：`SessionConfig::shadow_hypotheses`、
//! `Session::shadow_diffs()` 與 `Session::shadow_diff_counts()`。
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

/// 語料：注音、混打、日文羅馬字、跨 lane 各一輪；用 production 預設
/// `max_candidates`（200）。
///
/// 第三欄代表打完之後再補一個左方向鍵；具名鍵不比對，只驗它不會記差異。
/// 第二欄的 `\n` 代表按 Enter 後 `commit()`（日文 commit 後接著打注音）。
const CORPUS: [(&str, &str, bool); 11] = [
    ("ji3su3", "ji3su3", false),
    ("su3", "su3", false),
    (";528 ", ";528 ", false),
    ("ji3su3 <left>", "ji3su3", true),
    ("n", "n", false),
    ("hello", "hello", false),
    ("hello+su3", "hellosu3", false),
    ("我hello", "我hello", false),
    ("日文 commit 後 su3", "watashi\nsu3", false),
    ("watashi", "watashi", false),
    ("washi", "washi", false),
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
        if ch == '\n' {
            session.press(Key::new(KeyCode::Enter, None, false));
            let _ = session.commit();
            continue;
        }
        let key = if ch == ' ' {
            Key::new(KeyCode::Space, None, false)
        } else {
            Key::char(ch, false)
        };
        session.press(key);
    }
}

fn run_case(session: &mut Session, input: &str, left: bool) {
    type_into(session, input);
    if left {
        session.press(Key::new(KeyCode::ArrowLeft, None, false));
    }
}

#[test]
fn shadow_defaults_off() {
    assert!(!SessionConfig::default().shadow_hypotheses);
}

/// 驗收：語料九條，surface／units／candidates 三類差異全部為 0。
#[test]
fn corpus_has_no_shadow_diffs() {
    for (label, input, left) in CORPUS {
        let mut session = Session::new(config(true));
        run_case(&mut session, input, left);
        let counts = session.shadow_diff_counts();
        assert_eq!(
            counts.surface,
            0,
            "{label:?} 有 surface 差異：{:#?}",
            session.shadow_diffs()
        );
        assert_eq!(
            counts.units,
            0,
            "{label:?} 有 units 差異：{:#?}",
            session.shadow_diffs()
        );
        assert_eq!(
            counts.candidates,
            0,
            "{label:?} 有 candidates 差異：{:#?}",
            session.shadow_diffs()
        );
        assert_eq!(counts.total(), 0, "{label:?} 三類差異合計不是 0");
        assert!(
            session.shadow_diffs().is_empty(),
            "{label:?} 有差異：{:#?}",
            session.shadow_diffs()
        );
    }
}

/// 比對真的跑過：注音與日文 lane 都有比到按鍵，不是空測試。
#[test]
fn corpus_actually_compares_keys() {
    let mut total = 0;
    for (_, input, left) in CORPUS {
        let mut session = Session::new(config(true));
        run_case(&mut session, input, left);
        total += session.shadow_compared();
    }
    assert!(total > 0, "語料一條都沒比到，測試是空的");

    // `ji3su3` 六鍵全部在注音 lane，每鍵都比對。
    let mut session = Session::new(config(true));
    type_into(&mut session, "ji3su3");
    assert_eq!(session.shadow_compared(), 6);

    // 日文 lane 的語料也真的比到按鍵。
    let mut session = Session::new(config(true));
    type_into(&mut session, "washi");
    assert!(session.shadow_compared() >= 1);

    // 日文 commit 後打 su3：混打管線把注音鍵轉成漢字，lane 判斷修正後
    // 這些鍵要被比對（修正前整段被判成 ascii 而跳過）。
    let mut session = Session::new(config(true));
    type_into(&mut session, "watashi\nsu3");
    assert!(
        session.shadow_compared() > 3,
        "日文鍵 + 注音鍵都要比到，實際 {}",
        session.shadow_compared()
    );
}

#[test]
fn shadow_off_changes_nothing() {
    for (label, input, left) in CORPUS {
        let mut off = Session::new(config(false));
        run_case(&mut off, input, left);
        assert!(off.shadow_diffs().is_empty(), "{label:?}");
        assert_eq!(
            off.shadow_diff_counts().total(),
            0,
            "{label:?} 關閉時不得記任何差異"
        );
        assert_eq!(off.shadow_compared(), 0, "{label:?} 關閉時不得比對任何按鍵");

        let mut on = Session::new(config(true));
        run_case(&mut on, input, left);
        assert_eq!(off.preedit(), on.preedit(), "{label:?} 的 preedit 不同");
        assert_eq!(off.commit(), on.commit(), "{label:?} 的 commit 不同");
    }
}
