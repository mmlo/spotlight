//! Search index for the Spotlight panel.

mod files;
mod query;

pub use files::{walk_home, IndexedFile};
pub use query::{search, Action, Entry, Kind, Scored};
