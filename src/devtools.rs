//! Inline Developer Swiss-Army Knife: Port/Process Killer, Colors, Timestamps, UUIDs, JWT & Base64.

use crate::files::MediaKind;
use crate::fold::fold_text;
use crate::i18n;
use crate::query::{Action, Entry, Kind, Scored};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColorRgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl ColorRgba {
    pub fn hex(self) -> String {
        if self.a == 255 {
            format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
        } else {
            format!("#{:02X}{:02X}{:02X}{:02X}", self.r, self.g, self.b, self.a)
        }
    }

    pub fn rgb_str(self) -> String {
        if self.a == 255 {
            format!("rgb({}, {}, {})", self.r, self.g, self.b)
        } else {
            format!(
                "rgba({}, {}, {}, {:.2})",
                self.r,
                self.g,
                self.b,
                f64::from(self.a) / 255.0
            )
        }
    }

    pub fn hsl_str(self) -> String {
        let r = f64::from(self.r) / 255.0;
        let g = f64::from(self.g) / 255.0;
        let b = f64::from(self.b) / 255.0;
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let l = (max + min) / 2.0;
        let d = max - min;
        let (h, s) = if d.abs() < 1e-9 {
            (0.0, 0.0)
        } else {
            let s = if l > 0.5 {
                d / (2.0 - max - min)
            } else {
                d / (max + min)
            };
            let mut h = if (max - r).abs() < 1e-9 {
                (g - b) / d + if g < b { 6.0 } else { 0.0 }
            } else if (max - g).abs() < 1e-9 {
                (b - r) / d + 2.0
            } else {
                (r - g) / d + 4.0
            };
            h *= 60.0;
            (h, s)
        };
        format!(
            "hsl({}°, {}%, {}%)",
            h.round() as i32,
            (s * 100.0).round() as i32,
            (l * 100.0).round() as i32
        )
    }

    pub fn as_tuple(self) -> (u8, u8, u8, u8) {
        (self.r, self.g, self.b, self.a)
    }
}

