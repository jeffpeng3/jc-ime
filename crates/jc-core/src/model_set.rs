//! 模型集合 manifest 與可用性探測。
//!
//! 模型目錄可含一份 `manifest.json`：
//!
//! ```json
//! {
//!   "schema": "jc.model-set/1",
//!   "models": {
//!     "ja-rerank": { "dir": "reranker-extra" }
//!   }
//! }
//! ```
//!
//! 每個角色目錄內預設放 `model.safetensors` 與 `vocab.json`，可用 `model`、
//! `vocab` 欄位覆寫。manifest 或模型檔缺席都不算錯誤，只是該角色
//! `Availability::Unavailable`。

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::Deserialize;

use jc_infer::{ModelError, Result};
use jc_ja::ModelSpec;

/// 集合 manifest 的 schema 名稱。
pub const SET_SCHEMA: &str = "jc.model-set/1";

/// 模型角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    /// 注音選字模型。
    ZhSelect,
    /// 日文候選重排模型。
    JaRerank,
}

impl Role {
    /// manifest 使用的角色名稱。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ZhSelect => "zh-select",
            Self::JaRerank => "ja-rerank",
        }
    }

    /// 所有角色，固定順序。
    pub const fn all() -> [Role; 2] {
        [Self::ZhSelect, Self::JaRerank]
    }

    /// `drop-punct` 移除、但舊資料目錄的 manifest 仍可能列出的角色。
    ///
    /// 解析集合 manifest 時遇到這些名稱要直接跳過，不印警告；它們不會回到
    /// [`Role`] 列舉，也不該讓每次啟動都洗版。
    pub fn is_legacy_role(name: &str) -> bool {
        matches!(name, "zh-punct" | "ja-punct")
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Role {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "zh-select" => Ok(Self::ZhSelect),
            "ja-rerank" => Ok(Self::JaRerank),
            other => Err(format!("未知的模型角色：{other}")),
        }
    }
}

/// manifest.json 的頂層結構。
#[derive(Debug, Clone, Deserialize, Default)]
pub struct SetManifest {
    /// schema 名稱，必須是 [`SET_SCHEMA`]。
    #[serde(default)]
    pub schema: Option<String>,
    /// 角色名稱到模型設定的對應。
    #[serde(default)]
    pub models: BTreeMap<String, ModelSpec>,
}

/// 模型可用狀態；缺模型時引擎退回統計路徑，不應失敗。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    /// 模型檔存在，可以載入推論。
    Loaded {
        /// 角色。
        role: Role,
        /// 模型檔大小。
        bytes: u64,
    },
    /// 沒有可用的模型。
    Unavailable {
        /// 角色。
        role: Role,
        /// 原因（不含輸入文字）。
        reason: String,
    },
}

impl Availability {
    /// 是否可用。
    pub fn is_loaded(&self) -> bool {
        matches!(self, Self::Loaded { .. })
    }

    /// 角色。
    pub fn role(&self) -> Role {
        match self {
            Self::Loaded { role, .. } | Self::Unavailable { role, .. } => *role,
        }
    }
}

#[derive(Debug, Clone)]
struct Resolved {
    dir: PathBuf,
    model: PathBuf,
    vocab: PathBuf,
}

/// 一組模型目錄的解析結果。
#[derive(Debug, Clone)]
pub struct ModelSet {
    root: PathBuf,
    specs: BTreeMap<Role, ModelSpec>,
    resolved: BTreeMap<Role, Resolved>,
    availability: BTreeMap<Role, Availability>,
}

