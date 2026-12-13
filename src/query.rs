use crate::IndexedFile;

pub const RESULT_LIMIT: usize = 8;
const EMPTY_APPLICATIONS: usize = 5;

const EXACT: i32 = 1000;
const PREFIX: i32 = 820;
const WORD_PREFIX: i32 = 700;
const CONTAINS: i32 = 520;
const KEYWORD: i32 = 400;
const SUBSEQUENCE: i32 = 250;
const WEB_SCORE: i32 = 2100;
const CALCULATOR_SCORE: i32 = 2000;
const CONVERTER_SCORE: i32 = 1950;
const EMPTY_SCORE: i32 = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Application,
    Settings,
    File,
    Calculator,
    Converter,
    Web,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Launch,
    OpenPath,
    OpenUrl,
    Copy,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub title: String,
    pub keywords: String,
    pub detail: String,
    pub icon: String,
    pub kind: Kind,
    pub action: Action,
    pub target: String,
    pub directory: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scored {
    pub entry: Entry,
    pub score: i32,
}

struct WebShortcut {
    key: &'static str,
    title: &'static str,
    site: &'static str,
    query_base: &'static str,
    // PNG from https://dashboardicons.com, without the extension.
    icon: &'static str,
}

const SHORTCUTS: &[WebShortcut] = &[
    WebShortcut {
        key: "GOOGLE",
        title: "Google",
        site: "https://www.google.com/",
        query_base: "https://www.google.com/search?q=",
        icon: "google",
    },
    WebShortcut {
        key: "GROK",
        title: "Grok",
        site: "https://grok.com/",
        query_base: "https://grok.com/?q=",
        icon: "grok",
    },
    WebShortcut {
        key: "CHATGPT",
        title: "ChatGPT",
        site: "https://chatgpt.com/",
        query_base: "https://chatgpt.com/?q=",
        icon: "chatgpt",
    },
    WebShortcut {
        key: "CLAUDE",
        title: "Claude",
        site: "https://claude.ai/new",
        query_base: "https://claude.ai/new?q=",
        icon: "claude-ai",
    },
    WebShortcut {
        key: "DEEPSEEK",
        title: "DeepSeek",
        site: "https://chat.deepseek.com/",
        query_base: "https://chat.deepseek.com/?q=",
        icon: "deepseek",
    },
    WebShortcut {
        key: "QWEN",
        title: "Qwen",
        site: "https://chat.qwen.ai/",
        query_base: "https://chat.qwen.ai/?q=",
        icon: "qwen",
    },
    WebShortcut {
        key: "GEMINI",
        title: "Gemini",
        site: "https://gemini.google.com/app",
        query_base: "https://gemini.google.com/app?q=",
        icon: "google-gemini",
    },
];

const TLDS: &[&str] = &[
    "ai", "app", "ar", "at", "au", "be", "biz", "blog", "br", "ca", "cc", "ch", "cl", "cloud",
    "cn", "co", "com", "cz", "de", "design", "dev", "dk", "ec", "edu", "email", "es", "eu", "fi",
    "fr", "gov", "hk", "hu", "id", "ie", "il", "in", "info", "int", "io", "it", "jp", "kr", "live",
    "me", "media", "mil", "mx", "net", "news", "nl", "no", "nz", "online", "org", "page", "pe",
    "ph", "pl", "pro", "pt", "ru", "se", "sg", "site", "software", "store", "tech", "tv", "uk",
    "us", "wiki", "xyz",
];

