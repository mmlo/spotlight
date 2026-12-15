//! Explicitly authorized history from a browser profile via Chrome Native
//! Messaging. The launcher only sends a validated hostname to a local Unix
//! socket, and only while searching history.
use crate::history::{bridge_browser, domain_query, matches_domain, web_url, HistoryEntry};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::env;
use std::fs::{self, DirBuilder};
use std::io::{self, Read, Write};
use std::os::unix::fs::{symlink, DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const HOST: &str = "com.mmlo.spotlight_history";
const HELPER: &str = "spotlight-history-host-";
const MAX_REQUEST: usize = 1024;
const MAX_RESPONSE: usize = 1024 * 1024;
const MAX_RESULT: usize = 201;
const TIMEOUT: Duration = Duration::from_millis(1700);

pub(crate) fn browser_path(browser: &str) -> Option<&'static str> {
    Some(match browser {
        "google-chrome" => "google-chrome",
        "google-chrome-for-testing" => "google-chrome-for-testing",
        "google-chrome-beta" => "google-chrome-beta",
        "google-chrome-unstable" => "google-chrome-unstable",
        "chromium" => "chromium",
        "BraveSoftware/Brave-Browser" => "BraveSoftware/Brave-Browser",
        "microsoft-edge" => "microsoft-edge",
        "vivaldi" => "vivaldi",
        "opera" => "opera",
        _ => return None,
    })
}

fn short_name(browser: &str) -> &str {
    if browser == "BraveSoftware/Brave-Browser" {
        "brave"
    } else {
        browser
    }
}

fn long_name(browser: &str) -> &str {
    if browser == "brave" {
        "BraveSoftware/Brave-Browser"
    } else {
        browser
    }
}

fn extension_id(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|byte| (b'a'..=b'p').contains(&byte))
}

