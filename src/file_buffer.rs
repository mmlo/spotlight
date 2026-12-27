//! Alfred-style multi-file staging buffer (`Alt+Up` to toggle, `Alt+Down` for batch actions).

use crate::files::MediaKind;
use crate::fold::fold_text;
use crate::i18n;
use crate::query::{Action, Entry, Kind, Scored};
use gio::prelude::*;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Default)]
pub struct FileBuffer {
    paths: Vec<String>,
}

impl FileBuffer {
    pub fn len(&self) -> usize {
        self.paths.len()
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    pub fn paths(&self) -> &[String] {
        &self.paths
    }

    pub fn contains(&self, path: &str) -> bool {
        self.paths.iter().any(|p| p == path)
    }

    pub fn toggle(&mut self, path: &str) -> bool {
        if let Some(pos) = self.paths.iter().position(|p| p == path) {
            self.paths.remove(pos);
            false
        } else {
            self.paths.push(path.to_string());
            true
        }
    }

    pub fn remove(&mut self, path: &str) {
        self.paths.retain(|p| p != path);
    }

    pub fn clear(&mut self) {
        self.paths.clear();
    }

    pub fn batch_entries(&self, filter: &str) -> Vec<Scored> {
        let q = fold_text(filter.trim());
        let n = self.paths.len();
        if n == 0 {
            return Vec::new();
        }
        let n_str = n.to_string();
        let mut out = Vec::new();

        let actions = [
            ("buf.open_all", "document-open-symbolic", "open_all", 1950),
            ("buf.zip", "package-x-generic-symbolic", "zip", 1920),
            ("buf.copy_paths", "edit-copy-symbolic", "copy_paths", 1890),
            (
                "buf.copy_downloads",
                "folder-download-symbolic",
                "copy_downloads",
                1860,
            ),
            ("buf.trash_all", "user-trash-symbolic", "trash_all", 1830),
            ("buf.clear", "edit-clear-all-symbolic", "clear", 1800),
        ];

        for (act_id, icon, target, score) in actions {
            let act = i18n::action_text(act_id);
            let title = act.title.replace("{n}", &n_str);
            let detail = act.detail.replace("{n}", &n_str);
            let tf = fold_text(&title);
            let kw = fold_text(&act.keywords);
            if q.is_empty() || tf.contains(&q) || kw.contains(&q) {
                out.push(Scored {
                    entry: Entry {
                        title,
                        keywords: act.keywords,
                        detail,
                        icon: icon.to_string(),
                        kind: Kind::Buffer,
                        action: Action::BufferAction,
                        target: target.to_string(),
                        directory: false,
                        last_visit_unix_seconds: None,
                        history_browser_id: None,
                        media: MediaKind::Other,
                        dimensions: None,
                        file_size: None,
                        plugin_actions: Vec::new(),
                        preview_text: Some(self.paths.join("\n")),
                        color_rgba: None,
                        pinned: false,
                    },
                    score,
                });
            }
        }

        for (idx, path) in self.paths.iter().enumerate() {
            let p = Path::new(path);
            let title = p
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.clone());
            let tf = fold_text(&title);
            if !q.is_empty() && !tf.contains(&q) && !fold_text(path).contains(&q) {
                continue;
            }
            let is_dir = p.is_dir();
            out.push(Scored {
                entry: Entry {
                    title,
                    keywords: String::new(),
                    detail: i18n::tr_fmt("buffer.item_detail", &[("path", path)]),
                    icon: if is_dir { "folder" } else { "text-x-generic" }.to_string(),
                    kind: Kind::File,
                    action: Action::OpenPath,
                    target: path.clone(),
                    directory: is_dir,
                    last_visit_unix_seconds: None,
                    history_browser_id: None,
                    media: crate::files::classify_path(p),
                    dimensions: None,
                    file_size: std::fs::metadata(p).ok().map(|m| m.len()),
                    plugin_actions: Vec::new(),
                    preview_text: None,
                    color_rgba: None,
                    pinned: false,
                },
                score: 1500 - idx as i32,
            });
        }

        out
    }

    pub fn open_all(&self) -> bool {
        let mut any = false;
        for path in &self.paths {
            if let Ok(uri) = glib::filename_to_uri(path, None) {
                if gio::AppInfo::launch_default_for_uri(uri.as_str(), None::<&gio::AppLaunchContext>)
                    .is_ok()
                {
                    any = true;
                }
            }
        }
        any
    }