pub fn search(catalog: &[Entry], files: &[IndexedFile], query: &str) -> Vec<Scored> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return catalog
            .iter()
            .filter(|entry| entry.kind == Kind::Application)
            .take(EMPTY_APPLICATIONS)
            .map(|entry| Scored {
                entry: entry.clone(),
                score: EMPTY_SCORE,
            })
            .collect();
    }

    let mut results = Vec::new();
    if let Some(web) = evaluate_web(trimmed) {
        results.push(Scored {
            entry: Entry {
                title: web.title,
                detail: web.detail,
                icon: if web.icon.is_empty() {
                    "web-browser".to_string()
                } else {
                    web.icon
                },
                kind: Kind::Web,
                action: Action::OpenUrl,
                target: web.url,
                keywords: String::new(),
                directory: false,
            },
            score: WEB_SCORE,
        });
    } else if let Some((title, detail)) = evaluate_arithmetic(trimmed) {
        results.push(synthetic(title, detail, Kind::Calculator, CALCULATOR_SCORE));
    } else if let Some((title, detail)) = evaluate_unit_conversion(trimmed) {
        results.push(synthetic(title, detail, Kind::Converter, CONVERTER_SCORE));
    }

    let folded_query = fold(trimmed);
    for entry in catalog {
        if let Some(score) = score_folded(
            &folded_query,
            &fold(&entry.title),
            &fold(&entry.keywords),
            entry.kind,
        ) {
            results.push(Scored {
                entry: entry.clone(),
                score,
            });
        }
    }
    for file in files {
        let folded = if file.title_folded.is_empty() {
            fold(&file.title)
        } else {
            file.title_folded.clone()
        };
        let Some(score) = score_folded(&folded_query, &folded, "", Kind::File) else {
            continue;
        };
        results.push(Scored {
            entry: Entry {
                title: file.title.clone(),
                detail: file.path.clone(),
                icon: if file.directory {
                    "folder"
                } else {
                    "text-x-generic"
                }
                .to_string(),
                kind: Kind::File,
                action: Action::OpenPath,
                target: file.path.clone(),
                keywords: String::new(),
                directory: file.directory,
            },
            score,
        });
    }

    results.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.entry.title.len().cmp(&b.entry.title.len()))
            .then_with(|| a.entry.title.cmp(&b.entry.title))
    });
    results.truncate(RESULT_LIMIT);
    results
}

fn synthetic(title: String, detail: String, kind: Kind, score: i32) -> Scored {
    Scored {
        entry: Entry {
            target: title.clone(),
            title,
            detail,
            icon: "accessories-calculator".to_string(),
            kind,
            action: Action::Copy,
            keywords: String::new(),
            directory: false,
        },
        score,
    }
}

fn fold(text: &str) -> String {
    text.to_lowercase()
}

fn kind_boost(kind: Kind) -> i32 {
    match kind {
        Kind::Application => 180,
        Kind::Settings => 100,
        Kind::File | Kind::Web => 0,
        Kind::Calculator | Kind::Converter => 300,
    }
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut hay = haystack.chars();
    needle
        .chars()
        .all(|wanted| hay.any(|found| found == wanted))
}

fn score_folded(query: &str, title: &str, keywords: &str, kind: Kind) -> Option<i32> {
    if query.is_empty() {
        return None;
    }
    let boost = kind_boost(kind);
    if title == query {
        return Some(EXACT + boost);
    }
    if title.starts_with(query) {
        return Some(PREFIX + boost);
    }
    for piece in title.split(' ') {
        if piece.starts_with(query) {
            return Some(WORD_PREFIX + boost);
        }
    }
    if title.contains(query) {
        return Some(CONTAINS + boost);
    }
    if !keywords.is_empty() && keywords.contains(query) {
        return Some(KEYWORD + boost);
    }
    if query.chars().count() >= 2 && is_subsequence(query, title) {
        return Some(SUBSEQUENCE + boost);
    }
    None
}

fn format_number(value: f64) -> Option<String> {
    if !value.is_finite() {
        return None;
    }
    if (value - value.round()).abs() < 1e-6 && value.abs() < 1e14 {
        return Some(format!("{}", value.round() as i64));
    }
    let mut text = format!("{value:.4}");
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

struct ExprParser<'a> {
    source: &'a [u8],
    pos: usize,
    depth: i32,
}

impl<'a> ExprParser<'a> {
    fn parse(source: &'a str) -> Option<f64> {
        let mut parser = ExprParser {
            source: source.as_bytes(),
            pos: 0,
            depth: 0,
        };
        let value = parser.parse_expr()?;
        if parser.pos != parser.source.len() || !value.is_finite() {
            return None;
        }
        Some(value)
    }

    fn peek(&self) -> Option<u8> {
        self.source.get(self.pos).copied()
    }

    fn parse_expr(&mut self) -> Option<f64> {
        let mut lhs = self.parse_term()?;
        while let Some(op) = self.peek() {
            if op != b'+' && op != b'-' {
                break;
            }
            self.pos += 1;
            let rhs = self.parse_term()?;
            lhs = if op == b'+' { lhs + rhs } else { lhs - rhs };
        }
        Some(lhs)
    }

