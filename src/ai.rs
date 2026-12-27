//! Inline Quick AI (`?` prefix) with streaming responses to the side preview pane.
//! Supports local Ollama (`127.0.0.1:11434`) plus optional cloud BYOK (Gemini / OpenAI / Anthropic).

use crate::fold::truncate_utf8;
use crate::i18n;
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex, OnceLock,
};
use std::time::{Duration, Instant};
use url::{Host, Url};

const OLLAMA_PROBE_TTL: Duration = Duration::from_secs(30);
const MAX_AI_STREAM_BYTES: u64 = 2 * 1024 * 1024;
const MAX_AI_RESPONSE_BYTES: usize = 64 * 1024;
const MAX_AI_ENV_FILE_BYTES: u64 = 64 * 1024;
const MAX_OLLAMA_PROBE_BYTES: u64 = 256 * 1024;
type OllamaProbeEntry = (Instant, String, Option<String>);
static OLLAMA_CACHE: OnceLock<Mutex<Option<OllamaProbeEntry>>> = OnceLock::new();

pub type ActiveAiChild = Arc<Mutex<Option<(u64, Child)>>>;

fn load_ai_env_file() -> HashMap<String, String> {
    let mut map = HashMap::new();
    let cfg = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|h| h.join(".config"))
        });
    let Some(path) = cfg.map(|c| c.join("spotlight/ai.env")) else {
        return map;
    };
    let Ok(bytes) = crate::indexer::read_regular_file_bounded(&path, MAX_AI_ENV_FILE_BYTES) else {
        return map;
    };
    let Ok(raw) = String::from_utf8(bytes) else {
        return map;
    };
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed.strip_prefix("export ").map(str::trim).unwrap_or(trimmed);
        let Some((k, v)) = body.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if matches!(
            key,
            "GEMINI_API_KEY"
                | "OPENAI_API_KEY"
                | "OPENAI_BASE_URL"
                | "ANTHROPIC_API_KEY"
                | "SPOTLIGHT_AI_MODEL"
                | "OLLAMA_HOST"
                | "SPOTLIGHT_OLLAMA_MODEL"
        ) {
            let val = v.trim();
            let unquoted = val
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .or_else(|| val.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                .unwrap_or(val)
                .trim();
            if !unquoted.is_empty() {
                map.insert(key.to_string(), unquoted.to_string());
            }
        }
    }
    map
}

fn env_or_file(key: &str, file_vars: &HashMap<String, String>) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| file_vars.get(key).cloned())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AiBackend {
    Ollama { url: String, model: String },
    Gemini { api_key: String, model: String },
    OpenAi { base_url: String, api_key: String, model: String },
    Anthropic { api_key: String, model: String },
    Unconfigured,
}

impl AiBackend {
    pub fn label(&self) -> String {
        match self {
            Self::Ollama { model, .. } => format!("Ollama ({model})"),
            Self::Gemini { model, .. } => format!("Gemini ({model})"),
            Self::OpenAi { model, .. } => format!("OpenAI ({model})"),
            Self::Anthropic { model, .. } => format!("Claude ({model})"),
            Self::Unconfigured => i18n::tr("ai.unconfigured"),
        }
    }
}

fn is_loopback_host(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Normalize `OPENAI_BASE_URL` so schemeless values default to HTTPS and plaintext `http://`
/// is permitted only for loopback endpoints (never leaking `OPENAI_API_KEY` over cleartext HTTP).
fn normalize_openai_base_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let candidate = if lower.starts_with("https://") || lower.starts_with("http://") {
        trimmed.to_string()
    } else if trimmed.contains("://") {
        return None;
    } else {
        format!("https://{trimmed}")
    };
    let parsed = Url::parse(&candidate).ok()?;
    match parsed.scheme() {
        "https" => Some(parsed.as_str().trim_end_matches('/').to_string()),
        "http" if is_loopback_host(&parsed) => {
            Some(parsed.as_str().trim_end_matches('/').to_string())
        }
        _ => None,
    }
}

