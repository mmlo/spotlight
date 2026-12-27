//! Extensible, zero-hardcode internationalization (i18n) engine.
//!
//! - English (`locales/en.json`) is always the canonical default fallback.
//! - Automatically detects the user's system locale (`SPOTLIGHT_LANG` > `LC_ALL` > `LC_MESSAGES` > `LANGUAGE` > `LANG`).
//! - Supports runtime external translation files in:
//!   - `$XDG_CONFIG_HOME/spotlight/locales/<lang>.json`
//!   - `$XDG_DATA_HOME/spotlight/locales/<lang>.json`
//!   - `$XDG_DATA_DIRS/spotlight/locales/<lang>.json`
//!
//!   allowing contributors or forks to add/test new languages without recompiling.

use crate::fold::fold_text;
use serde_json::Value;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

const EN_JSON: &str = include_str!("../locales/en.json");
const PT_BR_JSON: &str = include_str!("../locales/pt-BR.json");
const MAX_EXTERNAL_LOCALE_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Debug)]
pub struct ActionTranslation {
    pub title: String,
    pub detail: String,
    /// Merged English + active locale keywords so both English and localized queries match.
    pub keywords: String,
}

#[derive(Clone, Debug)]
pub struct LocalizedEmoji {
    pub glyph: String,
    pub name: String,
    /// Merged English + active locale keywords so `:fire` and `:fogo` both work.
    pub keywords: String,
    pub name_folded: String,
    pub keywords_folded: String,
}

#[derive(Clone, Debug)]
struct LocaleBundle {
    code: String,
    strings: HashMap<String, String>,
    triggers: HashMap<String, Vec<String>>,
    actions: HashMap<String, ActionTranslation>,
    emojis: Vec<LocalizedEmoji>,
    default_snippets: Vec<(String, String, String)>,
}

static ACTIVE: OnceLock<RwLock<LocaleBundle>> = OnceLock::new();

thread_local! {
    static THREAD_OVERRIDE: RefCell<Option<LocaleBundle>> = const { RefCell::new(None) };
}

fn store() -> &'static RwLock<LocaleBundle> {
    ACTIVE.get_or_init(|| RwLock::new(build_bundle(None)))
}

fn with_bundle<R>(f: impl FnOnce(&LocaleBundle) -> R) -> R {
    THREAD_OVERRIDE.with(|cell| {
        if let Some(bundle) = cell.borrow().as_ref() {
            return f(bundle);
        }
        let guard = store().read().unwrap_or_else(|e| e.into_inner());
        f(&guard)
    })
}

/// Normalize a POSIX locale tag like `pt_BR.UTF-8` into candidate file stems in priority order,
/// e.g. `["pt-BR", "pt_BR", "pt"]`.
pub fn locale_candidates(raw: &str) -> Vec<String> {
    let cleaned = raw
        .trim()
        .split('.')
        .next()
        .unwrap_or("")
        .split('@')
        .next()
        .unwrap_or("")
        .trim();
    if cleaned.is_empty()
        || cleaned.len() > 32
        || !cleaned
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        || cleaned.eq_ignore_ascii_case("C")
        || cleaned.eq_ignore_ascii_case("POSIX")
    {
        return Vec::new();
    }
    let mut out = Vec::new();
    let hyphen = cleaned.replace('_', "-");
    if !hyphen.is_empty() {
        out.push(hyphen.clone());
    }
    if cleaned != hyphen {
        out.push(cleaned.to_string());
    }
    if let Some((lang, _)) = hyphen.split_once('-') {
        let lower = lang.to_ascii_lowercase();
        if !out.iter().any(|c| c.eq_ignore_ascii_case(&lower)) {
            out.push(lower);
        }
    }
    out
}

/// Detect the preferred locale tag from standard POSIX environment variables.
pub fn detect_system_locale_raw() -> Option<String> {
    for var in ["SPOTLIGHT_LANG", "LC_ALL", "LC_MESSAGES", "LANGUAGE", "LANG"] {
        if let Ok(val) = std::env::var(var) {
            let candidate = if var == "LANGUAGE" {
                val.split(':').next().unwrap_or("").trim()
            } else {
                val.trim()
            };
            if !candidate.is_empty() {
                return Some(candidate.to_string());
            }
        }
    }
    None
}

fn locale_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if let Some(cfg) = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home.as_ref().map(|h| h.join(".config")))
    {
        dirs.push(cfg.join("spotlight/locales"));
    }
    if let Some(data) = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home.as_ref().map(|h| h.join(".local/share")))
    {
        dirs.push(data.join("spotlight/locales"));
    }
    let data_dirs = std::env::var_os("XDG_DATA_DIRS")
        .unwrap_or_else(|| std::ffi::OsString::from("/usr/local/share:/usr/share"));
    for dir in std::env::split_paths(&data_dirs).filter(|p| p.is_absolute()) {
        dirs.push(dir.join("spotlight/locales"));
    }
    dirs
}

