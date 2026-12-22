//! 本地持久化：数据目录决策、`grading-exam.json` 读写、设置合并与用量累计。
//!
//! 数据目录优先级沿用 Electron 版（`src/main/store-path.ts`）：
//! 1. `GRADING_EXAM_DATA_DIR` —— 显式指定；
//! 2. `PORTABLE_EXECUTABLE_DIR` —— 便携模式，落在 `<便携目录>/data`；
//! 3. 否则 `%APPDATA%/grading-exam`（本机用户数据目录）。

use crate::model::*;
use std::path::{Path, PathBuf};

pub const ENV_DATA_DIR: &str = "GRADING_EXAM_DATA_DIR";
pub const ENV_PORTABLE_DIR: &str = "PORTABLE_EXECUTABLE_DIR";
pub const DEFAULT_DATA_SUBDIR: &str = "data";
pub const DB_FILE_NAME: &str = "grading-exam.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreSource {
    Explicit,
    Portable,
    Default,
}

impl StoreSource {
    pub fn key(self) -> &'static str {
        match self {
            StoreSource::Explicit => "explicit",
            StoreSource::Portable => "portable",
            StoreSource::Default => "default",
        }
    }
    pub fn describe(self) -> &'static str {
        match self {
            StoreSource::Explicit => "由环境变量 GRADING_EXAM_DATA_DIR 显式指定",
            StoreSource::Portable => "便携模式：数据随程序目录走",
            StoreSource::Default => "默认用户数据目录（%APPDATA%/grading-exam）",
        }
    }
}

/// 纯逻辑版本的数据目录决策，便于单测。
pub fn resolve_data_dir_from(
    explicit: Option<&str>,
    portable: Option<&str>,
    default_base: Option<&Path>,
) -> Option<(PathBuf, StoreSource)> {
    let explicit = explicit.unwrap_or("").trim();
    if !explicit.is_empty() {
        return Some((PathBuf::from(explicit), StoreSource::Explicit));
    }
    let portable = portable.unwrap_or("").trim();
    if !portable.is_empty() {
        let base = portable.trim_end_matches(['/', '\\']);
        return Some((
            PathBuf::from(base).join(DEFAULT_DATA_SUBDIR),
            StoreSource::Portable,
        ));
    }
    default_base.map(|b| (b.join("grading-exam"), StoreSource::Default))
}

/// 读取运行时环境变量决定数据目录。AppData 不可得时退回当前目录下 `data`。
pub fn resolve_data_dir() -> (PathBuf, StoreSource) {
    let explicit = std::env::var(ENV_DATA_DIR).ok();
    let portable = std::env::var(ENV_PORTABLE_DIR).ok();
    let default_base = directories::BaseDirs::new()
        .map(|b| b.data_dir().to_path_buf())
        .or_else(|| std::env::current_dir().ok());
    resolve_data_dir_from(
        explicit.as_deref(),
        portable.as_deref(),
        default_base.as_deref(),
    )
    .unwrap_or_else(|| (PathBuf::from("data"), StoreSource::Default))
}

pub fn db_file(dir: &Path) -> PathBuf {
    dir.join(DB_FILE_NAME)
}

/// 设置合并与旧模型迁移（与 `src/main/store.ts` loadSettings 对齐）。
pub fn normalize_settings(mut s: AppSettings) -> AppSettings {
    if s.ai.provider == ProviderId::Deepseek
        && (s.ai.model == "deepseek-chat" || s.ai.model == "deepseek-reasoner")
    {
        s.ai.model = provider_preset(ProviderId::Deepseek).default_model.to_string();
    }
    if s.ai.timeout_ms == 0 {
        s.ai.timeout_ms = 120_000;
    }
    if s.general.poll_interval_ms == 0 {
        s.general.poll_interval_ms = 400;
    }
    s
}