fn resolve_openai_base_url(configured: Option<&str>) -> Option<String> {
    match configured {
        None => Some("https://api.openai.com/v1".to_string()),
        Some(raw) if raw.trim().is_empty() => Some("https://api.openai.com/v1".to_string()),
        Some(raw) => normalize_openai_base_url(raw),
    }
}

/// Normalize `OLLAMA_HOST` values including `:11434`, `0.0.0.0`, `[::]`, `0.0.0.0:11434`, and bare hosts.
fn normalize_ollama_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let candidate = if lower.starts_with("http://") || lower.starts_with("https://") {
        trimmed.to_string()
    } else if trimmed.contains("://") {
        return None;
    } else if let Some(port_part) = trimmed.strip_prefix(':') {
        format!("http://127.0.0.1:{port_part}")
    } else if trimmed == "0.0.0.0" || trimmed == "::" || trimmed == "[::]" {
        "http://127.0.0.1:11434".to_string()
    } else if let Some(rest) = trimmed
        .strip_prefix("0.0.0.0:")
        .or_else(|| trimmed.strip_prefix("[::]:"))
    {
        format!("http://127.0.0.1:{rest}")
    } else if !trimmed.contains(':') {
        format!("http://{trimmed}:11434")
    } else {
        format!("http://{trimmed}")
    };
    let mut parsed = Url::parse(&candidate).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let unspecified = matches!(parsed.host(), Some(Host::Ipv4(ip)) if ip.is_unspecified())
        || matches!(parsed.host(), Some(Host::Ipv6(ip)) if ip.is_unspecified());
    if unspecified {
        let _ = parsed.set_host(Some("127.0.0.1"));
        if parsed.port().is_none() {
            let _ = parsed.set_port(Some(11434));
        }
    }
    Some(parsed.as_str().trim_end_matches('/').to_string())
}

/// Detect the active AI backend: explicit env/config (`~/.config/spotlight/ai.env`) cloud keys or local Ollama.
pub fn detect_backend() -> AiBackend {
    let file_vars = load_ai_env_file();
    if let Some(key) = env_or_file("GEMINI_API_KEY", &file_vars) {
        let model = env_or_file("SPOTLIGHT_AI_MODEL", &file_vars)
            .unwrap_or_else(|| "gemini-2.5-flash".to_string());
        return AiBackend::Gemini {
            api_key: key,
            model,
        };
    }
    if let Some(key) = env_or_file("OPENAI_API_KEY", &file_vars) {
        // Fail closed when a custom OPENAI_BASE_URL is configured but rejected (e.g. non-loopback HTTP),
        // so private/corporate API keys and prompts are never silently forwarded to api.openai.com.
        let Some(base_url) =
            resolve_openai_base_url(env_or_file("OPENAI_BASE_URL", &file_vars).as_deref())
        else {
            return AiBackend::Unconfigured;
        };
        let model = env_or_file("SPOTLIGHT_AI_MODEL", &file_vars)
            .unwrap_or_else(|| "gpt-4o-mini".to_string());
        return AiBackend::OpenAi {
            base_url,
            api_key: key,
            model,
        };
    }
    if let Some(key) = env_or_file("ANTHROPIC_API_KEY", &file_vars) {
        let model = env_or_file("SPOTLIGHT_AI_MODEL", &file_vars)
            .unwrap_or_else(|| "claude-3-5-haiku-latest".to_string());
        return AiBackend::Anthropic {
            api_key: key,
            model,
        };
    }

    let ollama_url = env_or_file("OLLAMA_HOST", &file_vars)
        .and_then(|u| normalize_ollama_host(&u))
        .unwrap_or_else(|| "http://127.0.0.1:11434".to_string());

    if let Some(model) = env_or_file("SPOTLIGHT_OLLAMA_MODEL", &file_vars) {
        return AiBackend::Ollama {
            url: ollama_url,
            model,
        };
    }

    // Probe local Ollama `/api/tags` quickly (1s max) to discover first installed model.
    if let Some(model) = probe_ollama_model(&ollama_url) {
        return AiBackend::Ollama {
            url: ollama_url,
            model,
        };
    }

    AiBackend::Unconfigured
}