fn err(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn absolute_var(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

// The XDG runtime directory must be owned by this user and accessible only to
// this user. Decline insecure runtimes rather than looking in a shared tmp dir.
fn private_dir(path: &Path) -> io::Result<()> {
    let m = fs::symlink_metadata(path)?;
    // SAFETY: geteuid has no arguments and no memory preconditions.
    if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
        return Err(err("Insecure Spotlight history runtime directory"));
    }
    Ok(())
}

fn runtime(create: bool) -> io::Result<PathBuf> {
    let base = absolute_var("XDG_RUNTIME_DIR").ok_or_else(|| err("No XDG runtime directory"))?;
    private_dir(&base)?;
    let path = base.join("spot-hist");
    if create {
        if let Err(e) = DirBuilder::new().mode(0o700).create(&path) {
            if e.kind() != io::ErrorKind::AlreadyExists {
                return Err(e);
            }
        }
    }
    private_dir(&path)?;
    Ok(path)
}

fn read_frame(input: &mut impl Read, max: usize) -> io::Result<Value> {
    let mut length = [0; 4];
    input.read_exact(&mut length)?;
    let length = u32::from_ne_bytes(length) as usize;
    if !(1..=max).contains(&length) {
        return Err(err("Invalid message length"));
    }
    let mut payload = vec![0; length];
    input.read_exact(&mut payload)?;
    serde_json::from_slice(&payload).map_err(|_| err("Invalid history protocol message"))
}

fn write_frame(output: &mut impl Write, value: &Value, max: usize) -> io::Result<()> {
    let payload =
        serde_json::to_vec(value).map_err(|_| err("Invalid history protocol response"))?;
    if !(1..=max).contains(&payload.len()) {
        return Err(err("Invalid response size"));
    }
    output.write_all(&(payload.len() as u32).to_ne_bytes())?;
    output.write_all(&payload)?;
    output.flush()
}

fn kind(message: &Value, name: &str) -> bool {
    message["v"].as_u64() == Some(1) && message["type"].as_str() == Some(name)
}

fn valid_host(host: &str) -> bool {
    host.len() <= 253 && domain_query(host).as_deref() == Some(host)
}

struct Unlink(PathBuf);
impl Drop for Unlink {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// The browser invokes the symlink we registered for its family. A profile
/// appears only while its extension is enabled and has sent its ready frame.
fn serve(browser: &str) -> io::Result<()> {
    let (send, receive) = mpsc::sync_channel(2);
    std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        while let Ok(message) = read_frame(&mut input, MAX_RESPONSE) {
            if send.send(message).is_err() {
                break;
            }
        }
    });
    let ready = receive
        .recv_timeout(Duration::from_secs(3))
        .map_err(|_| err("Extension did not initialize"))?;
    if !kind(&ready, "ready") {
        return Err(err("Invalid initialization frame"));
    }

    let dir = runtime(true)?;
    let prefix = format!("{}-", short_name(browser));
    let path = dir.join(format!("{prefix}{}.sock", std::process::id()));
    // Match only this family's own abandoned sockets. A live (or reused) PID
    // is left alone; the launcher checks the socket itself before sending data.
    for entry in fs::read_dir(&dir)?.filter_map(Result::ok) {
        if let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|text| socket_pid(text, &prefix))
        {
            if entry.file_type().is_ok_and(|kind| kind.is_socket())
                && !Path::new("/proc").join(pid.to_string()).exists()
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_socket()) {
        // This process uniquely owns its PID, so its name cannot be live yet.
        fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(&path)?;
    let _remove = Unlink(path);
    listener.set_nonblocking(true)?;
    let mut output = io::stdout().lock();
    let mut sequence = 0;
    loop {
        match receive.try_recv() {
            Ok(_) => return Err(err("Unsolicited native message")),
            Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        let (mut socket, _) = match listener.accept() {
            Ok(socket) => socket,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(40));
                continue;
            }
            Err(e) => return Err(e),
        };
        socket.set_read_timeout(Some(Duration::from_millis(250)))?;
        socket.set_write_timeout(Some(Duration::from_millis(250)))?;
        let Ok(request) = read_frame(&mut socket, MAX_REQUEST) else {
            continue;
        };
        let Some(host) = request["host"].as_str().filter(|host| valid_host(host)) else {
            continue;
        };
        let Some(limit) = request["limit"]
            .as_u64()
            .filter(|limit| (1..=MAX_RESULT as u64).contains(limit))
        else {
            continue;
        };
        if !kind(&request, "search") {
            continue;
        }
        sequence = (sequence % 1_000_000) + 1;
        write_frame(
            &mut output,
            &json!({"v":1,"type":"search","id":sequence,"host":host,"limit":limit}),
            MAX_REQUEST,
        )?;
        // If Chrome disconnected, or the result timed out, end this port so a
        // delayed result can never be mistaken for the next request.
        let response = receive
            .recv_timeout(TIMEOUT)
            .map_err(|_| err("Extension did not answer"))?;
        if response["id"].as_u64() != Some(sequence)
            || !(kind(&response, "results") || kind(&response, "error"))
        {
            return Err(err("Unexpected extension response"));
        }
        let _ = write_frame(&mut socket, &response, MAX_RESPONSE);
    }
}

fn socket_pid(name: &str, prefix: &str) -> Option<u32> {
    name.strip_prefix(prefix)?
        .strip_suffix(".sock")?
        .parse::<u32>()
        .ok()
        .filter(|p| *p > 0)
}

pub enum BridgeResult {
    NotChromium,
    SandboxUnsupported,
    Disconnected,
    MultipleProfiles,
    Unavailable,
    Page {
        entries: Vec<HistoryEntry>,
        limited: bool,
    },
}

fn decode_page(value: &Value, host: &str, offset: usize, limit: usize) -> BridgeResult {
    let Some(items) = value["items"]
        .as_array()
        .filter(|items| items.len() <= MAX_RESULT)
    else {
        return BridgeResult::Unavailable;
    };
    if !kind(value, "results") || value["truncated"].as_bool().is_none() {
        return BridgeResult::Unavailable;
    }
    let mut entries: Vec<_> = items
        .iter()
        .filter_map(|item| {
            let url = web_url(item["url"].as_str()?)?;
            if !matches_domain(&url, host) {
                return None;
            }
            let last_visit_unix_seconds = item["last_visit_unix_seconds"]
                .as_i64()
                .filter(|time| (0..=253_402_300_799).contains(time));
            let title = item["title"]
                .as_str()
                .unwrap_or("")
                .chars()
                .filter(|c| !c.is_control())
                .take(256)
                .collect();
            Some(HistoryEntry {
                url: url.into(),
                title,
                last_visit_unix_seconds,
            })
        })
        .collect();
    // Stable sort preserves the extension's millisecond ordering within the
    // same second (the panel only displays second-resolution timestamps).
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.last_visit_unix_seconds));
    let mut seen = HashSet::new();
    entries.retain(|entry| seen.insert(entry.url.clone()));
    let limited = value["truncated"].as_bool().unwrap_or(false)
        && entries.len() <= offset.saturating_add(limit.saturating_sub(1));
    BridgeResult::Page {
        entries: entries.into_iter().skip(offset).take(limit).collect(),
        limited,
    }
}