fn read_bounded_locale_file(path: &Path) -> Option<String> {
    let bytes = crate::indexer::read_regular_file_bounded(path, MAX_EXTERNAL_LOCALE_BYTES).ok()?;
    String::from_utf8(bytes).ok()
}

fn find_external_locale_in(candidates: &[String], dirs: &[PathBuf]) -> Option<(String, String)> {
    for dir in dirs {
        for cand in candidates {
            let p = dir.join(format!("{cand}.json"));
            if let Some(raw) = read_bounded_locale_file(&p) {
                return Some((cand.clone(), raw));
            }
            let lower = dir.join(format!("{}.json", cand.to_ascii_lowercase()));
            if lower != p {
                if let Some(raw) = read_bounded_locale_file(&lower) {
                    return Some((cand.clone(), raw));
                }
            }
        }
    }
    None
}

fn embedded_locale(tag: &str) -> Option<&'static str> {
    let lower = tag.to_ascii_lowercase();
    if lower == "en" || lower.starts_with("en-") || lower.starts_with("en_") {
        return Some(EN_JSON);
    }
    if lower == "pt" || lower.starts_with("pt-") || lower.starts_with("pt_") {
        return Some(PT_BR_JSON);
    }
    None
}

fn parse_base_en() -> LocaleBundle {
    let val: Value = serde_json::from_str(EN_JSON).expect("embedded locales/en.json must be valid JSON");
    let mut strings = HashMap::new();
    if let Some(obj) = val.get("strings").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                strings.insert(k.clone(), s.to_string());
            }
        }
    }
    let mut triggers = HashMap::new();
    if let Some(obj) = val.get("triggers").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            if let Some(arr) = v.as_array() {
                let list: Vec<String> = arr
                    .iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect();
                triggers.insert(k.clone(), list);
            }
        }
    }
    let mut actions = HashMap::new();
    if let Some(obj) = val.get("actions").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            let title = v.get("title").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let detail = v.get("detail").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let keywords = v
                .get("keywords")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            actions.insert(
                k.clone(),
                ActionTranslation {
                    title,
                    detail,
                    keywords,
                },
            );
        }
    }
    let mut emojis = Vec::new();
    if let Some(arr) = val.get("emojis").and_then(|v| v.as_array()) {
        for item in arr {
            let (Some(glyph), Some(name)) = (
                item.get("glyph").and_then(|x| x.as_str()),
                item.get("name").and_then(|x| x.as_str()),
            ) else {
                continue;
            };
            let keywords = item
                .get("keywords")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            emojis.push(LocalizedEmoji {
                glyph: glyph.to_string(),
                name_folded: fold_text(name),
                keywords_folded: fold_text(&keywords),
                name: name.to_string(),
                keywords,
            });
        }
    }
    let default_snippets = parse_snippets(&val);
    LocaleBundle {
        code: "en".to_string(),
        strings,
        triggers,
        actions,
        emojis,
        default_snippets,
    }
}

fn parse_snippets(val: &Value) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    if let Some(arr) = val.get("default_snippets").and_then(|v| v.as_array()) {
        for item in arr {
            if let (Some(k), Some(n), Some(t)) = (
                item.get("key").and_then(|x| x.as_str()),
                item.get("name").and_then(|x| x.as_str()),
                item.get("template").and_then(|x| x.as_str()),
            ) {
                out.push((k.to_string(), n.to_string(), t.to_string()));
            }
        }
    }
    out
}

