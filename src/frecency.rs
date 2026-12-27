//! Query-adaptive frecency ("Latching") persisted in SQLite (`0600`) with zero-I/O memory lookup.

use crate::fold::fold_text;
use rusqlite::{params, Connection};
use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_PREFIX_LEN: usize = 16;

#[derive(Default, Clone)]
struct DbHandle(Arc<Mutex<Option<Connection>>>);

impl fmt::Debug for DbHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DbHandle(..)")
    }
}

#[derive(Clone, Debug, Default)]
pub struct FrecencyStore {
    db_path: Option<PathBuf>,
    enabled: bool,
    conn: DbHandle,
    /// prefix -> (target -> (count, last_used_unix))
    by_prefix: HashMap<String, HashMap<String, (u32, i64)>>,
    /// global target -> (total_count, last_used_unix)
    by_target: HashMap<String, (u32, i64)>,
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn default_frecency_db_path() -> PathBuf {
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
    state.join("spotlight/frecency.db")
}

fn open_db(path: &Path) -> rusqlite::Result<Connection> {
    let conn = crate::indexer::open_private_sqlite(path, 200)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS latches (
             prefix TEXT NOT NULL,
             target TEXT NOT NULL,
             count INTEGER NOT NULL DEFAULT 1,
             last_used INTEGER NOT NULL DEFAULT 0,
             PRIMARY KEY (prefix, target)
         );
         CREATE INDEX IF NOT EXISTS idx_latches_prefix ON latches(prefix);",
    )?;
    for sidecar in crate::indexer::sqlite_sidecar_paths(path) {
        let _ = crate::indexer::harden_private_file_permissions(&sidecar);
    }
    Ok(conn)
}

impl FrecencyStore {
    pub fn load(enabled: bool) -> Self {
        Self::load_at(default_frecency_db_path(), enabled)
    }