    fn parse_term(&mut self) -> Option<f64> {
        let mut lhs = self.parse_power()?;
        while let Some(op) = self.peek() {
            if op != b'*' && op != b'/' && op != b'%' {
                break;
            }
            self.pos += 1;
            let rhs = self.parse_power()?;
            lhs = if op == b'*' {
                lhs * rhs
            } else if rhs.abs() < 1e-12 {
                return None;
            } else if op == b'/' {
                lhs / rhs
            } else {
                lhs % rhs
            };
        }
        Some(lhs)
    }

    fn parse_power(&mut self) -> Option<f64> {
        let base = self.parse_factor()?;
        if self.peek() != Some(b'^') {
            return Some(base);
        }
        self.pos += 1;
        let exponent = self.parse_power()?;
        Some(base.powf(exponent))
    }

    fn parse_factor(&mut self) -> Option<f64> {
        if self.depth >= 32 {
            return None;
        }
        match self.peek()? {
            b'+' => {
                self.pos += 1;
                self.parse_factor()
            }
            b'-' => {
                self.pos += 1;
                Some(-self.parse_factor()?)
            }
            b'(' => {
                self.pos += 1;
                self.depth += 1;
                let inner = self.parse_expr();
                self.depth -= 1;
                if inner.is_none() || self.peek() != Some(b')') {
                    return None;
                }
                self.pos += 1;
                inner
            }
            _ => self.parse_number(),
        }
    }

    fn parse_number(&mut self) -> Option<f64> {
        let start = self.pos;
        let mut saw_digit = false;
        let mut saw_dot = false;
        while let Some(character) = self.peek() {
            if character.is_ascii_digit() {
                saw_digit = true;
                self.pos += 1;
            } else if character == b'.' && !saw_dot {
                saw_dot = true;
                self.pos += 1;
            } else {
                break;
            }
        }
        if !saw_digit {
            return None;
        }
        let mut end = self.pos;
        if end > start && self.source[end - 1] == b'.' {
            end -= 1;
        }
        std::str::from_utf8(&self.source[start..end])
            .ok()?
            .parse()
            .ok()
    }
}

fn evaluate_arithmetic(raw: &str) -> Option<(String, String)> {
    let source = raw.trim();
    let mut expanded = String::new();
    let mut saw_operator = false;
    let mut chars = source.chars();
    while let Some(character) = chars.next() {
        if character.is_whitespace() {
            continue;
        }
        let mapped = match character {
            '×' => '*',
            '÷' => '/',
            ',' => '.',
            other if other.is_ascii() => other,
            _ => return None,
        };
        if matches!(mapped, '+' | '-' | '*' | '/' | '%' | '^') {
            saw_operator = true;
        }
        let allowed = mapped.is_ascii_digit()
            || matches!(mapped, '.' | '+' | '-' | '*' | '/' | '%' | '^' | '(' | ')');
        if !allowed {
            return None;
        }
        expanded.push(mapped);
    }
    if expanded.is_empty() || !saw_operator {
        return None;
    }
    let value = ExprParser::parse(&expanded)?;
    let formatted = format_number(value)?;
    Some((formatted.clone(), format!("{source} = {formatted}")))
}

fn norm_unit(unit: &str) -> &str {
    match unit {
        "c" | "celsius" | "°c" => "c",
        "f" | "fahrenheit" | "°f" => "f",
        "k" | "kelvin" => "k",
        "mm" => "mm",
        "cm" => "cm",
        "m" | "metros" | "metro" => "m",
        "km" | "quilometros" | "quilometro" | "quilômetro" | "quilômetros" => "km",
        "in" | "polegadas" | "polegada" | "inch" => "in",
        "ft" | "pes" | "pés" | "pe" => "ft",
        "yd" => "yd",
        "mi" | "milhas" | "milha" => "mi",
        "g" | "gramas" | "grama" => "g",
        "kg" | "quilos" | "quilogramas" | "quilograma" => "kg",
        "oz" => "oz",
        "lb" | "libras" | "libra" => "lb",
        "kb" => "kb",
        "mb" => "mb",
        "gb" => "gb",
        "tb" => "tb",
        other => other,
    }
}