fn probe_ollama_model(base_url: &str) -> Option<String> {
    let cache = OLLAMA_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some((checked_at, cached_url, cached_model)) = guard.as_ref() {
            if cached_url == base_url && checked_at.elapsed() < OLLAMA_PROBE_TTL {
                return cached_model.clone();
            }
        }
    }
    let discovered = (|| {
        let mut child = Command::new("curl")
            .args([
                "-fsSg",
                "--proto",
                "=http,https",
                "--max-time",
                "1",
                "--max-filesize",
                "262144",
                &format!("{base_url}/api/tags"),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut stdout = child.stdout.take()?;
        let mut buf = Vec::new();
        let _ = (&mut stdout)
            .take(MAX_OLLAMA_PROBE_BYTES + 1)
            .read_to_end(&mut buf);
        drop(stdout);
        if buf.len() as u64 > MAX_OLLAMA_PROBE_BYTES {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        let status = child.wait().ok()?;
        if !status.success() {
            return None;
        }
        let val: Value = serde_json::from_slice(&buf).ok()?;
        val.get("models")?
            .as_array()?
            .first()?
            .get("name")?
            .as_str()
            .map(String::from)
    })();
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((Instant::now(), base_url.to_string(), discovered.clone()));
    }
    discovered
}

fn curl_config_quote(val: &str) -> String {
    let mut out = String::with_capacity(val.len() + 2);
    out.push('"');
    for ch in val.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Build a `curl -K -` stdin configuration so URL, auth headers, API keys, and prompt body
/// never appear in `/proc/<pid>/cmdline` or exceed Linux `MAX_ARG_STRLEN`.
pub fn build_curl_config(url: &str, headers: &[String], body: &str) -> String {
    let clean_url: String = url.chars().filter(|&c| c != '\r' && c != '\n').collect();
    let mut cfg = String::with_capacity(body.len() + 256);
    cfg.push_str(&format!(
        "url = {}\nrequest = \"POST\"\n",
        curl_config_quote(&clean_url)
    ));
    for h in headers {
        let clean: String = h.chars().filter(|&c| c != '\r' && c != '\n').collect();
        cfg.push_str(&format!("header = {}\n", curl_config_quote(&clean)));
    }
    cfg.push_str(&format!("data-raw = {}\n", curl_config_quote(body)));
    cfg
}

fn reap_child_async(mut child: Child, kill_first: bool) {
    if kill_first {
        let _ = child.kill();
    }
    let _ = std::thread::Builder::new()
        .name("spot-ai-reap".into())
        .spawn(move || {
            let _ = child.wait();
        });
}

/// Kill any in-flight Quick AI `curl` child immediately to unblock `read_line`.
pub fn cancel_active_child(slot: &ActiveAiChild) {
    if let Ok(mut guard) = slot.lock() {
        if let Some((_, child)) = guard.take() {
            reap_child_async(child, true);
        }
    }
}

fn finish_generation_child(slot: &ActiveAiChild, expected_gen: u64, kill_first: bool) {
    if let Ok(mut guard) = slot.lock() {
        if guard.as_ref().is_some_and(|(g, _)| *g == expected_gen) {
            if let Some((_, child)) = guard.take() {
                reap_child_async(child, kill_first);
            }
        }
    }
}

fn extract_error_from_value(val: &Value) -> Option<&str> {
    if let Some(arr) = val.as_array() {
        for item in arr {
            if let Some(m) = extract_error_from_value(item) {
                return Some(m);
            }
        }
        return None;
    }
    val.get("error")
        .and_then(|e| e.get("message").and_then(Value::as_str).or_else(|| e.as_str()))
        .or_else(|| val.get("message").and_then(Value::as_str))
}

fn extract_api_error_message(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let try_parse = |candidate: &str| -> Option<String> {
        let val: Value = serde_json::from_str(candidate).ok()?;
        let clean = extract_error_from_value(&val)?.trim();
        if clean.is_empty() {
            return None;
        }
        let mut out = clean.to_string();
        truncate_utf8(&mut out, 400);
        Some(out)
    };
    if let Some(msg) = try_parse(trimmed) {
        return Some(msg);
    }
    // Also handle SSE `data: {...}` error lines returned by streaming endpoints.
    for line in trimmed.lines() {
        if let Some(rest) = line.trim().strip_prefix("data:").map(str::trim) {
            if let Some(msg) = try_parse(rest) {
                return Some(msg);
            }
        }
    }
    None
}

/// Extract text token delta from an Ollama NDJSON line or OpenAI/Gemini SSE `data:` line.
pub fn parse_stream_line(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed == "data: [DONE]" {
        return None;
    }
    let json_str = trimmed.strip_prefix("data:").map(str::trim).unwrap_or(trimmed);
    let val: Value = serde_json::from_str(json_str).ok()?;

    // Ollama `/api/generate`: {"response":"..."}
    if let Some(s) = val.get("response").and_then(|v| v.as_str()) {
        return (!s.is_empty()).then(|| s.to_string());
    }
    // OpenAI SSE: {"choices":[{"delta":{"content":"..."}}]}
    if let Some(s) = val
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("delta"))
        .and_then(|d| d.get("content"))
        .and_then(|v| v.as_str())
    {
        return (!s.is_empty()).then(|| s.to_string());
    }
    // Gemini SSE: {"candidates":[{"content":{"parts":[{"text":"..."}]}}]}
    // Skip Gemini 2.5 internal thinking parts (`"thought": true`).
    if let Some(parts) = val
        .get("candidates")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("content"))
        .and_then(|c| c.get("parts"))
        .and_then(|p| p.as_array())
    {
        let mut combined = String::new();
        for part in parts {
            if part.get("thought").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            if let Some(s) = part.get("text").and_then(Value::as_str) {
                combined.push_str(s);
            }
        }
        return (!combined.is_empty()).then_some(combined);
    }
    // Anthropic SSE: {"type":"content_block_delta","delta":{"text":"..."}}
    if let Some(s) = val
        .get("delta")
        .and_then(|d| d.get("text"))
        .and_then(|v| v.as_str())
    {
        return (!s.is_empty()).then(|| s.to_string());
    }
    None
}

