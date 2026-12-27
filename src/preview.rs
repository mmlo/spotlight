//! Universal asynchronous side preview pane:
//! Images, animated GIFs, silent-looping videos, PDF 1st page, code/Markdown/text snippets,
//! folder listings, color swatches, clipboard items, JWT payloads, script output, and Quick AI.

use crate::files::{format_bytes, MediaKind};
use crate::i18n;
use gdk_pixbuf::{Colorspace, Pixbuf, PixbufAnimation};
use gio::prelude::*;
use gtk::prelude::*;
use std::fs;
use std::io::{BufReader, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

pub const PREVIEW_WIDTH: i32 = 280;
pub const PREVIEW_HEIGHT: i32 = 210;
const MAX_TEXT_PREVIEW_BYTES: usize = 8 * 1024;
const MAX_TEXT_PREVIEW_LINES: usize = 45;

pub struct MediaPreviewReq<'a> {
    pub path: &'a str,
    pub media: MediaKind,
    pub dimensions: Option<(u32, u32)>,
    pub file_size: Option<u64>,
}

pub struct VideoFrame {
    pub generation: u64,
    pub width: i32,
    pub height: i32,
    pub rgb: Vec<u8>,
}

struct AsyncResult {
    generation: u64,
    payload: AsyncPreviewPayload,
}

enum AsyncPreviewPayload {
    Text { meta: Option<String>, body: String },
    PngBytes { meta: Option<String>, png: Vec<u8> },
}

pub struct PreviewController {
    generation: Arc<AtomicU64>,
    active_key: Option<String>,
    active_stop: Option<Arc<AtomicBool>>,
    active_child: Arc<Mutex<Option<(u64, Child)>>>,
    cancellable: Option<gio::Cancellable>,
    latest_frame: Arc<Mutex<Option<VideoFrame>>>,
    frame_pending: Arc<AtomicBool>,
    #[allow(deprecated)]
    frame_notify: glib::Sender<()>,
    #[allow(deprecated)]
    async_tx: glib::Sender<AsyncResult>,
    stack: gtk::Stack,
    text_label: gtk::Label,
}

fn kill_reap_async(mut child: Child) {
    let _ = child.kill();
    let _ = std::thread::Builder::new()
        .name("spot-reap".to_string())
        .spawn(move || {
            let _ = child.wait();
        });
}

impl PreviewController {
    #[allow(deprecated)]
    pub fn new(
        stack: gtk::Stack,
        image_widget: gtk::Image,
        text_label: gtk::Label,
        status_label: gtk::Label,
    ) -> Self {
        let generation = Arc::new(AtomicU64::new(0));
        let latest_frame: Arc<Mutex<Option<VideoFrame>>> = Arc::new(Mutex::new(None));
        let frame_pending = Arc::new(AtomicBool::new(false));
        let (tx, rx) = glib::MainContext::channel::<()>(glib::Priority::DEFAULT);
        let (async_tx, async_rx) = glib::MainContext::channel::<AsyncResult>(glib::Priority::DEFAULT);

        let gen_rx = generation.clone();
        let latest_rx = latest_frame.clone();
        let pending_rx = frame_pending.clone();
        let img_video = image_widget.clone();
        let meta_video = status_label.clone();
        rx.attach(None, move |_| {
            pending_rx.store(false, Ordering::Release);
            let frame = latest_rx.lock().ok().and_then(|mut slot| slot.take());
            if let Some(frame) = frame {
                if frame.generation == gen_rx.load(Ordering::Acquire)
                    && frame.width > 0
                    && frame.height > 0
                {
                    let rowstride = frame.width * 3;
                    let bytes = glib::Bytes::from_owned(frame.rgb);
                    let pixbuf = Pixbuf::from_bytes(
                        &bytes,
                        Colorspace::Rgb,
                        false,
                        8,
                        frame.width,
                        frame.height,
                        rowstride,
                    );
                    img_video.set_from_pixbuf(Some(&pixbuf));
                    let loading_hint = i18n::tr("preview.loading_preview");
                    if meta_video.text().as_str().contains(&loading_hint) {
                        meta_video.set_text(&i18n::tr("preview.video_loop"));
                    }
                }
            }
            glib::ControlFlow::Continue
        });

        let gen_async = generation.clone();
        let stack_async = stack.clone();
        let img_async = image_widget;
        let txt_async = text_label.clone();
        let meta_async = status_label;
        async_rx.attach(None, move |msg| {
            if msg.generation != gen_async.load(Ordering::Acquire) {
                return glib::ControlFlow::Continue;
            }
            match msg.payload {
                AsyncPreviewPayload::Text { meta, body } => {
                    txt_async.set_text(&body);
                    stack_async.set_visible_child_name("text");
                    if let Some(m) = meta {
                        meta_async.set_text(&m);
                    }
                }
                AsyncPreviewPayload::PngBytes { meta, png } => {
                    if let Some(pb) = decode_png_scaled(&png, PREVIEW_WIDTH, PREVIEW_HEIGHT) {
                        img_async.set_from_pixbuf(Some(&pb));
                        stack_async.set_visible_child_name("image");
                    }
                    if let Some(m) = meta {
                        meta_async.set_text(&m);
                    }
                }
            }
            glib::ControlFlow::Continue
        });

        Self {
            generation,
            active_key: None,
            active_stop: None,
            active_child: Arc::new(Mutex::new(None)),
            cancellable: None,
            latest_frame,
            frame_pending,
            frame_notify: tx,
            async_tx,
            stack,
            text_label,
        }
    }