/// No fallback to other opted-in profiles: if two profiles of this browser are
/// connected, refuse the search and ask the user to keep the intended one only.
pub fn search(
    default_id: &str,
    host: &str,
    offset: usize,
    limit: usize,
    cancelled: impl Fn() -> bool,
) -> BridgeResult {
    if !crate::history::is_chromium(default_id) {
        return BridgeResult::NotChromium;
    }
    let Some(browser) = bridge_browser(default_id) else {
        return BridgeResult::SandboxUnsupported;
    };
    if !valid_host(host) || limit == 0 || cancelled() {
        return BridgeResult::Unavailable;
    }
    let Ok(dir) = runtime(false).and_then(fs::read_dir) else {
        return BridgeResult::Disconnected;
    };
    let prefix = format!("{}-", short_name(browser));
    let mut active = None;
    for entry in dir.filter_map(Result::ok).take(512) {
        if cancelled() {
            return BridgeResult::Unavailable;
        }
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|name| socket_pid(name, &prefix).is_some())
            || !entry.file_type().is_ok_and(|kind| kind.is_socket())
        {
            continue;
        }
        if let Ok(socket) = UnixStream::connect(entry.path()) {
            if active.is_some() {
                return BridgeResult::MultipleProfiles;
            }
            active = Some(socket);
        }
    }
    let Some(mut socket) = active else {
        return BridgeResult::Disconnected;
    };
    if offset >= MAX_RESULT {
        return BridgeResult::Page {
            entries: vec![],
            limited: true,
        };
    }
    let request = json!({"v":1,"type":"search","host":host,"limit":offset.saturating_add(limit).min(MAX_RESULT)});
    if cancelled()
        || socket
            .set_write_timeout(Some(Duration::from_millis(250)))
            .is_err()
        || write_frame(&mut socket, &request, MAX_REQUEST).is_err()
    {
        return BridgeResult::Unavailable;
    }

    // read_exact may need multiple small reads. Cap the complete frame to a
    // deadline and stop consuming as soon as the panel's generation changes.
    let deadline = Instant::now() + TIMEOUT;
    let mut input = Cancellable {
        socket,
        deadline,
        cancelled,
    };
    match read_frame(&mut input, MAX_RESPONSE) {
        Ok(response) => decode_page(&response, host, offset, limit),
        Err(_) => BridgeResult::Unavailable,
    }
}

struct Cancellable<F> {
    socket: UnixStream,
    deadline: Instant,
    cancelled: F,
}
impl<F: Fn() -> bool> Read for Cancellable<F> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        loop {
            let left = self.deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || (self.cancelled)() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.socket
                .set_read_timeout(Some(left.min(Duration::from_millis(60))))?;
            match self.socket.read(output) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    continue
                }
                other => return other,
            }
        }
    }
}

fn browser_config(browser: &str) -> io::Result<PathBuf> {
    let family = browser_path(browser).ok_or_else(|| err("Navegador não reconhecido."))?;
    let home = absolute_var("HOME").ok_or_else(|| err("HOME indisponível."))?;
    let config = if family.starts_with("google-chrome") || family == "chromium" {
        absolute_var("CHROME_CONFIG_HOME").or_else(|| absolute_var("XDG_CONFIG_HOME"))
    } else {
        absolute_var("XDG_CONFIG_HOME")
    };
    Ok(config.unwrap_or_else(|| home.join(".config")).join(family))
}

