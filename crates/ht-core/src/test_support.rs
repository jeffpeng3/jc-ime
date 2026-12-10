//! lib 內測試共用的真實資料 fixture。
//!
//! 同一個測試 binary 只解碼一次 82 MB 的日文 pack：`Arc` 共用不可變的
//! decoder／lexicon，每個案例仍各自建立 [`crate::session::Session`] 與
//! personal store，避免測試互相污染。

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use crate::ja::decode::{JaDecoder, JaDictionary};
use crate::ja::lexicon::JaLexicon;

/// 出貨的日文詞典 pack 相對路徑。
pub(crate) const JA_PACK: &str = "packs/ja-lexicon-mozc-v2.pack";

/// 日文 pack 的絕對路徑；資料不存在時回傳 `None`。
pub(crate) fn ja_pack_path() -> Option<PathBuf> {
    ht_testdata::path(JA_PACK)
}

/// 共用的日文詞典；整個 test binary 只開啟一次。
pub(crate) fn ja_lexicon() -> Option<Arc<JaLexicon>> {
    static CACHE: OnceLock<Option<Arc<JaLexicon>>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let path = ja_pack_path()?;
            JaLexicon::open(path).ok().map(Arc::new)
        })
        .clone()
}

/// 共用的日文 decoder，帶 v2 context 連接矩陣；整個 test binary 只解碼一次。
///
/// 回傳的 [`Arc`] 是不可變的基底，需要助詞改寫等設定的案例自行 clone
/// 一份 [`JaDecoder`] 再套用，避免改到其他測試。
pub(crate) fn ja_decoder() -> Option<Arc<JaDecoder>> {
    static CACHE: OnceLock<Option<Arc<JaDecoder>>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let lex = ja_lexicon()?;
            let context = Arc::new(lex.connection_cost());
            let dict = Arc::new(JaDictionary::new(lex));
            Some(Arc::new(JaDecoder::new(dict).with_context_cost(context)))
        })
        .clone()
}

/// 共用 decoder 的獨立副本，可再加測試專屬設定。
pub(crate) fn ja_decoder_copy() -> Option<JaDecoder> {
    ja_decoder().map(|decoder| (*decoder).clone())
}