    pub fn stop(&mut self) {
        self.active_key = None;
        self.generation.fetch_add(1, Ordering::AcqRel);
        if let Some(stop) = self.active_stop.take() {
            stop.store(true, Ordering::Release);
        }
        if let Some(cancellable) = self.cancellable.take() {
            cancellable.cancel();
        }
        if let Ok(mut guard) = self.active_child.lock() {
            if let Some((_, child)) = guard.take() {
                kill_reap_async(child);
            }
        }
        if let Ok(mut slot) = self.latest_frame.lock() {
            *slot = None;
        }
        self.frame_pending.store(false, Ordering::Release);
    }

    pub fn show_color(
        &mut self,
        rgba: (u8, u8, u8, u8),
        title: &str,
        meta: &str,
        image_widget: &gtk::Image,
        title_label: &gtk::Label,
        meta_label: &gtk::Label,
    ) {
        let key = format!("color:{:?}:{title}", rgba);
        if self.active_key.as_deref() == Some(&key) {
            return;
        }
        self.stop();
        self.active_key = Some(key);
        let pb = build_color_swatch_pixbuf(rgba, PREVIEW_WIDTH, 180);
        image_widget.set_from_pixbuf(Some(&pb));
        self.stack.set_visible_child_name("image");
        title_label.set_text(title);
        meta_label.set_text(meta);
    }

    pub fn show_text(
        &mut self,
        key: &str,
        title: &str,
        meta: &str,
        body: &str,
        title_label: &gtk::Label,
        meta_label: &gtk::Label,
    ) {
        if self.active_key.as_deref() == Some(key) {
            return;
        }
        self.stop();
        self.active_key = Some(key.to_string());
        self.text_label.set_text(body);
        self.stack.set_visible_child_name("text");
        title_label.set_text(title);
        meta_label.set_text(meta);
    }

    pub fn update_streaming_text(
        &mut self,
        title: &str,
        meta: &str,
        body: &str,
        title_label: &gtk::Label,
        meta_label: &gtk::Label,
    ) {
        if self.active_key.as_deref() != Some("ai:stream") {
            self.stop();
        }
        self.active_key = Some("ai:stream".to_string());
        self.text_label.set_text(body);
        self.stack.set_visible_child_name("text");
        title_label.set_text(title);
        meta_label.set_text(meta);
    }

    pub fn show_text_file(
        &mut self,
        path: &str,
        file_size: Option<u64>,
        title_label: &gtk::Label,
        meta_label: &gtk::Label,
    ) {
        let key = format!("doc:{path}");
        if self.active_key.as_deref() == Some(&key) {
            return;
        }
        self.stop();
        self.active_key = Some(key);
        let gen = self.generation.load(Ordering::Acquire);
        let file_path = Path::new(path);
        let name = file_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string());
        title_label.set_text(&name);
        let size_str = file_size
            .or_else(|| fs::metadata(file_path).ok().map(|m| m.len()))
            .map(format_bytes)
            .unwrap_or_default();
        meta_label.set_text(&i18n::tr_fmt("preview.loading_text", &[("size", &size_str)]));
        self.text_label.set_text(&i18n::tr("preview.loading"));
        self.stack.set_visible_child_name("text");