/// Extract the first fenced Markdown code block (e.g. ```bash ... ```), if present.
pub fn extract_first_code_block(markdown: &str) -> Option<String> {
    let start = markdown.find("```")?;
    let after_ticks = &markdown[start + 3..];
    let nl = after_ticks.find('\n')?;
    let body = &after_ticks[nl + 1..];
    let end = body.find("```")?;
    let code = body[..end].trim();
    (!code.is_empty()).then(|| code.to_string())
}

/// Stream a concise Quick AI answer on a worker thread, invoking `on_update(label, accumulated_text, done)`.
pub fn ask_streaming(
    prompt: String,
    generation: Arc<AtomicU64>,
    expected_gen: u64,
    active_child: ActiveAiChild,
    on_update: impl Fn(String, String, bool) + Send + 'static,
) {
    cancel_active_child(&active_child);
    std::thread::spawn(move || {
        let backend = detect_backend();
        let label = backend.label();
        if generation.load(Ordering::Acquire) != expected_gen {
            return;
        }
        let system_prompt = i18n::tr("ai.system_prompt");

        let (url, headers, body) = match &backend {
            AiBackend::Ollama { url, model } => (
                format!("{url}/api/generate"),
                vec!["Content-Type: application/json".to_string()],
                serde_json::json!({
                    "model": model,
                    "system": system_prompt,
                    "prompt": prompt,
                    "stream": true
                })
                .to_string(),
            ),
            AiBackend::Gemini { api_key, model } => {
                let enc_model = crate::devtools::url_encode(model);
                (
                    format!(
                        "https://generativelanguage.googleapis.com/v1beta/models/{enc_model}:streamGenerateContent?alt=sse"
                    ),
                    vec![
                        "Content-Type: application/json".to_string(),
                        format!("x-goog-api-key: {api_key}"),
                    ],
                    serde_json::json!({
                        "systemInstruction": { "parts": [{ "text": system_prompt }] },
                        "contents": [{ "parts": [{ "text": prompt }] }]
                    })
                    .to_string(),
                )
            }
            AiBackend::OpenAi {
                base_url,
                api_key,
                model,
            } => (
                format!("{}/chat/completions", base_url.trim_end_matches('/')),
                vec![
                    "Content-Type: application/json".to_string(),
                    format!("Authorization: Bearer {api_key}"),
                ],
                serde_json::json!({
                    "model": model,
                    "stream": true,
                    "messages": [
                        { "role": "system", "content": system_prompt },
                        { "role": "user", "content": prompt }
                    ]
                })
                .to_string(),
            ),
            AiBackend::Anthropic { api_key, model } => (
                "https://api.anthropic.com/v1/messages".to_string(),
                vec![
                    "Content-Type: application/json".to_string(),
                    format!("x-api-key: {api_key}"),
                    "anthropic-version: 2023-06-01".to_string(),
                ],
                serde_json::json!({
                    "model": model,
                    "max_tokens": 512,
                    "stream": true,
                    "system": system_prompt,
                    "messages": [{ "role": "user", "content": prompt }]
                })
                .to_string(),
            ),
            AiBackend::Unconfigured => {
                on_update(label, i18n::tr("ai.setup_help"), true);
                return;
            }
        };

        let curl_cfg = build_curl_config(&url, &headers, &body);
        let mut cmd = Command::new("curl");
        cmd.args([
            "-sSNg",
            "--proto",
            "=http,https",
            "--max-time",
            "30",
            "--max-filesize",
            "2097152",
            "-K",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

        let Ok(mut child) = cmd.spawn() else {
            on_update(label, i18n::tr("ai.curl_error"), true);
            return;
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(curl_cfg.as_bytes());
            // Drop stdin immediately so curl receives EOF on `-K -` and starts the request.
        }
        let Some(stdout) = child.stdout.take() else {
            reap_child_async(child, true);
            return;
        };

        if let Ok(mut slot) = active_child.lock() {
            if generation.load(Ordering::Acquire) != expected_gen {
                drop(slot);
                reap_child_async(child, true);
                return;
            }
            if let Some((_, prev)) = slot.replace((expected_gen, child)) {
                reap_child_async(prev, true);
            }
        } else {
            reap_child_async(child, true);
            return;
        }

        let mut reader = BufReader::new(stdout.take(MAX_AI_STREAM_BYTES));
        let mut line = String::new();
        let mut accumulated = String::new();
        let mut raw_error_buf = String::new();
        loop {
            if generation.load(Ordering::Acquire) != expected_gen {
                finish_generation_child(&active_child, expected_gen, true);
                return;
            }
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if let Some(mut delta) = parse_stream_line(&line) {
                        if accumulated.len() < MAX_AI_RESPONSE_BYTES {
                            let remaining = MAX_AI_RESPONSE_BYTES - accumulated.len();
                            truncate_utf8(&mut delta, remaining);
                            accumulated.push_str(&delta);
                            on_update(label.clone(), accumulated.clone(), false);
                            if accumulated.len() >= MAX_AI_RESPONSE_BYTES {
                                finish_generation_child(&active_child, expected_gen, true);
                                break;
                            }
                        } else {
                            finish_generation_child(&active_child, expected_gen, true);
                            break;
                        }
                    } else if accumulated.is_empty() && raw_error_buf.len() < 4096 {
                        let remaining = 4096 - raw_error_buf.len();
                        let mut chunk = line.clone();
                        truncate_utf8(&mut chunk, remaining);
                        raw_error_buf.push_str(&chunk);
                    }
                }
            }
        }
        finish_generation_child(&active_child, expected_gen, false);
        if generation.load(Ordering::Acquire) == expected_gen {
            if accumulated.trim().is_empty() {
                accumulated = extract_api_error_message(&raw_error_buf)
                    .unwrap_or_else(|| i18n::tr("ai.no_response"));
            }
            on_update(label, accumulated, true);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ollama_openai_gemini_and_anthropic_stream_chunks() {
        assert_eq!(
            parse_stream_line(r#"{"response":"Olá ","done":false}"#).as_deref(),
            Some("Olá ")
        );
        assert_eq!(
            parse_stream_line(r#"data: {"choices":[{"delta":{"content":"mundo"}}]}"#).as_deref(),
            Some("mundo")
        );
        assert_eq!(
            parse_stream_line(
                r#"data: {"candidates":[{"content":{"parts":[{"text":"hidden thought","thought":true},{"text":"gemini"}]}}]}"#
            )
            .as_deref(),
            Some("gemini")
        );
        assert_eq!(
            parse_stream_line(
                r#"data: {"candidates":[{"content":{"parts":[{"text":"only thought","thought":true}]}}]}"#
            ),
            None
        );
        assert_eq!(
            parse_stream_line(r#"data: {"delta":{"text":"claude"}}"#).as_deref(),
            Some("claude")
        );
        assert_eq!(parse_stream_line("data: [DONE]"), None);

        // API error extraction from SSE data lines and JSON arrays.
        assert_eq!(
            extract_api_error_message(r#"[{"error":{"message":"Quota exceeded"}}]"#).as_deref(),
            Some("Quota exceeded")
        );
        assert_eq!(
            extract_api_error_message("event: error\ndata: {\"error\":{\"message\":\"Bad key\"}}")
                .as_deref(),
            Some("Bad key")
        );

        // OPENAI_BASE_URL TLS enforcement & OLLAMA_HOST normalization.
        assert_eq!(
            normalize_openai_base_url("api.deepseek.com/v1").as_deref(),
            Some("https://api.deepseek.com/v1")
        );
        assert_eq!(normalize_openai_base_url("http://remote.example.com/v1"), None);
        assert_eq!(
            normalize_openai_base_url("http://127.0.0.1:8080/v1").as_deref(),
            Some("http://127.0.0.1:8080/v1")
        );
        assert_eq!(
            normalize_ollama_host("0.0.0.0").as_deref(),
            Some("http://127.0.0.1:11434")
        );
        assert_eq!(
            normalize_ollama_host(":11434").as_deref(),
            Some("http://127.0.0.1:11434")
        );
        assert_eq!(
            normalize_ollama_host("0.0.0.0:11435").as_deref(),
            Some("http://127.0.0.1:11435")
        );
    }

    #[test]
    fn extracts_first_fenced_code_block() {
        let md = "Use este comando:\n```bash\ntar --zstd -xvf arquivo.tar.zst\n```\nPronto.";
        assert_eq!(
            extract_first_code_block(md).as_deref(),
            Some("tar --zstd -xvf arquivo.tar.zst")
        );
        // Invalid custom OPENAI_BASE_URL must fail closed (never fall back to api.openai.com).
        assert_eq!(resolve_openai_base_url(None).as_deref(), Some("https://api.openai.com/v1"));
        assert_eq!(resolve_openai_base_url(Some("http://corp-llm.internal/v1")), None);
        assert_eq!(
            resolve_openai_base_url(Some("http://127.0.0.1:8080/v1")).as_deref(),
            Some("http://127.0.0.1:8080/v1")
        );
        assert_eq!(
            normalize_ollama_host("HTTP://[::]:11434").as_deref(),
            Some("http://127.0.0.1:11434")
        );
        assert_eq!(
            normalize_ollama_host("[::]").as_deref(),
            Some("http://127.0.0.1:11434")
        );
    }

    #[test]
    fn curl_stdin_config_delivers_headers_and_body_without_argv_secrets() {
        use std::io::Read;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse");
        let headers = vec![
            "Content-Type: application/json".to_string(),
            "x-goog-api-key: test-secret-key-123".to_string(),
        ];
        let body = serde_json::json!({"prompt": "quote \"and\" \\ slash"}).to_string();
        let cfg = build_curl_config(&url, &headers, &body);
        assert!(cfg.contains("x-goog-api-key: test-secret-key-123"));
        assert!(!url.contains("test-secret-key-123"));

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut req = vec![0u8; 4096];
            let n = stream.read(&mut req).unwrap_or(0);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            String::from_utf8_lossy(&req[..n]).into_owned()
        });

        let Ok(mut child) = Command::new("curl")
            .args(["-sSN", "--max-time", "3", "-K", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return;
        };
        child
            .stdin
            .take()
            .unwrap()
            .write_all(cfg.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        let raw_req = server.join().unwrap();
        assert!(raw_req.to_ascii_lowercase().contains("x-goog-api-key: test-secret-key-123"));
        assert!(raw_req.contains(&body));
    }
}