    pub fn load_at(path: PathBuf, enabled: bool) -> Self {
        let mut store = Self {
            db_path: Some(path.clone()),
            enabled,
            conn: DbHandle::default(),
            by_prefix: HashMap::new(),
            by_target: HashMap::new(),
        };
        if !enabled {
            return store;
        }
        let Ok(conn) = open_db(&path) else {
            return store;
        };
        let _ = conn.execute(
            "DELETE FROM latches WHERE rowid NOT IN (
                 SELECT rowid FROM latches ORDER BY count DESC, last_used DESC LIMIT 4000
             )",
            [],
        );
        if let Ok(mut stmt) = conn.prepare(
            "SELECT prefix, target, count, last_used FROM latches ORDER BY last_used DESC LIMIT 4000",
        ) {
            if let Ok(rows) = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, u32>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            }) {
                for (prefix, target, count, last_used) in rows.flatten() {
                    if prefix == "*" {
                        store.by_target.insert(target, (count, last_used));
                    } else {
                        store
                            .by_prefix
                            .entry(prefix)
                            .or_default()
                            .insert(target, (count, last_used));
                    }
                }
            }
        }
        if let Ok(mut slot) = store.conn.0.lock() {
            *slot = Some(conn);
        }
        store
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.clear_and_purge();
        } else if let Some(path) = self.db_path.clone() {
            *self = Self::load_at(path, true);
        }
    }

    pub fn clear_and_purge(&mut self) {
        self.by_prefix.clear();
        self.by_target.clear();
        if let Ok(mut slot) = self.conn.0.lock() {
            *slot = None;
        }
        if let Some(path) = &self.db_path {
            let _ = fs::remove_file(path);
            for sidecar in crate::indexer::sqlite_sidecar_paths(path) {
                let _ = fs::remove_file(sidecar);
            }
        }
    }

    /// Record that the user chose `target` for the typed `query`.
    /// Updates both exact folded query, prefixes (1..=6 chars), and global target counter.
    pub fn record(&mut self, query: &str, target: &str) {
        if !self.enabled || target.trim().is_empty() {
            return;
        }
        let (_, body) = crate::query::parse_mode(query);
        let clean_q = fold_text(body.trim());
        let clean_q = clean_q.trim();
        if clean_q.is_empty() {
            return;
        }
        let now = now_unix();
        let mut keys: Vec<String> = Vec::with_capacity(8);
        let chars: Vec<char> = clean_q.chars().take(MAX_PREFIX_LEN).collect();
        let full: String = chars.iter().collect();
        if full != "*" {
            keys.push(full.clone());
        }
        // Record short prefixes (1..=6) so typing "c" or "co" also latches naturally.
        for len in 1..=chars.len().min(6) {
            let p: String = chars[..len].iter().collect();
            if p != full && p != "*" {
                keys.push(p);
            }
        }

        // Update in-memory maps immediately.
        let global = self.by_target.entry(target.to_string()).or_insert((0, 0));
        global.0 = global.0.saturating_add(1);
        global.1 = now;
        for key in &keys {
            let entry = self
                .by_prefix
                .entry(key.clone())
                .or_default()
                .entry(target.to_string())
                .or_insert((0, 0));
            entry.0 = entry.0.saturating_add(1);
            entry.1 = now;
        }

        // Persist to SQLite reusing the persistent connection in a single transaction.
        if let Some(path) = &self.db_path {
            if let Ok(mut slot) = self.conn.0.lock() {
                if slot.is_none() {
                    *slot = open_db(path).ok();
                }
                if let Some(conn) = slot.as_mut() {
                    if let Ok(tx) = conn.transaction() {
                        let _ = tx.execute(
                            "INSERT INTO latches (prefix, target, count, last_used) VALUES ('*', ?1, 1, ?2)
                             ON CONFLICT(prefix, target) DO UPDATE SET count = count + 1, last_used = excluded.last_used",
                            params![target, now],
                        );
                        for key in &keys {
                            let _ = tx.execute(
                                "INSERT INTO latches (prefix, target, count, last_used) VALUES (?1, ?2, 1, ?3)
                                 ON CONFLICT(prefix, target) DO UPDATE SET count = count + 1, last_used = excluded.last_used",
                                params![key, target, now],
                            );
                        }
                        let _ = tx.commit();
                    }
                }
            }
        }
    }

    /// Compute zero-I/O frecency score boost for `(folded_query, target)`.
    pub fn boost_for(&self, folded_query: &str, target: &str) -> i32 {
        if !self.enabled || target.is_empty() {
            return 0;
        }
        let now = now_unix();
        let q = folded_query.trim();
        let mut boost = 0i32;

        if !q.is_empty() {
            let truncated: String = q.chars().take(MAX_PREFIX_LEN).collect();
            if let Some(targets) = self.by_prefix.get(&truncated) {
                if let Some(&(count, last_used)) = targets.get(target) {
                    let recency = recency_bonus(now, last_used);
                    // Strong latch for exact prefix match (up to +480).
                    boost += (count.min(20) as i32 * 20 + recency).min(480);
                }
            }
        }

        if let Some(&(count, last_used)) = self.by_target.get(target) {
            let recency = recency_bonus(now, last_used) / 2;
            boost += (count.min(25) as i32 * 6 + recency).min(180);
        }

        boost
    }
}

fn recency_bonus(now: i64, last_used: i64) -> i32 {
    if last_used <= 0 {
        return 0;
    }
    let age = (now - last_used).max(0);
    if age < 3600 {
        120
    } else if age < 86_400 {
        80
    } else if age < 7 * 86_400 {
        45
    } else if age < 30 * 86_400 {
        20
    } else {
        5
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latches_prefix_to_chosen_target_and_persists() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("spotlight-frecency-{nanos}"));
        let db = dir.join("frecency.db");

        let mut store = FrecencyStore::load_at(db.clone(), true);
        assert_eq!(store.boost_for("co", "code.desktop"), 0);

        store.record("co", "code.desktop");
        store.record("co", "code.desktop");
        let code_boost = store.boost_for("co", "code.desktop");
        let calc_boost = store.boost_for("co", "calc.desktop");
        assert!(code_boost > 150);
        assert_eq!(calc_boost, 0);
        // Prefix "c" also learned from "co".
        assert!(store.boost_for("c", "code.desktop") > 100);

        // Reload from SQLite and confirm persistence.
        let mut reloaded = FrecencyStore::load_at(db.clone(), true);
        assert_eq!(reloaded.boost_for("co", "code.desktop"), code_boost);

        // Disabling purges DB and clears memory.
        reloaded.set_enabled(false);
        assert_eq!(reloaded.boost_for("co", "code.desktop"), 0);
        assert!(!db.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