fn length_meters(unit: &str) -> Option<f64> {
    Some(match unit {
        "mm" => 0.001,
        "cm" => 0.01,
        "m" => 1.0,
        "km" => 1000.0,
        "in" => 0.0254,
        "ft" => 0.3048,
        "yd" => 0.9144,
        "mi" => 1609.344,
        _ => return None,
    })
}

fn mass_grams(unit: &str) -> Option<f64> {
    Some(match unit {
        "g" => 1.0,
        "kg" => 1000.0,
        "oz" => 28.349523,
        "lb" => 453.59237,
        _ => return None,
    })
}

fn data_megabytes(unit: &str) -> Option<f64> {
    Some(match unit {
        "kb" => 1.0 / 1024.0,
        "mb" => 1.0,
        "gb" => 1024.0,
        "tb" => 1024.0 * 1024.0,
        _ => return None,
    })
}

fn convert_units(value: f64, from: &str, to: &str) -> Option<f64> {
    let source = norm_unit(from);
    let target = norm_unit(to);
    if source == target {
        return Some(value);
    }
    let source_temp = matches!(source, "c" | "f" | "k");
    let target_temp = matches!(target, "c" | "f" | "k");
    if source_temp && target_temp {
        let celsius = match source {
            "c" => value,
            "f" => (value - 32.0) * 5.0 / 9.0,
            _ => value - 273.15,
        };
        return Some(match target {
            "c" => celsius,
            "f" => celsius * 9.0 / 5.0 + 32.0,
            _ => celsius + 273.15,
        });
    }
    if let (Some(from_meters), Some(to_meters)) = (length_meters(source), length_meters(target)) {
        return Some(value * from_meters / to_meters);
    }
    if let (Some(from_grams), Some(to_grams)) = (mass_grams(source), mass_grams(target)) {
        return Some(value * from_grams / to_grams);
    }
    if let (Some(from_data), Some(to_data)) = (data_megabytes(source), data_megabytes(target)) {
        return Some(value * from_data / to_data);
    }
    None
}

fn is_connector(token: &str) -> bool {
    matches!(token, "em" | "to" | "para" | "in")
}

fn evaluate_unit_conversion(raw: &str) -> Option<(String, String)> {
    let folded = fold(raw.trim());
    let tokens: Vec<&str> = folded.split_whitespace().collect();
    if !(3..=4).contains(&tokens.len()) {
        return None;
    }
    let (value_text, source_unit, target_unit) = if tokens.len() == 4 && is_connector(tokens[2]) {
        (tokens[0].to_string(), tokens[1], tokens[3])
    } else if tokens.len() == 3 && is_connector(tokens[1]) {
        let fused = tokens[0];
        let split = fused
            .char_indices()
            .find(|(_, character)| {
                !character.is_ascii_digit() && !matches!(character, '.' | ',' | '-' | '+')
            })
            .map(|(index, _)| index)
            .unwrap_or(fused.len());
        if split == 0 || split == fused.len() {
            return None;
        }
        (fused[..split].to_string(), &fused[split..], tokens[2])
    } else {
        return None;
    };
    let value_text = value_text.replace(',', ".");
    let value: f64 = value_text.parse().ok()?;
    if value_text.is_empty() {
        return None;
    }
    let converted = convert_units(value, source_unit, target_unit)?;
    if !converted.is_finite() {
        return None;
    }
    let number = format_number(converted)?;
    let label = format!("{number} {}", norm_unit(target_unit));
    Some((label.clone(), format!("{} = {label}", raw.trim())))
}

