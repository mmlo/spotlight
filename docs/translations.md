# Translating Spotlight

Spotlight defaults to **English (`en`)** and automatically loads the translation matching the user's system locale (`SPOTLIGHT_LANG` → `LC_ALL` → `LC_MESSAGES` → `LANGUAGE` → `LANG`).

All user-facing strings, system command descriptions, emoji names/keywords, and default snippets live in JSON files under [`locales/`](../locales/) — nothing is hardcoded in Rust.

## Testing a New Translation Without Recompiling

1. Copy [`locales/en.json`](../locales/en.json) to your user config directory with your BCP-47 language code (for example `es.json`, `fr.json`, `de.json`, `ja.json`):
   ```sh
   mkdir -p ~/.config/spotlight/locales
   cp locales/en.json ~/.config/spotlight/locales/es.json
   ```
2. Edit `~/.config/spotlight/locales/es.json`:
   - Update `meta.code` and `meta.name`.
   - Translate the values inside `strings`, `actions`, `emojis`, `default_snippets`, and add local aliases to `triggers`.
   - Keep `{placeholder}` tokens (such as `{current}`, `{total}`, `{title}`, `{name}`, `{n}`) unchanged.
   - Any omitted key automatically falls back to `en.json`, and English search keywords remain active alongside your localized keywords.
3. Launch Spotlight with your locale to preview immediately:
   ```sh
   SPOTLIGHT_LANG=es spotlight
   ```

## Contributing a Translation via Pull Request

1. Fork this repository and add `locales/<lang>.json` (e.g. `locales/es.json`).
2. Optionally register it in `embedded_locale()` inside `src/i18n.rs` so standalone binaries include it out of the box.
3. Run `cargo test --locked` to verify JSON validity and key parity, then open a Pull Request.
