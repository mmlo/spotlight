use std::collections::BTreeSet;
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

#[derive(Clone)]
pub(crate) struct Preferences {
    pub history: bool,
    pub recents: bool,
    pub lite_mode: bool,
    pub disabled_plugins: BTreeSet<String>,
}

impl Preferences {
    fn path() -> PathBuf {
        glib::user_config_dir().join("spotlight/preferences.ini")
    }

    fn parse(text: &str) -> Self {
        let mut result = Self {
            history: true,
            recents: true,
            lite_mode: false,
            disabled_plugins: BTreeSet::new(),
        };
        for line in text.lines() {
            match line {
                "browser_history=false" => result.history = false,
                "browser_history=true" => result.history = true,
                "recent_apps=false" => result.recents = false,
                "recent_apps=true" => result.recents = true,
                "lite_mode=false" => result.lite_mode = false,
                "lite_mode=true" => result.lite_mode = true,
                _ if line.starts_with("disabled_plugins=") => {
                    let raw = line.trim_start_matches("disabled_plugins=");
                    for id in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        result.disabled_plugins.insert(id.to_string());
                    }
                }
                _ => {}
            }
        }
        result
    }

    pub fn is_plugin_enabled(&self, id: &str) -> bool {
        !self.disabled_plugins.contains(id)
    }

    pub fn set_plugin_enabled(&mut self, id: &str, enabled: bool) {
        let id = id.trim();
        if id.is_empty() || id.contains(',') || id.contains('\n') {
            return;
        }
        if enabled {
            self.disabled_plugins.remove(id);
        } else {
            self.disabled_plugins.insert(id.to_string());
        }
    }

    pub fn load() -> Self {
        match std::fs::read_to_string(Self::path()) {
            Ok(contents) => Self::parse(&contents),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Self::parse(""),
            // Do not resume searching private data if a previous preference can't be read.
            Err(_) => Self {
                history: false,
                recents: false,
                lite_mode: false,
                disabled_plugins: BTreeSet::new(),
            },
        }
    }

    pub fn save(&self) -> io::Result<()> {
        self.save_at(&Self::path())
    }

    fn save_at(&self, path: &Path) -> io::Result<()> {
        use std::io::Write;
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        std::fs::create_dir_all(parent)?;
        let temporary = parent.join(format!(
            ".preferences-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        let result = (|| {
            let disabled: Vec<&str> = self.disabled_plugins.iter().map(String::as_str).collect();
            writeln!(
                file,
                "browser_history={}\nrecent_apps={}\nlite_mode={}\ndisabled_plugins={}",
                self.history,
                self.recents,
                self.lite_mode,
                disabled.join(",")
            )?;
            file.sync_all()?;
            std::fs::rename(&temporary, path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(temporary);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_preferences_are_enabled_by_default_and_independent() {
        let defaults = Preferences::parse("");
        assert!(defaults.history && defaults.recents);
        let off = Preferences::parse("browser_history=false");
        assert!(!off.history && off.recents);
        let off = Preferences::parse("recent_apps=false");
        assert!(off.history && !off.recents);
    }

    #[test]
    fn disabled_plugins_round_trip() {
        let mut prefs = Preferences::parse("disabled_plugins=org.a, org.b");
        assert!(!prefs.is_plugin_enabled("org.a"));
        assert!(!prefs.is_plugin_enabled("org.b"));
        assert!(prefs.is_plugin_enabled("org.c"));

        prefs.set_plugin_enabled("org.a", true);
        prefs.set_plugin_enabled("org.c", false);
        let serialized = format!(
            "browser_history={}\nrecent_apps={}\nlite_mode={}\ndisabled_plugins={}",
            prefs.history,
            prefs.recents,
            prefs.lite_mode,
            prefs.disabled_plugins.iter().cloned().collect::<Vec<_>>().join(",")
        );
        let reparsed = Preferences::parse(&serialized);
        assert!(reparsed.is_plugin_enabled("org.a"));
        assert!(!reparsed.is_plugin_enabled("org.b"));
        assert!(!reparsed.is_plugin_enabled("org.c"));
    }
}
