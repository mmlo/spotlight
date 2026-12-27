//! Local recent apps: GNOME's last-focus data, or Spotlight launches as a fallback.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::{c_char, CStr};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::ptr;

use gio::prelude::*;

const PRIVACY_SCHEMA: &str = "org.gnome.desktop.privacy";
const PRIVACY_KEY: &str = "remember-app-usage";
const MAX_GNOME_BYTES: u64 = 2 * 1024 * 1024;
const MAX_LOCAL_BYTES: u64 = 32 * 1024;
const MAX_RECENTS: usize = 100;

pub(crate) struct Recents {
    enabled: bool,
    gnome: Option<GnomeSource>,
    gnome_ids: Vec<String>,
    local_path: PathBuf,
    local_ids: Vec<String>,
}

type XbelCache = Option<((i64, i64), Vec<String>)>;

struct GnomeSource {
    privacy: gio::Settings,
    path: PathBuf,
    cache: RefCell<XbelCache>,
}

impl GnomeSource {
    fn discover() -> Option<Self> {
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").ok()?;
        if !desktop.split(':').any(|part| {
            part.eq_ignore_ascii_case("GNOME") || part.to_ascii_lowercase().starts_with("gnome-")
        }) {
            return None;
        }
        let schema = gio::SettingsSchemaSource::default()?.lookup(PRIVACY_SCHEMA, true)?;
        if !schema.has_key(PRIVACY_KEY) {
            return None;
        }
        Some(Self {
            privacy: gio::Settings::new_full(&schema, gio::SettingsBackend::NONE, None),
            path: glib::user_data_dir().join("gnome-shell/application_state"),
            cache: RefCell::new(None),
        })
    }

    fn recent_ids(&self) -> Vec<String> {
        if !self.privacy.boolean(PRIVACY_KEY) {
            self.cache.borrow_mut().take();
            return Vec::new();
        }
        let stamp = fs::symlink_metadata(&self.path)
            .ok()
            .filter(|m| m.file_type().is_file())
            .map(|m| (m.mtime(), m.mtime_nsec()));
        if let (Some(st), Some((cached_st, cached_ids))) = (stamp, self.cache.borrow().as_ref()) {
            if *cached_st == st {
                return cached_ids.clone();
            }
        }
        let ids: Vec<String> = read_bounded(&self.path, MAX_GNOME_BYTES)
            .map(|raw| {
                parse_gnome_usage(&raw)
                    .into_iter()
                    .filter(|id| gio::DesktopAppInfo::new(id).is_some_and(|app| app.should_show()))
                    .take(MAX_RECENTS)
                    .collect()
            })
            .unwrap_or_default();
        if let Some(st) = stamp {
            *self.cache.borrow_mut() = Some((st, ids.clone()));
        }
        ids
    }
}

