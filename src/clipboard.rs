//! Persistent rich clipboard vault (text, colors, images, pins) with password-manager exclusion.

use crate::devtools::parse_color;
use crate::files::MediaKind;
use crate::fold::fold_text;
use crate::i18n;
use crate::query::{Action, Entry, Kind, Scored};
use gdk_pixbuf::Pixbuf;
use rusqlite::{params, Connection};
use std::collections::VecDeque;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_ITEMS: usize = 100;
const MAX_IMAGES: usize = 25;
const MAX_ITEM_BYTES: usize = 64 * 1024;
static EPHEMERAL_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardPayload {
    Text(String),
    Image { path: String, width: i32, height: i32 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardItem {
    pub id: String,
    pub payload: ClipboardPayload,
    pub preview: String,
    pub copied_unix: i64,
    pub pinned: bool,
}

#[derive(Default)]
pub struct ClipboardHistory {
    items: VecDeque<ClipboardItem>,
    db_path: Option<PathBuf>,
    media_dir: Option<PathBuf>,
    ephemeral_media_dir: Option<PathBuf>,
    persist: bool,
    conn: Option<Connection>,
}

impl Drop for ClipboardHistory {
    fn drop(&mut self) {
        if let Some(dir) = self.ephemeral_media_dir.take() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

fn is_owned_private_dir(path: &Path, uid: u32) -> bool {
    fs::symlink_metadata(path)
        .map(|m| {
            !m.file_type().is_symlink()
                && m.file_type().is_dir()
                && m.uid() == uid
                && (m.mode() & 0o077) == 0
        })
        .unwrap_or(false)
}

fn create_ephemeral_media_dir() -> Option<PathBuf> {
    let uid = unsafe { libc::geteuid() };
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && is_owned_private_dir(p, uid))
        .or_else(|| {
            let fallback = std::env::temp_dir().join(format!("spotlight-run-{uid}"));
            crate::indexer::ensure_private_dir(&fallback).ok()?;
            Some(fallback)
        })?;
    if !is_owned_private_dir(&base, uid) {
        return None;
    }
    let seq = EPHEMERAL_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = base.join(format!("spotlight-clip-{}-{seq}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&dir).ok()?;
    crate::indexer::ensure_private_dir(&dir).ok()?;
    Some(dir)
}

/// Returns true if advertised clipboard target atoms indicate a password manager / concealed secret.
pub fn is_secret_target_name(atom_name: &str) -> bool {
    let lower = atom_name.to_ascii_lowercase();
    lower == "x-kde-passwordmanagerhint"
        || lower == "application/x-1password-sentinel"
        || lower == "org.nspasteboard.concealedtype"
        || lower == "org.nspasteboard.transienttype"
        || lower == "application/x-keepassxc-secret"
        || lower.contains("passwordmanager")
}

pub fn default_clipboard_paths() -> (PathBuf, PathBuf) {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|h| h.join(".local/state"))
                .unwrap_or_else(|| {
                    let uid = unsafe { libc::geteuid() };
                    std::env::temp_dir().join(format!("spotlight-{uid}"))
                })
        });
    let base = state.join("spotlight");
    (base.join("clipboard.db"), base.join("clipboard-media"))
}

fn open_db(path: &Path) -> rusqlite::Result<Connection> {
    let conn = crate::indexer::open_private_sqlite(path, 200)?;
    conn.execute_batch(
        "PRAGMA secure_delete = ON;
         CREATE TABLE IF NOT EXISTS clipboard_items (
             id TEXT PRIMARY KEY,
             kind TEXT NOT NULL,
             content TEXT NOT NULL,
             preview TEXT NOT NULL,
             width INTEGER NOT NULL DEFAULT 0,
             height INTEGER NOT NULL DEFAULT 0,
             copied_unix INTEGER NOT NULL,
             pinned INTEGER NOT NULL DEFAULT 0
         );
         CREATE INDEX IF NOT EXISTS idx_clip_order
             ON clipboard_items(pinned DESC, copied_unix DESC);",
    )?;
    for sidecar in crate::indexer::sqlite_sidecar_paths(path) {
        let _ = crate::indexer::harden_private_file_permissions(&sidecar);
    }
    Ok(conn)
}

fn hash_bytes_hex(bytes: &[u8]) -> String {
    // 64-bit FNV-1a hex fingerprint for fast deduplication without extra crates.
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

impl ClipboardHistory {
    pub fn open_persistent(persist: bool) -> Self {
        let (db, media) = default_clipboard_paths();
        Self::open_at(db, media, persist)
    }

    pub fn open_at(db_path: PathBuf, media_dir: PathBuf, persist: bool) -> Self {
        let mut hist = Self {
            items: VecDeque::new(),
            db_path: Some(db_path.clone()),
            media_dir: Some(media_dir.clone()),
            ephemeral_media_dir: None,
            persist,
            conn: None,
        };
        if !persist {
            return hist;
        }
        let Ok(conn) = open_db(&db_path) else {
            return hist;
        };
        if let Ok(mut stmt) = conn.prepare(
            "SELECT id, kind, content, preview, width, height, copied_unix, pinned
             FROM clipboard_items
             ORDER BY pinned DESC, copied_unix DESC
             LIMIT ?1",
        ) {
            if let Ok(rows) = stmt.query_map(params![(MAX_ITEMS + 50) as i64], |r| {
                let id: String = r.get(0)?;
                let kind: String = r.get(1)?;
                let content: String = r.get(2)?;
                let preview: String = r.get(3)?;
                let width: i32 = r.get(4)?;
                let height: i32 = r.get(5)?;
                let copied_unix: i64 = r.get(6)?;
                let pinned: bool = r.get::<_, i32>(7)? != 0;
                Ok((id, kind, content, preview, width, height, copied_unix, pinned))
            }) {
                for (id, kind, content, preview, width, height, copied_unix, pinned) in rows.flatten() {
                    let payload = if kind == "image" {
                        let img_path = Path::new(&content);
                        if width <= 0
                            || height <= 0
                            || img_path.parent() != Some(media_dir.as_path())
                            || !fs::symlink_metadata(img_path)
                                .is_ok_and(|m| m.file_type().is_file())
                        {
                            continue;
                        }
                        ClipboardPayload::Image {
                            path: content,
                            width,
                            height,
                        }
                    } else {
                        ClipboardPayload::Text(content)
                    };
                    hist.items.push_back(ClipboardItem {
                        id,
                        payload,
                        preview,
                        copied_unix,
                        pinned,
                    });
                }
            }
        }
        hist.conn = Some(conn);
        hist
    }

    fn ensure_conn(&mut self) -> Option<&Connection> {
        if !self.persist {
            return None;
        }
        if self.conn.is_none() {
            let db = self.db_path.as_ref()?;
            self.conn = open_db(db).ok();
        }
        self.conn.as_ref()
    }

    fn active_media_dir(&mut self) -> Option<PathBuf> {
        if self.persist {
            return self.media_dir.clone();
        }
        if self.ephemeral_media_dir.is_none() {
            self.ephemeral_media_dir = create_ephemeral_media_dir();
        }
        self.ephemeral_media_dir.clone()
    }

    fn migrate_images_to(&mut self, dest_dir: &Path) {
        let has_images = self
            .items
            .iter()
            .any(|i| matches!(i.payload, ClipboardPayload::Image { .. }));
        if !has_images {
            return;
        }
        if crate::indexer::ensure_private_dir(dest_dir).is_err() {
            return;
        }
        for item in &mut self.items {
            if let ClipboardPayload::Image { path, .. } = &mut item.payload {
                let src = Path::new(path.as_str());
                if src.parent() == Some(dest_dir) {
                    continue;
                }
                let Some(fname) = src.file_name() else {
                    continue;
                };
                let dst = dest_dir.join(fname);
                if let Ok(bytes) = crate::indexer::read_regular_file_bounded(src, 8 * 1024 * 1024) {
                    let ok = OpenOptions::new()
                        .create(true)
                        .truncate(true)
                        .write(true)
                        .custom_flags(libc::O_NOFOLLOW)
                        .mode(0o600)
                        .open(&dst)
                        .and_then(|mut f| {
                            f.write_all(&bytes)?;
                            f.set_permissions(fs::Permissions::from_mode(0o600))
                        })
                        .is_ok();
                    if ok {
                        *path = dst.to_string_lossy().into_owned();
                    }
                }
            }
        }
    }

    pub fn set_persistent(&mut self, persist: bool) {
        self.persist = persist;
        if !persist {
            self.conn = None;
            if let Some(ephem) = self.active_media_dir() {
                self.migrate_images_to(&ephem);
            }
            self.purge_disk();
        } else {
            if let Some(dest) = self.media_dir.clone() {
                self.migrate_images_to(&dest);
            }
            if let Some(ephem) = self.ephemeral_media_dir.take() {
                let _ = fs::remove_dir_all(ephem);
            }
            self.sync_all_to_disk();
        }
    }

    pub fn latest_text(&self) -> Option<&str> {
        self.items.iter().find_map(|item| match &item.payload {
            ClipboardPayload::Text(s) => Some(s.as_str()),
            ClipboardPayload::Image { .. } => None,
        })
    }

    pub fn push(&mut self, text: &str, now_unix: i64) {
        if text.trim().is_empty() || text.len() > MAX_ITEM_BYTES {
            return;
        }
        let id = format!("txt:{}", hash_bytes_hex(text.as_bytes()));
        let was_pinned = self
            .items
            .iter()
            .find(|i| i.id == id)
            .is_some_and(|i| i.pinned);
        self.items.retain(|existing| existing.id != id);
        let compact: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let preview = if compact.chars().count() > 80 {
            let mut s: String = compact.chars().take(77).collect();
            s.push_str("...");
            s
        } else {
            compact
        };
        let item = ClipboardItem {
            id,
            payload: ClipboardPayload::Text(text.to_string()),
            preview,
            copied_unix: now_unix,
            pinned: was_pinned,
        };
        self.insert_item(item);
    }

    pub fn push_image(&mut self, pixbuf: &Pixbuf, now_unix: i64) {
        let w = pixbuf.width();
        let h = pixbuf.height();
        if w <= 0 || h <= 0 {
            return;
        }
        let Ok(png_bytes) = pixbuf.save_to_bufferv("png", &[]) else {
            return;
        };
        self.push_png_bytes_with_dims(&png_bytes, w, h, now_unix);
    }

    /// Store raw PNG bytes directly without decoding or re-encoding via GdkPixbuf on the UI thread.
    pub fn push_png_bytes(&mut self, png_bytes: &[u8], now_unix: i64) -> bool {
        if png_bytes.is_empty()
            || png_bytes.len() > 8 * 1024 * 1024
            || !png_bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        {
            return false;
        }
        let Some((w, h)) = crate::files::image_dimensions_from_bytes(png_bytes) else {
            return false;
        };
        let (Ok(wi), Ok(hi)) = (i32::try_from(w), i32::try_from(h)) else {
            return false;
        };
        if wi <= 0 || hi <= 0 {
            return false;
        }
        self.push_png_bytes_with_dims(png_bytes, wi, hi, now_unix)
    }

    fn push_png_bytes_with_dims(
        &mut self,
        png_bytes: &[u8],
        w: i32,
        h: i32,
        now_unix: i64,
    ) -> bool {
        let Some(media_dir) = self.active_media_dir() else {
            return false;
        };
        if png_bytes.is_empty() || png_bytes.len() > 8 * 1024 * 1024 {
            return false;
        }
        let hash = hash_bytes_hex(png_bytes);
        let id = format!("img:{hash}");
        let was_pinned = self
            .items
            .iter()
            .find(|i| i.id == id)
            .is_some_and(|i| i.pinned);
        self.items.retain(|existing| existing.id != id);

        if crate::indexer::ensure_private_dir(&media_dir).is_err() {
            return false;
        }
        let file_path = media_dir.join(format!("{hash}.png"));
        if !fs::symlink_metadata(&file_path).is_ok_and(|m| m.file_type().is_file()) {
            let write_ok = OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .custom_flags(libc::O_NOFOLLOW)
                .mode(0o600)
                .open(&file_path)
                .and_then(|mut f| {
                    f.write_all(png_bytes)?;
                    f.set_permissions(fs::Permissions::from_mode(0o600))
                })
                .is_ok();
            if !write_ok {
                return false;
            }
        }

        let w_str = w.to_string();
        let h_str = h.to_string();
        let item = ClipboardItem {
            id,
            payload: ClipboardPayload::Image {
                path: file_path.to_string_lossy().into_owned(),
                width: w,
                height: h,
            },
            preview: i18n::tr_fmt("clipboard.image_title", &[("w", &w_str), ("h", &h_str)]),
            copied_unix: now_unix,
            pinned: was_pinned,
        };
        self.insert_item(item);
        self.trim_images();
        true
    }

    fn insert_item(&mut self, item: ClipboardItem) {
        self.persist_upsert(&item);
        self.items.push_front(item);
        self.resort();
        // Evict oldest unpinned items beyond MAX_ITEMS.
        let mut unpinned = self.items.iter().filter(|i| !i.pinned).count();
        while unpinned > MAX_ITEMS {
            if let Some(pos) = self.items.iter().rposition(|i| !i.pinned) {
                if let Some(removed) = self.items.remove(pos) {
                    self.persist_delete(&removed.id);
                    if let ClipboardPayload::Image { path, .. } = removed.payload {
                        let _ = fs::remove_file(path);
                    }
                }
                unpinned -= 1;
            } else {
                break;
            }
        }
    }

    fn trim_images(&mut self) {
        let mut unpinned_imgs = self
            .items
            .iter()
            .filter(|i| !i.pinned && matches!(i.payload, ClipboardPayload::Image { .. }))
            .count();
        while unpinned_imgs > MAX_IMAGES {
            if let Some(pos) = self
                .items
                .iter()
                .rposition(|i| !i.pinned && matches!(i.payload, ClipboardPayload::Image { .. }))
            {
                if let Some(removed) = self.items.remove(pos) {
                    self.persist_delete(&removed.id);
                    if let ClipboardPayload::Image { path, .. } = removed.payload {
                        let _ = fs::remove_file(path);
                    }
                }
                unpinned_imgs -= 1;
            } else {
                break;
            }
        }
    }

    fn resort(&mut self) {
        let mut vec: Vec<ClipboardItem> = self.items.drain(..).collect();
        vec.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| b.copied_unix.cmp(&a.copied_unix))
        });
        self.items = vec.into();
    }

    pub fn toggle_pin(&mut self, id: &str) -> bool {
        let Some(item) = self.items.iter_mut().find(|i| i.id == id) else {
            return false;
        };
        item.pinned = !item.pinned;
        let cloned = item.clone();
        self.persist_upsert(&cloned);
        self.resort();
        true
    }

    pub fn delete_by_id(&mut self, id: &str) -> bool {
        let Some(pos) = self.items.iter().position(|i| i.id == id) else {
            return false;
        };
        if let Some(removed) = self.items.remove(pos) {
            self.persist_delete(&removed.id);
            if let ClipboardPayload::Image { path, .. } = removed.payload {
                let _ = fs::remove_file(path);
            }
            return true;
        }
        false
    }

    pub fn clear(&mut self) {
        for item in self.items.drain(..) {
            if let ClipboardPayload::Image { path, .. } = item.payload {
                let _ = fs::remove_file(path);
            }
        }
        if self.persist {
            if let Some(dir) = &self.media_dir {
                if let Ok(entries) = fs::read_dir(dir) {
                    for entry in entries.flatten() {
                        let p = entry.path();
                        if p.extension().and_then(|e| e.to_str()) == Some("png")
                            && fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_file())
                        {
                            let _ = fs::remove_file(p);
                        }
                    }
                }
            }
        }
        if let Some(ephem) = self.ephemeral_media_dir.take() {
            let _ = fs::remove_dir_all(ephem);
        }
        if let Some(conn) = self.ensure_conn() {
            let _ = conn.execute_batch(
                "DELETE FROM clipboard_items; VACUUM; PRAGMA wal_checkpoint(TRUNCATE);",
            );
        }
    }

    fn purge_disk(&self) {
        if let Some(db) = &self.db_path {
            let _ = fs::remove_file(db);
            for sidecar in crate::indexer::sqlite_sidecar_paths(db) {
                let _ = fs::remove_file(sidecar);
            }
        }
        if let Some(dir) = &self.media_dir {
            let _ = fs::remove_dir_all(dir);
        }
    }

    fn sync_all_to_disk(&mut self) {
        if !self.persist {
            return;
        }
        let snapshot: Vec<ClipboardItem> = self.items.iter().cloned().collect();
        for item in &snapshot {
            self.persist_upsert(item);
        }
    }

    fn persist_upsert(&mut self, item: &ClipboardItem) {
        let Some(conn) = self.ensure_conn() else {
            return;
        };
        let (kind, content, w, h) = match &item.payload {
            ClipboardPayload::Text(t) => ("text", t.as_str(), 0, 0),
            ClipboardPayload::Image {
                path,
                width,
                height,
            } => ("image", path.as_str(), *width, *height),
        };
        let _ = conn.execute(
            "INSERT INTO clipboard_items (id, kind, content, preview, width, height, copied_unix, pinned)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(id) DO UPDATE SET
                kind = excluded.kind,
                content = excluded.content,
                preview = excluded.preview,
                width = excluded.width,
                height = excluded.height,
                copied_unix = excluded.copied_unix,
                pinned = excluded.pinned",
            params![
                item.id,
                kind,
                content,
                item.preview,
                w,
                h,
                item.copied_unix,
                i32::from(item.pinned)
            ],
        );
    }

    fn persist_delete(&mut self, id: &str) {
        let Some(conn) = self.ensure_conn() else {
            return;
        };
        let _ = conn.execute("DELETE FROM clipboard_items WHERE id = ?1", params![id]);
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    }

    pub fn search(&self, filter: &str, limit: usize) -> Vec<Scored> {
        let q = fold_text(filter.trim());
        self.items
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                let pin_boost = if item.pinned { 200 } else { 0 };
                match &item.payload {
                    ClipboardPayload::Text(text) => {
                        let folded = fold_text(text);
                        let preview_folded = fold_text(&item.preview);
                        let base = if q.is_empty() {
                            900 - idx as i32
                        } else if preview_folded.starts_with(&q) {
                            950 - idx as i32
                        } else if folded.contains(&q) {
                            800 - idx as i32
                        } else {
                            return None;
                        };
                        let chars = text.chars().count().to_string();
                        let color = parse_color(text.trim());
                        let pin_tag = if item.pinned {
                            i18n::tr("clipboard.pinned_prefix")
                        } else {
                            String::new()
                        };
                        let detail = if let Some(c) = color {
                            let hex = c.hex();
                            let rgb = c.rgb_str();
                            i18n::tr_fmt(
                                "clipboard.color_detail",
                                &[("pin", &pin_tag), ("hex", &hex), ("rgb", &rgb)],
                            )
                        } else {
                            i18n::tr_fmt(
                                "clipboard.text_detail",
                                &[("pin", &pin_tag), ("chars", &chars)],
                            )
                        };
                        Some(Scored {
                            entry: Entry {
                                title: item.preview.clone(),
                                keywords: item.id.clone(),
                                detail,
                                icon: if color.is_some() {
                                    "applications-graphics-symbolic"
                                } else {
                                    "edit-paste-symbolic"
                                }
                                .to_string(),
                                kind: Kind::Clipboard,
                                action: Action::Copy,
                                target: text.clone(),
                                directory: false,
                                last_visit_unix_seconds: Some(item.copied_unix),
                                history_browser_id: None,
                                media: MediaKind::Other,
                                dimensions: None,
                                file_size: None,
                                plugin_actions: Vec::new(),
                                preview_text: Some(text.clone()),
                                color_rgba: color.map(|c| c.as_tuple()),
                                pinned: item.pinned,
                            },
                            score: base + pin_boost,
                        })
                    }
                    ClipboardPayload::Image {
                        path,
                        width,
                        height,
                    } => {
                        let preview_folded = fold_text(&item.preview);
                        let base = if q.is_empty() {
                            900 - idx as i32
                        } else if preview_folded.contains(&q) || "imagem image foto png".contains(&q) {
                            850 - idx as i32
                        } else {
                            return None;
                        };
                        let pin_tag = if item.pinned {
                            i18n::tr("clipboard.pinned_prefix")
                        } else {
                            String::new()
                        };
                        let w_str = width.to_string();
                        let h_str = height.to_string();
                        Some(Scored {
                            entry: Entry {
                                title: item.preview.clone(),
                                keywords: item.id.clone(),
                                detail: i18n::tr_fmt(
                                    "clipboard.image_detail",
                                    &[("pin", &pin_tag), ("w", &w_str), ("h", &h_str)],
                                ),
                                icon: "image-x-generic".to_string(),
                                kind: Kind::Clipboard,
                                action: Action::CopyImage,
                                target: path.clone(),
                                directory: false,
                                last_visit_unix_seconds: Some(item.copied_unix),
                                history_browser_id: None,
                                media: MediaKind::Image,
                                dimensions: Some((*width as u32, *height as u32)),
                                file_size: fs::metadata(path).ok().map(|m| m.len()),
                                plugin_actions: Vec::new(),
                                preview_text: None,
                                color_rgba: None,
                                pinned: item.pinned,
                            },
                            score: base + pin_boost,
                        })
                    }
                }
            })
            .take(limit)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn deduplicates_and_searches_clipboard_history() {
        let mut hist = ClipboardHistory::default();
        hist.push("primeira linha", 10);
        hist.push("segunda\nlinha", 20);
        hist.push("primeira linha", 30);
        let all = hist.search("", 10);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].entry.target, "primeira linha");
        let filtered = hist.search("segunda", 10);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].entry.title, "segunda linha");
    }

    #[test]
    fn persists_pins_colors_and_detects_secret_atoms() {
        assert!(is_secret_target_name("x-kde-passwordManagerHint"));
        assert!(is_secret_target_name("application/x-1password-sentinel"));
        assert!(!is_secret_target_name("UTF8_STRING"));

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("spotlight-clip-{nanos}"));
        let db = root.join("clipboard.db");
        let media = root.join("media");

        let mut hist = ClipboardHistory::open_at(db.clone(), media.clone(), true);
        hist.push("#38bdf8", 100);
        hist.push("nota importante", 200);
        let color_id = hist.search("#38bdf8", 5)[0].entry.keywords.clone();
        assert!(hist.toggle_pin(&color_id));

        assert_eq!(fs::metadata(&root).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&db).unwrap().permissions().mode() & 0o777, 0o600);
        for sidecar in crate::indexer::sqlite_sidecar_paths(&db) {
            if sidecar.exists() {
                assert_eq!(
                    fs::metadata(&sidecar).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
        }

        let reloaded = ClipboardHistory::open_at(db.clone(), media.clone(), true);
        let hits = reloaded.search("", 10);
        assert_eq!(hits.len(), 2);
        assert!(hits[0].entry.pinned);
        assert_eq!(hits[0].entry.color_rgba, Some((56, 189, 248, 255)));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn non_persistent_mode_never_creates_persistent_db_or_media_dir() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("spotlight-clip-ephem-{nanos}"));
        let db = root.join("clipboard.db");
        let media = root.join("clipboard-media");

        let ephem_path = {
            let mut hist = ClipboardHistory::open_at(db.clone(), media.clone(), false);
            hist.push("ephemeral secret", 10);
            let pb = Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, false, 8, 8, 8).unwrap();
            hist.push_image(&pb, 20);
            assert!(!db.exists(), "non-persistent mode must not create DB");
            assert!(
                !media.exists(),
                "non-persistent mode must not create persistent media dir"
            );
            let hits = hist.search("", 10);
            assert_eq!(hits.len(), 2);
            let img_hit = hits
                .iter()
                .find(|h| h.entry.action == Action::CopyImage)
                .unwrap();
            let p = PathBuf::from(&img_hit.entry.target);
            assert!(p.is_file());
            p
        };
        assert!(
            !ephem_path.exists(),
            "ephemeral image must be wiped on drop"
        );
        let _ = fs::remove_dir_all(&root);
    }
}