fn apply_overlay(bundle: &mut LocaleBundle, raw_json: &str, fallback_code: &str) {
    let Ok(val) = serde_json::from_str::<Value>(raw_json) else {
        return;
    };
    bundle.code = val
        .get("meta")
        .and_then(|m| m.get("code"))
        .and_then(|c| c.as_str())
        .unwrap_or(fallback_code)
        .to_string();

    if let Some(obj) = val.get("strings").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                bundle.strings.insert(k.clone(), s.to_string());
            }
        }
    }

    // Merge localized triggers with English triggers (folded so matching is diacritic/case-safe).
    if let Some(obj) = val.get("triggers").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            if let Some(arr) = v.as_array() {
                let entry = bundle.triggers.entry(k.clone()).or_default();
                let mut seen: HashSet<String> = entry.iter().map(|s| fold_text(s)).collect();
                for item in arr.iter().filter_map(|x| x.as_str()) {
                    let folded_item = fold_text(item);
                    if !folded_item.is_empty() && seen.insert(folded_item.clone()) {
                        entry.push(folded_item);
                    }
                }
            }
        }
    }

    // Overlay action titles/details while combining English + localized keywords.
    if let Some(obj) = val.get("actions").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            let new_title = v.get("title").and_then(|x| x.as_str());
            let new_detail = v.get("detail").and_then(|x| x.as_str());
            let new_kw = v.get("keywords").and_then(|x| x.as_str()).unwrap_or("");
            if let Some(existing) = bundle.actions.get_mut(k) {
                let en_title = existing.title.clone();
                if let Some(t) = new_title {
                    existing.title = t.to_string();
                }
                if let Some(d) = new_detail {
                    existing.detail = d.to_string();
                }
                existing.keywords = format!("{} {} {}", existing.keywords, en_title, new_kw)
                    .trim()
                    .to_string();
            } else if let Some(t) = new_title {
                bundle.actions.insert(
                    k.clone(),
                    ActionTranslation {
                        title: t.to_string(),
                        detail: new_detail.unwrap_or("").to_string(),
                        keywords: new_kw.to_string(),
                    },
                );
            }
        }
    }

    // Overlay emoji names while combining English + localized keywords.
    if let Some(arr) = val.get("emojis").and_then(|v| v.as_array()) {
        let mut by_glyph: HashMap<&str, (&str, &str)> = HashMap::new();
        for item in arr {
            if let (Some(g), Some(n)) = (
                item.get("glyph").and_then(|x| x.as_str()),
                item.get("name").and_then(|x| x.as_str()),
            ) {
                let kw = item.get("keywords").and_then(|x| x.as_str()).unwrap_or("");
                by_glyph.insert(g, (n, kw));
            }
        }
        for emoji in &mut bundle.emojis {
            if let Some((loc_name, loc_kw)) = by_glyph.get(emoji.glyph.as_str()) {
                let en_name = emoji.name.clone();
                emoji.name = (*loc_name).to_string();
                emoji.keywords = format!("{} {} {}", emoji.keywords, en_name, loc_kw)
                    .trim()
                    .to_string();
                emoji.name_folded = fold_text(&emoji.name);
                emoji.keywords_folded = fold_text(&emoji.keywords);
            }
        }
    }

    let loc_snippets = parse_snippets(&val);
    if !loc_snippets.is_empty() {
        let mut merged = loc_snippets;
        let seen_keys: HashSet<String> = merged.iter().map(|(k, _, _)| k.clone()).collect();
        for item in bundle.default_snippets.drain(..) {
            if !seen_keys.contains(&item.0) {
                merged.push(item);
            }
        }
        bundle.default_snippets = merged;
    }
}

fn build_bundle(override_locale: Option<&str>) -> LocaleBundle {
    let dirs = locale_search_dirs();
    build_bundle_with_dirs(override_locale, &dirs)
}

fn build_bundle_with_dirs(override_locale: Option<&str>, external_dirs: &[PathBuf]) -> LocaleBundle {
    let mut bundle = parse_base_en();
    let raw = override_locale
        .map(String::from)
        .or_else(detect_system_locale_raw);
    let Some(raw) = raw else {
        return bundle;
    };
    let candidates = locale_candidates(&raw);
    if candidates.is_empty() {
        return bundle;
    }

    // 1. Apply built-in embedded overlay if matching (e.g. pt-BR).
    for cand in &candidates {
        if let Some(raw_embedded) = embedded_locale(cand) {
            if !std::ptr::eq(raw_embedded, EN_JSON) {
                apply_overlay(&mut bundle, raw_embedded, cand);
            }
            break;
        }
    }

    // 2. Apply external user/system override file if present (supports any new language!).
    if let Some((code, raw_ext)) = find_external_locale_in(&candidates, external_dirs) {
        apply_overlay(&mut bundle, &raw_ext, &code);
    }

    bundle
}

pub fn active_locale_code() -> String {
    with_bundle(|b| b.code.clone())
}

pub fn set_locale_override(code: Option<&str>) {
    THREAD_OVERRIDE.with(|cell| {
        *cell.borrow_mut() = code.map(|c| build_bundle(Some(c)));
    });
}

pub fn reload_from_env() {
    THREAD_OVERRIDE.with(|cell| {
        *cell.borrow_mut() = None;
    });
    if let Some(lock) = ACTIVE.get() {
        let mut guard = lock.write().unwrap_or_else(|e| e.into_inner());
        *guard = build_bundle(None);
    }
}

pub fn tr(key: &str) -> String {
    with_bundle(|b| {
        b.strings
            .get(key)
            .cloned()
            .unwrap_or_else(|| key.to_string())
    })
}

pub fn tr_fmt(key: &str, vars: &[(&str, &str)]) -> String {
    let template = tr(key);
    if vars.is_empty() || !template.contains('{') {
        return template;
    }
    let mut out = String::with_capacity(template.len());
    let mut rest = template.as_str();
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let token = &after_open[..close];
        if let Some((_, val)) = vars.iter().find(|(k, _)| *k == token) {
            out.push_str(val);
        } else {
            out.push('{');
            out.push_str(token);
            out.push('}');
        }
        rest = &after_open[close + 1..];
    }
    out.push_str(rest);
    out
}