pub fn parse_color(raw: &str) -> Option<ColorRgba> {
    let t = raw.trim();
    if let Some(hex) = t.strip_prefix('#') {
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        return match hex.len() {
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                Some(ColorRgba { r, g, b, a: 255 })
            }
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                Some(ColorRgba { r, g, b, a: 255 })
            }
            8 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
                Some(ColorRgba { r, g, b, a })
            }
            _ => None,
        };
    }

    let lower = t.to_ascii_lowercase();
    if let Some(inner) = lower
        .strip_prefix("rgb(")
        .or_else(|| lower.strip_prefix("rgba("))
        .and_then(|s| s.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner.split([',', '/']).map(str::trim).filter(|s| !s.is_empty()).collect();
        if !(3..=4).contains(&parts.len()) {
            return None;
        }
        let r: u8 = parts[0].parse().ok()?;
        let g: u8 = parts[1].parse().ok()?;
        let b: u8 = parts[2].parse().ok()?;
        let a = if let Some(a_str) = parts.get(3) {
            let af: f64 = a_str.parse().ok()?;
            if !(0.0..=1.0).contains(&af) {
                return None;
            }
            (af * 255.0).round() as u8
        } else {
            255
        };
        return Some(ColorRgba { r, g, b, a });
    }

    if let Some(inner) = lower
        .strip_prefix("hsl(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() != 3 {
            return None;
        }
        let h: f64 = parts[0].trim_end_matches("deg").trim_end_matches('°').parse().ok()?;
        let s: f64 = parts[1].trim_end_matches('%').parse::<f64>().ok()? / 100.0;
        let l: f64 = parts[2].trim_end_matches('%').parse::<f64>().ok()? / 100.0;
        if !h.is_finite() || !(0.0..=1.0).contains(&s) || !(0.0..=1.0).contains(&l) {
            return None;
        }
        let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
        let h_mod = ((h % 360.0) + 360.0) % 360.0;
        let x = c * (1.0 - ((h_mod / 60.0) % 2.0 - 1.0).abs());
        let m = l - c / 2.0;
        let (r1, g1, b1) = match h_mod as i32 {
            0..=59 => (c, x, 0.0),
            60..=119 => (x, c, 0.0),
            120..=179 => (0.0, c, x),
            180..=239 => (0.0, x, c),
            240..=299 => (x, 0.0, c),
            _ => (c, 0.0, x),
        };
        return Some(ColorRgba {
            r: ((r1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
            g: ((g1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
            b: ((b1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
            a: 255,
        });
    }
    None
}

pub fn color_to_scored(color: ColorRgba, raw: &str) -> Scored {
    let hex = color.hex();
    let rgb = color.rgb_str();
    let hsl = color.hsl_str();
    let copy_val = if raw.trim().starts_with('#') {
        rgb.clone()
    } else {
        hex.clone()
    };
    Scored {
        entry: Entry {
            title: format!("{hex}  ·  {rgb}"),
            keywords: String::new(),
            detail: i18n::tr_fmt("devtools.color_detail", &[("hsl", &hsl), ("copy", &copy_val)]),
            icon: "applications-graphics-symbolic".to_string(),
            kind: Kind::DevTool,
            action: Action::Copy,
            target: copy_val,
            directory: false,
            last_visit_unix_seconds: None,
            history_browser_id: None,
            media: MediaKind::Other,
            dimensions: None,
            file_size: None,
            plugin_actions: Vec::new(),
            preview_text: Some(format!("HEX: {hex}\nRGB: {rgb}\nHSL: {hsl}")),
            color_rgba: Some(color.as_tuple()),
            pinned: false,
        },
        score: 2050,
    }
}

fn read_random_bytes(buf: &mut [u8]) {
    if let Ok(mut f) = File::open("/dev/urandom") {
        if f.read_exact(buf).is_ok() {
            return;
        }
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut state = (nanos as u64) ^ ((std::process::id() as u64) << 32) ^ 0x9e37_79b9_7f4a_7c15;
    for byte in buf.iter_mut() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        *byte = (state & 0xFF) as u8;
    }
}

pub fn generate_uuid_v4() -> String {
    let mut b = [0u8; 16];
    read_random_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format_uuid(&b)
}

pub fn generate_uuid_v7() -> String {
    let mut b = [0u8; 16];
    read_random_bytes(&mut b);
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    b[0] = ((ms >> 40) & 0xFF) as u8;
    b[1] = ((ms >> 32) & 0xFF) as u8;
    b[2] = ((ms >> 24) & 0xFF) as u8;
    b[3] = ((ms >> 16) & 0xFF) as u8;
    b[4] = ((ms >> 8) & 0xFF) as u8;
    b[5] = (ms & 0xFF) as u8;
    b[6] = (b[6] & 0x0f) | 0x70;
    b[8] = (b[8] & 0x3f) | 0x80;
    format_uuid(&b)
}

fn format_uuid(b: &[u8; 16]) -> String {
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let clean: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    if clean.is_empty() {
        return None;
    }
    let mut vals = Vec::with_capacity(clean.len());
    let mut padding = 0usize;
    for byte in clean.bytes() {
        if byte == b'=' {
            padding += 1;
            if padding > 2 {
                return None;
            }
            continue;
        }
        if padding > 0 {
            return None;
        }
        let v = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        vals.push(v);
    }
    if padding > 0 && (clean.len() & 3) != 0 {
        return None;
    }
    if vals.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(vals.len() * 3 / 4);
    for chunk in vals.chunks(4) {
        out.push((chunk[0] << 2) | (chunk[1] >> 4));
        if chunk.len() > 2 {
            out.push((chunk[1] << 4) | (chunk[2] >> 2));
        }
        if chunk.len() > 3 {
            out.push((chunk[2] << 6) | chunk[3]);
        }
    }
    Some(out)
}

pub fn url_encode(text: &str) -> String {
    const HEX: &[u8] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0F) as usize] as char);
        }
    }
    out
}

pub fn url_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return None;
                }
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
                let val = u8::from_str_radix(hex, 16).ok()?;
                out.push(val);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

