//! `ht-cli eval ja` 的逐題 golden 對照。
//!
//! 門檻準備與顯示邏輯重構時，評測輸出必須逐字不變。這裡固定一組語料
//! （`hard-cases` 全數與 `modern-500` 前 25 題）與逐字／整句兩條路徑，
//! 比對每一題的轉換結果、N-best 與邊界。時間與逾時欄位不進 golden：
//! 它們依機器而變，與行為無關。
//!
//! golden 由改動前的 `ht-cli eval ja --neural off --items` 產生；`--neural off`
//! 讓輸出只取決於統計解碼，不依賴模型載入與推論時間。

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

/// 由 `ht-testdata/ja` 取上層 `ht-testdata` 目錄。
fn testdata_dir(ja_dir: &Path) -> PathBuf {
    ja_dir.parent().unwrap().to_path_buf()
}

/// 把題庫截成前 `count` 題，回傳暫存檔路徑。
fn write_subset(source: &Path, tag: &str, count: usize) -> PathBuf {
    let raw = std::fs::read_to_string(source).unwrap();
    let mut doc: Value = serde_json::from_str(&raw).unwrap();
    doc["name"] = Value::String(format!("{tag}-subset"));
    doc["count"] = Value::from(count);
    doc["items"].as_array_mut().unwrap().truncate(count);

    let path = std::env::temp_dir().join(format!(
        "ht-cli-ja-golden-{tag}-{}.json",
        std::process::id()
    ));
    std::fs::write(&path, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
    path
}

/// 跑一次 `eval ja`，回傳逐題結果；時間與逾時欄位在比對前移除。
fn eval_items(testdata: &Path, corpus: &Path, live: bool) -> Value {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ht-cli"));
    command
        .arg("eval")
        .arg("ja")
        .arg("--testdata")
        .arg(testdata)
        .arg("--corpus")
        .arg(corpus)
        .arg("--neural")
        .arg("off")
        .arg("--items");
    command.arg(if live { "--live" } else { "--no-live" });
    let output = command.output().expect("執行 ht-cli eval ja 失敗");
    assert!(
        output.status.success(),
        "ht-cli 失敗：{}",
        String::from_utf8_lossy(&output.stderr)
    );

    // `--items` 的 JSON 後面可能接人類可讀的逐字統計列，解析前先移除。
    let stdout = String::from_utf8(output.stdout).unwrap();
    let json: String = stdout
        .lines()
        .filter(|line| !line.starts_with("live：") && !line.starts_with("neural："))
        .collect::<Vec<_>>()
        .join("\n");
    let doc: Value = serde_json::from_str(&json).unwrap();
    let mut items = doc["corpora"][0]["items"].as_array().unwrap().clone();
    for item in &mut items {
        let item = item.as_object_mut().unwrap();
        item.remove("duration_ms");
        item.remove("timed_out");
    }
    Value::Array(items)
}

/// 一份 golden 的內容。
fn golden() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/eval_ja.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// 同一組語料在改動前後的逐題輸出必須完全相同。
#[test]
fn test_eval_ja_matches_golden() {
    let pack = ht_testdata::require_data!("packs/ja-lexicon-mozc-v2.pack");
    let ja_dir = ht_testdata::require_data!("ht-testdata/ja");
    let hard = ht_testdata::require_data!("ht-testdata/ja/hard_cases.json");
    let modern = ht_testdata::require_data!("ht-testdata/ja/modern_500.json");
    let testdata = testdata_dir(&ja_dir);
    let modern_subset = write_subset(&modern, "modern-500", 25);
    let golden = golden();

    let cases = [
        ("hard-cases", hard.as_path(), "hard-cases"),
        ("modern-500", modern_subset.as_path(), "modern-500"),
    ];
    for (name, corpus, key) in cases {
        for (live, mode) in [(true, "live"), (false, "no-live")] {
            let actual = eval_items(&testdata, corpus, live);
            assert_eq!(
                actual,
                golden[key][mode],
                "{name} / {mode} 與 golden 不一致（pack {}）",
                pack.display()
            );
        }
    }

    let _ = std::fs::remove_file(&modern_subset);
}
