//! Fast ASCII and Unicode diacritic-insensitive case folding.

fn fold_char(ch: char, out: &mut String) {
    // Skip Unicode combining diacritical marks (NFD decomposed accents).
    if ('\u{0300}'..='\u{036F}').contains(&ch) {
        return;
    }
    if ch.is_ascii() {
        out.push(ch.to_ascii_lowercase());
        return;
    }
    match ch {
        'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'Ā' | 'ā'
        | 'Ă' | 'ă' | 'Ą' | 'ą' => out.push('a'),
        'Ç' | 'ç' | 'Ć' | 'ć' | 'Ĉ' | 'ĉ' | 'Ċ' | 'ċ' | 'Č' | 'č' => out.push('c'),
        'Ď' | 'ď' | 'Đ' | 'đ' => out.push('d'),
        'È' | 'É' | 'Ê' | 'Ë' | 'è' | 'é' | 'ê' | 'ë' | 'Ē' | 'ē' | 'Ĕ' | 'ĕ' | 'Ė' | 'ė'
        | 'Ę' | 'ę' | 'Ě' | 'ě' => out.push('e'),
        'Ĝ' | 'ĝ' | 'Ğ' | 'ğ' | 'Ġ' | 'ġ' | 'Ģ' | 'ģ' => out.push('g'),
        'Ĥ' | 'ĥ' | 'Ħ' | 'ħ' => out.push('h'),
        'Ì' | 'Í' | 'Î' | 'Ï' | 'ì' | 'í' | 'î' | 'ï' | 'Ĩ' | 'ĩ' | 'Ī' | 'ī' | 'Ĭ' | 'ĭ'
        | 'Į' | 'į' | 'İ' | 'ı' => out.push('i'),
        'Ĵ' | 'ĵ' => out.push('j'),
        'Ķ' | 'ķ' => out.push('k'),
        'Ĺ' | 'ĺ' | 'Ļ' | 'ļ' | 'Ľ' | 'ľ' | 'Ŀ' | 'ŀ' | 'Ł' | 'ł' => out.push('l'),
        'Ñ' | 'ñ' | 'Ń' | 'ń' | 'Ņ' | 'ņ' | 'Ň' | 'ň' => out.push('n'),
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'Ō' | 'ō'
        | 'Ŏ' | 'ŏ' | 'Ő' | 'ő' => out.push('o'),
        'Ŕ' | 'ŕ' | 'Ŗ' | 'ŗ' | 'Ř' | 'ř' => out.push('r'),
        'Ś' | 'ś' | 'Ŝ' | 'ŝ' | 'Ş' | 'ş' | 'Š' | 'š' => out.push('s'),
        'Ţ' | 'ţ' | 'Ť' | 'ť' | 'Ŧ' | 'ŧ' => out.push('t'),
        'Ù' | 'Ú' | 'Û' | 'Ü' | 'ù' | 'ú' | 'û' | 'ü' | 'Ũ' | 'ũ' | 'Ū' | 'ū' | 'Ŭ' | 'ŭ'
        | 'Ů' | 'ů' | 'Ű' | 'ű' | 'Ų' | 'ų' => out.push('u'),
        'Ŵ' | 'ŵ' => out.push('w'),
        'Ý' | 'ý' | 'ÿ' | 'Ÿ' | 'Ŷ' | 'ŷ' => out.push('y'),
        'Ź' | 'ź' | 'Ż' | 'ż' | 'Ž' | 'ž' => out.push('z'),
        'ß' => out.push_str("ss"),
        'Æ' | 'æ' => out.push_str("ae"),
        'Œ' | 'œ' => out.push_str("oe"),
        other => {
            for lc in other.to_lowercase() {
                if !('\u{0300}'..='\u{036F}').contains(&lc) {
                    out.push(lc);
                }
            }
        }
    }
}

/// Lowercase and strip Latin diacritics (both NFC precomposed and NFD combining marks)
/// so queries like `configuracoes` or `audio` match `Configurações` and `Áudio`.
pub fn fold_text(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        fold_char(ch, &mut out);
    }
    out
}

/// Match an already-folded prefix against `original` and return the remaining suffix slice
/// on a guaranteed valid UTF-8 character boundary.
pub fn strip_folded_prefix<'a>(original: &'a str, folded_prefix: &str) -> Option<&'a str> {
    if folded_prefix.is_empty() {
        return Some(original);
    }
    let mut matched = String::with_capacity(folded_prefix.len());
    let mut iter = original.char_indices().peekable();
    while let Some((_, ch)) = iter.next() {
        fold_char(ch, &mut matched);
        if !folded_prefix.starts_with(&matched) {
            return None;
        }
        if matched == folded_prefix {
            while iter
                .peek()
                .is_some_and(|&(_, next_ch)| ('\u{0300}'..='\u{036F}').contains(&next_ch))
            {
                iter.next();
            }
            let end_idx = iter.peek().map(|&(i, _)| i).unwrap_or(original.len());
            return Some(&original[end_idx..]);
        }
    }
    None
}

/// Truncate `text` in-place to at most `max_bytes` without ever splitting a UTF-8 codepoint.
pub fn truncate_utf8(text: &mut String, max_bytes: usize) {
    if text.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_pt_br_and_nfd_diacritics() {
        assert_eq!(fold_text("Configurações de Áudio"), "configuracoes de audio");
        assert_eq!(fold_text("São Paulo — Ação"), "sao paulo — acao");
        assert_eq!(fold_text("Música & Vídeos"), "musica & videos");
        // NFD decomposed "Cafe\u{0301}"
        assert_eq!(fold_text("Cafe\u{0301} Crème"), "cafe creme");
        assert_eq!(fold_text("PlainASCII123"), "plainascii123");
    }

    #[test]
    fn strips_folded_prefixes_and_truncates_on_utf8_boundaries() {
        assert_eq!(
            strip_folded_prefix("Saudar Usuário café", "saudar usuario "),
            Some("café")
        );
        assert_eq!(
            strip_folded_prefix("Cafe\u{0301} mundo", "cafe "),
            Some("mundo")
        );
        assert_eq!(
            strip_folded_prefix("Cafe\u{0301}", "cafe"),
            Some("")
        );
        assert_eq!(
            strip_folded_prefix("Straße test", "strasse "),
            Some("test")
        );
        assert_eq!(strip_folded_prefix("ß", "s"), None);

        let mut s = "café…🚀".to_string();
        truncate_utf8(&mut s, 4); // inside 'é' (bytes 3..5)
        assert_eq!(s, "caf");
        let mut s2 = "café…🚀".to_string();
        truncate_utf8(&mut s2, 6); // inside '…' (bytes 5..8)
        assert_eq!(s2, "café");
        let mut s3 = "café…🚀".to_string();
        truncate_utf8(&mut s3, 10); // inside '🚀' (bytes 8..12)
        assert_eq!(s3, "café…");
    }
}
