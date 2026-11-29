//! 应用数据目录：普通模式写 `%APPDATA%` / `%LOCALAPPDATA%`，便携模式跟随 exe。

use std::path::PathBuf;

/// exe 所在目录。
pub fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(PathBuf::from))
}

/// exe 旁是否存在 `portable.txt`。
pub fn is_portable() -> bool {
    exe_dir()
        .map(|dir| dir.join("portable.txt").is_file())
        .unwrap_or(false)
}

/// 配置、日志等应用数据的根目录。
pub fn data_dir() -> PathBuf {
    if is_portable() {
        return exe_dir().unwrap_or_else(|| PathBuf::from("."));
    }
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("window-cap")
}

/// 配置文件路径。
pub fn config_path() -> PathBuf {
    data_dir().join("config.toml")
}

/// 日志目录；便携模式在 exe 旁 `logs`，普通模式在 `%LOCALAPPDATA%\window-cap\logs`。
pub fn log_dir() -> Option<PathBuf> {
    let base = if is_portable() {
        exe_dir()?
    } else {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)?
            .join("window-cap")
    };
    let dir = base.join("logs");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// 相对保存目录的基准：便携模式是 exe 目录，否则是用户目录。
pub fn save_base() -> PathBuf {
    if is_portable() {
        return exe_dir().unwrap_or_else(|| PathBuf::from("."));
    }
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_dir_ends_with_portable_or_app_name() {
        let dir = data_dir();
        if is_portable() {
            assert_eq!(Some(dir), exe_dir());
        } else {
            assert!(dir.ends_with("window-cap"));
        }
    }
}