pub fn decode_jwt(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    if !trimmed.starts_with("eyJ") {
        return None;
    }
    let parts: Vec<&str> = trimmed.split('.').collect();
    if parts.len() != 3 || parts[0].is_empty() || parts[1].is_empty() {
        return None;
    }
    let header_bytes = base64_decode(parts[0])?;
    let payload_bytes = base64_decode(parts[1])?;
    let header: serde_json::Value = serde_json::from_slice(&header_bytes).ok()?;
    let payload: serde_json::Value = serde_json::from_slice(&payload_bytes).ok()?;
    let header_pretty = serde_json::to_string_pretty(&header).ok()?;
    let payload_pretty = serde_json::to_string_pretty(&payload).ok()?;

    let alg = header
        .get("alg")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");
    let sub = payload
        .get("sub")
        .and_then(|v| v.as_str())
        .or_else(|| payload.get("email").and_then(|v| v.as_str()))
        .unwrap_or("payload");
    let exp_note = payload
        .get("exp")
        .and_then(|v| v.as_i64())
        .and_then(|ts| format_unix_local(ts).map(|s| format!(" · exp {s}")))
        .unwrap_or_default();

    let summary = format!("JWT ({alg}) · {sub}{exp_note}");
    let full = format!("// Header\n{header_pretty}\n\n// Payload\n{payload_pretty}");
    Some((summary, full))
}

fn format_unix_local(secs: i64) -> Option<String> {
    let fmt = i18n::tr("time.format");
    glib::DateTime::from_unix_local(secs)
        .ok()?
        .format(&fmt)
        .ok()
        .map(String::from)
}

fn format_unix_utc_iso(secs: i64) -> Option<String> {
    glib::DateTime::from_unix_utc(secs)
        .ok()?
        .format("%Y-%m-%dT%H:%M:%SZ")
        .ok()
        .map(String::from)
}

pub fn decode_unix_timestamp(raw: &str) -> Option<(String, String, String)> {
    let trimmed = raw.trim();
    if trimmed.len() != 10 && trimmed.len() != 13 {
        return None;
    }
    if !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let val: i64 = trimmed.parse().ok()?;
    let secs = if trimmed.len() == 13 { val / 1000 } else { val };
    if !(1_000_000_000..=4_102_444_800).contains(&secs) {
        return None;
    }
    let local = format_unix_local(secs)?;
    let iso = format_unix_utc_iso(secs)?;
    let unit = if trimmed.len() == 13 { "ms" } else { "s" };
    let detail = i18n::tr_fmt("devtools.timestamp_detail", &[("unit", unit), ("iso", &iso)]);
    let preview = i18n::tr_fmt(
        "devtools.timestamp_preview",
        &[("raw", trimmed), ("unit", unit), ("local", &local), ("iso", &iso)],
    );
    Some((local, detail, preview))
}

#[derive(Clone, Debug)]
pub struct ProcInfo {
    pub pid: i32,
    pub starttime: u64,
    pub name: String,
    pub cmdline: String,
    pub rss_mb: f64,
    pub ports: Vec<u16>,
}

fn proc_starttime(pid: i32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = stat.rsplit_once(')')?.1;
    // Field 22 in /proc/<pid>/stat is the 20th field after `(comm)` (0-indexed 19).
    after_comm.split_whitespace().nth(19)?.parse().ok()
}

fn parse_proc_net_tcp_inodes(path: &str) -> HashMap<u64, Vec<u16>> {
    let mut map: HashMap<u64, Vec<u16>> = HashMap::new();
    let Ok(raw) = fs::read_to_string(path) else {
        return map;
    };
    for line in raw.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 10 {
            continue;
        }
        // Only LISTEN (0A) sockets so outbound connections don't pollute listening ports.
        if cols[3] != "0A" {
            continue;
        }
        let Some((_, port_hex)) = cols[1].split_once(':') else {
            continue;
        };
        let Ok(port) = u16::from_str_radix(port_hex, 16) else {
            continue;
        };
        let Ok(inode) = cols[9].parse::<u64>() else {
            continue;
        };
        if inode > 0 && port > 0 {
            let entry = map.entry(inode).or_default();
            if !entry.contains(&port) {
                entry.push(port);
            }
        }
    }
    map
}

