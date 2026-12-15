//! Incremental, priority-ordered SQLite + FTS5 file index with usage weighting.

use crate::files::{
    classify_path, image_dimensions, is_text_indexable, read_text_snippet, skipped_dir_or_file,
    IndexedFile, MediaKind,
};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;

const MAX_SNIPPET_BYTES: usize = 32 * 1024;
const MAX_XBEL_BYTES: u64 = 4 * 1024 * 1024;
pub const HOT_CACHE_LIMIT: usize = 12_000;
pub const FULL_SCAN_CAP: usize = 50_000;

#[derive(Clone, Debug)]
pub struct RecentXbelItem {
    pub path: String,
    pub modified_unix: i64,
    pub app_name: Option<String>,
}

/// Lower CPU and I/O scheduling priority for background indexing threads.
pub fn lower_background_priority() {
    #[cfg(target_os = "linux")]
    unsafe {
        // Nice 19 (lowest CPU priority within normal scheduler).
        let _ = libc::setpriority(libc::PRIO_PROCESS, 0, 19);
        // IOPRIO_WHO_PROCESS = 1, IOPRIO_CLASS_IDLE = 3 << 13.
        let _ = libc::syscall(libc::SYS_ioprio_set, 1 as libc::c_int, 0 as libc::c_int, 3 << 13);
    }
}

fn cpu_cores() -> f64 {
    std::thread::available_parallelism()
        .map(|n| n.get() as f64)
        .unwrap_or(2.0)
}

/// Returns true when 1-minute system load exceeds available CPU cores.
pub fn system_busy() -> bool {
    let Ok(raw) = fs::read_to_string("/proc/loadavg") else {
        return false;
    };
    let Some(first) = raw.split_whitespace().next() else {
        return false;
    };
    let Ok(load1) = first.parse::<f64>() else {
        return false;
    };
    load1 > cpu_cores() * 0.9
}

pub fn default_db_path() -> PathBuf {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp"))
                .join(".local/share")
        });
    data.join("spotlight/index.db")
}

pub fn open_db(path: &Path) -> rusqlite::Result<Connection> {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_millis(500))?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA temp_store = MEMORY;
         CREATE TABLE IF NOT EXISTS files (
             path TEXT PRIMARY KEY,
             title TEXT NOT NULL,
             title_folded TEXT NOT NULL,
             directory INTEGER NOT NULL,
             size INTEGER NOT NULL,
             mtime INTEGER NOT NULL,
             media INTEGER NOT NULL,
             width INTEGER,
             height INTEGER,
             usage_score INTEGER NOT NULL DEFAULT 0,
             open_count INTEGER NOT NULL DEFAULT 0,
             last_opened INTEGER NOT NULL DEFAULT 0,
             tags TEXT NOT NULL DEFAULT '',
             recent_app TEXT NOT NULL DEFAULT '',
             content TEXT NOT NULL DEFAULT ''
         );
         CREATE INDEX IF NOT EXISTS idx_files_hot
             ON files (usage_score DESC, mtime DESC);
         CREATE INDEX IF NOT EXISTS idx_files_media
             ON files (media, mtime DESC);
         CREATE VIRTUAL TABLE IF NOT EXISTS files_fts USING fts5(
             path UNINDEXED,
             title,
             tags,
             content,
             content='files',
             content_rowid='rowid',
             tokenize='unicode61 remove_diacritics 2'
         );
         CREATE TRIGGER IF NOT EXISTS files_ai AFTER INSERT ON files BEGIN
             INSERT INTO files_fts(rowid, path, title, tags, content)
             VALUES (new.rowid, new.path, new.title, new.tags, new.content);
         END;
         CREATE TRIGGER IF NOT EXISTS files_ad AFTER DELETE ON files BEGIN
             INSERT INTO files_fts(files_fts, rowid, path, title, tags, content)
             VALUES ('delete', old.rowid, old.path, old.title, old.tags, old.content);
         END;
         CREATE TRIGGER IF NOT EXISTS files_au AFTER UPDATE OF title, tags, content ON files BEGIN
             INSERT INTO files_fts(files_fts, rowid, path, title, tags, content)
             VALUES ('delete', old.rowid, old.path, old.title, old.tags, old.content);
             INSERT INTO files_fts(rowid, path, title, tags, content)
             VALUES (new.rowid, new.path, new.title, new.tags, new.content);
         END;",
    )?;
    Ok(conn)
}