impl Recents {
    pub(crate) fn load(enabled: bool) -> Self {
        let state = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| glib::home_dir().join(".local/state"));
        Self::from_sources(
            enabled,
            state.join("spotlight/recent-apps"),
            GnomeSource::discover(),
        )
    }

    fn from_sources(enabled: bool, local_path: PathBuf, gnome: Option<GnomeSource>) -> Self {
        let local_ids = if enabled {
            read_bounded(&local_path, MAX_LOCAL_BYTES)
                .map(|raw| parse_local(&raw))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        // The panel refreshes when opened; don't read GNOME data twice on startup.
        Self {
            enabled,
            gnome,
            gnome_ids: Vec::new(),
            local_path,
            local_ids,
        }
    }

    pub(crate) fn refresh(&mut self) {
        self.gnome_ids = if self.enabled {
            self.gnome
                .as_ref()
                .map(GnomeSource::recent_ids)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
    }

    pub(crate) fn set_enabled(&mut self, enabled: bool) -> io::Result<()> {
        self.enabled = enabled;
        if enabled {
            self.refresh();
        } else {
            self.gnome_ids.clear();
            self.local_ids.clear();
            match fs::remove_file(&self.local_path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    pub(crate) fn record_launch(&mut self, id: &str) -> io::Result<()> {
        if !self.enabled || !valid_id(id) {
            return Ok(());
        }
        self.local_ids.retain(|old| old != id);
        self.local_ids.insert(0, id.to_owned());
        self.local_ids.truncate(MAX_RECENTS);
        if let Some(dir) = self.local_path.parent() {
            spotlight::indexer::ensure_private_dir(dir)?;
        }
        let data = self.local_ids.join("\n");
        glib::file_set_contents_full(
            &self.local_path,
            data.as_bytes(),
            glib::FileSetContentsFlags::CONSISTENT | glib::FileSetContentsFlags::DURABLE,
            0o600,
        )
        .map_err(io::Error::other)
    }

    pub(crate) fn ids(&self) -> &[String] {
        if !self.enabled {
            &[]
        } else if self.gnome_ids.is_empty() {
            &self.local_ids
        } else {
            &self.gnome_ids
        }
    }

    pub(crate) fn label(&self) -> Option<String> {
        if self.ids().is_empty() {
            None
        } else if self.gnome_ids.is_empty() {
            Some(spotlight::i18n::tr("recents.spotlight"))
        } else {
            Some(spotlight::i18n::tr("recents.gnome"))
        }
    }
}

fn valid_id(id: &str) -> bool {
    id.len() <= 255
        && id.len() > ".desktop".len()
        && id.ends_with(".desktop")
        && id.trim() == id
        && !id.contains(['/', '\\'])
        && !id.chars().any(char::is_control)
}

fn read_bounded(path: &Path, max_bytes: u64) -> io::Result<String> {
    let bytes = spotlight::indexer::read_regular_file_bounded(path, max_bytes)?;
    String::from_utf8(bytes).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-utf8 recents"))
}

fn parse_local(raw: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    raw.lines()
        .filter(|id| valid_id(id) && seen.insert(*id))
        .take(MAX_RECENTS)
        .map(str::to_owned)
        .collect()
}

fn parse_gnome_usage(raw: &str) -> Vec<String> {
    // GNOME Shell emits <application id="..." score="..." last-seen="..."/>.
    // GLib's GMarkup parser interprets escaped IDs without loading an external DTD.
    unsafe extern "C" fn start(
        _context: *mut glib::ffi::GMarkupParseContext,
        name: *const c_char,
        mut names: *mut *const c_char,
        mut values: *mut *const c_char,
        user_data: glib::ffi::gpointer,
        _error: *mut *mut glib::ffi::GError,
    ) {
        // GMarkup owns the NUL-terminated element string and attribute arrays and
        // only calls this while the mutable map provided below is alive.
        unsafe {
            if CStr::from_ptr(name).to_bytes() != b"application" {
                return;
            }
            let mut id = None;
            let mut ts = None;
            while !(*names).is_null() {
                let key = CStr::from_ptr(*names).to_bytes();
                let value = CStr::from_ptr(*values).to_str().ok();
                match key {
                    b"id" => id = value.filter(|value| valid_id(value)),
                    b"last-seen" => ts = value.and_then(|value| value.parse::<u64>().ok()),
                    _ => {}
                }
                names = names.add(1);
                values = values.add(1);
            }
            if let (Some(id), Some(ts)) = (id, ts.filter(|value| *value > 0)) {
                let apps = &mut *user_data.cast::<HashMap<String, u64>>();
                let newest = apps.entry(id.to_owned()).or_default();
                *newest = (*newest).max(ts);
            }
        }
    }

    let mut apps = HashMap::<String, u64>::new();
    let parser = glib::ffi::GMarkupParser {
        start_element: Some(start),
        end_element: None,
        text: None,
        passthrough: None,
        error: None,
    };
    // Parser and apps outlive the context; parse and end_parse run synchronously.
    // GLib only uses the provided length of the borrowed input.
    let success = unsafe {
        let context = glib::ffi::g_markup_parse_context_new(
            &parser,
            glib::ffi::G_MARKUP_DEFAULT_FLAGS,
            (&mut apps as *mut HashMap<String, u64>).cast(),
            None,
        );
        let success = glib::ffi::g_markup_parse_context_parse(
            context,
            raw.as_ptr().cast(),
            raw.len() as _,
            ptr::null_mut(),
        ) != 0
            && glib::ffi::g_markup_parse_context_end_parse(context, ptr::null_mut()) != 0;
        glib::ffi::g_markup_parse_context_unref(context);
        success
    };
    if !success {
        return Vec::new();
    }
    let mut ordered: Vec<_> = apps.into_iter().collect();
    ordered.sort_unstable_by(|(a, at), (b, bt)| bt.cmp(at).then_with(|| a.cmp(b)));
    ordered.into_iter().map(|(id, _)| id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gnome_uses_last_focus_not_frequency_and_deduplicates() {
        let fixture = r#"<?xml version="1.0"?>
<application-state><context id="">
    <application id="older.desktop" score="299" last-seen="17"/>
    <application last-seen="32" id="new&amp;used.desktop" score="1"/>
    <application id="older.desktop" last-seen="4"/>
    <application id="never.desktop" last-seen="0"/>
    <application id="/an/invalid.desktop" last-seen="500"/>
    <application id="badtime.desktop" last-seen="garbage"/>
</context></application-state>"#;
        assert_eq!(
            parse_gnome_usage(fixture),
            ["new&used.desktop", "older.desktop"]
        );
        assert!(parse_gnome_usage("<application-state>").is_empty());
    }

    #[test]
    fn local_fallback_is_ordered_private_and_purged_when_disabled() {
        use std::os::unix::fs::PermissionsExt;
        spotlight::i18n::set_locale_override(Some("pt-BR"));
        let dir = glib::tmp_dir().join(format!("spotlight-recents-{}", glib::uuid_string_random()));
        let path = dir.join("recent-apps");
        let mut recents = Recents::from_sources(true, path.clone(), None);
        recents.record_launch("alpha.desktop").unwrap();
        recents.record_launch("beta.desktop").unwrap();
        recents.record_launch("alpha.desktop").unwrap();
        assert_eq!(recents.ids(), ["alpha.desktop", "beta.desktop"]);
        assert_eq!(recents.label().as_deref(), Some("Recentes no Spotlight"));
        spotlight::i18n::set_locale_override(Some("en"));
        assert_eq!(recents.label().as_deref(), Some("Recent in Spotlight"));
        spotlight::i18n::reload_from_env();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let mut restored = Recents::from_sources(true, path.clone(), None);
        assert_eq!(restored.ids(), ["alpha.desktop", "beta.desktop"]);
        restored.set_enabled(false).unwrap();
        restored.record_launch("ignored.desktop").unwrap();
        assert!(restored.ids().is_empty());
        assert!(restored.label().is_none());
        assert!(!path.exists());
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn local_does_not_accept_paths_or_duplicate_ids() {
        assert_eq!(
            parse_local("a.desktop\n../../other.desktop\na.desktop\nb.desktop\n"),
            ["a.desktop", "b.desktop"]
        );
    }
}
