//! 真實資料包的整合測試。
//!
//! 資料不存在時用 `jc_testdata::require_data!` 跳過，不讓測試失敗。
//!
//! 出貨的資料根目錄把詞典放 `build-zh/`、bigram 放 `build-zh-bigram/`，
//! 不是單一目錄的完整 pack；需要 `Bundle` 的測試用 [`Bundle::open_split`]
//! 讀同一個根目錄的兩邊。`build-zh/lm.bin` 已退役、不在資料包裡，
//! unigram-only 的拒絕行為用測試自己產生的最小 `lm.bin` 重現。

use super::*;

/// 資料根目錄下的 shipped 注音 pack，分成詞典與 bigram 兩個目錄。
fn shipped_pack() -> Option<Bundle> {
    let root = jc_testdata::root()?;
    Bundle::open_split(root.join("build-zh"), root.join("build-zh-bigram")).ok()
}

#[test]
fn real_bigram_pack_matches_manifest() {
    // 缺資料時跳過；資料在但格式不對時這裡的 unwrap 會讓測試紅。
    jc_testdata::require_data!("build-zh-bigram");
    let bundle = shipped_pack().expect("shipped 注音資料包要能載入");
    assert_eq!(bundle.lexicon.len(), 271_170);
    assert_eq!(bundle.lexicon.longest_word(), 16);
    assert_eq!(bundle.lm.words(), 238_021);
    assert_eq!(bundle.lm.bigrams(), 7_028_326);
    assert_eq!(bundle.manifest.count("entries"), Some(271_170));
    assert_eq!(bundle.manifest.count("words"), Some(238_021));
    assert_eq!(bundle.manifest.count("bigrams"), Some(7_028_326));
}

#[test]
fn real_lexicon_answers_exact_and_prefix() {
    let dir = jc_testdata::require_data!("build-zh");
    let lexicon = Lexicon::open(dir.join("lexicon.bin")).unwrap();

    let exact = lexicon.exact("ㄨㄛˇ");
    assert!(exact.iter().any(|entry| entry.surface == "我"));
    assert!(exact.iter().all(|entry| !entry.surface.is_empty()));

    let prefixed = lexicon.prefixed("ㄨㄛˇ");
    assert!(prefixed.len() > exact.len());
    assert!(lexicon.has_prefix("ㄨㄛˇ"));
    assert!(!lexicon.has_prefix("ㄅㄨˋ ㄨㄛˇ"));

    let wo = lexicon.lookup("我");
    assert_eq!(wo.len(), 2, "我 有 ㄨㄛˇ 與 ㄜˇ 兩個讀音");
    assert!(wo
        .iter()
        .any(|entry| lexicon.reading(entry.index) == "ㄨㄛˇ"));
}

#[test]
fn real_lexicon_reencodes_byte_identical() {
    // 現有 build-zh/lexicon.bin 是 Go 編譯器的產物；用測試寫入器重編碼
    // 必須位元組一致，否則合併工具寫出的詞庫會與 Go 的版面不相容。
    use crate::zh::encode::{encode_lexicon, Sample};

    let dir = jc_testdata::require_data!("build-zh");
    let path = dir.join("lexicon.bin");
    let original = std::fs::read(&path).unwrap();
    let lexicon = Lexicon::open(&path).unwrap();

    let samples: Vec<Sample> = lexicon
        .entries()
        .map(|entry| {
            let flags = u8::from(entry.correction) | (u8::from(entry.rare) << 1);
            Sample::flags(
                entry.surface,
                &lexicon.reading_units(entry.index),
                entry.prw,
                flags,
            )
        })
        .collect();
    let reencoded = encode_lexicon(&samples);
    assert_eq!(
        reencoded.len(),
        original.len(),
        "重編碼大小應與原檔相同：{} vs {}",
        reencoded.len(),
        original.len()
    );
    assert_eq!(reencoded, original, "重編碼應位元組一致");
}

#[test]
fn real_lm_unigram_matches_known_words() {
    let dir = jc_testdata::require_data!("build-zh-bigram");
    let lm = Lm::open(dir.join("lm.bin")).unwrap();
    assert!((lm.uni("我") - 0.005_417_9).abs() < 1e-6);
    assert!(lm.uni("愛") > 0.0);
    assert_eq!(lm.uni("這個詞不存在於詞表"), UNSEEN);
}

#[test]
fn real_bigram_pack_exposes_bigrams() {
    jc_testdata::require_data!("build-zh-bigram");
    let bundle = shipped_pack().expect("shipped 注音資料包要能載入");
    assert_eq!(bundle.lm.words(), 238_021);
    assert_eq!(bundle.lm.bigrams(), 7_028_326);
    assert!(bundle.lm.bi("我", "愛") > 0.0);
    assert_eq!(bundle.lm.bi("我", "這個詞不存在"), 0.0);
    assert!(bundle.lm.has_left("我"));
    assert!(!bundle.lm.has_left("這個詞不存在"));
}

#[test]
fn unigram_only_pack_is_rejected() {
    use crate::zh::encode::encode_lm;
    use crate::zh::format::sha256_hex;

    let dir = jc_testdata::require_data!("build-zh");
    // 退役的 unigram-only `lm.bin` 不再出貨，用最小的合法檔重現。
    let lm_bytes = encode_lm(&[("我", 0.5)], &[]);
    let lexicon_bytes = std::fs::read(dir.join("lexicon.bin")).unwrap();
    let work = std::env::temp_dir().join(format!("jc-data-zh-unigram-only-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("lm.bin"), &lm_bytes).unwrap();
    let manifest = serde_json::json!({
        "format": 1,
        "files": {
            "lexicon.bin": {
                "sha256": sha256_hex(&lexicon_bytes),
                "size": lexicon_bytes.len(),
            },
            "lm.bin": {
                "sha256": sha256_hex(&lm_bytes),
                "size": lm_bytes.len(),
            },
        },
    });
    std::fs::write(
        work.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let err = Lm::open(work.join("lm.bin"))
        .err()
        .expect("unigram-only 應被拒絕");
    assert!(
        err.to_string().contains("bigram"),
        "unigram-only lm.bin 要回報必須有 bigram：{err}"
    );
    assert!(matches!(err, ZhDataError::MissingBigram), "{err:?}");
    let err = Bundle::open_split(&dir, &work)
        .err()
        .expect("unigram-only 應被拒絕");
    assert!(
        err.to_string().contains("bigram"),
        "Bundle::open_split 也要拒絕 unigram-only 資料包：{err}"
    );
    std::fs::remove_dir_all(&work).unwrap();
}
