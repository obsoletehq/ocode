use std::path::PathBuf;

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn app_data_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("OCODE_HOME") {
        return PathBuf::from(home);
    }
    #[cfg(target_os = "macos")]
    {
        home_dir().join("Library/Application Support/ocode")
    }
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join("AppData/Roaming"))
            .join("ocode")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join(".local/share"))
            .join("ocode")
    }
}

pub fn global_config_path() -> PathBuf {
    if let Some(home) = std::env::var_os("OCODE_HOME") {
        return PathBuf::from(home).join("config.toml");
    }
    #[cfg(target_os = "macos")]
    {
        home_dir().join("Library/Application Support/ocode/config.toml")
    }
    #[cfg(target_os = "windows")]
    {
        app_data_dir().join("config.toml")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join(".config"))
            .join("ocode/config.toml")
    }
}

pub fn project_config_path(project_root: &std::path::Path) -> PathBuf {
    project_root.join(".ocode/config.toml")
}

pub fn sessions_db_path(configured: &str, project_root: &std::path::Path) -> PathBuf {
    if configured == "auto" {
        app_data_dir().join("sessions.db")
    } else {
        resolve(configured, project_root)
    }
}

pub fn global_taste_db_path(configured: &str, project_root: &std::path::Path) -> PathBuf {
    if configured == "auto" {
        app_data_dir().join("taste.db")
    } else {
        resolve(configured, project_root)
    }
}

pub fn project_taste_db_path(configured: &str, project_root: &std::path::Path) -> PathBuf {
    resolve(configured, project_root)
}

pub fn resolve(configured: &str, project_root: &std::path::Path) -> PathBuf {
    let path = PathBuf::from(configured);
    if path.is_absolute() {
        path
    } else {
        project_root.join(path)
    }
}
