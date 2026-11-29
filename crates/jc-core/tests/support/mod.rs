//! 整合測試共用的真實資料 fixture。
//!
//! 每個 test binary 只解碼一次日文 pack、只建一次注音 lexicon／LM；案例
//! 之間只共用不可變的 `Arc` 資料，`Session` 與 personal store 一律新建。

#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use jc_core::ja::decode::JaDecoder;
use jc_core::lattice::{InMemoryLexicon, LexEntry};
use jc_core::score::{probability_cost, BigramLm, ScoreContext, ZhLm};
use jc_core::session::{Session, SessionConfig};
use jc_core::Mode;

/// 出貨的日文詞典 pack 相對路徑。
pub const JA_PACK: &str = "packs/ja-lexicon-mozc-v2.pack";

/// 日文 pack 的絕對路徑；資料不存在時回傳 `None`。
pub fn ja_pack_path() -> Option<PathBuf> {
    jc_testdata::path(JA_PACK)
}

/// 共用的日文 decoder，帶 v2 context 連接矩陣；整個 test binary 只解碼一次。
///
/// 需要助詞改寫等設定的案例自行 clone 再套用，不動到共用基底。
pub fn ja_decoder() -> Option<Arc<JaDecoder>> {
    static CACHE: OnceLock<Option<Arc<JaDecoder>>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let path = ja_pack_path()?;
            JaDecoder::open_with_context(path).ok().map(Arc::new)
        })
        .clone()
}

/// 共用 decoder 的獨立副本，可再加測試專屬設定。
pub fn ja_decoder_copy() -> Option<JaDecoder> {
    ja_decoder().map(|decoder| (*decoder).clone())
}

/// 注音 lexicon 與 bigram LM，建立後不再改寫。
pub struct ZhFixture {
    /// 固定詞典。
    pub lexicon: Arc<InMemoryLexicon>,
    /// bigram 語言模型。
    pub lm: Arc<ZhLm>,
}

impl ZhFixture {
    /// 為單一案例建立 session；personal store 每次都是新的。
    pub fn session(&self, mode: Mode, with_lm: bool) -> Session {
        let mut config = SessionConfig::new(mode);
        config.zh_lexicon = Some(Arc::clone(&self.lexicon));
        config.zh_ctx = Some(ScoreContext {
            unknown_cost: 30_000,
            ..ScoreContext::default()
        });
        if with_lm {
            config.zh_lm = Some(Arc::clone(&self.lm));
        }
        Session::new(config)
    }
}

/// 共用的注音 fixture；出貨資料不存在時回傳 `None`。
pub fn zh_fixture() -> Option<&'static ZhFixture> {
    static CACHE: OnceLock<Option<ZhFixture>> = OnceLock::new();
    CACHE.get_or_init(load_zh_fixture).as_ref()
}

/// 用出貨版面建立一次 lexicon／LM。
fn load_zh_fixture() -> Option<ZhFixture> {
    let root = jc_testdata::root()?;
    // 出貨版面：詞典在 build-zh/、bigram 在 build-zh-bigram/。
    if !root.join("build-zh-bigram/manifest.json").is_file() {
        return None;
    }
    let bundle =
        jc_data::zh::Bundle::open_split(root.join("build-zh"), root.join("build-zh-bigram"))
            .expect("shipped 注音資料包要能載入");
    let lm = ZhLm::from_lm(bundle.lm);
    let mut lexicon = InMemoryLexicon::new();
    for view in bundle.lexicon.entries() {
        let unigram = lm.uni(view.surface);
        let cost = probability_cost(view.prw as f64).saturating_add(probability_cost(unigram));
        lexicon.push(LexEntry::new(
            view.surface,
            bundle.lexicon.reading(view.index),
            cost,
            0,
        ));
    }
    Some(ZhFixture {
        lexicon: Arc::new(lexicon),
        lm: Arc::new(lm),
    })
}

/// 建立一個新的注音 session；資料不存在時回傳 `None`。
pub fn zh_session(mode: Mode, with_lm: bool) -> Option<Session> {
    zh_fixture().map(|fixture| fixture.session(mode, with_lm))
}
