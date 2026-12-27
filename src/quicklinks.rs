//! Parameterized Quicklinks (`gh {query}`) and Dynamic Snippets (`;sig`, `{date}`, `{clipboard}`, `{uuid}`).

use crate::devtools::{generate_uuid_v4, url_encode};
use crate::files::MediaKind;
use crate::fold::{fold_text, strip_folded_prefix};
use crate::i18n;
use crate::query::{Action, Entry, Kind, Scored};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Quicklink {
    pub key: String,
    pub name: String,
    pub url_template: String,
    pub icon: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snippet {
    pub key: String,
    pub name: String,
    pub template: String,
}

#[derive(Clone, Debug)]
pub struct QuicklinkStore {
    path: PathBuf,
    items: Vec<Quicklink>,
}

#[derive(Clone, Debug)]
pub struct SnippetStore {
    path: PathBuf,
    items: Vec<Snippet>,
}

fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|h| h.join(".config"))
                .unwrap_or_else(|| {
                    let uid = unsafe { libc::geteuid() };
                    std::env::temp_dir().join(format!("spotlight-{uid}"))
                })
        })
        .join("spotlight")
}

fn is_valid_http_template(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

fn default_quicklinks() -> Vec<Quicklink> {
    vec![
        Quicklink {
            key: "gh".into(),
            name: "GitHub Search".into(),
            url_template: "https://github.com/search?q={query}".into(),
            icon: "web-browser".into(),
        },
        Quicklink {
            key: "yt".into(),
            name: "YouTube".into(),
            url_template: "https://www.youtube.com/results?search_query={query}".into(),
            icon: "video-x-generic".into(),
        },
        Quicklink {
            key: "crates".into(),
            name: "crates.io".into(),
            url_template: "https://crates.io/search?q={query}".into(),
            icon: "package-x-generic".into(),
        },
        Quicklink {
            key: "npm".into(),
            name: "npm".into(),
            url_template: "https://www.npmjs.com/search?q={query}".into(),
            icon: "package-x-generic".into(),
        },
        Quicklink {
            key: "wiki".into(),
            name: "Wikipedia".into(),
            url_template: i18n::tr("quicklinks.wiki_url"),
            icon: "web-browser".into(),
        },
        Quicklink {
            key: "maps".into(),
            name: "Google Maps".into(),
            url_template: "https://www.google.com/maps/search/{query}".into(),
            icon: "mark-location-symbolic".into(),
        },
        Quicklink {
            key: "trad".into(),
            name: "Google Translate".into(),
            url_template: "https://translate.google.com/?sl=auto&tl=en&text={query}".into(),
            icon: "accessories-dictionary".into(),
        },
    ]
}

fn default_snippets() -> Vec<Snippet> {
    i18n::default_snippets()
        .into_iter()
        .map(|(key, name, template)| Snippet {
            key,
            name,
            template,
        })
        .collect()
}

impl QuicklinkStore {
    pub fn load() -> Self {
        Self::load_at(config_dir().join("quicklinks.json"))
    }

    fn parse_items(arr: &[Value]) -> Vec<Quicklink> {
        let mut custom = Vec::new();
        for item in arr {
            let (Some(key), Some(name), Some(url_template)) = (
                item.get("key").and_then(|v| v.as_str()),
                item.get("name").and_then(|v| v.as_str()),
                item.get("url").and_then(|v| v.as_str()),
            ) else {
                continue;
            };
            let key = fold_text(key.trim());
            if key.is_empty() || !is_valid_http_template(url_template) {
                continue;
            }
            let icon = item
                .get("icon")
                .and_then(|v| v.as_str())
                .unwrap_or("web-browser")
                .to_string();
            custom.push(Quicklink {
                key,
                name: name.to_string(),
                url_template: url_template.trim().to_string(),
                icon,
            });
        }
        custom
    }

    pub fn load_at(path: PathBuf) -> Self {
        let mut items = default_quicklinks();
        if let Ok(bytes) = crate::indexer::read_regular_file_bounded(&path, 512 * 1024) {
            if let Ok(val) = serde_json::from_slice::<Value>(&bytes) {
                if let Some(arr) = val.get("items").and_then(|v| v.as_array()) {
                    // Explicit versioned format: honor exact saved list (including empty []).
                    items = Self::parse_items(arr);
                } else if let Some(arr) = val.as_array() {
                    // Legacy hand-written array: overlay custom entries on top of defaults.
                    let custom = Self::parse_items(arr);
                    if !custom.is_empty() {
                        let mut merged = custom;
                        for def in default_quicklinks() {
                            if !merged.iter().any(|q| q.key == def.key) {
                                merged.push(def);
                            }
                        }
                        items = merged;
                    }
                }
            }
        }
        Self { path, items }
    }

    pub fn items(&self) -> &[Quicklink] {
        &self.items
    }

    pub fn add(&mut self, key: &str, name: &str, url_template: &str) -> bool {
        let key = fold_text(key.trim());
        if key.is_empty() || key.contains(char::is_whitespace) || !is_valid_http_template(url_template)
        {
            return false;
        }
        let title = if name.trim().is_empty() {
            key.to_uppercase()
        } else {
            name.trim().to_string()
        };
        self.items.retain(|q| q.key != key);
        self.items.insert(
            0,
            Quicklink {
                key,
                name: title,
                url_template: url_template.trim().to_string(),
                icon: "web-browser".to_string(),
            },
        );
        self.save()
    }

    pub fn remove(&mut self, key: &str) -> bool {
        let key = fold_text(key.trim());
        let before = self.items.len();
        self.items.retain(|q| q.key != key);
        self.items.len() != before && self.save()
    }

    fn save(&self) -> bool {
        save_json(
            &self.path,
            &json!({
                "version": 1,
                "items": self.items
                    .iter()
                    .map(|q| {
                        json!({
                            "key": q.key,
                            "name": q.name,
                            "url": q.url_template,
                            "icon": q.icon,
                        })
                    })
                    .collect::<Vec<_>>()
            }),
        )
    }

    /// Match queries like `gh rust async` or `gh: rust async` against saved Quicklinks.
    pub fn match_query(&self, raw: &str, clipboard: &str) -> Vec<Scored> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let (head, arg) = if let Some((k, rest)) = trimmed.split_once(' ') {
            (fold_text(k.trim_end_matches(':')), rest.trim())
        } else if let Some((k, rest)) = trimmed.split_once(':') {
            if rest.starts_with('/') {
                return out;
            }
            (fold_text(k), rest.trim())
        } else {
            (fold_text(trimmed), "")
        };

        for ql in &self.items {
            if ql.key == head {
                let url = expand_url_template(&ql.url_template, arg, clipboard);
                if !is_valid_http_template(&url) {
                    continue;
                }
                let title = if arg.is_empty() {
                    ql.name.clone()
                } else {
                    format!("{}: {arg}", ql.name)
                };
                out.push(Scored {
                    entry: Entry {
                        title,
                        keywords: ql.key.clone(),
                        detail: i18n::tr_fmt("quicklinks.detail", &[("key", &ql.key), ("url", &url)]),
                        icon: ql.icon.clone(),
                        kind: Kind::Quicklink,
                        action: Action::OpenUrl,
                        target: url,
                        directory: false,
                        last_visit_unix_seconds: None,
                        history_browser_id: None,
                        media: MediaKind::Other,
                        dimensions: None,
                        file_size: None,
                        plugin_actions: Vec::new(),
                        preview_text: None,
                        color_rgba: None,
                        pinned: false,
                    },
                    score: if arg.is_empty() { 940 } else { 2060 },
                });
            }
        }
        out
    }
}