/// Parse `~/.local/share/recently-used.xbel` for recently accessed local files.
pub fn read_recently_used_xbel(path: Option<&Path>) -> HashMap<String, RecentXbelItem> {
    let default_path = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|h| h.join(".local/share"))
        })
        .map(|d| d.join("recently-used.xbel"));
    let target = path.map(PathBuf::from).or(default_path);
    let Some(target) = target else {
        return HashMap::new();
    };
    let Ok(meta) = fs::symlink_metadata(&target) else {
        return HashMap::new();
    };
    if !meta.is_file() || meta.len() > MAX_XBEL_BYTES {
        return HashMap::new();
    }
    let mut xml = String::new();
    let Ok(mut file) = File::open(&target) else {
        return HashMap::new();
    };
    if (&mut file)
        .take(MAX_XBEL_BYTES + 1)
        .read_to_string(&mut xml)
        .is_err()
    {
        return HashMap::new();
    }
    parse_xbel(&xml)
}

pub fn parse_xbel(xml: &str) -> HashMap<String, RecentXbelItem> {
    let mut map = HashMap::new();
    let mut pos = 0;
    while let Some(rel) = xml[pos..].find("<bookmark ") {
        let start = pos + rel;
        let end = xml[start..]
            .find("</bookmark>")
            .map(|e| start + e + "</bookmark>".len())
            .unwrap_or(xml.len());
        let block = &xml[start..end];
        if let Some(href) = extract_xml_attr(block, "href=\"") {
            if let Ok(url) = Url::parse(&href) {
                if url.scheme() == "file" {
                    if let Ok(file_path) = url.to_file_path() {
                        let path_str = file_path.to_string_lossy().into_owned();
                        let modified_unix = extract_xml_attr(block, "modified=\"")
                            .and_then(|s| parse_iso8601_basic(&s))
                            .unwrap_or(0);
                        let app_name = block
                            .rfind("<bookmark:application ")
                            .and_then(|idx| extract_xml_attr(&block[idx..], "name=\""));
                        map.insert(
                            path_str.clone(),
                            RecentXbelItem {
                                path: path_str,
                                modified_unix,
                                app_name,
                            },
                        );
                    }
                }
            }
        }
        pos = end;
    }
    map
}

fn extract_xml_attr(text: &str, attr: &str) -> Option<String> {
    let idx = text.find(attr)? + attr.len();
    let end = text[idx..].find('"')?;
    Some(
        text[idx..idx + end]
            .replace("&amp;", "&")
            .replace("&quot;", "\"")
            .replace("&lt;", "<")
            .replace("&gt;", ">"),
    )
}