    pub fn compress_to_zip(&self, dest_dir: Option<&Path>) -> Option<PathBuf> {
        if self.paths.is_empty() {
            return None;
        }
        let target_dir = dest_dir
            .map(PathBuf::from)
            .unwrap_or_else(default_downloads_dir);
        let _ = std::fs::create_dir_all(&target_dir);
        let target_dir = std::fs::canonicalize(&target_dir).unwrap_or(target_dir);

        let valid_paths: Vec<&String> = self
            .paths
            .iter()
            .filter(|p| {
                std::fs::symlink_metadata(p)
                    .is_ok_and(|m| !m.file_type().is_symlink() && (m.is_file() || m.is_dir()))
            })
            .collect();
        if valid_paths.is_empty() {
            return None;
        }

        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let zip_name = format!("Spotlight-Buffer-{ts}.zip");
        let zip_path = unique_dest_path(&target_dir, std::ffi::OsStr::new(&zip_name));

        let mut py_cmd = Command::new("python3");
        py_cmd
            .args([
                "-I",
                "-c",
                "import os, sys, zipfile\nout = sys.argv[1]\nout_real = os.path.realpath(out)\nused = set()\nwritten = 0\ndef alloc_name(base_name):\n  if base_name not in used:\n    used.add(base_name)\n    return base_name\n  stem, ext = os.path.splitext(base_name)\n  n = 2\n  while True:\n    cand = f'{stem} ({n}){ext}'\n    if cand not in used:\n      used.add(cand)\n      return cand\n    n += 1\nwith zipfile.ZipFile(out, 'w', zipfile.ZIP_DEFLATED) as z:\n  for p in sys.argv[2:]:\n    if os.path.isdir(p) and not os.path.islink(p):\n      root_name = alloc_name(os.path.basename(os.path.normpath(p)))\n      for r, _, fs in os.walk(p):\n        for f in fs:\n          full = os.path.join(r, f)\n          if os.path.islink(full) or not os.path.isfile(full) or os.path.realpath(full) == out_real:\n            continue\n          rel = os.path.relpath(full, p)\n          z.write(full, os.path.join(root_name, rel))\n          written += 1\n    elif os.path.isfile(p) and not os.path.islink(p) and os.path.realpath(p) != out_real:\n      z.write(p, alloc_name(os.path.basename(p)))\n      written += 1\nif written == 0:\n  try:\n    os.unlink(out)\n  except OSError:\n    pass\n  sys.exit(1)\n",
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        py_cmd.arg(&zip_path);
        for p in &valid_paths {
            py_cmd.arg(p);
        }
        if py_cmd.status().is_ok_and(|s| s.success()) && zip_path.is_file() {
            return Some(zip_path);
        }
        // Clean up any corrupt/partial archive left by a failed Python run before Info-ZIP fallback.
        let _ = std::fs::remove_file(&zip_path);

        // Preserve directory hierarchies in `zip` fallback without following symlinks or
        // interpreting leading-hyphen filenames (`-T`, `-TT`, etc.) as Info-ZIP options.
        let mut any_ok = false;
        let zip_exclude = zip_path
            .file_name()
            .map(|n| format!("*/{}", n.to_string_lossy()))
            .unwrap_or_default();
        for p in &valid_paths {
            let path = Path::new(p);
            let Some((parent, name)) = path.parent().zip(path.file_name()) else {
                continue;
            };
            let work_dir = if parent.as_os_str().is_empty() {
                Path::new(".")
            } else {
                parent
            };
            let mut cmd = Command::new("zip");
            cmd.args(["-q", "-r", "-y"]).arg(&zip_path);
            if !zip_exclude.is_empty() {
                cmd.args(["-x", &zip_exclude]);
            }
            if cmd
                .arg("--")
                .arg(name)
                .current_dir(work_dir)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
            {
                any_ok = true;
            }
        }
        if any_ok && zip_path.is_file() {
            Some(zip_path)
        } else {
            let _ = std::fs::remove_file(&zip_path);
            None
        }
    }

    pub fn copy_all_to_dir(&self, dest_dir: Option<&Path>) -> usize {
        let target_dir = dest_dir
            .map(PathBuf::from)
            .unwrap_or_else(default_downloads_dir);
        let _ = std::fs::create_dir_all(&target_dir);
        let mut copied = 0;
        for path in &self.paths {
            let src = Path::new(path);
            let Some(name) = src.file_name() else {
                continue;
            };
            if !src.exists() {
                continue;
            }
            let dst = unique_dest_path(&target_dir, name);
            if crate::actions::copy_path_recursive(src, &dst).is_ok() {
                copied += 1;
            }
        }
        copied
    }

    pub fn trash_all(&mut self) -> usize {
        let mut trashed = 0;
        let mut failed = Vec::new();
        for path in self.paths.drain(..) {
            if gio::File::for_path(&path)
                .trash(None::<&gio::Cancellable>)
                .is_ok()
            {
                trashed += 1;
            } else {
                failed.push(path);
            }
        }
        self.paths = failed;
        trashed
    }
}

fn unique_dest_path(dir: &Path, file_name: &std::ffi::OsStr) -> PathBuf {
    let initial = dir.join(file_name);
    if !initial.exists() {
        return initial;
    }
    let copy_word = i18n::tr("actions.copy_suffix");
    let as_path = Path::new(file_name);
    let stem = as_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| file_name.to_string_lossy().into_owned());
    let ext = as_path.extension().and_then(|e| e.to_str());
    let first_copy = if let Some(ext) = ext {
        dir.join(format!("{stem} ({copy_word}).{ext}"))
    } else {
        dir.join(format!("{stem} ({copy_word})"))
    };
    if !first_copy.exists() {
        return first_copy;
    }
    for idx in 2..1000 {
        let cand = if let Some(ext) = ext {
            dir.join(format!("{stem} ({copy_word} {idx}).{ext}"))
        } else {
            dir.join(format!("{stem} ({copy_word} {idx})"))
        };
        if !cand.exists() {
            return cand;
        }
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    if let Some(ext) = ext {
        dir.join(format!("{stem} ({copy_word} {nanos}).{ext}"))
    } else {
        dir.join(format!("{stem} ({copy_word} {nanos})"))
    }
}

fn default_downloads_dir() -> PathBuf {
    if let Some(dl) = glib::user_special_dir(glib::UserDirectory::Downloads) {
        if dl.is_dir() {
            return dl;
        }
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let dl = home.join("Downloads");
    if dl.is_dir() {
        dl
    } else {
        home
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggles_paths_and_compresses_to_zip() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("spotlight-buf-{nanos}"));
        std::fs::create_dir_all(&root).unwrap();
        let f1 = root.join("alpha.txt");
        let f2 = root.join("beta.txt");
        std::fs::write(&f1, "hello").unwrap();
        std::fs::write(&f2, "world").unwrap();

        let mut buf = FileBuffer::default();
        assert!(buf.toggle(f1.to_str().unwrap()));
        assert!(buf.toggle(f2.to_str().unwrap()));
        assert_eq!(buf.len(), 2);
        assert!(buf.contains(f1.to_str().unwrap()));

        let entries = buf.batch_entries("zip");
        assert!(entries.iter().any(|e| e.entry.target == "zip"));

        let zip = buf.compress_to_zip(Some(&root)).unwrap();
        assert!(zip.is_file());
        assert!(std::fs::metadata(&zip).unwrap().len() > 20);

        assert!(!buf.toggle(f1.to_str().unwrap()));
        assert_eq!(buf.len(), 1);
        buf.clear();
        assert!(buf.is_empty());

        // Non-destructive copy of duplicate basenames + directory
        let dir_a = root.join("dir_a");
        let dir_b = root.join("dir_b");
        let dest = root.join("dest");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        let dup_a = dir_a.join("readme.txt");
        let dup_b = dir_b.join("readme.txt");
        std::fs::write(&dup_a, "from A").unwrap();
        std::fs::write(&dup_b, "from B").unwrap();
        buf.toggle(dup_a.to_str().unwrap());
        buf.toggle(dup_b.to_str().unwrap());
        buf.toggle(dir_a.to_str().unwrap());
        let copied = buf.copy_all_to_dir(Some(&dest));
        assert_eq!(copied, 3);
        assert_eq!(std::fs::read_to_string(dest.join("readme.txt")).unwrap(), "from A");
        assert!(dest.join("dir_a/readme.txt").is_file());
        let count_entries = std::fs::read_dir(&dest).unwrap().count();
        assert_eq!(count_entries, 3);

        // Self-copy (copying a directory into itself) must be rejected without infinite recursion.
        let mut self_buf = FileBuffer::default();
        self_buf.toggle(dest.to_str().unwrap());
        assert_eq!(self_buf.copy_all_to_dir(Some(&dest)), 0);

        // Symlink-only buffer must return None rather than creating an empty 22-byte ZIP.
        let link = root.join("sym.txt");
        let _ = std::os::unix::fs::symlink(&f1, &link);
        let mut sym_buf = FileBuffer::default();
        sym_buf.toggle(link.to_str().unwrap());
        assert!(sym_buf.compress_to_zip(Some(&root)).is_none());

        let _ = std::fs::remove_dir_all(&root);
    }
}