        let tx = self.async_tx.clone();
        let gen_ref = self.generation.clone();
        let path_owned = path.to_string();
        std::thread::spawn(move || {
            if gen_ref.load(Ordering::Acquire) != gen {
                return;
            }
            let body = read_numbered_text_preview(Path::new(&path_owned))
                .unwrap_or_else(|| i18n::tr("preview.text_unavailable"));
            let meta = if size_str.is_empty() {
                i18n::tr("preview.document")
            } else {
                i18n::tr_fmt("preview.document_sized", &[("size", &size_str)])
            };
            let _ = tx.send(AsyncResult {
                generation: gen,
                payload: AsyncPreviewPayload::Text {
                    meta: Some(meta),
                    body,
                },
            });
        });
    }

    pub fn show_directory(
        &mut self,
        path: &str,
        title_label: &gtk::Label,
        meta_label: &gtk::Label,
    ) {
        let key = format!("dir:{path}");
        if self.active_key.as_deref() == Some(&key) {
            return;
        }
        self.stop();
        self.active_key = Some(key);
        let gen = self.generation.load(Ordering::Acquire);
        let dir_path = Path::new(path);
        let name = dir_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string());
        title_label.set_text(&name);
        meta_label.set_text(&i18n::tr("preview.folder_loading_meta"));
        self.text_label.set_text(&i18n::tr("preview.folder_loading"));
        self.stack.set_visible_child_name("text");

        let tx = self.async_tx.clone();
        let gen_ref = self.generation.clone();
        let path_owned = path.to_string();
        std::thread::spawn(move || {
            if gen_ref.load(Ordering::Acquire) != gen {
                return;
            }
            let (meta, body) = read_directory_preview(Path::new(&path_owned));
            let _ = tx.send(AsyncResult {
                generation: gen,
                payload: AsyncPreviewPayload::Text {
                    meta: Some(meta),
                    body,
                },
            });
        });
    }

    pub fn show_pdf(
        &mut self,
        path: &str,
        file_size: Option<u64>,
        image_widget: &gtk::Image,
        title_label: &gtk::Label,
        meta_label: &gtk::Label,
    ) {
        let key = format!("pdf:{path}");
        if self.active_key.as_deref() == Some(&key) {
            return;
        }
        self.stop();
        self.active_key = Some(key);
        let gen = self.generation.load(Ordering::Acquire);
        let file_path = Path::new(path);
        let name = file_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string());
        title_label.set_text(&name);
        let size_str = file_size
            .or_else(|| fs::metadata(file_path).ok().map(|m| m.len()))
            .map(format_bytes)
            .unwrap_or_default();
        meta_label.set_text(&i18n::tr_fmt("preview.pdf_loading", &[("size", &size_str)]));
        image_widget.set_from_icon_name(Some("application-pdf"), gtk::IconSize::Dialog);
        self.stack.set_visible_child_name("image");

        let tx = self.async_tx.clone();
        let gen_ref = self.generation.clone();
        let child_slot = self.active_child.clone();
        let path_owned = path.to_string();
        std::thread::spawn(move || {
            const PDF_TIMEOUT: Duration = Duration::from_secs(4);
            const MAX_PDF_PNG_BYTES: u64 = 8 * 1024 * 1024;
            std::thread::sleep(Duration::from_millis(45));
            if gen_ref.load(Ordering::Acquire) != gen {
                return;
            }
            let spawn_res = Command::new("pdftoppm")
                .args([
                    "-png",
                    "-f",
                    "1",
                    "-l",
                    "1",
                    "-scale-to",
                    &PREVIEW_WIDTH.to_string(),
                    "-singlefile",
                    "--",
                    &path_owned,
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn();

            let mut png_bytes = Vec::new();
            let mut rendered_ok = false;
            if let Ok(mut child) = spawn_res {
                let stdout_pipe = child.stdout.take();
                let mut registered = false;
                if let Ok(mut guard) = child_slot.lock() {
                    if gen_ref.load(Ordering::Acquire) != gen {
                        drop(guard);
                        kill_reap_async(child);
                        return;
                    }
                    if let Some((_, prev)) = guard.replace((gen, child)) {
                        kill_reap_async(prev);
                    }
                    registered = true;
                } else {
                    kill_reap_async(child);
                }

                if registered {
                    let reader = std::thread::spawn(move || {
                        let mut buf = Vec::new();
                        if let Some(mut p) = stdout_pipe {
                            let _ = (&mut p).take(MAX_PDF_PNG_BYTES).read_to_end(&mut buf);
                        }
                        buf
                    });

                    let started = Instant::now();
                    loop {
                        if gen_ref.load(Ordering::Acquire) != gen || started.elapsed() >= PDF_TIMEOUT
                        {
                            if let Ok(mut guard) = child_slot.lock() {
                                if guard.as_ref().is_some_and(|(g, _)| *g == gen) {
                                    if let Some((_, c)) = guard.take() {
                                        kill_reap_async(c);
                                    }
                                }
                            }
                            let _ = reader.join();
                            return;
                        }
                        let done_status = if let Ok(mut guard) = child_slot.lock() {
                            if let Some((g, c)) = guard.as_mut() {
                                if *g != gen {
                                    drop(guard);
                                    let _ = reader.join();
                                    return;
                                }
                                match c.try_wait() {
                                    Ok(Some(st)) => {
                                        guard.take();
                                        Some(st)
                                    }
                                    Ok(None) => None,
                                    Err(_) => {
                                        if let Some((_, c2)) = guard.take() {
                                            kill_reap_async(c2);
                                        }
                                        drop(guard);
                                        let _ = reader.join();
                                        return;
                                    }
                                }
                            } else {
                                drop(guard);
                                let _ = reader.join();
                                return;
                            }
                        } else {
                            let _ = reader.join();
                            return;
                        };
                        if let Some(st) = done_status {
                            png_bytes = reader.join().unwrap_or_default();
                            rendered_ok = st.success() && !png_bytes.is_empty();
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                }
            }
            if gen_ref.load(Ordering::Acquire) != gen {
                return;
            }
            let meta = if size_str.is_empty() {
                i18n::tr("preview.pdf_meta")
            } else {
                i18n::tr_fmt("preview.pdf_meta_sized", &[("size", &size_str)])
            };
            if rendered_ok {
                let _ = tx.send(AsyncResult {
                    generation: gen,
                    payload: AsyncPreviewPayload::PngBytes {
                        meta: Some(meta),
                        png: png_bytes,
                    },
                });
                return;
            }
            let fallback_meta = if size_str.is_empty() {
                "PDF".to_string()
            } else {
                format!("{size_str} · PDF")
            };
            let _ = tx.send(AsyncResult {
                generation: gen,
                payload: AsyncPreviewPayload::Text {
                    meta: Some(fallback_meta),
                    body: i18n::tr_fmt("preview.pdf_fallback", &[("path", &path_owned)]),
                },
            });
        });
    }

    pub fn show_media(
        &mut self,
        req: MediaPreviewReq<'_>,
        image_widget: &gtk::Image,
        title_label: &gtk::Label,
        meta_label: &gtk::Label,
    ) {
        let path = req.path;
        let media = req.media;
        let dimensions = req.dimensions;
        let file_size = req.file_size;
        let key = format!("media:{:?}:{path}", media);
        if self.active_key.as_deref() == Some(&key) {
            return;
        }
        self.stop();
        self.active_key = Some(key);
        self.stack.set_visible_child_name("image");
        let gen = self.generation.load(Ordering::Acquire);
        let file_path = Path::new(path);
        let name = file_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string());
        title_label.set_text(&name);

        let size_str = file_size
            .or_else(|| fs::metadata(file_path).ok().map(|m| m.len()))
            .map(format_bytes)
            .unwrap_or_default();

        match media {
            MediaKind::Image => {
                let mut parts = Vec::new();
                if let Some((w, h)) = dimensions {
                    parts.push(format!("{w}×{h}"));
                }
                if !size_str.is_empty() {
                    parts.push(size_str);
                }
                parts.push(i18n::tr("preview.image"));
                meta_label.set_text(&parts.join(" · "));

                image_widget.set_from_icon_name(Some("image-x-generic"), gtk::IconSize::Dialog);

                let is_gif = file_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("gif"));
                let small_safe_gif = is_gif
                    && fs::metadata(file_path)
                        .ok()
                        .is_some_and(|m| m.len() <= 2 * 1024 * 1024)
                    && dimensions
                        .or_else(|| crate::files::image_dimensions(file_path))
                        .is_some_and(|(w, h)| w <= 800 && h <= 800);
                if small_safe_gif {
                    if let Ok(anim) = PixbufAnimation::from_file(file_path) {
                        image_widget.set_from_animation(&anim);
                        return;
                    }
                }

                let cancellable = gio::Cancellable::new();
                self.cancellable = Some(cancellable.clone());
                let gfile = gio::File::for_path(file_path);
                let img = image_widget.clone();
                let gen_ref = self.generation.clone();
                let cancel_read = cancellable.clone();

                gfile.read_async(glib::Priority::DEFAULT, Some(&cancellable), move |res| {
                    let Ok(stream) = res else { return };
                    Pixbuf::from_stream_at_scale_async(
                        &stream,
                        PREVIEW_WIDTH,
                        PREVIEW_HEIGHT,
                        true,
                        Some(&cancel_read),
                        move |pix_res| {
                            if gen_ref.load(Ordering::Acquire) != gen {
                                return;
                            }
                            if let Ok(pixbuf) = pix_res {
                                img.set_from_pixbuf(Some(&pixbuf));
                            }
                        },
                    );
                });
            }
            MediaKind::Video => {
                let mut parts = Vec::new();
                if !size_str.is_empty() {
                    parts.push(size_str);
                }
                parts.push(i18n::tr("preview.loading_preview"));
                meta_label.set_text(&parts.join(" · "));
                image_widget.set_from_icon_name(Some("video-x-generic"), gtk::IconSize::Dialog);

                let stop = Arc::new(AtomicBool::new(false));
                self.active_stop = Some(stop.clone());

                let child_slot = self.active_child.clone();
                let gen_ref = self.generation.clone();
                let latest = self.latest_frame.clone();
                let pending = self.frame_pending.clone();
                let notify = self.frame_notify.clone();
                let video_path = path.to_string();

                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(55));
                    if stop.load(Ordering::Acquire) || gen_ref.load(Ordering::Acquire) != gen {
                        return;
                    }
                    let vf = format!(
                        "fps=20,scale={PREVIEW_WIDTH}:{PREVIEW_HEIGHT}:force_original_aspect_ratio=decrease"
                    );
                    let Ok(mut child) = Command::new("ffmpeg")
                        .args([
                            "-nostdin",
                            "-loglevel",
                            "error",
                            "-stream_loop",
                            "-1",
                            "-i",
                            &video_path,
                            "-an",
                            "-sn",
                            "-dn",
                            "-vf",
                            &vf,
                            "-f",
                            "image2pipe",
                            "-vcodec",
                            "ppm",
                            "pipe:1",
                        ])
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .spawn()
                    else {
                        return;
                    };
                    let Some(stdout) = child.stdout.take() else {
                        kill_reap_async(child);
                        return;
                    };
                    if let Ok(mut guard) = child_slot.lock() {
                        if stop.load(Ordering::Acquire) || gen_ref.load(Ordering::Acquire) != gen {
                            drop(guard);
                            kill_reap_async(child);
                            return;
                        }
                        if let Some((_, prev)) = guard.replace((gen, child)) {
                            kill_reap_async(prev);
                        }
                    } else {
                        kill_reap_async(child);
                        return;
                    }

                    let mut reader = BufReader::with_capacity(256 * 1024, stdout);
                    let frame_interval = Duration::from_millis(50);
                    while !stop.load(Ordering::Acquire) && gen_ref.load(Ordering::Acquire) == gen {
                        let started = Instant::now();
                        let Some((w, h, rgb)) = read_ppm_frame(&mut reader) else {
                            break;
                        };
                        if stop.load(Ordering::Acquire) || gen_ref.load(Ordering::Acquire) != gen {
                            break;
                        }
                        if let Ok(mut slot) = latest.lock() {
                            *slot = Some(VideoFrame {
                                generation: gen,
                                width: w,
                                height: h,
                                rgb,
                            });
                        }
                        if !pending.swap(true, Ordering::AcqRel) {
                            let _ = notify.send(());
                        }
                        let elapsed = started.elapsed();
                        if elapsed < frame_interval {
                            std::thread::sleep(frame_interval - elapsed);
                        }
                    }

                    if let Ok(mut guard) = child_slot.lock() {
                        if guard.as_ref().is_some_and(|(g, _)| *g == gen) {
                            if let Some((_, child)) = guard.take() {
                                kill_reap_async(child);
                            }
                        }
                    }
                });
            }
            _ => {}
        }
    }
}