fn parse_iso8601_basic(ts: &str) -> Option<i64> {
    // Format like 2026-12-14T21:10:05Z
    let bytes = ts.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let year: i64 = ts.get(0..4)?.parse().ok()?;
    let month: i64 = ts.get(5..7)?.parse().ok()?;
    let day: i64 = ts.get(8..10)?.parse().ok()?;
    let hour: i64 = ts.get(11..13)?.parse().ok()?;
    let min: i64 = ts.get(14..16)?.parse().ok()?;
    let sec: i64 = ts.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Civil-from-days / days-from-civil (Howard Hinnant algorithm).
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + hour * 3600 + min * 60 + sec)
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn mtime_unix(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn priority_roots(home: &Path) -> Vec<PathBuf> {
    let candidates = [
        "Desktop",
        "Documents",
        "Downloads",
        "Pictures",
        "Videos",
        "Music",
        "Área de trabalho",
        "Documentos",
        "Imagens",
        "Vídeos",
        "Música",
    ];
    let mut seen = HashSet::new();
    let mut roots = Vec::new();
    for name in candidates {
        let p = home.join(name);
        if p.is_dir() && seen.insert(p.clone()) {
            roots.push(p);
        }
    }
    roots
}

fn compute_usage_score(
    path: &str,
    mtime: i64,
    now: i64,
    open_count: i32,
    last_opened: i64,
    xbel: Option<&RecentXbelItem>,
    is_priority_dir: bool,
) -> i32 {
    let mut score = open_count.min(30) * 15;
    if last_opened > 0 {
        let age = (now - last_opened).max(0);
        if age < 3600 {
            score += 180;
        } else if age < 86_400 {
            score += 120;
        } else if age < 7 * 86_400 {
            score += 60;
        }
    }
    if let Some(recent) = xbel {
        let age = (now - recent.modified_unix).max(0);
        if age < 86_400 {
            score += 140;
        } else if age < 7 * 86_400 {
            score += 80;
        } else {
            score += 35;
        }
    }
    let mtime_age = (now - mtime).max(0);
    if mtime_age < 86_400 {
        score += 45;
    } else if mtime_age < 7 * 86_400 {
        score += 20;
    }
    if is_priority_dir || path.contains("/Documents/") || path.contains("/Desktop/") {
        score += 15;
    }
    score
}

/// Upsert a single file or directory path into SQLite incrementally.
pub fn upsert_path(
    conn: &Connection,
    path: &Path,
    xbel: &HashMap<String, RecentXbelItem>,
    index_text: bool,
) -> rusqlite::Result<bool> {
    let Ok(meta) = fs::symlink_metadata(path) else {
        remove_path(conn, path)?;
        return Ok(false);
    };
    if meta.file_type().is_symlink() {
        return Ok(false);
    }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return Ok(false);
    };
    if skipped_dir_or_file(name) {
        return Ok(false);
    }
    let path_str = path.to_string_lossy().into_owned();
    let is_dir = meta.file_type().is_dir();
    let size = if is_dir { 0 } else { meta.len() };
    let mtime = mtime_unix(&meta);

    let existing: Option<(i64, i32, i64, String)> = conn
        .query_row(
            "SELECT mtime, open_count, last_opened, tags FROM files WHERE path = ?1",
            params![&path_str],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;

    let now = now_unix();
    let recent = xbel.get(&path_str);
    let (open_count, last_opened, tags) = existing
        .as_ref()
        .map(|(_, c, l, t)| (*c, *l, t.clone()))
        .unwrap_or_else(|| (0, 0, String::new()));
    let usage = compute_usage_score(&path_str, mtime, now, open_count, last_opened, recent, false);
    let recent_app = recent
        .and_then(|r| r.app_name.as_deref())
        .unwrap_or("");

    // Skip expensive content/header re-read if mtime has not changed.
    if let Some((old_mtime, _, _, _)) = existing {
        if old_mtime == mtime {
            conn.execute(
                "UPDATE files SET usage_score = ?1, recent_app = ?2 WHERE path = ?3",
                params![usage, recent_app, &path_str],
            )?;
            return Ok(true);
        }
    }

    let media = if is_dir {
        MediaKind::Other
    } else {
        classify_path(path)
    };
    let dims = if !is_dir && media == MediaKind::Image {
        image_dimensions(path)
    } else {
        None
    };
    let content = if !is_dir && index_text && is_text_indexable(path) {
        read_text_snippet(path, MAX_SNIPPET_BYTES).unwrap_or_default()
    } else {
        String::new()
    };

    let title = name.to_string();
    let title_folded = title.to_lowercase();
    conn.execute(
        "INSERT INTO files (path, title, title_folded, directory, size, mtime, media, width, height, usage_score, open_count, last_opened, tags, recent_app, content)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
         ON CONFLICT(path) DO UPDATE SET
            title = excluded.title,
            title_folded = excluded.title_folded,
            directory = excluded.directory,
            size = excluded.size,
            mtime = excluded.mtime,
            media = excluded.media,
            width = excluded.width,
            height = excluded.height,
            usage_score = excluded.usage_score,
            recent_app = excluded.recent_app,
            content = excluded.content",
        params![
            path_str,
            title,
            title_folded,
            i32::from(is_dir),
            size as i64,
            mtime,
            media.to_i32(),
            dims.map(|d| d.0 as i64),
            dims.map(|d| d.1 as i64),
            usage,
            open_count,
            last_opened,
            tags,
            recent_app,
            content
        ],
    )?;
    Ok(true)
}

pub fn remove_path(conn: &Connection, path: &Path) -> rusqlite::Result<()> {
    let path_str = path.to_string_lossy();
    conn.execute("DELETE FROM files WHERE path = ?1", params![path_str.as_ref()])?;
    Ok(())
}

pub fn record_file_open(conn: &Connection, path: &str) -> rusqlite::Result<()> {
    let now = now_unix();
    conn.execute(
        "UPDATE files
         SET open_count = open_count + 1,
             last_opened = ?1,
             usage_score = usage_score + 100
         WHERE path = ?2",
        params![now, path],
    )?;
    Ok(())
}

pub fn add_tag(conn: &Connection, path: &str, tag: &str) -> rusqlite::Result<Vec<String>> {
    let clean = tag.trim().trim_start_matches('#').to_lowercase();
    if clean.is_empty() || clean.contains(char::is_whitespace) {
        return Ok(Vec::new());
    }
    let current: Option<String> = conn
        .query_row("SELECT tags FROM files WHERE path = ?1", params![path], |r| r.get(0))
        .optional()?;
    let Some(current) = current else {
        return Ok(Vec::new());
    };
    let mut tags: Vec<String> = current.split_whitespace().map(str::to_string).collect();
    if !tags.iter().any(|t| t == &clean) {
        tags.push(clean);
    }
    let joined = tags.join(" ");
    conn.execute(
        "UPDATE files SET tags = ?1 WHERE path = ?2",
        params![joined, path],
    )?;
    Ok(tags)
}

pub fn remove_tag(conn: &Connection, path: &str, tag: &str) -> rusqlite::Result<Vec<String>> {
    let clean = tag.trim().trim_start_matches('#').to_lowercase();
    let current: Option<String> = conn
        .query_row("SELECT tags FROM files WHERE path = ?1", params![path], |r| r.get(0))
        .optional()?;
    let Some(current) = current else {
        return Ok(Vec::new());
    };
    let tags: Vec<String> = current
        .split_whitespace()
        .filter(|t| *t != clean)
        .map(str::to_string)
        .collect();
    let joined = tags.join(" ");
    conn.execute(
        "UPDATE files SET tags = ?1 WHERE path = ?2",
        params![joined, path],
    )?;
    Ok(tags)
}

fn row_to_indexed_file(row: &rusqlite::Row<'_>) -> rusqlite::Result<IndexedFile> {
    let width: Option<i64> = row.get(7)?;
    let height: Option<i64> = row.get(8)?;
    let tags_raw: String = row.get(10)?;
    let recent_app_raw: String = row.get(11)?;
    Ok(IndexedFile {
        path: row.get(0)?,
        title: row.get(1)?,
        title_folded: row.get(2)?,
        directory: row.get::<_, i32>(3)? != 0,
        size: row.get::<_, i64>(4)?.max(0) as u64,
        mtime: row.get(5)?,
        media: MediaKind::from_i32(row.get(6)?),
        dimensions: match (width, height) {
            (Some(w), Some(h)) if w > 0 && h > 0 => Some((w as u32, h as u32)),
            _ => None,
        },
        usage_score: row.get(9)?,
        tags: tags_raw.split_whitespace().map(str::to_string).collect(),
        recent_app: (!recent_app_raw.is_empty()).then_some(recent_app_raw),
    })
}

pub fn load_hot_cache(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<IndexedFile>> {
    let mut stmt = conn.prepare(
        "SELECT path, title, title_folded, directory, size, mtime, media, width, height, usage_score, tags, recent_app
         FROM files
         ORDER BY usage_score DESC, mtime DESC
         LIMIT ?1",
    )?;
    let rows = stmt.query_map(params![limit as i64], row_to_indexed_file)?;
    let mut out = Vec::new();
    for item in rows.flatten() {
        out.push(item);
    }
    Ok(out)
}

/// Query SQLite FTS5 for content, tags, or filenames beyond the hot cache.
pub fn query_fts(conn: &Connection, query: &str, limit: usize) -> rusqlite::Result<Vec<IndexedFile>> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let tag_only = trimmed.starts_with('#');
    let raw_terms = trimmed.trim_start_matches('#').trim();
    if raw_terms.is_empty() {
        let mut stmt = conn.prepare(
            "SELECT path, title, title_folded, directory, size, mtime, media, width, height, usage_score, tags, recent_app
             FROM files WHERE tags != '' ORDER BY usage_score DESC, mtime DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], row_to_indexed_file)?;
        return Ok(rows.flatten().collect());
    }

    let tokens: Vec<String> = raw_terms
        .split_whitespace()
        .map(|w| {
            let clean: String = w
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            clean
        })
        .filter(|w| !w.is_empty())
        .collect();
    if tokens.is_empty() {
        return Ok(Vec::new());
    }
    let fts_expr = if tag_only {
        tokens
            .iter()
            .map(|t| format!("tags : \"{t}\"*"))
            .collect::<Vec<_>>()
            .join(" AND ")
    } else {
        tokens
            .iter()
            .map(|t| format!("\"{t}\"*"))
            .collect::<Vec<_>>()
            .join(" AND ")
    };

    let mut stmt = conn.prepare(
        "SELECT f.path, f.title, f.title_folded, f.directory, f.size, f.mtime, f.media, f.width, f.height, f.usage_score, f.tags, f.recent_app
         FROM files_fts
         JOIN files f ON f.rowid = files_fts.rowid
         WHERE files_fts MATCH ?1
         ORDER BY f.usage_score DESC, bm25(files_fts) ASC
         LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![fts_expr, limit as i64], row_to_indexed_file)?;
    Ok(rows.flatten().collect())
}

