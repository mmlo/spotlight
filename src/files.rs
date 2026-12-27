use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum MediaKind {
    #[default]
    Other,
    Image,
    Video,
    Audio,
    Document,
}

impl MediaKind {
    pub fn to_i32(self) -> i32 {
        match self {
            Self::Other => 0,
            Self::Image => 1,
            Self::Video => 2,
            Self::Audio => 3,
            Self::Document => 4,
        }
    }

    pub fn from_i32(value: i32) -> Self {
        match value {
            1 => Self::Image,
            2 => Self::Video,
            3 => Self::Audio,
            4 => Self::Document,
            _ => Self::Other,
        }
    }
}

/// A file or directory found under the home folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexedFile {
    pub title: String,
    pub title_folded: String,
    pub path: String,
    pub directory: bool,
    pub size: u64,
    pub mtime: i64,
    pub media: MediaKind,
    pub dimensions: Option<(u32, u32)>,
    pub usage_score: i32,
    pub tags: Vec<String>,
    pub recent_app: Option<String>,
}

impl IndexedFile {
    pub fn basic(title: String, path: String, directory: bool) -> Self {
        let media = if directory {
            MediaKind::Other
        } else {
            classify_path(Path::new(&path))
        };
        Self {
            title_folded: crate::fold::fold_text(&title),
            title,
            path,
            directory,
            size: 0,
            mtime: 0,
            media,
            dimensions: None,
            usage_score: 0,
            tags: Vec::new(),
            recent_app: None,
        }
    }
}

pub fn classify_path(path: &Path) -> MediaKind {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return MediaKind::Other;
    };
    let lower = ext.to_ascii_lowercase();
    match lower.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg" | "avif" | "tif" | "tiff"
        | "ico" | "jxl" => MediaKind::Image,
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "flv" | "wmv" | "ogv" | "3gp"
        | "mpg" | "mpeg" => MediaKind::Video,
        "mp3" | "flac" | "ogg" | "opus" | "wav" | "m4a" | "aac" => MediaKind::Audio,
        "txt" | "md" | "markdown" | "org" | "rst" | "rs" | "py" | "js" | "jsx" | "ts"
        | "tsx" | "json" | "toml" | "yaml" | "yml" | "c" | "h" | "cpp" | "hpp" | "go"
        | "java" | "sh" | "bash" | "zsh" | "css" | "html" | "htm" | "sql" | "csv" | "ini"
        | "conf" | "log" | "tex" | "pdf" | "odt" | "docx" => MediaKind::Document,
        _ => MediaKind::Other,
    }
}

pub fn is_text_indexable(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "txt"
            | "md"
            | "markdown"
            | "org"
            | "rst"
            | "rs"
            | "py"
            | "js"
            | "jsx"
            | "ts"
            | "tsx"
            | "json"
            | "toml"
            | "yaml"
            | "yml"
            | "c"
            | "h"
            | "cpp"
            | "hpp"
            | "go"
            | "java"
            | "sh"
            | "bash"
            | "zsh"
            | "css"
            | "html"
            | "htm"
            | "sql"
            | "csv"
            | "ini"
            | "conf"
            | "log"
            | "tex"
    )
}

/// Read bounded UTF-8 text from small documents/code for FTS indexing.
/// Uses `O_NOFOLLOW | O_NONBLOCK` and recovers the valid UTF-8 prefix when the byte
/// cap splits a multi-byte UTF-8 character (e.g. accented Portuguese text at 32 KiB).
pub fn read_text_snippet(path: &Path, max_bytes: usize) -> Option<String> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > 512 * 1024 {
        return None;
    }
    let mut buf = Vec::with_capacity(max_bytes.min(meta.len() as usize));
    (&mut file)
        .take(max_bytes as u64)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.contains(&0) {
        return None;
    }
    let text = match String::from_utf8(buf) {
        Ok(s) => s,
        Err(err) if err.utf8_error().error_len().is_none() => {
            let valid = err.utf8_error().valid_up_to();
            let mut bytes = err.into_bytes();
            bytes.truncate(valid);
            String::from_utf8(bytes).ok()?
        }
        Err(_) => return None,
    };
    let compact: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.is_empty() {
        None
    } else {
        Some(compact)
    }
}

