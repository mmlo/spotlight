//! Search index and desktop integration for the Spotlight panel.

pub mod actions;
pub mod ai;
pub mod clipboard;
pub mod devtools;
pub mod emoji;
pub mod file_buffer;
mod files;
pub mod fold;
pub mod frecency;
pub mod history;
pub mod i18n;
pub mod indexer;
pub mod plugins;
pub mod preview;
mod query;
pub mod quicklinks;
pub mod scripts;
pub mod windows;

pub use files::{format_bytes, image_dimensions, is_text_indexable, walk_home, IndexedFile, MediaKind};
pub use fold::{fold_text, strip_folded_prefix, truncate_utf8};
pub use query::{
    browser_url, file_to_scored, parse_mode, refresh_currency_rates_sync, search, search_prepared,
    search_prepared_with_frecency, sort_and_limit, sort_and_limit_to, Action, CalcContext, Entry,
    Kind, PreparedEntry, QueryMode, Scored, APPS_RESULT_LIMIT, RESULT_LIMIT, VISIBLE_RESULTS,
};