fn percent_encode(text: &str) -> String {
    const HEX: &[u8] = b"0123456789ABCDEF";
    let mut encoded = String::new();
    for byte in text.bytes() {
        let plain = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if plain {
            encoded.push(byte as char);
            continue;
        }
        encoded.push('%');
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    encoded
}

struct WebHit {
    title: String,
    detail: String,
    url: String,
    icon: String,
}

fn shortcut_hit(text: &str) -> Option<WebHit> {
    let colon = text.find(':')?;
    if colon == 0 || text.as_bytes().get(colon + 1) == Some(&b'/') {
        return None;
    }
    let key = fold(text[..colon].trim());
    let shortcut = SHORTCUTS
        .iter()
        .find(|candidate| candidate.key.eq_ignore_ascii_case(&key))?;
    let query = text[colon + 1..].trim();
    let url = if query.is_empty() {
        shortcut.site.to_string()
    } else {
        format!("{}{}", shortcut.query_base, percent_encode(query))
    };
    Some(WebHit {
        title: shortcut.title.to_string(),
        detail: query.to_string(),
        url,
        icon: format!("site:{}", shortcut.icon),
    })
}

fn is_listed_tld(tld: &str) -> bool {
    TLDS.contains(&tld)
}

fn is_dns_label(label: &str) -> bool {
    if label.is_empty() || label.len() > 63 || label.starts_with('-') || label.ends_with('-') {
        return false;
    }
    label.chars().all(|character| {
        !character.is_ascii() || character.is_ascii_alphanumeric() || character == '-'
    })
}

fn is_port(text: &str) -> bool {
    if text.is_empty() || text.len() > 5 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    matches!(text.parse::<u32>(), Ok(value) if (1..=65535).contains(&value))
}

fn is_ipv4(host: &str) -> bool {
    let mut parts = 0;
    let bytes = host.as_bytes();
    let mut index = 0;
    while parts < 4 {
        if index >= bytes.len() || !bytes[index].is_ascii_digit() {
            return false;
        }
        let mut value = 0u32;
        let mut digits = 0;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            value = value * 10 + u32::from(bytes[index] - b'0');
            digits += 1;
            if value > 255 || digits > 3 {
                return false;
            }
            index += 1;
        }
        parts += 1;
        if parts == 4 {
            break;
        }
        if index >= bytes.len() || bytes[index] != b'.' {
            return false;
        }
        index += 1;
    }
    index == bytes.len()
}

fn is_named_host(mut host: &str) -> Option<bool> {
    if host.ends_with('.') {
        host = &host[..host.len() - 1];
    }
    if host.is_empty() || host.starts_with('.') || host.ends_with('.') {
        return None;
    }
    let mut last = "";
    let mut labels = 0;
    for label in host.split('.') {
        if !is_dns_label(label) {
            return None;
        }
        last = label;
        labels += 1;
    }
    if labels < 2 {
        return None;
    }
    let tld = last.to_ascii_lowercase();
    if tld.len() < 2 || !tld.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        return None;
    }
    Some(is_listed_tld(&tld))
}