fn register(browser: &str, id: &str) -> io::Result<()> {
    if !extension_id(id) {
        return Err(err(
            "ID inválido: copie as 32 letras de chrome://extensions.",
        ));
    }
    let dir = browser_config(browser)?.join("NativeMessagingHosts");
    let binary = env::current_exe()?;
    let helper = dir.join(format!("{HELPER}{}", short_name(browser)));
    let manifest = dir.join(format!("{HOST}.json"));
    fs::create_dir_all(&dir)?;
    if let Ok(old) = fs::symlink_metadata(&helper) {
        if !old.file_type().is_symlink() || fs::read_link(&helper)? != binary {
            return Err(err(
                "Já existe outro helper. Remova o registro anterior antes de reinstalar.",
            ));
        }
    } else {
        symlink(&binary, &helper)?;
    }
    let origin = format!("chrome-extension://{id}/");
    let payload = json!({
        "name": HOST, "description": "Spotlight History (Linux)",
        "path": helper, "type": "stdio", "allowed_origins": [origin]
    });
    let tmp = dir.join(format!(".{HOST}-{}.tmp", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    let _remove = Unlink(tmp.clone());
    serde_json::to_writer_pretty(&mut file, &payload).map_err(io::Error::other)?;
    file.write_all(b"\n")?;
    fs::rename(&tmp, &manifest)?;
    println!(
        "Ponte registrada para {}. Agora conecte apenas o perfil desejado pela extensão.",
        short_name(browser)
    );
    Ok(())
}

/// Handle CLI modes before GTK opens a display. The native mode must write
/// only binary-framed JSON to stdout; diagnostics go to stderr.
pub fn run_cli() -> Option<i32> {
    let args: Vec<_> = env::args().collect();
    let name = Path::new(args.first()?).file_name()?.to_str()?;
    let result = if let Some(alias) = name.strip_prefix(HELPER) {
        let browser = long_name(alias);
        let origin_ok = args
            .get(1)
            .and_then(|arg| arg.strip_prefix("chrome-extension://"))
            .and_then(|origin| origin.strip_suffix('/'))
            .is_some_and(extension_id);
        if browser_path(browser).is_none() || !origin_ok {
            Err(err("Invalid native messaging invocation"))
        } else {
            serve(browser)
        }
    } else if args
        .get(1)
        .is_some_and(|a| a == "--register-history-extension")
    {
        match args.as_slice() {
            [_, _, browser, id] => register(long_name(browser), id),
            _ => Err(err("Uso: spotlight --register-history-extension <google-chrome|chromium|brave|microsoft-edge|vivaldi|opera> <id-da-extensao>")),
        }
    } else {
        return None;
    };
    if let Err(e) = result {
        eprintln!("Spotlight: {e}");
        Some(1)
    } else {
        Some(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_bounds_and_browser_registration() {
        let value = json!({"v":1,"type":"ready"});
        let mut bytes = vec![];
        write_frame(&mut bytes, &value, 100).unwrap();
        assert_eq!(read_frame(&mut bytes.as_slice(), 100).unwrap(), value);
        assert!(read_frame(&mut bytes.as_slice(), 1).is_err());
        assert_eq!(
            bridge_browser("brave-browser.desktop"),
            Some("BraveSoftware/Brave-Browser")
        );
        assert_eq!(bridge_browser("org.chromium.Chromium.desktop"), None);
        assert_eq!(bridge_browser("firefox.desktop"), None);
        assert!(extension_id("abcdefghijklmnopabcdefghijklmnop"));
        assert!(!extension_id("abcdefghijklmnopabcdefghijklmnox"));
    }

    #[test]
    fn defensive_recheck_of_extension_results() {
        let message = json!({"v":1,"type":"results","truncated":false,"items":[
            {"url":"https://x.com/old","title":"Old","last_visit_unix_seconds":5},
            {"url":"https://notx.com/?q=x.com","title":"False positive","last_visit_unix_seconds":90},
            {"url":"https://x.com/old","title":"Duplicate","last_visit_unix_seconds":4},
            {"url":"https://a.x.com/new","title":"N\u{0007}ew","last_visit_unix_seconds":10}
        ]});
        let BridgeResult::Page { entries, limited } = decode_page(&message, "x.com", 0, 8) else {
            panic!()
        };
        assert!(!limited);
        assert_eq!(
            entries.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(),
            vec!["New", "Old"]
        );
        assert_eq!(entries[0].last_visit_unix_seconds, Some(10));
    }
}