impl SnippetStore {
    pub fn load() -> Self {
        Self::load_at(config_dir().join("snippets.json"))
    }

    fn parse_items(arr: &[Value]) -> Vec<Snippet> {
        let mut custom = Vec::new();
        for item in arr {
            let (Some(key), Some(template)) = (
                item.get("key").and_then(|v| v.as_str()),
                item.get("template").and_then(|v| v.as_str()),
            ) else {
                continue;
            };
            let key = fold_text(key.trim().trim_start_matches(';'));
            if key.is_empty() || template.is_empty() {
                continue;
            }
            let name = item
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or(&key)
                .to_string();
            custom.push(Snippet {
                key,
                name,
                template: template.to_string(),
            });
        }
        custom
    }

    pub fn load_at(path: PathBuf) -> Self {
        let mut items = default_snippets();
        if let Ok(bytes) = crate::indexer::read_regular_file_bounded(&path, 512 * 1024) {
            if let Ok(val) = serde_json::from_slice::<Value>(&bytes) {
                if let Some(arr) = val.get("items").and_then(|v| v.as_array()) {
                    items = Self::parse_items(arr);
                } else if let Some(arr) = val.as_array() {
                    let custom = Self::parse_items(arr);
                    if !custom.is_empty() {
                        let mut merged = custom;
                        for def in default_snippets() {
                            if !merged.iter().any(|s| s.key == def.key) {
                                merged.push(def);
                            }
                        }
                        items = merged;
                    }
                }
            }
        }
        Self { path, items }
    }

