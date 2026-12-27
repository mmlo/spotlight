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
    pub persist_clipboard: bool,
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
            persist_clipboard: true,
            disabled_plugins: BTreeSet::new(),
        };
        let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
        let parse_bool_strict = |v: &str| -> Option<bool> {
            if v.eq_ignore_ascii_case("true") {
                Some(true)
            } else if v.eq_ignore_ascii_case("false") {
                Some(false)
            } else {
                None
            }
        };
        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim();
            match key {
                // Privacy-sensitive flags fail closed (`false`) if hand-edited to an unrecognized value.
                "browser_history" => result.history = parse_bool_strict(val).unwrap_or(false),
                "recent_apps" => result.recents = parse_bool_strict(val).unwrap_or(false),
                "persist_clipboard" => {
                    result.persist_clipboard = parse_bool_strict(val).unwrap_or(false);
                }
                "lite_mode" => {
                    if let Some(b) = parse_bool_strict(val) {
                        result.lite_mode = b;
                    }
                }
                "disabled_plugins" => {
                    for id in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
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
        if id.is_empty() || id.contains(',') || id.chars().any(char::is_control) {
            return;
        }
        if enabled {
            self.disabled_plugins.remove(id);
        } else {
            self.disabled_plugins.insert(id.to_string());
        }
    }

    pub fn load() -> Self {
        const MAX_PREF_BYTES: u64 = 64 * 1024;
        let path = Self::path();
        match spotlight::indexer::read_regular_file_bounded(&path, MAX_PREF_BYTES) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(contents) => Self::parse(&contents),
                Err(_) => Self {
                    history: false,
                    recents: false,
                    lite_mode: false,
                    persist_clipboard: false,
                    disabled_plugins: BTreeSet::new(),
                },
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => Self::parse(""),
            // Do not resume searching private data if a previous preference can't be read.
            Err(_) => Self {
                history: false,
                recents: false,
                lite_mode: false,
                persist_clipboard: false,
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
        spotlight::indexer::ensure_private_dir(parent)?;
        let temporary = parent.join(format!(
            ".preferences-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(0o600)
            .open(&temporary)?;
        let result = (|| {
            let disabled: Vec<&str> = self.disabled_plugins.iter().map(String::as_str).collect();
            writeln!(
                file,
                "browser_history={}\nrecent_apps={}\nlite_mode={}\npersist_clipboard={}\ndisabled_plugins={}",
                self.history,
                self.recents,
                self.lite_mode,
                self.persist_clipboard,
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
        // Whitespace, uppercase, BOM, and unrecognized privacy values must fail closed.
        let spaced = Preferences::parse("\u{FEFF}browser_history = FALSE \npersist_clipboard = bogus\n");
        assert!(!spaced.history);
        assert!(!spaced.persist_clipboard);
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
