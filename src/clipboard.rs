//! In-memory circular clipboard history with search.

use crate::files::MediaKind;
use crate::query::{Action, Entry, Kind, Scored};
use std::collections::VecDeque;

const MAX_ITEMS: usize = 50;
const MAX_ITEM_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardItem {
    pub text: String,
    pub preview: String,
    pub copied_unix: i64,
}

#[derive(Default)]
pub struct ClipboardHistory {
    items: VecDeque<ClipboardItem>,
}

impl ClipboardHistory {
    pub fn push(&mut self, text: &str, now_unix: i64) {
        if text.trim().is_empty() || text.len() > MAX_ITEM_BYTES {
            return;
        }
        self.items.retain(|existing| existing.text != text);
        let compact: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let preview = if compact.chars().count() > 80 {
            let mut s: String = compact.chars().take(77).collect();
            s.push_str("...");
            s
        } else {
            compact
        };
        self.items.push_front(ClipboardItem {
            text: text.to_string(),
            preview,
            copied_unix: now_unix,
        });
        while self.items.len() > MAX_ITEMS {
            self.items.pop_back();
        }
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    pub fn search(&self, filter: &str, limit: usize) -> Vec<Scored> {
        let q = filter.trim().to_lowercase();
        self.items
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                let folded = item.text.to_lowercase();
                let score = if q.is_empty() {
                    900 - idx as i32
                } else if item.preview.to_lowercase().starts_with(&q) {
                    950 - idx as i32
                } else if folded.contains(&q) {
                    800 - idx as i32
                } else {
                    return None;
                };
                let chars = item.text.chars().count();
                Some(Scored {
                    entry: Entry {
                        title: item.preview.clone(),
                        keywords: String::new(),
                        detail: format!("Clipboard · {chars} caracteres · Enter para copiar"),
                        icon: "edit-paste-symbolic".to_string(),
                        kind: Kind::Clipboard,
                        action: Action::Copy,
                        target: item.text.clone(),
                        directory: false,
                        last_visit_unix_seconds: Some(item.copied_unix),
                        history_browser_id: None,
                        media: MediaKind::Other,
                        dimensions: None,
                        file_size: None,
                        plugin_actions: Vec::new(),
                    },
                    score,
                })
            })
            .take(limit)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
