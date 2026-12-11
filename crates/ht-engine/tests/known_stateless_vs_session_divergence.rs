//! 釘住既知分歧：stateless 整句解碼與 Session 視窗解碼的 top-1。
//!
//! 機制、影響面與「修 vs 釘」的建議見 `docs/port/testing.md` 的
//! 「視窗解碼與 stateless n-best 的既知分歧（釘住）」一節，與 2026-12-12 的
//! parity-stateless 診斷（`/tmp/opencode/parity-stateless-result.md`，未進版控）：
//!
//! * stateless（`ht-cli bopomola` 的 `ZhConverter::nbest`）把整句讀音一次丟進
//!   `Decoder::nbest`，整句 bigram 上下文。
//! * Session（`ht-cli replay` 的引擎實際路徑）每鍵只重解「尾巴 4 音節＋左上下文
//!   2 音節」的視窗（`rebuild_zh_inner`、`ZH_WINDOW_SYLLABLES=4`、
//!   `ZH_WINDOW_CONTEXT=2`），視窗外的前綴片段釘住沿用、`stitch_segments` 接回。
//! * 到/道、鍵/件 在看不見整句的視窗裡決定，釘住後整句上下文反轉不了。
//!
//! 1151 題評測中只有這 3 題分歧（top1_ok 口徑；picks_per100 影響 −0.03）。
//! 這些期望值是**刻意釘住**，不是 bug 修好後的結果；要消除分歧的正解是
//! 「settle/commit 時整句重解一次」（一次性，非逐鍵），屬延遲／準度的產品
//! 決策，尚未做。資料（LM）或視窗參數改動讓這 3 題翻轉時，先重跑診斷確認
//! 是資料輪還是行為變更，再動期望值。

use ht_core::decode::{Decoder, Locks, DEFAULT_BEAM};
use ht_core::lattice::Lattice;
use ht_core::score::LmScorer;
use ht_core::session::Session;
use ht_core::{Key, Mode};

mod support;

/// 一題釘住：評測集 id、讀音、正解（stateless top1 應等於它）、
/// Session 顯示（釘住值，與正解不同是預期的）。
struct Pinned {
    id: &'static str,
    reading: &'static str,
    gold: &'static str,
    session_display: &'static str,
}

/// 2026-12-12 診斷的 3 題（`/mnt/work/jc/eval/bopomola`，lm `ed41faf9`）。
/// 讀音與正解取自評測檔；Session 顯示是 `replay` 實測的目前值。
const PINNED: &[Pinned] = &[
    Pinned {
        id: "dev/user-reported/120",
        reading: "ㄕㄨㄛ ㄕˋ ㄊㄚ ㄗㄨㄛˋ ㄉㄜ˙ ㄧ ㄐㄧㄢˋ ㄅㄨˋ ㄕㄨˇ ㄐㄧㄠˇ ㄅㄣˇ",
        gold: "說是他做的一鍵部署腳本",
        session_display: "說是他做的一件部署腳本",
    },
    Pinned {
        id: "dev/homophones/56",
        reading: "ㄨㄛˇ ㄨㄣˋ ㄉㄠˋ ㄌㄜ˙ ㄗㄨㄟˋ ㄒㄧㄣ ㄉㄜ˙ ㄒㄧㄠ ㄒㄧˊ",
        gold: "我問到了最新的消息",
        session_display: "我問道了最新的消息",
    },
    Pinned {
        id: "dev/homophones/57",
        reading: "ㄌㄠˇ ㄕ ㄨㄣˋ ㄉㄠˋ ㄕㄟˊ ㄓ ㄉㄠˋ ㄉㄚˊ ㄢˋ",
        gold: "老師問道誰知道答案",
        session_display: "老師問到誰知道答案",
    },
];