/// Perform a priority-ordered incremental crawl of `home` into SQLite.
pub fn incremental_crawl(
    conn: &mut Connection,
    home: &Path,
    cap: usize,
    cancel: &AtomicBool,
) -> rusqlite::Result<usize> {
    let xbel = read_recently_used_xbel(None);
    let mut visited = HashSet::new();
    let mut queue: Vec<(PathBuf, usize, usize)> = Vec::new();

    // 1. Priority user folders first (up to depth 5).
    for dir in priority_roots(home) {
        queue.push((dir, 1, 5));
    }
    // 2. Remaining home directory (up to depth 4).
    queue.push((home.to_path_buf(), 1, 4));

    let mut seen_paths = HashSet::new();
    let mut count = 0usize;
    let mut batch = Vec::with_capacity(256);

    // Ensure recently-used files are indexed immediately with highest priority.
    for path_str in xbel.keys() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(count);
        }
        let p = PathBuf::from(path_str);
        if p.starts_with(home) && seen_paths.insert(p.clone()) {
            batch.push(p);
        }
    }

    let mut idx = 0usize;
    while idx < queue.len() && count + batch.len() < cap {
        if cancel.load(Ordering::Relaxed) {
            return Ok(count);
        }
        let (dir, depth, max_depth) = queue[idx].clone();
        idx += 1;
        if !visited.insert(dir.clone()) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if count + batch.len() >= cap {
                break;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if skipped_dir_or_file(&name) {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            let path = entry.path();
            if seen_paths.insert(path.clone()) {
                batch.push(path.clone());
            }
            if kind.is_dir() && depth < max_depth {
                queue.push((path, depth + 1, max_depth));
            }
            if batch.len() >= 200 {
                count += flush_batch(conn, &mut batch, &xbel)?;
                if system_busy() {
                    std::thread::sleep(Duration::from_millis(40));
                }
            }
        }
    }
    if !batch.is_empty() {
        count += flush_batch(conn, &mut batch, &xbel)?;
    }

    // Prune stale entries that no longer exist on disk (bounded check).
    let stale: Vec<String> = {
        let mut stmt = conn.prepare("SELECT path FROM files LIMIT ?1")?;
        let rows = stmt
            .query_map(params![cap as i64], |r| r.get::<_, String>(0))?
            .flatten()
            .filter(|p| !Path::new(p).exists())
            .collect();
        rows
    };
    if !stale.is_empty() {
        let tx = conn.transaction()?;
        for p in stale {
            tx.execute("DELETE FROM files WHERE path = ?1", params![p])?;
        }
        tx.commit()?;
    }

    Ok(count)
}