/// Lightweight pure-Rust header parser for PNG, GIF, BMP, JPEG, and WebP dimensions from bytes.
pub fn image_dimensions_from_bytes(data: &[u8]) -> Option<(u32, u32)> {
    // PNG (validate signature + IHDR chunk)
    if data.len() >= 24 && &data[..8] == b"\x89PNG\r\n\x1a\n" && &data[12..16] == b"IHDR" {
        let w = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
        let h = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
        return (w > 0 && h > 0).then_some((w, h));
    }

    // GIF
    if data.len() >= 10 && (&data[..6] == b"GIF87a" || &data[..6] == b"GIF89a") {
        let w = u32::from(u16::from_le_bytes([data[6], data[7]]));
        let h = u32::from(u16::from_le_bytes([data[8], data[9]]));
        return (w > 0 && h > 0).then_some((w, h));
    }

    // BMP
    if data.len() >= 26 && &data[..2] == b"BM" {
        let w = i32::from_le_bytes([data[18], data[19], data[20], data[21]]).unsigned_abs();
        let h = i32::from_le_bytes([data[22], data[23], data[24], data[25]]).unsigned_abs();
        return (w > 0 && h > 0).then_some((w, h));
    }

    // WebP
    if data.len() >= 30 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        match &data[12..16] {
            b"VP8X" if data.len() >= 30 => {
                let w = 1 + u32::from_le_bytes([data[24], data[25], data[26], 0]);
                let h = 1 + u32::from_le_bytes([data[27], data[28], data[29], 0]);
                return Some((w, h));
            }
            b"VP8L" if data.len() >= 25 => {
                let b = u32::from_le_bytes([data[21], data[22], data[23], data[24]]);
                let w = (b & 0x3FFF) + 1;
                let h = ((b >> 14) & 0x3FFF) + 1;
                return Some((w, h));
            }
            b"VP8 " if data.len() >= 30 && &data[23..26] == b"\x9d\x01\x2a" => {
                let w = u32::from(u16::from_le_bytes([data[26], data[27]]) & 0x3FFF);
                let h = u32::from(u16::from_le_bytes([data[28], data[29]]) & 0x3FFF);
                return (w > 0 && h > 0).then_some((w, h));
            }
            _ => {}
        }
    }

    // JPEG
    if data.len() >= 4 && data[0] == 0xFF && data[1] == 0xD8 {
        let mut i = 2;
        while i + 3 < data.len() {
            if data[i] != 0xFF {
                i += 1;
                continue;
            }
            while i < data.len() && data[i] == 0xFF {
                i += 1;
            }
            if i >= data.len() {
                break;
            }
            let marker = data[i];
            i += 1;
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            if matches!(marker, 0x00 | 0x01 | 0xD0..=0xD8) {
                continue;
            }
            if i + 1 >= data.len() {
                break;
            }
            let seg_len = usize::from(u16::from_be_bytes([data[i], data[i + 1]]));
            if seg_len < 2 || i + seg_len > data.len() {
                break;
            }
            if matches!(
                marker,
                0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
            ) && seg_len >= 7
            {
                let h = u32::from(u16::from_be_bytes([data[i + 3], data[i + 4]]));
                let w = u32::from(u16::from_be_bytes([data[i + 5], data[i + 6]]));
                return (w > 0 && h > 0).then_some((w, h));
            }
            i += seg_len;
        }
    }

    None
}

/// Lightweight pure-Rust header parser for PNG, GIF, BMP, JPEG, and WebP dimensions.
/// Never follows symlinks and never blocks on FIFOs/devices (`O_NOFOLLOW | O_NONBLOCK`).
pub fn image_dimensions(path: &Path) -> Option<(u32, u32)> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.file_type().is_file() {
        return None;
    }
    let mut buf = Vec::with_capacity(4096);
    (&mut file)
        .take(32 * 1024)
        .read_to_end(&mut buf)
        .ok()?;
    image_dimensions_from_bytes(&buf)
}

pub fn skipped_dir_or_file(name: &str) -> bool {
    name.is_empty()
        || name.starts_with('.')
        || name == "node_modules"
        || name == "target"
        || name == "__pycache__"
        || name == ".git"
        || name == "dist"
        || name == "build"
}

