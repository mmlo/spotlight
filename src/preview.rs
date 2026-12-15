//! Asynchronous image and silent-looping video preview for the side pane.

use crate::files::{format_bytes, MediaKind};
use gdk_pixbuf::{Colorspace, Pixbuf, PixbufAnimation};
use gio::prelude::*;
use gtk::prelude::*;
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

pub struct VideoFrame {
    pub generation: u64,
    pub width: i32,
    pub height: i32,
    pub rgb: Vec<u8>,
}

pub struct PreviewController {
    generation: Arc<AtomicU64>,
    active_media: Option<(String, MediaKind)>,
    active_stop: Option<Arc<AtomicBool>>,
    active_child: Arc<Mutex<Option<Child>>>,
    cancellable: Option<gio::Cancellable>,
    latest_frame: Arc<Mutex<Option<VideoFrame>>>,
    frame_pending: Arc<AtomicBool>,
    #[allow(deprecated)]
    frame_notify: glib::Sender<()>,
}

impl PreviewController {
    #[allow(deprecated)]
    pub fn new(image_widget: gtk::Image, status_label: gtk::Label) -> Self {
        let generation = Arc::new(AtomicU64::new(0));
        let latest_frame: Arc<Mutex<Option<VideoFrame>>> = Arc::new(Mutex::new(None));
        let frame_pending = Arc::new(AtomicBool::new(false));
        let (tx, rx) = glib::MainContext::channel::<()>(glib::Priority::DEFAULT);

        let gen_rx = generation.clone();
        let latest_rx = latest_frame.clone();
        let pending_rx = frame_pending.clone();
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
                    image_widget.set_from_pixbuf(Some(&pixbuf));
                    if status_label.text().contains("Carregando") {
                        status_label.set_text("Vídeo · Sem áudio (loop)");
                    }
                }
            }
            glib::ControlFlow::Continue
        });

        Self {
            generation,
            active_media: None,
            active_stop: None,
            active_child: Arc::new(Mutex::new(None)),
            cancellable: None,
            latest_frame,
            frame_pending,
            frame_notify: tx,
        }
    }

    pub fn stop(&mut self) {
        self.active_media = None;
        self.generation.fetch_add(1, Ordering::AcqRel);
        if let Some(stop) = self.active_stop.take() {
            stop.store(true, Ordering::Release);
        }
        if let Some(cancellable) = self.cancellable.take() {
            cancellable.cancel();
        }
        if let Ok(mut guard) = self.active_child.lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        if let Ok(mut slot) = self.latest_frame.lock() {
            *slot = None;
        }
        self.frame_pending.store(false, Ordering::Release);
    }

    pub fn show_media(
        &mut self,
        path: &str,
        media: MediaKind,
        dimensions: Option<(u32, u32)>,
        file_size: Option<u64>,
        image_widget: &gtk::Image,
        title_label: &gtk::Label,
        meta_label: &gtk::Label,
    ) {
        if self
            .active_media
            .as_ref()
            .is_some_and(|(p, m)| p == path && *m == media)
        {
            return;
        }
        self.stop();
        self.active_media = Some((path.to_string(), media));
        let gen = self.generation.load(Ordering::Acquire);
        let file_path = Path::new(path);
        let name = file_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string());
        title_label.set_text(&name);

        let size_str = file_size
            .or_else(|| std::fs::metadata(file_path).ok().map(|m| m.len()))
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
                parts.push("Imagem".to_string());
                meta_label.set_text(&parts.join(" · "));

                image_widget.set_from_icon_name(Some("image-x-generic"), gtk::IconSize::Dialog);

                // Animated GIF support (bounded at 12 MB so giant GIFs never stall UI).
                let is_gif = file_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("gif"));
                if is_gif
                    && std::fs::metadata(file_path)
                        .ok()
                        .is_some_and(|m| m.len() <= 12 * 1024 * 1024)
                {
                    if let Ok(anim) = PixbufAnimation::from_file(file_path) {
                        image_widget.set_from_animation(&anim);
                        return;
                    }
                }

                let cancellable = gio::Cancellable::new();
                self.cancellable = Some(cancellable.clone());
                let gfile = gio::File::for_path(file_path);
                let img = image_widget.clone();
                let meta_lbl = meta_label.clone();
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
                                if dimensions.is_none() && meta_lbl.text().starts_with("Imagem") {
                                    // Keep metadata clean.
                                }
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
                parts.push("Carregando preview…".to_string());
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
                    // Brief debounce (55ms) so rapid arrow-key scrolling doesn't spawn ffmpeg needlessly.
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
                        let _ = child.kill();
                        let _ = child.wait();
                        return;
                    };
                    if let Ok(mut guard) = child_slot.lock() {
                        if stop.load(Ordering::Acquire) || gen_ref.load(Ordering::Acquire) != gen {
                            drop(guard);
                            let _ = child.kill();
                            let _ = child.wait();
                            return;
                        }
                        *guard = Some(child);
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
                        if let Some(mut child) = guard.take() {
                            let _ = child.kill();
                            let _ = child.wait();
                        }
                    }
                });
            }
            _ => {}
        }
    }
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
    let byte_len = usize::try_from(width).ok()?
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
}
