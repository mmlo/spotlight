//! Search index and desktop integration for the Spotlight panel.

pub mod actions;
pub mod clipboard;
mod files;
pub mod history;
pub mod history_bridge;
pub mod indexer;
pub mod plugins;
pub mod preview;
mod query;

pub use files::{format_bytes, walk_home, IndexedFile, MediaKind};
pub use query::{
    browser_url, file_to_scored, parse_mode, refresh_currency_rates_sync, search, search_prepared,
    sort_and_limit, Action, CalcContext, Entry, Kind, PreparedEntry, QueryMode, Scored,
    RESULT_LIMIT,
};