pub fn build_color_swatch_pixbuf(rgba: (u8, u8, u8, u8), width: i32, height: i32) -> Pixbuf {
    let w = width.max(1) as usize;
    let h = height.max(1) as usize;
    let mut pixels = vec![0u8; w * h * 4];
    let (r, g, b, a) = rgba;
    let alpha = f64::from(a) / 255.0;
    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) * 4;
            if a == 255 {
                pixels[idx] = r;
                pixels[idx + 1] = g;
                pixels[idx + 2] = b;
                pixels[idx + 3] = 255;
            } else {
                let checker = if ((x / 10) + (y / 10)) % 2 == 0 {
                    210.0
                } else {
                    160.0
                };
                pixels[idx] = (f64::from(r) * alpha + checker * (1.0 - alpha)) as u8;
                pixels[idx + 1] = (f64::from(g) * alpha + checker * (1.0 - alpha)) as u8;
                pixels[idx + 2] = (f64::from(b) * alpha + checker * (1.0 - alpha)) as u8;
                pixels[idx + 3] = 255;
            }
        }
    }
    let bytes = glib::Bytes::from_owned(pixels);
    Pixbuf::from_bytes(&bytes, Colorspace::Rgb, true, 8, width, height, width * 4)
}

pub fn read_numbered_text_preview(path: &Path) -> Option<String> {
    use std::os::unix::fs::OpenOptionsExt;
    // Allow user-selected symlinked dotfiles (e.g. Nix / GNU Stow) while preventing FIFO/device hangs.
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.file_type().is_file() || meta.len() == 0 {
        return None;
    }
    let mut buf = Vec::with_capacity(MAX_TEXT_PREVIEW_BYTES.min(meta.len() as usize));
    (&mut file)
        .take(MAX_TEXT_PREVIEW_BYTES as u64)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.contains(&0) {
        return None;
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = Vec::new();
    for (idx, line) in text.lines().take(MAX_TEXT_PREVIEW_LINES).enumerate() {
        let trimmed_line: String = line.chars().take(120).collect();
        lines.push(format!("{:>2} │ {}", idx + 1, trimmed_line));
    }
    if text.lines().count() > MAX_TEXT_PREVIEW_LINES || meta.len() > MAX_TEXT_PREVIEW_BYTES as u64 {
        lines.push("   …".to_string());
    }
    Some(lines.join("\n"))
}

pub fn read_directory_preview(path: &Path) -> (String, String) {
    let Ok(entries) = fs::read_dir(path) else {
        return (i18n::tr("kind.folder"), i18n::tr("preview.folder_no_perm"));
    };
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            dirs.push(name);
        } else {
            let sz = entry.metadata().map(|m| format_bytes(m.len())).unwrap_or_default();
            files.push((name, sz));
        }
    }
    dirs.sort_by_key(|a| a.to_lowercase());
    files.sort_by_key(|(a, _)| a.to_lowercase());
    let total = dirs.len() + files.len();
    let total_s = total.to_string();
    let meta = if total == 1 {
        i18n::tr_fmt("preview.folder_meta_singular", &[("count", &total_s)])
    } else {
        i18n::tr_fmt("preview.folder_meta_plural", &[("count", &total_s)])
    };
    if total == 0 {
        return (meta, i18n::tr("preview.folder_empty"));
    }
    let mut lines = Vec::new();
    for d in dirs.iter().take(15) {
        lines.push(format!("📁 {d}/"));
    }
    let remaining = 25usize.saturating_sub(lines.len());
    for (f, sz) in files.iter().take(remaining) {
        if sz.is_empty() {
            lines.push(format!("📄 {f}"));
        } else {
            lines.push(format!("📄 {f} ({sz})"));
        }
    }
    if total > lines.len() {
        let more = (total - lines.len()).to_string();
        lines.push(i18n::tr_fmt("preview.folder_more", &[("count", &more)]));
    }
    (meta, lines.join("\n"))
}