fn browser_url(text: &str) -> Option<String> {
    if text.bytes().any(|byte| byte <= 0x20 || byte == 0x7f) {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    let (mut body, scheme) = if let Some(rest) = lower.strip_prefix("https://").map(|_| &text[8..])
    {
        (rest, true)
    } else if lower.starts_with("http://") {
        (&text[7..], true)
    } else {
        (text, false)
    };
    if body.is_empty() || body.starts_with('/') || body.starts_with('?') || body.starts_with('#') {
        return None;
    }
    if !scheme && body.contains('@') {
        return None;
    }
    if let Some(at) = body.rfind('@') {
        body = &body[at + 1..];
    }
    if body.is_empty() {
        return None;
    }
    let route = body.find(['/', '?', '#']);
    let hostport = match route {
        Some(index) => &body[..index],
        None => body,
    };
    if hostport.is_empty() {
        return None;
    }
    let (host, has_port) = match hostport.rfind(':') {
        Some(colon) if is_port(&hostport[colon + 1..]) => (&hostport[..colon], true),
        Some(_) => return None,
        None => (hostport, false),
    };
    if host.is_empty() {
        return None;
    }
    let local = host.eq_ignore_ascii_case("localhost") || is_ipv4(host);
    let known_tld = if local { None } else { is_named_host(host) };
    let named = known_tld.is_some();
    let single_label = !local && !named && scheme && is_dns_label(host);
    if !local && !named && !single_label {
        return None;
    }
    let www = host.len() >= 4 && host[..4].eq_ignore_ascii_case("www.");
    let known = known_tld.unwrap_or(false);
    if !scheme && !local && !known && !has_port && route.is_none() && !www {
        return None;
    }
    if scheme {
        return Some(text.to_string());
    }
    let prefix = if local { "http://" } else { "https://" };
    Some(format!("{prefix}{text}"))
}

fn evaluate_web(raw: &str) -> Option<WebHit> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(shortcut) = shortcut_hit(text) {
        return Some(shortcut);
    }
    let url = browser_url(text)?;
    Some(WebHit {
        title: url.clone(),
        detail: String::new(),
        url,
        icon: String::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(title: &str) -> Entry {
        Entry {
            title: title.to_string(),
            keywords: String::new(),
            detail: String::new(),
            icon: String::new(),
            kind: Kind::Application,
            action: Action::Launch,
            target: format!("{title}.desktop"),
            directory: false,
        }
    }

    #[test]
    fn empty_query_lists_the_first_applications() {
        let catalog: Vec<Entry> = (0..8).map(|index| app(&format!("App {index}"))).collect();
        let results = search(&catalog, &[], "  ");
        assert_eq!(results.len(), 5);
        assert!(results.iter().all(|result| result.score == EMPTY_SCORE));
        assert_eq!(results[0].entry.title, "App 0");
    }

    #[test]
    fn arithmetic_and_units_rank_above_names() {
        let catalog = vec![app("Calculator")];
        let sum = search(&catalog, &[], "2+2");
        assert_eq!(sum[0].entry.kind, Kind::Calculator);
        assert_eq!(sum[0].entry.title, "4");
        assert_eq!(sum[0].entry.detail, "2+2 = 4");
        assert_eq!(sum[0].entry.action, Action::Copy);

        let product = search(&[], &[], "(3+4)*5");
        assert_eq!(product[0].entry.title, "35");

        let miles = search(&[], &[], "10 km to mi");
        assert_eq!(miles[0].entry.kind, Kind::Converter);
        assert_eq!(miles[0].entry.title, "6.2137 mi");

        let celsius = search(&[], &[], "32 f to c");
        assert_eq!(celsius[0].entry.title, "0 c");

        let grams = search(&[], &[], "1kg para g");
        assert_eq!(grams[0].entry.title, "1000 g");
    }

    #[test]
    fn sites_and_shortcuts_open_a_url() {
        let site = search(&[], &[], "google.com");
        assert_eq!(site[0].entry.action, Action::OpenUrl);
        assert_eq!(site[0].entry.target, "https://google.com");

        let secure = search(&[], &[], "https://Example.com/a");
        assert_eq!(secure[0].entry.target, "https://Example.com/a");

        let local = search(&[], &[], "localhost:3000");
        assert_eq!(local[0].entry.target, "http://localhost:3000");

        let google = search(&[], &[], "google: hello world");
        assert_eq!(google[0].entry.title, "Google");
        assert_eq!(google[0].entry.icon, "site:google");
        assert_eq!(
            google[0].entry.target,
            "https://www.google.com/search?q=hello%20world"
        );

        let grok = search(&[], &[], "grok: oi");
        assert_eq!(grok[0].entry.icon, "site:grok");
        assert_eq!(grok[0].entry.target, "https://grok.com/?q=oi");
        assert_eq!(
            search(&[], &[], "chatgpt: hi")[0].entry.icon,
            "site:chatgpt"
        );
        assert_eq!(
            search(&[], &[], "Claude: hi")[0].entry.icon,
            "site:claude-ai"
        );
        assert_eq!(
            search(&[], &[], "deepseek: hi")[0].entry.icon,
            "site:deepseek"
        );
        assert_eq!(search(&[], &[], "qwen: hi")[0].entry.icon, "site:qwen");

        let gemini = search(&[], &[], "gemini:");
        assert_eq!(gemini[0].entry.icon, "site:google-gemini");
        assert_eq!(gemini[0].entry.target, "https://gemini.google.com/app");
        assert_eq!(site[0].entry.icon, "web-browser");

        assert!(search(&[], &[], "notes.txt").is_empty());
        assert!(search(&[], &[], "hello world").is_empty());
    }

    #[test]
    fn names_match_by_prefix_keyword_and_subsequence() {
        let mut firefox = app("Firefox");
        firefox.keywords = "browser web".to_string();
        let files = vec![IndexedFile {
            title: "notes.txt".to_string(),
            title_folded: "notes.txt".to_string(),
            path: "/home/me/notes.txt".to_string(),
            directory: false,
        }];
        let results = search(&[firefox], &files, "note");
        assert_eq!(results[0].entry.kind, Kind::File);
        assert_eq!(results[0].entry.target, "/home/me/notes.txt");

        let browser = search(&[app("Firefox")], &[], "ff");
        assert_eq!(browser[0].entry.title, "Firefox");
        assert_eq!(browser[0].score, SUBSEQUENCE + 180);
    }
}