pub fn triggers(group: &str) -> Vec<String> {
    with_bundle(|b| b.triggers.get(group).cloned().unwrap_or_default())
}

pub fn action_text(id: &str) -> ActionTranslation {
    with_bundle(|b| {
        b.actions
            .get(id)
            .cloned()
            .unwrap_or_else(|| ActionTranslation {
                title: id.to_string(),
                detail: String::new(),
                keywords: String::new(),
            })
    })
}

pub fn emojis() -> Vec<LocalizedEmoji> {
    with_bundle(|b| b.emojis.clone())
}

pub fn with_emojis<R>(f: impl FnOnce(&[LocalizedEmoji]) -> R) -> R {
    with_bundle(|b| f(&b.emojis))
}

pub fn default_snippets() -> Vec<(String, String, String)> {
    with_bundle(|b| b.default_snippets.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn en_and_pt_br_have_complete_key_parity() {
        let en: Value = serde_json::from_str(EN_JSON).unwrap();
        let pt: Value = serde_json::from_str(PT_BR_JSON).unwrap();

        let en_str: HashSet<&str> = en["strings"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let pt_str: HashSet<&str> = pt["strings"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(en_str, pt_str, "strings keys differ between en.json and pt-BR.json");

        let en_act: HashSet<&str> = en["actions"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let pt_act: HashSet<&str> = pt["actions"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(en_act, pt_act, "actions keys differ between en.json and pt-BR.json");

        let en_em: HashSet<&str> = en["emojis"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["glyph"].as_str().unwrap())
            .collect();
        let pt_em: HashSet<&str> = pt["emojis"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["glyph"].as_str().unwrap())
            .collect();
        assert_eq!(en_em, pt_em, "emoji glyphs differ between en.json and pt-BR.json");
    }

    #[test]
    fn resolves_default_english_pt_br_and_external_locale_file() {
        let en_b = build_bundle(Some("en_US.UTF-8"));
        assert_eq!(en_b.code, "en");
        assert_eq!(en_b.strings["search.no_results"], "No results");

        let fallback_b = build_bundle(Some("zz_ZZ.UTF-8"));
        assert_eq!(fallback_b.code, "en");
        assert_eq!(fallback_b.strings["search.no_results"], "No results");

        let pt_b = build_bundle(Some("pt_BR.UTF-8"));
        assert_eq!(pt_b.code, "pt-BR");
        assert_eq!(pt_b.strings["search.no_results"], "Nenhum resultado");
        // Both Portuguese and English emoji keywords work in pt-BR!
        let fire = pt_b.emojis.iter().find(|e| e.glyph == "🔥").unwrap();
        assert_eq!(fire.name, "Fogo");
        assert!(fire.keywords.contains("fogo") && fire.keywords.contains("fire"));

        // External runtime locale file (e.g. Spanish community translation).
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("spotlight-i18n-{nanos}"));
        let loc_dir = tmp.join("spotlight/locales");
        fs::create_dir_all(&loc_dir).unwrap();
        fs::write(
            loc_dir.join("es.json"),
            r#"{"meta":{"code":"es","name":"Español"},"strings":{"search.no_results":"Sin resultados"}}"#,
        )
        .unwrap();
        let es_b = build_bundle_with_dirs(Some("es_ES.UTF-8"), &[loc_dir]);
        assert_eq!(es_b.code, "es");
        assert_eq!(es_b.strings["search.no_results"], "Sin resultados");
        // Missing keys gracefully fall back to English!
        assert_eq!(es_b.strings["settings.tooltip"], "Spotlight settings");

        // Single-pass tr_fmt must not re-expand placeholders inside substituted values.
        set_locale_override(Some("en"));
        let formatted = tr_fmt("quicklinks.detail", &[("key", "{url}"), ("url", "SECRET")]);
        assert!(formatted.contains("{url}"));
        assert!(formatted.contains("SECRET"));
        assert!(!formatted.contains("SECRET · SECRET"));
        reload_from_env();

        // Path traversal in locale tags must be rejected completely.
        assert!(locale_candidates("/tmp/evil").is_empty());
        assert!(locale_candidates("../../etc/passwd").is_empty());
        assert!(locale_candidates("pt\\BR").is_empty());

        // Portuguese overlay must preserve English fallback snippet keys (;date, ;time, ;now).
        assert!(pt_b.default_snippets.iter().any(|(k, _, _)| k == "data"));
        assert!(pt_b.default_snippets.iter().any(|(k, _, _)| k == "date"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