fn collect_proc_ports(
    proc_dir: &std::path::Path,
    inode_ports: &HashMap<u64, Vec<u16>>,
) -> Vec<u16> {
    let mut ports = Vec::new();
    if inode_ports.is_empty() {
        return ports;
    }
    if let Ok(fds) = fs::read_dir(proc_dir.join("fd")) {
        let mut seen_ports = HashSet::new();
        for fd in fds.flatten().take(16_384) {
            if let Ok(link) = fs::read_link(fd.path()) {
                if let Some(s) = link.to_str() {
                    if let Some(inode_s) =
                        s.strip_prefix("socket:[").and_then(|r| r.strip_suffix(']'))
                    {
                        if let Ok(inode) = inode_s.parse::<u64>() {
                            if let Some(ps) = inode_ports.get(&inode) {
                                for &p in ps {
                                    if seen_ports.insert(p) {
                                        ports.push(p);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    ports.sort_unstable();
    ports
}

pub fn scan_processes(filter_port: Option<u16>, query: &str, limit: usize) -> Vec<ProcInfo> {
    use std::os::unix::fs::MetadataExt;

    let mut inode_ports = parse_proc_net_tcp_inodes("/proc/net/tcp");
    for (inode, ports) in parse_proc_net_tcp_inodes("/proc/net/tcp6") {
        let entry = inode_ports.entry(inode).or_default();
        for p in ports {
            if !entry.contains(&p) {
                entry.push(p);
            }
        }
    }

    let my_pid = std::process::id() as i32;
    let my_euid = unsafe { libc::geteuid() };
    let page_kb = (unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as f64 / 1024.0).max(4.0);
    let q = fold_text(query.trim());
    let mut out = Vec::new();

    let Ok(entries) = fs::read_dir("/proc") else {
        return out;
    };
    for entry in entries.flatten() {
        let fname = entry.file_name();
        let Some(pid_str) = fname.to_str() else {
            continue;
        };
        if !pid_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = pid_str.parse::<i32>() else {
            continue;
        };
        if pid <= 1 || pid == my_pid {
            continue;
        }
        let proc_dir = entry.path();
        if fs::metadata(&proc_dir).map(|m| m.uid()).ok() != Some(my_euid) {
            continue;
        }
        let Ok(comm) = fs::read_to_string(proc_dir.join("comm")) else {
            continue;
        };
        let name = comm.trim().to_string();
        if name.is_empty() {
            continue;
        }

        let cmdline = fs::read(proc_dir.join("cmdline"))
            .ok()
            .map(|bytes| {
                bytes
                    .split(|&b| b == 0)
                    .filter(|s| !s.is_empty())
                    .map(|s| String::from_utf8_lossy(s).into_owned())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();

        if !q.is_empty() {
            let name_f = fold_text(&name);
            let cmd_f = fold_text(&cmdline);
            if !name_f.contains(&q) && !cmd_f.contains(&q) && !pid_str.contains(&q) {
                continue;
            }
        }

        let ports = if let Some(wanted_port) = filter_port {
            let p = collect_proc_ports(&proc_dir, &inode_ports);
            if !p.contains(&wanted_port) {
                continue;
            }
            p
        } else {
            Vec::new()
        };

        let rss_mb = fs::read_to_string(proc_dir.join("statm"))
            .ok()
            .and_then(|s| s.split_whitespace().nth(1)?.parse::<f64>().ok())
            .map(|pages| (pages * page_kb) / 1024.0)
            .unwrap_or(0.0);
        let starttime = proc_starttime(pid).unwrap_or(0);

        out.push(ProcInfo {
            pid,
            starttime,
            name,
            cmdline,
            rss_mb,
            ports,
        });
    }

    out.sort_by(|a, b| {
        b.rss_mb
            .partial_cmp(&a.rss_mb)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.pid.cmp(&b.pid))
    });
    out.truncate(limit);

    // Populate listening ports only for the top `limit` processes when not filtering by port.
    if filter_port.is_none() && !inode_ports.is_empty() {
        for proc in &mut out {
            let proc_dir = std::path::PathBuf::from(format!("/proc/{}", proc.pid));
            proc.ports = collect_proc_ports(&proc_dir, &inode_ports);
        }
    }
    out
}

fn proc_to_scored(proc: &ProcInfo, port_highlight: Option<u16>, base_score: i32) -> Scored {
    let port_str = if let Some(p) = port_highlight {
        i18n::tr_fmt("devtools.port_single", &[("port", &p.to_string())])
    } else if !proc.ports.is_empty() {
        let list: Vec<String> = proc.ports.iter().take(3).map(|p| format!(":{p}")).collect();
        i18n::tr_fmt("devtools.port_multi", &[("ports", &list.join(", "))])
    } else {
        String::new()
    };
    let cmd_preview = if proc.cmdline.is_empty() {
        proc.name.clone()
    } else {
        proc.cmdline.clone()
    };
    let pid_str = proc.pid.to_string();
    let rss_str = format!("{:.1}", proc.rss_mb);
    let ports_plain = if proc.ports.is_empty() {
        "—".to_string()
    } else {
        proc.ports
            .iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };
    Scored {
        entry: Entry {
            title: i18n::tr_fmt("devtools.proc_title", &[("name", &proc.name), ("pid", &pid_str)]),
            keywords: format!("{} {}", proc.name, proc.pid),
            detail: i18n::tr_fmt(
                "devtools.proc_detail",
                &[("ports", &port_str), ("rss", &rss_str)],
            ),
            icon: "process-stop-symbolic".to_string(),
            kind: Kind::DevTool,
            action: Action::KillProcess,
            target: format!("term:{}:{}", proc.pid, proc.starttime),
            directory: false,
            last_visit_unix_seconds: None,
            history_browser_id: None,
            media: MediaKind::Other,
            dimensions: None,
            file_size: None,
            plugin_actions: Vec::new(),
            preview_text: Some(i18n::tr_fmt(
                "devtools.proc_preview",
                &[
                    ("name", &proc.name),
                    ("pid", &pid_str),
                    ("rss", &rss_str),
                    ("ports", &ports_plain),
                    ("cmd", &cmd_preview),
                ],
            )),
            color_rgba: None,
            pinned: false,
        },
        score: base_score,
    }
}

pub fn kill_process(target: &str) -> bool {
    use std::os::unix::fs::MetadataExt;

    let (sig, rest) = if let Some(p) = target.strip_prefix("kill:") {
        (libc::SIGKILL, p)
    } else if let Some(p) = target.strip_prefix("term:") {
        (libc::SIGTERM, p)
    } else {
        (libc::SIGTERM, target)
    };
    let Some((pid_str, start_str)) = rest.split_once(':') else {
        return false;
    };
    let Ok(pid) = pid_str.trim().parse::<i32>() else {
        return false;
    };
    let Ok(expected_start) = start_str.trim().parse::<u64>() else {
        return false;
    };
    if pid <= 1 || pid == std::process::id() as i32 || expected_start == 0 {
        return false;
    }
    let my_euid = unsafe { libc::geteuid() };

    // Open a pidfd BEFORE verifying UID and starttime so a recycled PID can never receive the signal.
    #[cfg(target_os = "linux")]
    {
        let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0u32) as i32 };
        if pidfd >= 0 {
            let proc_dir = format!("/proc/{pid}");
            let verified = fs::metadata(&proc_dir).map(|m| m.uid()).ok() == Some(my_euid)
                && proc_starttime(pid) == Some(expected_start);
            let sent = if verified {
                unsafe {
                    libc::syscall(
                        libc::SYS_pidfd_send_signal,
                        pidfd,
                        sig,
                        std::ptr::null::<libc::siginfo_t>(),
                        0u32,
                    ) == 0
                }
            } else {
                false
            };
            unsafe {
                libc::close(pidfd);
            }
            return sent;
        }
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOSYS) {
            return false;
        }
    }

    let proc_dir = format!("/proc/{pid}");
    if fs::metadata(&proc_dir).map(|m| m.uid()).ok() != Some(my_euid) {
        return false;
    }
    if proc_starttime(pid) != Some(expected_start) {
        return false;
    }
    unsafe { libc::kill(pid, sig) == 0 }
}

fn dev_copy_entry(title: String, detail: String, target: String, preview: Option<String>, score: i32) -> Scored {
    Scored {
        entry: Entry {
            title,
            keywords: String::new(),
            detail,
            icon: "utilities-terminal-symbolic".to_string(),
            kind: Kind::DevTool,
            action: Action::Copy,
            target,
            directory: false,
            last_visit_unix_seconds: None,
            history_browser_id: None,
            media: MediaKind::Other,
            dimensions: None,
            file_size: None,
            plugin_actions: Vec::new(),
            preview_text: preview,
            color_rgba: None,
            pinned: false,
        },
        score,
    }
}

/// Inline developer tools evaluated in `QueryMode::All`.
pub fn evaluate_inline_devtools(raw: &str) -> Vec<Scored> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();

    if let Some(color) = parse_color(trimmed) {
        out.push(color_to_scored(color, trimmed));
        return out;
    }

    if let Some((local, detail, preview)) = decode_unix_timestamp(trimmed) {
        out.push(dev_copy_entry(local.clone(), detail, local, Some(preview), 2020));
        return out;
    }

    if let Some((summary, full)) = decode_jwt(trimmed) {
        out.push(dev_copy_entry(
            summary,
            i18n::tr("devtools.jwt_detail"),
            full.clone(),
            Some(full),
            2080,
        ));
        return out;
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower == "uuid" || lower == "uuid4" || lower == "uuid7" {
        let v4 = generate_uuid_v4();
        let v7 = generate_uuid_v7();
        let (v4_score, v7_score) = if lower == "uuid7" {
            (2040, 2050)
        } else {
            (2040, 2030)
        };
        if lower == "uuid7" {
            out.push(dev_copy_entry(
                v7.clone(),
                i18n::tr("devtools.uuid7_detail"),
                v7,
                None,
                v7_score,
            ));
            out.push(dev_copy_entry(
                v4.clone(),
                i18n::tr("devtools.uuid4_detail"),
                v4,
                None,
                v4_score,
            ));
        } else {
            out.push(dev_copy_entry(
                v4.clone(),
                i18n::tr("devtools.uuid4_detail"),
                v4,
                None,
                v4_score,
            ));
            out.push(dev_copy_entry(
                v7.clone(),
                i18n::tr("devtools.uuid7_detail"),
                v7,
                None,
                v7_score,
            ));
        }
        return out;
    }

    if lower == "timestamp" || lower == "epoch" || lower == "unixtime" {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let iso = format_unix_utc_iso(now).unwrap_or_default();
        let secs_s = now.to_string();
        let ms_s = (now * 1000).to_string();
        out.push(dev_copy_entry(
            secs_s.clone(),
            i18n::tr_fmt("devtools.timestamp_now_detail", &[("iso", &iso)]),
            secs_s.clone(),
            Some(i18n::tr_fmt(
                "devtools.timestamp_now_preview",
                &[("secs", &secs_s), ("ms", &ms_s), ("iso", &iso)],
            )),
            2020,
        ));
        return out;
    }

    if let Some(rest) = trimmed.strip_prefix("b64 ").or_else(|| trimmed.strip_prefix("base64 ")) {
        if !rest.is_empty() {
            let encoded = base64_encode(rest.as_bytes());
            out.push(dev_copy_entry(
                encoded.clone(),
                i18n::tr("devtools.b64_encode_detail"),
                encoded.clone(),
                Some(i18n::tr_fmt(
                    "devtools.b64_encode_preview",
                    &[("input", rest), ("output", &encoded)],
                )),
                2020,
            ));
            return out;
        }
    }
    if let Some(rest) = trimmed.strip_prefix("b64d ").or_else(|| trimmed.strip_prefix("base64d ")) {
        if let Some(bytes) = base64_decode(rest.trim()) {
            let decoded = String::from_utf8_lossy(&bytes).into_owned();
            out.push(dev_copy_entry(
                decoded.clone(),
                i18n::tr("devtools.b64_decode_detail"),
                decoded.clone(),
                Some(decoded),
                2020,
            ));
            return out;
        }
    }
    if let Some(rest) = trimmed.strip_prefix("urlenc ") {
        let encoded = url_encode(rest);
        out.push(dev_copy_entry(
            encoded.clone(),
            i18n::tr("devtools.url_encode_detail"),
            encoded,
            None,
            2020,
        ));
        return out;
    }
    if let Some(rest) = trimmed.strip_prefix("urldec ") {
        if let Some(decoded) = url_decode(rest) {
            out.push(dev_copy_entry(
                decoded.clone(),
                i18n::tr("devtools.url_decode_detail"),
                decoded,
                None,
                2020,
            ));
            return out;
        }
    }

    for prefix in i18n::triggers("cmd_port") {
        if let Some(port_str) = lower.strip_prefix(&prefix) {
            if let Ok(port) = port_str.trim().parse::<u16>() {
                if port > 0 {
                    let procs = scan_processes(Some(port), "", 12);
                    for (idx, p) in procs.iter().enumerate() {
                        out.push(proc_to_scored(p, Some(port), 2000 - idx as i32));
                    }
                }
            }
            break;
        }
    }

    out
}

/// Command-mode (`>`) process/port killer & dev utilities.
pub fn command_devtools(filter: &str) -> Vec<Scored> {
    let trimmed = filter.trim();
    let lower = fold_text(trimmed);
    let mut out = Vec::new();

    for prefix in i18n::triggers("cmd_port") {
        if let Some(port_str) = lower.strip_prefix(&prefix) {
            if let Ok(port) = port_str.trim().parse::<u16>() {
                if port == 0 {
                    return out;
                }
                let port_s = port.to_string();
                let procs = scan_processes(Some(port), "", 15);
                if procs.is_empty() {
                    out.push(dev_copy_entry(
                        i18n::tr_fmt("devtools.port_free_title", &[("port", &port_s)]),
                        i18n::tr("devtools.port_free_detail"),
                        port_s,
                        None,
                        1900,
                    ));
                } else {
                    for (idx, p) in procs.iter().enumerate() {
                        out.push(proc_to_scored(p, Some(port), 1980 - idx as i32));
                    }
                }
            }
            return out;
        }
    }

    let kill_prefixes = i18n::triggers("cmd_kill");
    for prefix in &kill_prefixes {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let procs = scan_processes(None, rest.trim(), 20);
            for (idx, p) in procs.iter().enumerate() {
                out.push(proc_to_scored(p, None, 1960 - idx as i32));
            }
            return out;
        }
    }
    if kill_prefixes.iter().any(|p| p.trim() == lower) {
        let procs = scan_processes(None, "", 15);
        for (idx, p) in procs.iter().enumerate() {
            out.push(proc_to_scored(p, None, 1900 - idx as i32));
        }
        return out;
    }

    out.extend(evaluate_inline_devtools(trimmed));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_rgb_hsl_colors() {
        let c = parse_color("#ff5733").unwrap();
        assert_eq!((c.r, c.g, c.b, c.a), (255, 87, 51, 255));
        assert_eq!(c.hex(), "#FF5733");
        assert_eq!(c.rgb_str(), "rgb(255, 87, 51)");
        assert!(c.hsl_str().starts_with("hsl("));

        let short = parse_color("#0f8").unwrap();
        assert_eq!((short.r, short.g, short.b), (0, 255, 136));

        let rgb = parse_color("rgb(10, 20, 30)").unwrap();
        assert_eq!(rgb.hex(), "#0A141E");

        let hsl = parse_color("hsl(0, 100%, 50%)").unwrap();
        assert_eq!((hsl.r, hsl.g, hsl.b), (255, 0, 0));

        assert!(parse_color("#projeto").is_none());
        assert!(parse_color("hsl(NaN, 50%, 50%)").is_none());
        assert!(parse_color("hsl(inf, 50%, 50%)").is_none());
    }

    #[test]
    fn generates_valid_uuid_v4_and_v7() {
        let u4 = generate_uuid_v4();
        let u7 = generate_uuid_v7();
        assert_eq!(u4.len(), 36);
        assert_eq!(&u4[14..15], "4");
        assert_eq!(u7.len(), 36);
        assert_eq!(&u7[14..15], "7");
        assert_ne!(u4, generate_uuid_v4());

        let hits = evaluate_inline_devtools("uuid7");
        assert_eq!(hits.len(), 2);
        assert_eq!(&hits[0].entry.title[14..15], "7");
        assert!(hits[0].score > hits[1].score);
    }

    #[test]
    fn decodes_jwt_base64_url_and_unix_timestamps() {
        let b64 = base64_encode(b"hello spotlight");
        assert_eq!(b64, "aGVsbG8gc3BvdGxpZ2h0");
        assert_eq!(base64_decode(&b64).unwrap(), b"hello spotlight");
        assert_eq!(base64_decode("AB=C"), None);
        assert_eq!(base64_decode("A==="), None);

        let header = base64_encode(br#"{"alg":"HS256","typ":"JWT"}"#)
            .replace('+', "-")
            .replace('/', "_")
            .trim_end_matches('=')
            .to_string();
        let payload = base64_encode(br#"{"sub":"alice","role":"admin"}"#)
            .replace('+', "-")
            .replace('/', "_")
            .trim_end_matches('=')
            .to_string();
        let token = format!("{header}.{payload}.sig123");
        let (summary, full) = decode_jwt(&token).unwrap();
        assert!(summary.contains("HS256"));
        assert!(summary.contains("alice"));
        assert!(full.contains("\"role\": \"admin\""));

        let (local, detail, _) = decode_unix_timestamp("1766790000").unwrap();
        assert!(!local.is_empty());
        assert!(detail.contains("2025-12-26"));

        assert_eq!(url_decode(&url_encode("a b/c?d=1")).unwrap(), "a b/c?d=1");
        assert_eq!(url_decode("trailing%"), None);
        assert!(command_devtools("port 0").is_empty());
        assert!(!kill_process("term:999999"));
        assert!(!kill_process("term:999999:0"));
    }
}