fn flush_batch(
    conn: &mut Connection,
    batch: &mut Vec<PathBuf>,
    xbel: &HashMap<String, RecentXbelItem>,
) -> rusqlite::Result<usize> {
    let tx = conn.transaction()?;
    let mut inserted = 0usize;
    for path in batch.drain(..) {
        if upsert_path(&tx, &path, xbel, true)? {
            inserted += 1;
        }
    }
    tx.commit()?;
    Ok(inserted)
}

pub fn start_background_indexer(
    db_path: PathBuf,
    home: PathBuf,
    cancel: Arc<AtomicBool>,
    on_snapshot: impl Fn(Vec<IndexedFile>) + Send + 'static,
) {
    std::thread::spawn(move || {
        lower_background_priority();
        let Ok(mut conn) = open_db(&db_path) else {
            return;
        };
        // Fast initial snapshot from existing DB so reopening/startup is instant (<10ms).
        if let Ok(cached) = load_hot_cache(&conn, HOT_CACHE_LIMIT) {
            if !cached.is_empty() {
                on_snapshot(cached);
            }
        }
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let _ = incremental_crawl(&mut conn, &home, FULL_SCAN_CAP, &cancel);
        if !cancel.load(Ordering::Relaxed) {
            if let Ok(fresh) = load_hot_cache(&conn, HOT_CACHE_LIMIT) {
                on_snapshot(fresh);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_recently_used_xbel_and_scores_priorities() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<xbel version="1.0" xmlns:bookmark="http://www.freedesktop.org/standards/desktop-bookmarks">
  <bookmark href="file:///home/user/Documents/report%20final.pdf" added="2026-12-14T20:00:00Z" modified="2026-12-14T21:10:05Z" visited="2026-12-14T21:10:05Z">
    <info>
      <metadata owner="http://freedesktop.org">
        <bookmark:applications>
          <bookmark:application name="Document Viewer" exec="&apos;evince %u&apos;" modified="2026-12-14T21:10:05Z" count="2"/>
        </bookmark:applications>
      </metadata>
    </info>
  </bookmark>
</xbel>"#;
        let parsed = parse_xbel(xml);
        let item = parsed.get("/home/user/Documents/report final.pdf").unwrap();
        assert_eq!(item.app_name.as_deref(), Some("Document Viewer"));
        assert!(item.modified_unix > 0);
    }

    #[test]
    fn sqlite_fts5_indexes_text_tags_and_hot_cache() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("spotlight-idx-{nanos}"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("Documents")).unwrap();
        let note = root.join("Documents/architecture.md");
        fs::write(&note, "Incremental SQLite FTS5 search engine design").unwrap();
        let db_path = root.join("index.db");
        let mut conn = open_db(&db_path).unwrap();
        let cancel = AtomicBool::new(false);
        let count = incremental_crawl(&mut conn, &root, 1000, &cancel).unwrap();
        assert!(count >= 2);

        let fts_hits = query_fts(&conn, "FTS5", 10).unwrap();
        assert_eq!(fts_hits.len(), 1);
        assert_eq!(fts_hits[0].title, "architecture.md");

        let tags = add_tag(&conn, note.to_str().unwrap(), "projeto").unwrap();
        assert_eq!(tags, vec!["projeto"]);

        let tag_hits = query_fts(&conn, "#projeto", 10).unwrap();
        assert_eq!(tag_hits.len(), 1);

        record_file_open(&conn, note.to_str().unwrap()).unwrap();
        let hot = load_hot_cache(&conn, 10).unwrap();
        assert_eq!(hot[0].title, "architecture.md");
        assert!(hot[0].usage_score >= 100);

        let _ = fs::remove_dir_all(&root);
    }
}