fn decode_png_scaled(bytes: &[u8], max_w: i32, max_h: i32) -> Option<Pixbuf> {
    let loader = gdk_pixbuf::PixbufLoader::with_type("png").ok()?;
    loader.write(bytes).ok()?;
    loader.close().ok()?;
    let pb = loader.pixbuf()?;
    let w = pb.width();
    let h = pb.height();
    if w <= 0 || h <= 0 {
        return Some(pb);
    }
    if w <= max_w && h <= max_h {
        return Some(pb);
    }
    let scale = (f64::from(max_w) / f64::from(w)).min(f64::from(max_h) / f64::from(h));
    let sw = (f64::from(w) * scale).round().max(1.0) as i32;
    let sh = (f64::from(h) * scale).round().max(1.0) as i32;
    pb.scale_simple(sw, sh, gdk_pixbuf::InterpType::Bilinear)
}

/// Read one binary PPM (`P6`) frame from `reader`.
pub fn read_ppm_frame<R: Read>(reader: &mut R) -> Option<(i32, i32, Vec<u8>)> {
    let magic = read_ppm_token(reader)?;
    if magic != b"P6" {
        return None;
    }
    let width: i32 = std::str::from_utf8(&read_ppm_token(reader)?).ok()?.parse().ok()?;
    let height: i32 = std::str::from_utf8(&read_ppm_token(reader)?).ok()?.parse().ok()?;
    let maxval: i32 = std::str::from_utf8(&read_ppm_token(reader)?).ok()?.parse().ok()?;
    if width <= 0 || height <= 0 || width > 1920 || height > 1920 || maxval != 255 {
        return None;
    }
    let byte_len = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(3)?;
    let mut rgb = vec![0u8; byte_len];
    reader.read_exact(&mut rgb).ok()?;
    Some((width, height, rgb))
}

