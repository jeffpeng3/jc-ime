//! 注音詞庫 manifest 的 `counts` 欄位。
//!
//! `zh-lexmerge` 產出的 manifest 要用同一份格式；抽成 lib 模組是為了讓
//! 「新產出的 manifest 一定寫 `lm_words`」有一個不需要 `HT_TESTDATA` 的
//! 建置層測試（`zh-lexmerge` 是 dev bin，`required-features = ["dev"]`，
//! 一般 workspace gate 不會編它，測試也就不會跑）。

/// manifest `counts` 物件。
///
/// `words` 是詞庫詞面數，`lm_words` 是 LM 的 unigram 詞面數；T2／T3 新詞
/// 不進 LM，所以 `lm_words` 可以小於 `words`（舊資料包沒有這個欄位，當時
/// 每個新詞面都有 PseudoUnigram）。本函式**無條件**寫 `lm_words`，沒有
/// 「缺值就不寫」的分支。
pub fn counts_json(
    entries: usize,
    words: usize,
    lm_words: usize,
    bigrams: usize,
) -> serde_json::Value {
    serde_json::json!({
        "entries": entries,
        "words": words,
        "lm_words": lm_words,
        "bigrams": bigrams,
    })
}

#[cfg(test)]
mod tests {
    use super::counts_json;

    /// 新產出的 manifest 一定要有 `lm_words`，而且值就是傳進來的 LM 詞面數。
    ///
    /// 實作是無條件寫入（沒有「缺值就不寫」的分支），所以只驗寫入值；舊資料
    /// 包沒有這個欄位是「舊版工具產生的 manifest」的性質，不是這支工具的行為。
    #[test]
    fn counts_json_always_records_lm_words() {
        let counts = counts_json(650_649, 608_664, 263_145, 7_028_326);
        assert_eq!(counts["entries"], 650_649);
        assert_eq!(counts["words"], 608_664);
        assert_eq!(counts["lm_words"], 263_145, "lm_words 要等於傳入值");
        assert_eq!(counts["bigrams"], 7_028_326);

        // 兩者相等的資料（沒有 T2／T3 新詞）也要照實寫，不能省略。
        let same = counts_json(1, 2, 2, 3);
        assert_eq!(same["lm_words"], 2);
        assert_eq!(same["words"], 2);
    }
}
