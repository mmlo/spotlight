//! Locale-driven `:emoji` and symbol picker (loaded from `locales/*.json`, zero hardcoding).

use crate::files::MediaKind;
use crate::fold::fold_text;
use crate::i18n;
use crate::query::{Action, Entry, Kind, Scored};

pub fn search_emojis(query: &str, limit: usize) -> Vec<Scored> {
    let trimmed = query.trim().trim_end_matches(':');
    let normalized = trimmed.replace(['_', '-'], " ");
    let q = fold_text(normalized.trim());
    let mut results = Vec::new();

    i18n::with_emojis(|catalog| {
        for (idx, item) in catalog.iter().enumerate() {
            let name_folded = &item.name_folded;
            let kw_folded = &item.keywords_folded;
            let score = if q.is_empty() {
                900 - idx as i32
            } else if item.glyph == trimmed {
                1200
            } else if name_folded == &q {
                1100
            } else if name_folded.starts_with(&q) {
                950
            } else if kw_folded.split_whitespace().any(|kw| kw == q) {
                920
            } else if kw_folded.split_whitespace().any(|kw| kw.starts_with(&q)) {
                840
            } else if name_folded.contains(&q) || kw_folded.contains(&q) {
                700
            } else {
                continue;
            };

            let codepoints: String = item
                .glyph
                .chars()
                .map(|c| format!("U+{:04X}", c as u32))
                .collect::<Vec<_>>()
                .join(" ");

            results.push(Scored {
                entry: Entry {
                    title: format!("{}  {}", item.glyph, item.name),
                    keywords: item.keywords.clone(),
                    detail: i18n::tr_fmt("emoji.detail", &[("codepoints", &codepoints)]),
                    icon: "face-smile-symbolic".to_string(),
                    kind: Kind::Emoji,
                    action: Action::Copy,
                    target: item.glyph.clone(),
                    directory: false,
                    last_visit_unix_seconds: None,
                    history_browser_id: None,
                    media: MediaKind::Other,
                    dimensions: None,
                    file_size: None,
                    plugin_actions: Vec::new(),
                    preview_text: Some(i18n::tr_fmt(
                        "emoji.preview",
                        &[
                            ("glyph", &item.glyph),
                            ("name", &item.name),
                            ("codepoints", &codepoints),
                            ("keywords", &item.keywords),
                        ],
                    )),
                    color_rgba: None,
                    pinned: false,
                },
                score,
            });
        }
    });

    results.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.entry.title.cmp(&b.entry.title)));
    results.truncate(limit);
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_emojis_in_english_and_pt_br() {
        i18n::set_locale_override(Some("en"));
        let fire_en = search_emojis("fire", 10);
        assert_eq!(fire_en[0].entry.target, "🔥");
        assert!(fire_en[0].entry.title.contains("Fire"));

        i18n::set_locale_override(Some("pt-BR"));
        let fire_pt = search_emojis("fogo", 10);
        assert_eq!(fire_pt[0].entry.target, "🔥");
        assert!(fire_pt[0].entry.title.contains("Fogo"));
        // English keyword still matches under pt-BR!
        let fire_cross = search_emojis("fire", 10);
        assert_eq!(fire_cross[0].entry.target, "🔥");

        let heart = search_emojis("coracao", 10);
        assert!(heart.iter().any(|r| r.entry.target == "❤️"));

        let arrow = search_emojis("seta", 10);
        assert!(arrow.iter().any(|r| r.entry.target == "→"));

        // Trailing colon (`:fire:`) and underscore separators (`thumbs_up`) must match.
        i18n::set_locale_override(Some("en"));
        assert_eq!(search_emojis("fire:", 10)[0].entry.target, "🔥");
        assert!(!search_emojis("thumbs_up", 10).is_empty());
        i18n::reload_from_env();

        let all = search_emojis("", 20);
        assert_eq!(all.len(), 20);
        i18n::reload_from_env();
    }
}