fn read_ppm_token<R: Read>(reader: &mut R) -> Option<Vec<u8>> {
    let mut byte = [0u8; 1];
    loop {
        reader.read_exact(&mut byte).ok()?;
        if byte[0] == b'#' {
            loop {
                reader.read_exact(&mut byte).ok()?;
                if byte[0] == b'\n' {
                    break;
                }
            }
        } else if !byte[0].is_ascii_whitespace() {
            break;
        }
    }
    let mut token = vec![byte[0]];
    while token.len() < 32 {
        reader.read_exact(&mut byte).ok()?;
        if byte[0].is_ascii_whitespace() {
            return Some(token);
        }
        token.push(byte[0]);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn decodes_ppm_frame_stream() {
        let mut stream = Vec::new();
        stream.extend_from_slice(b"P6\n2 2\n255\n");
        stream.extend_from_slice(&[255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255]);
        stream.extend_from_slice(b"P6\n# comment\n1 1\n255\n");
        stream.extend_from_slice(&[10, 20, 30]);
        let mut cursor = Cursor::new(stream);
        let (w1, h1, rgb1) = read_ppm_frame(&mut cursor).unwrap();
        assert_eq!((w1, h1), (2, 2));
        assert_eq!(rgb1.len(), 12);
        let (w2, h2, rgb2) = read_ppm_frame(&mut cursor).unwrap();
        assert_eq!((w2, h2), (1, 1));
        assert_eq!(rgb2, vec![10, 20, 30]);
    }

    #[test]
    fn previews_text_files_directories_and_color_swatches() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("spotlight-prev-{nanos}"));
        fs::create_dir_all(dir.join("sub")).unwrap();
        let file = dir.join("hello.rs");
        fs::write(&file, "fn main() {\n    println!(\"hi\");\n}\n").unwrap();

        let txt = read_numbered_text_preview(&file).unwrap();
        assert!(txt.contains("1 │ fn main()"));
        assert!(txt.contains("2 │     println!"));

        let (meta, listing) = read_directory_preview(&dir);
        assert!(meta.contains('2'));
        assert!(listing.contains("📁 sub/"));
        assert!(listing.contains("📄 hello.rs"));

        let swatch = build_color_swatch_pixbuf((255, 87, 51, 255), 32, 16);
        assert_eq!((swatch.width(), swatch.height()), (32, 16));

        let _ = fs::remove_dir_all(&dir);
    }
}