impl ModelSet {
    /// 讀取模型集合目錄。
    ///
    /// 目錄或 `manifest.json` 缺席時回傳全部 `Unavailable` 的集合，
    /// 不視為錯誤；manifest 損壞才回傳 [`ModelError::Manifest`]。
    ///
    /// manifest 可能由較新或較舊的版本寫入，含有不支援的角色。`drop-punct`
    /// 移除的 [`Role::is_legacy_role`] 條目直接跳過且不印警告；其他不認得的
    /// 角色只記警告並跳過，不讓整個集合載入失敗。
    pub fn load(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref().to_path_buf();
        let mut specs = BTreeMap::new();
        let path = root.join("manifest.json");
        match fs::read(&path) {
            Ok(raw) => {
                let m: SetManifest = serde_json::from_slice(&raw)
                    .map_err(|e| ModelError::manifest(format!("{}：{e}", path.display())))?;
                if let Some(schema) = &m.schema {
                    if schema != SET_SCHEMA {
                        return Err(ModelError::manifest(format!(
                            "schema 應為 {SET_SCHEMA}，實際為 {schema}"
                        )));
                    }
                }
                for (name, spec) in m.models {
                    if Role::is_legacy_role(&name) {
                        // 舊資料目錄仍可能列著已移除的標點角色；靜默忽略，
                        // 不讓每次啟動都印兩則警告。
                        continue;
                    }
                    match name.parse::<Role>() {
                        Ok(role) => {
                            specs.insert(role, spec);
                        }
                        Err(err) => log::warn!("manifest 忽略不支援的模型角色：{err}"),
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }

        let mut resolved = BTreeMap::new();
        let mut availability = BTreeMap::new();
        for role in Role::all() {
            let Some(spec) = specs.get(&role).cloned() else {
                availability.insert(
                    role,
                    Availability::Unavailable {
                        role,
                        reason: "manifest 未列出模型".into(),
                    },
                );
                continue;
            };
            match resolve(&root, role, &spec) {
                Ok(r) => {
                    let bytes = fs::metadata(&r.model).map(|m| m.len()).unwrap_or(0);
                    availability.insert(role, Availability::Loaded { role, bytes });
                    resolved.insert(role, r);
                }
                Err(reason) => {
                    availability.insert(role, Availability::Unavailable { role, reason });
                }
            }
        }
        Ok(Self {
            root,
            specs,
            resolved,
            availability,
        })
    }

    /// 集合根目錄。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 指定角色的可用狀態。
    pub fn availability(&self, role: Role) -> &Availability {
        &self.availability[&role]
    }

    /// 所有角色的可用狀態，依 [`Role::all`] 的順序。
    pub fn availabilities(&self) -> impl Iterator<Item = &Availability> {
        Role::all()
            .into_iter()
            .map(|role| &self.availability[&role])
    }

    /// 指定角色的 manifest 設定。
    pub fn spec(&self, role: Role) -> Option<&ModelSpec> {
        self.specs.get(&role)
    }

    /// 已解析的角色：目錄、模型檔與 tokenizer。
    pub fn model_dir(&self, role: Role) -> Option<&Path> {
        self.resolved.get(&role).map(|r| r.dir.as_path())
    }

    /// 模型檔路徑。
    pub fn model_path(&self, role: Role) -> Option<&Path> {
        self.resolved.get(&role).map(|r| r.model.as_path())
    }

    /// tokenizer 路徑。
    pub fn vocab_path(&self, role: Role) -> Option<&Path> {
        self.resolved.get(&role).map(|r| r.vocab.as_path())
    }
}

fn resolve(root: &Path, role: Role, spec: &ModelSpec) -> std::result::Result<Resolved, String> {
    let dir = match spec.dir.as_deref() {
        Some(d) => absolute(root, d),
        None => root.join(role.as_str()),
    };
    if !dir.is_dir() {
        return Err(format!("模型目錄不存在：{}", dir.display()));
    }
    let model = absolute(&dir, spec.model_file());
    if !model.is_file() {
        return Err(format!("模型檔不存在：{}", model.display()));
    }
    let vocab = absolute(&dir, spec.vocab_file());
    if !vocab.is_file() {
        return Err(format!("tokenizer 不存在：{}", vocab.display()));
    }
    Ok(Resolved { dir, model, vocab })
}

fn absolute(base: &Path, path: &str) -> PathBuf {
    let p = Path::new(path);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Mutex, Once};

    struct CapturingLogger;
    static LOGGER: CapturingLogger = CapturingLogger;
    static LOGGER_INIT: Once = Once::new();
    static WARNINGS: Mutex<Vec<String>> = Mutex::new(Vec::new());

    impl log::Log for CapturingLogger {
        fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
            metadata.level() <= log::Level::Warn
        }

        fn log(&self, record: &log::Record<'_>) {
            if self.enabled(record.metadata()) {
                WARNINGS.lock().unwrap().push(record.args().to_string());
            }
        }

        fn flush(&self) {}
    }

    fn install_logger() {
        LOGGER_INIT.call_once(|| {
            log::set_logger(&LOGGER).unwrap();
            log::set_max_level(log::LevelFilter::Warn);
        });
        WARNINGS.lock().unwrap().clear();
    }

    fn tempdir(tag: &str) -> PathBuf {
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("jc-model-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_manifest_is_unavailable_not_error() {
        let dir = tempdir("empty");
        let set = ModelSet::load(&dir).unwrap();
        for role in Role::all() {
            let a = set.availability(role);
            assert!(!a.is_loaded());
            match a {
                Availability::Unavailable { reason, .. } => {
                    assert_eq!(reason, "manifest 未列出模型");
                }
                Availability::Loaded { .. } => unreachable!(),
            }
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_model_files_are_unavailable() {
        let dir = tempdir("missing");
        fs::write(
            dir.join("manifest.json"),
            r#"{"schema":"jc.model-set/1","models":{"ja-rerank":{"dir":"rerank"}}}"#,
        )
        .unwrap();
        fs::create_dir_all(dir.join("rerank")).unwrap();
        let set = ModelSet::load(&dir).unwrap();
        match set.availability(Role::JaRerank) {
            Availability::Unavailable { reason, .. } => {
                assert!(reason.starts_with("模型檔不存在："), "{reason}");
                assert!(reason.ends_with("model.safetensors"), "{reason}");
            }
            other => panic!("未預期的狀態：{other:?}"),
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn manifest_resolves_files_and_reports_size() {
        let dir = tempdir("loaded");
        fs::create_dir_all(dir.join("rerank")).unwrap();
        fs::write(dir.join("rerank/model.safetensors"), vec![0u8; 1234]).unwrap();
        fs::write(dir.join("rerank/vocab.json"), b"{}").unwrap();
        fs::write(
            dir.join("manifest.json"),
            r#"{
              "schema": "jc.model-set/1",
              "models": {
                "ja-rerank": {"dir": "rerank", "seq_len": 96,
                  "candidate_slot": 48, "timeout_ms": 50}
              }
            }"#,
        )
        .unwrap();

        let set = ModelSet::load(&dir).unwrap();
        // 檔案解析與執行期能否推論無關，路徑一律要解析出來。
        assert_eq!(
            set.model_path(Role::JaRerank).unwrap(),
            dir.join("rerank/model.safetensors")
        );
        assert_eq!(
            set.vocab_path(Role::JaRerank).unwrap(),
            dir.join("rerank/vocab.json")
        );
        match set.availability(Role::JaRerank) {
            Availability::Loaded { role, bytes } => {
                assert_eq!(*role, Role::JaRerank);
                assert_eq!(*bytes, 1234);
            }
            other => panic!("未預期的狀態：{other:?}"),
        }
        let spec = set.spec(Role::JaRerank).unwrap();
        assert_eq!(spec.seq_len(), 96);
        assert_eq!(spec.candidate_slot(), 48);
        assert_eq!(spec.timeout(), std::time::Duration::from_millis(50));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn malformed_manifest_is_an_error() {
        let dir = tempdir("bad");
        fs::write(dir.join("manifest.json"), b"not json").unwrap();
        assert!(matches!(ModelSet::load(&dir), Err(ModelError::Manifest(_))));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unknown_role_is_ignored() {
        let dir = tempdir("role");
        fs::create_dir_all(dir.join("rerank")).unwrap();
        fs::write(dir.join("rerank/model.safetensors"), vec![0u8; 5]).unwrap();
        fs::write(dir.join("rerank/vocab.json"), b"{}").unwrap();
        fs::write(
            dir.join("manifest.json"),
            r#"{"schema":"jc.model-set/1","models":{
              "klingon":{"dir":"x"},
              "ja-rerank":{"dir":"rerank"}
            }}"#,
        )
        .unwrap();
        // 不認得的角色只跳過，同一份 manifest 的已知角色仍要載入。
        let set = ModelSet::load(&dir).unwrap();
        assert!(set.spec(Role::JaRerank).is_some());
        assert_eq!(
            set.model_path(Role::JaRerank).unwrap(),
            dir.join("rerank/model.safetensors")
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn legacy_punct_roles_are_filtered_without_warning() {
        install_logger();
        assert!(Role::is_legacy_role("zh-punct"));
        assert!(Role::is_legacy_role("ja-punct"));
        assert!(!Role::is_legacy_role("zh-select"));
        assert!(!Role::is_legacy_role("klingon"));

        let dir = tempdir("legacy");
        fs::create_dir_all(dir.join("rerank")).unwrap();
        fs::write(dir.join("rerank/model.safetensors"), vec![0u8; 5]).unwrap();
        fs::write(dir.join("rerank/vocab.json"), b"{}").unwrap();
        fs::write(
            dir.join("manifest.json"),
            r#"{"schema":"jc.model-set/1","models":{
              "zh-punct":{"dir":"zh-punct"},
              "ja-punct":{"dir":"punctuation-public-core"},
              "ja-rerank":{"dir":"rerank"}
            }}"#,
        )
        .unwrap();

        // 兩個已移除角色直接跳過，同一份 manifest 的已知角色仍要載入。
        let set = ModelSet::load(&dir).unwrap();
        assert!(set.spec(Role::JaRerank).is_some());
        assert_eq!(
            set.model_path(Role::JaRerank).unwrap(),
            dir.join("rerank/model.safetensors")
        );
        {
            let warnings = WARNINGS.lock().unwrap();
            assert!(
                warnings.iter().all(|line| !line.contains("punct")),
                "已移除的標點角色不該印警告：{warnings:?}"
            );
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod role_tests {
    use super::*;

    #[test]
    fn unavailable_is_not_an_error() {
        let a = Availability::Unavailable {
            role: Role::JaRerank,
            reason: "no model".into(),
        };
        assert!(!a.is_loaded());
        assert_eq!(a.role(), Role::JaRerank);
    }

    #[test]
    fn role_names_roundtrip() {
        for role in Role::all() {
            assert_eq!(role.as_str().parse::<Role>(), Ok(role));
        }
        assert_eq!(Role::ZhSelect.as_str(), "zh-select");
    }

    #[test]
    fn public_types_are_send() {
        fn assert_send<T: Send>() {}
        assert_send::<ModelSet>();
        assert_send::<Availability>();
    }
}
