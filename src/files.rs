use std::fs;
use std::path::Path;

/// A file or directory found under the home folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexedFile {
    pub title: String,
    pub title_folded: String,
    pub path: String,
    pub directory: bool,
}

fn skipped(name: &str) -> bool {
    name.is_empty()
        || name.starts_with('.')
        || name == "node_modules"
        || name == "target"
        || name == "__pycache__"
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
        if skipped(&name) {
            continue;
        }
        let kind = match entry.file_type() {
            Ok(kind) => kind,
            Err(_) => continue,
        };
        if kind.is_symlink() {
            continue;
        }
        let directory_entry = kind.is_dir();
        let path = entry.path();
        files.push(IndexedFile {
            title_folded: name.to_lowercase(),
            title: name.into_owned(),
            path: path.to_string_lossy().into_owned(),
            directory: directory_entry,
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
}
