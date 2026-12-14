use std::fs;
use std::path::PathBuf;

/// Persistent user preferences stored in `%APPDATA%\Q1mon\settings.cfg`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppSettings {
    pub port: String,
    pub auto_shutdown_enabled: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            port: "COM3".to_string(),
            auto_shutdown_enabled: false,
        }
    }
}

impl AppSettings {
    pub fn config_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|dir| PathBuf::from(dir).join("Q1mon").join("settings.cfg"))
    }

    pub fn load() -> Self {
        let mut settings = Self::default();
        let Some(path) = Self::config_path() else {
            return settings;
        };
        let Ok(contents) = fs::read_to_string(path) else {
            return settings;
        };

        for line in contents.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            match k.trim() {
                "port" if !v.trim().is_empty() => settings.port = v.trim().to_string(),
                "auto_shutdown" => {
                    settings.auto_shutdown_enabled = matches!(v.trim(), "1" | "true" | "yes");
                }
                _ => {}
            }
        }
        settings
    }

    pub fn save(&self) {
        let Some(path) = Self::config_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let body = format!(
            "port={}\nauto_shutdown={}\n",
            self.port, self.auto_shutdown_enabled
        );
        let _ = fs::write(path, body);
    }
}