/// stateless 整句解碼的 top1；重現 `ht-cli bopomola` 的
/// `ZhConverter::nbest(reading, 32)` 呼叫列（同詞典／ctx／LM／beam／評分器，
/// `crates/ht-cli/src/converter.rs`）。
fn stateless_top1(data: &ht_engine::loader::EngineData, reading: &str) -> Option<String> {
    let resources = &data.zh;
    let syllables = ht_core::zh::syllable::parse_reading(reading);
    if syllables.is_empty() {
        return None;
    }
    let units: Vec<&str> = syllables.iter().map(|s| s.as_str()).collect();
    let lattice = Lattice::build(&units, &resources.lexicon, &resources.ctx).ok()?;
    let scorer = resources
        .lm
        .as_deref()
        .filter(|lm| lm.bigrams() > 0)
        .map(|lm| LmScorer::new(&resources.ctx, lm));
    let (hypotheses, _) = match scorer.as_ref() {
        Some(scorer) => {
            let mut decoder = Decoder::new(&resources.lexicon, &resources.ctx).with_scorer(scorer);
            decoder.beam = DEFAULT_BEAM;
            decoder.nbest(&lattice, &Locks::new(), false, 32)
        }
        None => {
            let decoder = Decoder::new(&resources.lexicon, &resources.ctx);
            decoder.nbest(&lattice, &Locks::new(), false, 32)
        }
    };
    hypotheses.first().map(|hypothesis| hypothesis.text.clone())
}

/// Session 引擎實際路徑的顯示；與 `ht-cli replay` 同參數
/// （`session_config(Mixed)`、`max_candidates=32`、`learning=false`）、
/// 按鍵序列與 `replay_cmd::type_reading`／`zh_reading_rules.rs` 相同。
fn session_display(data: &ht_engine::loader::EngineData, reading: &str) -> String {
    let mut config = data.session_config(Mode::Mixed);
    config.max_candidates = 32;
    config.learning = false;
    let mut session = Session::new(config);
    let keyboard = ht_core::zh::keyboard::Keyboard::standard();
    for syllable in ht_core::zh::syllable::parse_reading(reading) {
        let keys = keyboard.keys(&syllable).expect("音節應該有對應按鍵");
        for ch in keys.chars() {
            session.press(Key::char(ch, false));
        }
    }
    session.preedit()
}

/// 既知分歧釘住：3 題各驗 (a) stateless top1＝正解、(b) Session 顯示＝釘住值。
#[test]
fn known_stateless_vs_session_divergence() {
    // 與 `replay` 相同：日文神經模型與本測試無關，關掉避免多載一份模型。
    if std::env::var_os(ht_engine::loader::JA_NEURAL_ENV).is_none() {
        std::env::set_var(ht_engine::loader::JA_NEURAL_ENV, "off");
    }
    let Some(data) = support::data() else {
        ht_testdata::skip_missing!("缺少測試資料：HT_TESTDATA");
    };
    // 資料根的 `models/` 會被 `load_engine_data` 裝上 zh-select，而
    // `Decoder::nbest` 內部會呼叫 `rerank_nbest` 重排。評測路徑
    // （`replay`／`bopomola`）為可重現都關掉模型；這裡一併關，釘住值才不依賴
    // 模型檔。
    ht_engine::loader::disable_select_model();

    for case in PINNED {
        // (a) 評測路徑（整句解碼）：top1 必須等於正解。
        let top1 = stateless_top1(data, case.reading);
        assert_eq!(
            top1.as_deref(),
            Some(case.gold),
            "{}：stateless n-best top1 應為 {:?}（整句解碼是對的），實際 {:?}。\
             注意：這不是 bug 修好後的期望，是刻意釘住；Session 的視窗解碼\
             （尾巴 4 音節＋左上下文 2 音節、前綴釘住）與整句解碼不同；要消除\
             分歧需做「settle/commit 時整句重解一次」，見 \
             docs/port/testing.md「視窗解碼與 stateless n-best 的既知分歧（釘住）」。",
            case.id,
            case.gold,
            top1.as_deref().unwrap_or("(無候選)"),
        );
        // (b) 引擎實際路徑（Session）：顯示必須等於釘住值；與正解不同是預期。
        let display = session_display(data, case.reading);
        assert_eq!(
            display, case.session_display,
            "{}：Session 的 preedit 應為釘住值 {:?}（與正解 {:?} 不同是預期的\
             既知分歧），實際 {:?}。注意：這不是 bug 修好後的期望，是刻意釘住；\
             視窗釘住前綴導致整句上下文反轉不了，要改需做「settle/commit 時\
             整句重解一次」，見 docs/port/testing.md\
             「視窗解碼與 stateless n-best 的既知分歧（釘住）」。",
            case.id, case.session_display, case.gold, display,
        );
    }
}