/// 读取数据库。文件不存在返回默认值；JSON 损坏时保留原文件为 `.corrupt-<ts>.bak`
/// 再从默认值开始 —— 不静默丢数据，也不让应用启动失败。
pub fn load_db(dir: &Path) -> (PersistedDb, Vec<String>) {
    let mut notices = Vec::new();
    let path = db_file(dir);
    let mut db: PersistedDb = match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<PersistedDb>(&text) {
            Ok(db) => db,
            Err(e) => {
                let backup = dir.join(format!("grading-exam.corrupt-{}.bak", now_ms()));
                let moved = std::fs::rename(&path, &backup);
                notices.push(format!(
                    "配置文件解析失败（{e}）。原文件{}，本次使用默认设置。",
                    match moved {
                        Ok(_) => format!("已备份到 {}", backup.display()),
                        Err(_) => "无法备份（原文件保持不动）".to_string(),
                    }
                ));
                PersistedDb::default()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => PersistedDb::default(),
        Err(e) => {
            notices.push(format!("读取配置失败：{e}"));
            PersistedDb::default()
        }
    };
    // 旧版本可能缺少某个字段：serde default 已兜底；这里再做业务迁移。
    db.settings = normalize_settings(db.settings.clone());
    (db, notices)
}

/// 原子写入：先写临时文件再改名，避免中途断电留下半个 JSON。
pub fn save_db(db: &PersistedDb, dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("创建数据目录失败：{e}"))?;
    let path = db_file(dir);
    let tmp = dir.join(format!("grading-exam.json.tmp-{}", std::process::id()));
    let text = serde_json::to_string_pretty(db).map_err(|e| format!("序列化配置失败：{e}"))?;
    std::fs::write(&tmp, text).map_err(|e| format!("写入配置失败：{e}"))?;
    // Windows 上 rename 目标已存在会失败：先删旧文件再改名。
    if path.exists() {
        let _ = std::fs::remove_file(&path);
    }
    std::fs::rename(&tmp, &path).map_err(|e| format!("替换配置文件失败：{e}"))?;
    Ok(())
}

/// 导出目录：设置为空时落在 `<数据目录>/exports`。
pub fn export_dir(settings: &AppSettings, data_dir: &Path) -> PathBuf {
    let configured = settings.general.export_dir.trim();
    if configured.is_empty() {
        let dir = data_dir.join("exports");
        let _ = std::fs::create_dir_all(&dir);
        dir
    } else {
        PathBuf::from(configured)
    }
}

#[derive(Debug, Clone)]
pub struct AppInfo {
    pub version: String,
    pub egui_version: String,
    pub store_path: String,
    pub store_source: StoreSource,
}

pub fn app_info(data_dir: &Path, source: StoreSource) -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
        egui_version: "0.38".to_string(),
        store_path: db_file(data_dir).display().to_string(),
        store_source: source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_dir_wins() {
        let (dir, src) = resolve_data_dir_from(Some("  D:/x/data  "), Some("C:/portable"), None).unwrap();
        assert_eq!(dir, PathBuf::from("D:/x/data"));
        assert_eq!(src, StoreSource::Explicit);
    }

    #[test]
    fn portable_dir_uses_data_subdir() {
        let (dir, src) = resolve_data_dir_from(None, Some("C:/portable/"), Some(Path::new("C:/appdata"))).unwrap();
        assert_eq!(dir, PathBuf::from("C:/portable/data"));
        assert_eq!(src, StoreSource::Portable);
    }

    #[test]
    fn default_dir() {
        let (dir, src) = resolve_data_dir_from(Some("  "), None, Some(Path::new("C:/appdata"))).unwrap();
        assert_eq!(dir, PathBuf::from("C:/appdata/grading-exam"));
        assert_eq!(src, StoreSource::Default);
    }

    #[test]
    fn normalize_migrates_legacy_deepseek_chat_model() {
        let mut s = AppSettings::default();
        s.ai.model = "deepseek-chat".into();
        let n = normalize_settings(s);
        assert_eq!(n.ai.model, "deepseek-flash");
    }

    #[test]
    fn normalize_keeps_user_chosen_model() {
        let mut s = AppSettings::default();
        s.ai.model = "deepseek-v4".into();
        let n = normalize_settings(s);
        assert_eq!(n.ai.model, "deepseek-v4");
    }

    #[test]
    fn roundtrip_db_and_missing_file() {
        let dir = std::env::temp_dir().join(format!("ge-store-test-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        let (db, notices) = load_db(&dir);
        assert!(notices.is_empty());
        assert_eq!(db.settings.ai.model, "deepseek-flash");
        let mut db = db;
        db.usage_totals.total = 42;
        save_db(&db, &dir).unwrap();
        let (back, notices) = load_db(&dir);
        assert!(notices.is_empty());
        assert_eq!(back.usage_totals.total, 42);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_file_is_backed_up_not_silently_dropped() {
        let dir = std::env::temp_dir().join(format!("ge-store-corrupt-{}", now_ms()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(db_file(&dir), "{not json").unwrap();
        let (db, notices) = load_db(&dir);
        assert_eq!(notices.len(), 1);
        assert_eq!(db.usage_totals.total, 0);
        assert!(!db_file(&dir).exists());
        let backups = std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(backups, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