    pub fn add(&mut self, key: &str, name: &str, template: &str) -> bool {
        let key = fold_text(key.trim().trim_start_matches(';'));
        if key.is_empty() || key.contains(char::is_whitespace) || template.is_empty() {
            return false;
        }
        let title = if name.trim().is_empty() {
            i18n::tr_fmt("snippets.default_name", &[("key", &key)])
        } else {
            name.trim().to_string()
        };
        let mut unescaped = String::with_capacity(template.len());
        let mut chars = template.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('n') => unescaped.push('\n'),
                    Some('\\') => unescaped.push('\\'),
                    Some(other) => {
                        unescaped.push('\\');
                        unescaped.push(other);
                    }
                    None => unescaped.push('\\'),
                }
            } else {
                unescaped.push(ch);
            }
        }
        self.items.retain(|s| s.key != key);
        self.items.insert(
            0,
            Snippet {
                key,
                name: title,
                template: unescaped,
            },
        );
        self.save()
    }

    pub fn remove(&mut self, key: &str) -> bool {
        let key = fold_text(key.trim().trim_start_matches(';'));
        let before = self.items.len();
        self.items.retain(|s| s.key != key);
        self.items.len() != before && self.save()
    }

    fn save(&self) -> bool {
        save_json(
            &self.path,
            &json!({
                "version": 1,
                "items": self.items
                    .iter()
                    .map(|s| {
                        json!({
                            "key": s.key,
                            "name": s.name,
                            "template": s.template,
                        })
                    })
                    .collect::<Vec<_>>()
            }),
        )
    }

    pub fn search(&self, filter: &str, clipboard: &str, limit: usize) -> Vec<Scored> {
        let q = fold_text(filter.trim());
        let mut out = Vec::new();
        for (idx, item) in self.items.iter().enumerate() {
            let name_f = fold_text(&item.name);
            let score = if q.is_empty() {
                950 - idx as i32
            } else if item.key == q {
                1200
            } else if item.key.starts_with(&q) {
                1050
            } else if name_f.contains(&q) || fold_text(&item.template).contains(&q) {
                820
            } else {
                continue;
            };
            let expanded = expand_snippet_template(&item.template, clipboard);
            let single_line: String = expanded.split_whitespace().collect::<Vec<_>>().join(" ");
            let preview_line = if single_line.chars().count() > 72 {
                let mut s: String = single_line.chars().take(69).collect();
                s.push_str("...");
                s
            } else {
                single_line
            };
            out.push(Scored {
                entry: Entry {
                    title: format!(";{}  ·  {}", item.key, item.name),
                    keywords: item.key.clone(),
                    detail: i18n::tr_fmt("snippets.detail", &[("preview", &preview_line)]),
                    icon: "document-edit-symbolic".to_string(),
                    kind: Kind::Snippet,
                    action: Action::Copy,
                    target: expanded.clone(),
                    directory: false,
                    last_visit_unix_seconds: None,
                    history_browser_id: None,
                    media: MediaKind::Other,
                    dimensions: None,
                    file_size: None,
                    plugin_actions: Vec::new(),
                    preview_text: Some(expanded),
                    color_rgba: None,
                    pinned: false,
                },
                score,
            });
        }
        out.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.entry.title.cmp(&b.entry.title)));
        out.truncate(limit);
        out
    }
}

