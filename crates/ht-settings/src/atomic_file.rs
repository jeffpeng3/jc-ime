//! 原子寫檔：先寫同目錄的暫存檔，成功後再改名。
//!
//! 對照前身 `internal/atomicfile`。設定檔與 `active.json` 都靠這支工具避免
//! 中斷時留下半份檔案。暫存檔建立在目的目錄內，改名才不會跨檔案系統。

use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

/// 暫存檔名稱的序號，避免同一個 process 併發寫入時撞名。
static NEXT: AtomicU32 = AtomicU32::new(0);

/// 暫存檔撞名時的嘗試次數。
const TMP_ATTEMPTS: u32 = 8;

/// 把 `bytes` 原子寫進 `path`。
///
/// 目錄不存在時以 0700 建立（Unix）。寫入、`sync`、改名任一步失敗都會刪掉
/// 暫存檔，原本的檔案保持不動。改名成功後會 fsync 父目錄，確保新的檔名
/// 在斷電後仍存在。
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    create_dir_all(dir)?;
    let (tmp, mut file) = create_tmp(dir)?;
    let result = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        sync_dir(dir)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// 建立同目錄下唯一的暫存檔；名稱碰撞時換下一個候選。
fn create_tmp(dir: &Path) -> io::Result<(std::path::PathBuf, fs::File)> {
    create_unique(|| {
        dir.join(format!(
            ".settings-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    })
}

/// 用 `name` 產生候選路徑並以 `create_new` 建立；碰撞時重試。
fn create_unique(
    mut name: impl FnMut() -> std::path::PathBuf,
) -> io::Result<(std::path::PathBuf, fs::File)> {
    for _ in 0..TMP_ATTEMPTS {
        let candidate = name();
        match open_private(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "無法建立唯一的暫存檔",
    ))
}

/// fsync 目錄，讓改名後的目錄項真正落地。
#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    fs::File::open(dir)?.sync_all()
}

/// Windows 不支援 fsync 目錄；改名本身已由檔案系統保證可見。
#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

/// 把 `value` 序列化成縮排 JSON（結尾加換行）後原子寫入。
pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    bytes.push(b'\n');
    write_atomic(path, &bytes)
}

fn create_dir_all(dir: &Path) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

fn open_private(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_write_atomic_replaces_content() {
        let dir = std::env::temp_dir().join(format!("ht-settings-atomic-{}", std::process::id()));
        let path = dir.join("settings.json");
        write_atomic(&path, b"first").expect("第一次寫入");
        write_atomic(&path, b"second").expect("第二次寫入");
        assert_eq!(fs::read(&path).expect("讀回"), b"second");
        let leftovers = fs::read_dir(&dir)
            .expect("列目錄")
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name() != "settings.json")
            .count();
        assert_eq!(leftovers, 0, "暫存檔應該清乾淨");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_create_unique_retries_on_collision() {
        let dir = std::env::temp_dir().join(format!("ht-settings-collide-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("建立目錄");
        let taken = dir.join("taken.tmp");
        fs::write(&taken, b"stale").expect("留下殘檔");
        // 第一個候選已被佔用，第二個才成功。
        let mut candidates = vec![taken, dir.join("fresh.tmp")].into_iter();
        let (path, mut file) =
            create_unique(|| candidates.next().expect("候選用完")).expect("碰撞後要重試成功");
        assert_eq!(path, dir.join("fresh.tmp"));
        file.write_all(b"ok").expect("寫入");
        drop(file);
        assert_eq!(fs::read(&path).expect("讀回"), b"ok");
        let _ = fs::remove_dir_all(&dir);
    }
}