fn mtime_seconds(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn walk(
    directory: &Path,
    depth: usize,
    max_depth: usize,
    cap: usize,
    files: &mut Vec<IndexedFile>,
) {
    if files.len() >= cap {
        return;
    }
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        if files.len() >= cap {
            return;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if skipped_dir_or_file(&name) {
            continue;
        }
        let kind = match entry.file_type() {
            Ok(kind) => kind,
            Err(_) => continue,
        };
        if !kind.is_file() && !kind.is_dir() {
            continue;
        }
        let directory_entry = kind.is_dir();
        let path = entry.path();
        let (size, mtime) = entry
            .metadata()
            .map(|m| (if directory_entry { 0 } else { m.len() }, mtime_seconds(&m)))
            .unwrap_or((0, 0));
        let media = if directory_entry {
            MediaKind::Other
        } else {
            classify_path(&path)
        };
        files.push(IndexedFile {
            title_folded: crate::fold::fold_text(&name),
            title: name.into_owned(),
            path: path.to_string_lossy().into_owned(),
            directory: directory_entry,
            size,
            mtime,
            media,
            dimensions: None,
            usage_score: 0,
            tags: Vec::new(),
            recent_app: None,
        });
        if directory_entry && depth < max_depth {
            walk(&path, depth + 1, max_depth, cap, files);
        }
    }
}

/// Names starting with '.' are skipped, and so are `node_modules`, `target`, and `__pycache__`.
/// Symlinks are not followed. `depth` counts components below `root`.
pub fn walk_home(root: &Path, depth: usize, cap: usize) -> Vec<IndexedFile> {
    if root.as_os_str().is_empty() || depth == 0 || cap == 0 {
        return Vec::new();
    }
    match fs::symlink_metadata(root) {
        Ok(meta) if meta.file_type().is_dir() => {}
        _ => return Vec::new(),
    }
    let mut files = Vec::new();
    walk(root, 1, depth, cap, &mut files);
    files
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn walk_skips_hidden_and_heavy_directories() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("spotlight-walk-{nanos}"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("notes")).unwrap();
        fs::write(root.join("notes/todo.txt"), "a").unwrap();
        fs::create_dir_all(root.join(".secret")).unwrap();
        fs::write(root.join(".secret/hidden.txt"), "b").unwrap();
        fs::create_dir_all(root.join("target")).unwrap();
        fs::write(root.join("target/out.txt"), "c").unwrap();
        let found = walk_home(&root, 4, 100);
        let titles: Vec<&str> = found.iter().map(|file| file.title.as_str()).collect();
        assert!(titles.contains(&"notes"));
        assert!(titles.contains(&"todo.txt"));
        assert!(!titles.contains(&".secret"));
        assert!(!titles.contains(&"hidden.txt"));
        assert!(!titles.contains(&"target"));
        assert!(!titles.contains(&"out.txt"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn classifies_media_and_parses_png_dimensions() {
        assert_eq!(classify_path(Path::new("photo.JPG")), MediaKind::Image);
        assert_eq!(classify_path(Path::new("clip.mp4")), MediaKind::Video);
        assert_eq!(classify_path(Path::new("notes.md")), MediaKind::Document);

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let png_path = std::env::temp_dir().join(format!("spotlight-dim-{nanos}.png"));
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&1920u32.to_be_bytes());
        png.extend_from_slice(&1080u32.to_be_bytes());
        png.extend_from_slice(&[8, 2, 0, 0, 0]);
        fs::write(&png_path, &png).unwrap();
        assert_eq!(image_dimensions(&png_path), Some((1920, 1080)));
        let _ = fs::remove_file(&png_path);

        // UTF-8 multi-byte split at exact max_bytes boundary must recover valid prefix.
        let utf8_path = std::env::temp_dir().join(format!("spotlight-utf8-{nanos}.txt"));
        let mut body = "a".repeat(31);
        body.push('ã'); // 2-byte UTF-8 char straddling byte 32
        body.push_str(" fim");
        fs::write(&utf8_path, &body).unwrap();
        let snip = read_text_snippet(&utf8_path, 32).expect("must recover UTF-8 prefix");
        assert_eq!(snip, "a".repeat(31));
        let _ = fs::remove_file(&utf8_path);

        // Named pipe (FIFO) with image extension must return None immediately without blocking.
        let fifo_path = std::env::temp_dir().join(format!("spotlight-fifo-{nanos}.png"));
        let c_fifo = std::ffi::CString::new(fifo_path.to_str().unwrap()).unwrap();
        if unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) } == 0 {
            assert_eq!(image_dimensions(&fifo_path), None);
            assert_eq!(read_text_snippet(&fifo_path, 1024), None);
            let _ = fs::remove_file(&fifo_path);
        }
    }
}