pub fn expand_url_template(template: &str, arg: &str, clipboard: &str) -> String {
    let encoded_query = url_encode(arg);
    let encoded_clip = url_encode(clipboard.trim());
    let parts: Vec<&str> = arg.split_whitespace().collect();
    let p1 = url_encode(parts.first().copied().unwrap_or(""));
    let p2 = url_encode(parts.get(1).copied().unwrap_or(""));

    // Single-pass scan so literal `{clipboard}` in `{raw}` never leaks clipboard contents.
    let mut out = String::with_capacity(template.len() + encoded_query.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let token = &after_open[..close];
        match token {
            "query" => out.push_str(&encoded_query),
            "raw" => out.push_str(arg),
            "1" => out.push_str(&p1),
            "2" => out.push_str(&p2),
            "clipboard" => out.push_str(&encoded_clip),
            _ => {
                out.push('{');
                out.push_str(token);
                out.push('}');
            }
        }
        rest = &after_open[close + 1..];
    }
    out.push_str(rest);
    out
}

pub fn expand_snippet_template(template: &str, clipboard: &str) -> String {
    let now = glib::DateTime::now_local().ok();
    let date_fmt = i18n::tr("snippets.date_format");
    let dt_fmt = i18n::tr("snippets.datetime_format");
    let date = now
        .as_ref()
        .and_then(|d| d.format(&date_fmt).ok())
        .map(String::from)
        .unwrap_or_default();
    let iso = now
        .as_ref()
        .and_then(|d| d.format("%Y-%m-%d").ok())
        .map(String::from)
        .unwrap_or_default();
    let time = now
        .as_ref()
        .and_then(|d| d.format("%H:%M").ok())
        .map(String::from)
        .unwrap_or_default();
    let datetime = now
        .as_ref()
        .and_then(|d| d.format(&dt_fmt).ok())
        .map(String::from)
        .unwrap_or_default();

    // Single-pass scan so literal `{uuid}`/`{date}` inside clipboard text is never re-expanded,
    // and multiple `{uuid}` tokens each get a distinct UUID v4.
    let mut out = String::with_capacity(template.len() + clipboard.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let token = &after_open[..close];
        match token {
            "date" => out.push_str(&date),
            "iso" => out.push_str(&iso),
            "time" => out.push_str(&time),
            "datetime" => out.push_str(&datetime),
            "clipboard" => out.push_str(clipboard),
            "uuid" => out.push_str(&generate_uuid_v4()),
            _ => {
                out.push('{');
                out.push_str(token);
                out.push('}');
            }
        }
        rest = &after_open[close + 1..];
    }
    out.push_str(rest);
    out
}

/// Command-mode helpers for `> quicklink add ...` and `> snippet add ...`.
pub fn command_entries(filter: &str) -> Vec<Scored> {
    let trimmed = filter.trim();
    let mut out = Vec::new();

    // `> quicklink add <key> <url_with_{query}>`
    if let Some(rest_orig) = strip_folded_prefix(trimmed, "quicklink add ") {
        let orig = rest_orig.trim();
        let mut parts = orig.splitn(2, char::is_whitespace);
        if let (Some(key), Some(url)) = (parts.next(), parts.next()) {
            let url = url.trim();
            if !key.is_empty() && is_valid_http_template(url) {
                out.push(Scored {
                    entry: Entry {
                        title: i18n::tr_fmt("quicklinks.save_title", &[("key", key)]),
                        keywords: String::new(),
                        detail: url.to_string(),
                        icon: "bookmark-new-symbolic".to_string(),
                        kind: Kind::Command,
                        action: Action::QuicklinkManage,
                        target: format!("ql:add\0{key}\0{key}\0{url}"),
                        directory: false,
                        last_visit_unix_seconds: None,
                        history_browser_id: None,
                        media: MediaKind::Other,
                        dimensions: None,
                        file_size: None,
                        plugin_actions: Vec::new(),
                        preview_text: Some(i18n::tr_fmt(
                            "quicklinks.save_preview",
                            &[("key", key), ("url", url)],
                        )),
                        color_rgba: None,
                        pinned: false,
                    },
                    score: 1980,
                });
            }
        }
    }

    // `> snippet add <key> <template>`
    if let Some(rest_orig) = strip_folded_prefix(trimmed, "snippet add ") {
        let orig = rest_orig.trim();
        let mut parts = orig.splitn(2, char::is_whitespace);
        if let (Some(key), Some(body)) = (parts.next(), parts.next()) {
            let body = body.trim();
            if !key.is_empty() && !body.is_empty() {
                out.push(Scored {
                    entry: Entry {
                        title: i18n::tr_fmt("snippets.save_title", &[("key", key)]),
                        keywords: String::new(),
                        detail: body.to_string(),
                        icon: "document-edit-symbolic".to_string(),
                        kind: Kind::Command,
                        action: Action::QuicklinkManage,
                        target: format!("sn:add\0{key}\0{key}\0{body}"),
                        directory: false,
                        last_visit_unix_seconds: None,
                        history_browser_id: None,
                        media: MediaKind::Other,
                        dimensions: None,
                        file_size: None,
                        plugin_actions: Vec::new(),
                        preview_text: Some(i18n::tr_fmt(
                            "snippets.save_preview",
                            &[("key", key), ("body", body)],
                        )),
                        color_rgba: None,
                        pinned: false,
                    },
                    score: 1980,
                });
            }
        }
    }

    out
}

