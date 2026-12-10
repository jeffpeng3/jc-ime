//! 單一寫入 API 的守門測試（P3）。
//!
//! `PersonalStore` 的學習寫入方法（`note_*`、`forget_in`、`add_vocab`、…）是
//! `pub(crate)`，但編譯期擋不住「同 crate 內直接呼叫」：`Session`、
//! `ja::personal` 與 `personal` 同在 jc-core，`pub(crate)` 對它們全部可見。
//! 所以補這支機械式的 source-grep 測試：掃 `src/` 底下所有 `.rs`，斷言
//! `src/learn/` 之外沒有直接呼叫這些方法；學習寫入一律走 `learn::writer`。
//!
//! 排除 `src/personal/`：寫入方法就定義在那裡，store 的內部組合
//! （例如 `note_language` 轉呼叫 `note_language_weighted`）必然出現同名呼叫，
//! 那不是呼叫點而是實作本身。`learn/` 內是 writer 與引擎 journal 自己，
//! 同樣排除。除此之外任何檔案（含 `#[cfg(test)]` 的測試碼）都不能出現。

use std::path::{Path, PathBuf};

/// 禁止的寫入呼叫；含前導點，只匹配方法呼叫語法。
const FORBIDDEN: &[&str] = &[
    ".note_manual(",
    ".note_passive(",
    ".note_passive_evidence(",
    ".note_seed(",
    ".note_skip(",
    ".clear_skip(",
    ".add_vocab(",
    ".remove_vocab(",
    ".forget_in(",
    ".relearn(",
    ".note_language(",
    ".note_language_weighted(",
    ".note_language_surface(",
    ".undo_language_note(",
    ".note_english_correction(",
];

/// 允許直接呼叫的第一層模組：`learn`（writer 與引擎 journal）與
/// `personal`（寫入方法的定義處）。`learn_guard.rs` 之類的第一層檔案不排除。
fn allowed(rel: &Path) -> bool {
    rel.components()
        .next()
        .and_then(|component| component.as_os_str().to_str())
        .is_some_and(|first| first == "learn" || first == "personal")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries =
        std::fs::read_dir(dir).unwrap_or_else(|err| panic!("讀 {}: {err}", dir.display()));
    for entry in entries {
        let entry = entry.expect("目錄項可讀");
        let path = entry.path();
        let file_type = entry.file_type().expect("檔案型別可讀");
        if file_type.is_dir() {
            rust_files(&path, out);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

/// `src/learn/` 與 `src/personal/` 之外不得直接呼叫 store 的學習寫入方法。
#[test]
fn no_direct_store_writes_outside_learn() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    assert!(
        files.len() > 10,
        "至少掃到十個原始檔，實際 {}（路徑錯了嗎？）",
        files.len()
    );

    let mut violations = Vec::new();
    let mut scanned = 0;
    for file in &files {
        let rel = file.strip_prefix(&src).expect("在 src 底下");
        if allowed(rel) {
            continue;
        }
        scanned += 1;
        let text = std::fs::read_to_string(file).unwrap_or_else(|err| {
            panic!("讀 {}: {err}", file.display());
        });
        for (index, line) in text.lines().enumerate() {
            for pattern in FORBIDDEN {
                if line.contains(pattern) {
                    violations.push(format!(
                        "{}:{}:{} {}",
                        rel.display(),
                        index + 1,
                        pattern.trim(),
                        line.trim()
                    ));
                }
            }
        }
    }
    assert!(scanned > 0, "有檔案被掃到");
    assert!(
        violations.is_empty(),
        "學習寫入要走 learn::writer；src/learn/ 與 src/personal/ 之外發現直接呼叫（{} 個檔案被掃）：\n{}",
        scanned,
        violations.join("\n")
    );
}