fn save_json(path: &Path, val: &Value) -> bool {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::time::{SystemTime, UNIX_EPOCH};

    let Ok(bytes) = serde_json::to_vec_pretty(val) else {
        return false;
    };
    let Some(parent) = path.parent() else {
        return false;
    };
    if crate::indexer::ensure_private_dir(parent).is_err() {
        return false;
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "data.json".to_string());
    let tmp = parent.join(format!(".{name}.{}.{stamp}.tmp", std::process::id()));
    let write_res = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| {
            f.write_all(&bytes)?;
            f.sync_all()
        });
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    if fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn expands_quicklinks_and_dynamic_snippets() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("spotlight-ql-{nanos}"));
        let mut ql = QuicklinkStore::load_at(dir.join("quicklinks.json"));
        assert!(ql.add("jira", "Jira Ticket", "https://jira.local/browse/{1}?q={clipboard}"));
        let hits = ql.match_query("jira PROJ-42", "abc def");
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hits[0].entry.target,
            "https://jira.local/browse/PROJ-42?q=abc%20def"
        );

        let mut sn = SnippetStore::load_at(dir.join("snippets.json"));
        assert!(sn.add("sig", "Assinatura", "Oi {clipboard}\\nID: {uuid}"));
        let sh = sn.search("sig", "Mundo", 10);
        assert_eq!(sh.len(), 1);
        assert!(sh[0].entry.target.starts_with("Oi Mundo\nID: "));
        assert_eq!(sh[0].entry.target.len(), "Oi Mundo\nID: ".len() + 36);

        // Reject unsafe non-HTTP(S) schemes in Quicklinks.
        assert!(!ql.add("bad1", "XSS", "javascript:alert(1)"));
        assert!(!ql.add("bad2", "File", "file:///etc/passwd"));

        // Single-pass snippet expansion: literal `{uuid}` in clipboard must NOT be rewritten,
        // and repeated `{uuid}` placeholders must produce distinct values.
        let safe_clip = expand_snippet_template("clip={clipboard} id={uuid}", "{uuid}");
        assert!(safe_clip.starts_with("clip={uuid} id="));
        let pair = expand_snippet_template("{uuid}|{uuid}", "");
        let (u1, u2) = pair.split_once('|').unwrap();
        assert_ne!(u1, u2);

        // Deleting all quicklinks must persist empty list across reload.
        let keys: Vec<String> = ql.items().iter().map(|q| q.key.clone()).collect();
        for k in keys {
            assert!(ql.remove(&k));
        }
        let reloaded = QuicklinkStore::load_at(dir.join("quicklinks.json"));
        assert!(reloaded.items().is_empty());

        // Accented command prefixes must never panic on UTF-8 boundaries.
        let cmds = command_entries("qüíçklîñk ádd demo https://example.com/{query}");
        assert_eq!(cmds.len(), 1);

        // Single-pass URL expansion: literal `{clipboard}` in `{raw}` must NOT leak clipboard.
        let expanded = expand_url_template(
            "https://example.com/?r={raw}&c={clipboard}",
            "{clipboard}",
            "SECRET_TOKEN",
        );
        assert_eq!(
            expanded,
            "https://example.com/?r={clipboard}&c=SECRET_TOKEN"
        );

        // Saved JSON files must be atomic with 0600 permissions.
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(dir.join("quicklinks.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
