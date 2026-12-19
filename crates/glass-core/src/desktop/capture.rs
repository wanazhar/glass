use std::{
    io::Read,
    process::Child,
    sync::{Arc, Condvar, Mutex, OnceLock},
    thread,
    time::{Duration, Instant},
};

use super::MAX_FRAME;

const MIN_STARTUP_FRAME_SEQUENCE: u64 = 6;

pub(super) struct Frame {
    pub(super) seq: u64,
    pub(super) since_start_ms: u64,
    pub(super) captured_at: Instant,
    pub(super) rgb: Vec<u8>,
    /// Bumps only when the pixels differ from the previous capture, so viewers can skip repeats.
    pub(super) content: u64,
    jpeg: OnceLock<Result<Vec<u8>, String>>,
}

#[cfg(test)]
pub(super) fn frame_for_test(seq: u64, content: u64, fill: u8) -> Arc<Frame> {
    Arc::new(Frame {
        seq,
        since_start_ms: seq.saturating_mul(33),
        captured_at: Instant::now(),
        rgb: vec![fill; (super::WIDTH * super::HEIGHT * 3) as usize],
        content,
        jpeg: OnceLock::new(),
    })
}

#[derive(Default)]
pub(super) struct Frames {
    pub(super) changed: Arc<Condvar>,
    pub(super) current: Option<Arc<Frame>>,
    pub(super) error: Option<String>,
    /// One continuous capture timeline for the managed session. Restarting
    /// the ffmpeg child must not move RTP timestamps or frame watermarks
    /// backwards for viewers that survived the restart.
    pub(super) time_origin: Option<Instant>,
    /// Incremented before each replacement capture reader starts. A reader
    /// draining the previous child's pipe must neither publish frames nor
    /// report its EOF into the replacement generation.
    pub(super) epoch: u64,
}

impl Frame {
    pub(super) fn jpeg(&self) -> Result<&[u8], String> {
        self.jpeg
            .get_or_init(|| {
                let mut jpeg = Vec::new();
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 80)
                    .encode(
                        &self.rgb,
                        super::WIDTH,
                        super::HEIGHT,
                        image::ExtendedColorType::Rgb8,
                    )
                    .map_err(|_| "Desktop image encoding failed".to_owned())?;
                if jpeg.len() > MAX_FRAME {
                    return Err("Desktop JPEG frame exceeded size limit".into());
                }
                Ok(jpeg)
            })
            .as_ref()
            .map(Vec::as_slice)
            .map_err(Clone::clone)
    }
}

/// Crops a normalized region of a full-resolution frame and enlarges it up to
/// 4x, so small text can be read without a second full screenshot.
pub(super) fn zoom(rgb: &[u8], region: &serde_json::Value) -> Result<serde_json::Value, String> {
    use base64::Engine as _;
    let field = |name: &str| {
        region[name]
            .as_f64()
            .filter(|value| (0.0..=1.0).contains(value))
            .ok_or_else(|| format!("region.{name} must be a number between 0 and 1"))
    };
    if region.as_object().is_none_or(|object| object.len() != 4) {
        return Err("region must be {x, y, width, height}, each a fraction of the screen".into());
    }
    let (x, y, width, height) = (field("x")?, field("y")?, field("width")?, field("height")?);
    if width < 0.02 || height < 0.02 || x + width > 1.0001 || y + height > 1.0001 {
        return Err("region must be at least 0.02 wide and tall and stay inside the screen (x + width <= 1, y + height <= 1)".into());
    }
    let (screen_w, screen_h) = (super::WIDTH, super::HEIGHT);
    let left = ((x * screen_w as f64).floor() as u32).min(screen_w - 1);
    let top = ((y * screen_h as f64).floor() as u32).min(screen_h - 1);
    let crop_w = ((width * screen_w as f64).round() as u32).clamp(1, screen_w - left);
    let crop_h = ((height * screen_h as f64).round() as u32).clamp(1, screen_h - top);
    let frame = image::RgbImage::from_raw(screen_w, screen_h, rgb.to_vec())
        .ok_or("Desktop frame has an unexpected size")?;
    let crop = image::imageops::crop_imm(&frame, left, top, crop_w, crop_h).to_image();
    let scale = (screen_w as f64 / crop_w as f64)
        .min(screen_h as f64 / crop_h as f64)
        .clamp(1.0, 4.0);
    let zoomed = if scale > 1.0 {
        image::imageops::resize(
            &crop,
            (crop_w as f64 * scale) as u32,
            (crop_h as f64 * scale) as u32,
            image::imageops::FilterType::CatmullRom,
        )
    } else {
        crop
    };
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85)
        .encode(
            &zoomed,
            zoomed.width(),
            zoomed.height(),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|_| "Desktop image encoding failed".to_owned())?;
    if jpeg.len() > MAX_FRAME {
        return Err("Desktop JPEG frame exceeded size limit".into());
    }
    let round = |value: f64| (value * 10_000.0).round() / 10_000.0;
    Ok(serde_json::json!({
        "jpeg": base64::engine::general_purpose::STANDARD.encode(jpeg),
        "region": {
            "x": round(left as f64 / screen_w as f64),
            "y": round(top as f64 / screen_h as f64),
            "width": round(crop_w as f64 / screen_w as f64),
            "height": round(crop_h as f64 / screen_h as f64)
        },
        "imageWidth": zoomed.width(),
        "imageHeight": zoomed.height()
    }))
}

/// Most numbered boxes one labelled screenshot draws.
pub(super) const MAX_LABELS: usize = 40;

const LABEL_COLORS: [[u8; 3]; 4] = [[220, 0, 120], [0, 110, 230], [230, 110, 0], [0, 150, 70]];

// 3x5 bitmaps for 0-9, one row per byte, high bit on the left.
const DIGITS: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b001, 0b001, 0b001],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];

/// Draws a numbered box on the full frame for each `{x, y, width, height}`
/// screen fraction in `labels`, numbered from 1 in order.
pub(super) fn labelled(
    rgb: &[u8],
    labels: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    use base64::Engine as _;
    let labels = labels
        .as_array()
        .filter(|labels| !labels.is_empty() && labels.len() <= MAX_LABELS)
        .ok_or_else(|| format!("labels must list 1 to {MAX_LABELS} boxes"))?;
    let (screen_w, screen_h) = (super::WIDTH, super::HEIGHT);
    let mut frame = image::RgbImage::from_raw(screen_w, screen_h, rgb.to_vec())
        .ok_or("Desktop frame has an unexpected size")?;
    for (index, label) in labels.iter().enumerate() {
        let field = |name: &str| {
            label[name]
                .as_f64()
                .filter(|value| (0.0..=1.0).contains(value))
                .ok_or_else(|| format!("labels[{index}].{name} must be a number between 0 and 1"))
        };
        let (x, y, width, height) = (field("x")?, field("y")?, field("width")?, field("height")?);
        let left = ((x * screen_w as f64) as u32).min(screen_w - 1);
        let top = ((y * screen_h as f64) as u32).min(screen_h - 1);
        let right = (((x + width) * screen_w as f64) as u32).clamp(left + 1, screen_w);
        let bottom = (((y + height) * screen_h as f64) as u32).clamp(top + 1, screen_h);
        let color = image::Rgb(LABEL_COLORS[index % LABEL_COLORS.len()]);
        let mut fill = |x0: u32, y0: u32, x1: u32, y1: u32, color: image::Rgb<u8>| {
            for py in y0..y1.min(screen_h) {
                for px in x0..x1.min(screen_w) {
                    frame.put_pixel(px, py, color);
                }
            }
        };
        fill(left, top, right, (top + 2).min(bottom), color);
        fill(
            left,
            bottom.saturating_sub(2).max(top),
            right,
            bottom,
            color,
        );
        fill(left, top, (left + 2).min(right), bottom, color);
        fill(right.saturating_sub(2).max(left), top, right, bottom, color);
        let number = (index + 1).to_string();
        let (scale, pad) = (3, 2);
        let tag_w = number.len() as u32 * 4 * scale + pad * 2 - scale;
        let tag_h = 5 * scale + pad * 2;
        let tag_left = left.min(screen_w.saturating_sub(tag_w));
        let tag_top = if top >= tag_h { top - tag_h } else { top };
        fill(tag_left, tag_top, tag_left + tag_w, tag_top + tag_h, color);
        for (position, digit) in number.bytes().enumerate() {
            let glyph = DIGITS[(digit - b'0') as usize];
            let origin_x = tag_left + pad + position as u32 * 4 * scale;
            for (row, bits) in glyph.iter().enumerate() {
                for column in 0..3u32 {
                    if bits & (0b100 >> column) != 0 {
                        let px = origin_x + column * scale;
                        let py = tag_top + pad + row as u32 * scale;
                        fill(px, py, px + scale, py + scale, image::Rgb([255, 255, 255]));
                    }
                }
            }
        }
    }
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85)
        .encode(&frame, screen_w, screen_h, image::ExtendedColorType::Rgb8)
        .map_err(|_| "Desktop image encoding failed".to_owned())?;
    if jpeg.len() > MAX_FRAME {
        return Err("Desktop JPEG frame exceeded size limit".into());
    }
    Ok(serde_json::json!({
        "jpeg": base64::engine::general_purpose::STANDARD.encode(jpeg),
        "labels": labels.len()
    }))
}

/// Publishes frames into the shared slot with identical sequence, content,
/// and epoch semantics no matter which capture backend produced the pixels.
/// Sequence and damage numbers continue across a capture restart: a viewer
/// watermark or RTP timestamp must never jump backwards when the capture
/// source is replaced underneath the same managed desktop.
pub(super) struct FramePublisher {
    seq: u64,
    previous: Option<Arc<Frame>>,
    started: Instant,
    epoch: u64,
}

impl FramePublisher {
    pub(super) fn new(frames: &Arc<Mutex<Frames>>, started: Instant, epoch: u64) -> Option<Self> {
        let state = frames.lock().unwrap();
        if state.epoch != epoch {
            return None;
        }
        let current = state.current.clone();
        Some(Self {
            seq: current.as_ref().map_or(0, |frame| frame.seq),
            previous: current,
            started,
            epoch,
        })
    }

    /// Publish one full RGB frame. Returns false once this publisher's capture
    /// generation has been replaced, at which point the backend must exit
    /// without touching shared state again.
    pub(super) fn publish(&mut self, frames: &Arc<Mutex<Frames>>, rgb: Vec<u8>) -> bool {
        let same_content = self.previous.as_ref().is_some_and(|last| last.rgb == rgb);
        let captured_at = Instant::now();
        let mut state = frames.lock().unwrap();
        if state.epoch != self.epoch {
            return false;
        }
        self.seq = self.seq.saturating_add(1);
        let content = match &self.previous {
            Some(last) if same_content => last.content,
            Some(last) => last.content.saturating_add(1),
            None => 1,
        };
        let frame = Arc::new(Frame {
            seq: self.seq,
            since_start_ms: captured_at
                .saturating_duration_since(self.started)
                .as_millis()
                .min(u64::MAX as u128) as u64,
            captured_at,
            content,
            rgb,
            jpeg: OnceLock::new(),
        });
        self.previous = Some(frame.clone());
        state.current = Some(frame);
        state.error = None;
        let changed = state.changed.clone();
        drop(state);
        changed.notify_all();
        true
    }

    /// Report a fatal backend error into the shared slot, unless this capture
    /// generation has already been replaced.
    pub(super) fn publish_error(&mut self, frames: &Arc<Mutex<Frames>>, error: &str) {
        let mut state = frames.lock().unwrap();
        if state.epoch == self.epoch {
            state.error = Some(error.into());
            let changed = state.changed.clone();
            drop(state);
            changed.notify_all();
        }
    }
}

pub(super) fn read_frames(
    mut input: impl Read,
    frames: Arc<Mutex<Frames>>,
    started: Instant,
    epoch: u64,
) {
    // Always drain capture into one current raw frame. JPEG is lazy and cached
    // per frame; neither encoding nor a slow viewer can block this reader.
    let Some(mut publisher) = FramePublisher::new(&frames, started, epoch) else {
        return;
    };
    loop {
        let mut rgb = vec![0; (super::WIDTH * super::HEIGHT * 3) as usize];
        if input.read_exact(&mut rgb).is_err() {
            publisher.publish_error(&frames, "Desktop frame source exited");
            return;
        }
        if !publisher.publish(&frames, rgb) {
            return;
        }
    }
}

/// One capture generation. The XCB backend runs damage-driven in-process;
/// the ffmpeg child remains as the fallback for displays that cannot speak
/// DAMAGE or MIT-SHM.
pub(super) enum Capture {
    #[cfg(target_os = "linux")]
    Xcb(super::xcb_capture::XcbCapture),
    Ffmpeg(Child),
}

impl Capture {
    pub(super) fn exited(&mut self) -> bool {
        match self {
            #[cfg(target_os = "linux")]
            Self::Xcb(capture) => capture.exited(),
            Self::Ffmpeg(child) => child.try_wait().ok().flatten().is_some(),
        }
    }

    pub(super) fn terminate(&mut self) {
        match self {
            #[cfg(target_os = "linux")]
            Self::Xcb(capture) => capture.terminate(),
            Self::Ffmpeg(child) => stop_child(child),
        }
    }
}

pub(super) fn wait_for_first_frame(
    frames: &Arc<Mutex<Frames>>,
    capture: &mut Capture,
    baseline_seq: u64,
) -> bool {
    let wait_started = Instant::now();
    let deadline = wait_started + Duration::from_secs(15);
    // ffmpeg frames trickle in one capture interval apart, so a handful of
    // sequence numbers is what proves the child is producing a usable stream.
    // The XCB backend instead publishes one complete full-screen frame as its
    // first action and then stays silent until pixels change; requiring more
    // than that first frame would fail every session that starts on a static
    // desktop.
    #[cfg(target_os = "linux")]
    let required_frames = match capture {
        Capture::Xcb(_) => 1,
        Capture::Ffmpeg(_) => MIN_STARTUP_FRAME_SEQUENCE,
    };
    #[cfg(not(target_os = "linux"))]
    let required_frames = MIN_STARTUP_FRAME_SEQUENCE;
    let startup_seq = baseline_seq.saturating_add(required_frames);
    let mut checked_seq = baseline_seq;
    while Instant::now() < deadline {
        let current = frames.lock().unwrap().current.as_ref().and_then(|frame| {
            (frame.seq > checked_seq && frame.seq >= startup_seq).then(|| frame.clone())
        });
        if let Some(frame) = current {
            checked_seq = frame.seq;
            // FFmpeg can capture a fresh but empty Xvfb framebuffer before
            // XFCE paints. Wait for desktop-sized pixel coverage so Connect
            // does not report a black startup buffer as a usable live view.
            if wait_started.elapsed() >= Duration::from_millis(500)
                || frame.jpeg().is_ok_and(has_visible_desktop_pixels)
            {
                return true;
            }
        }
        if capture.exited() {
            return false;
        }
        thread::sleep(Duration::from_millis(40));
    }
    false
}

fn has_visible_desktop_pixels(jpeg: &[u8]) -> bool {
    let Ok(image) = image::load_from_memory(jpeg) else {
        return false;
    };
    let image = image.to_rgb8();
    let step_x = (image.width() / 160).max(1) as usize;
    let step_y = (image.height() / 100).max(1) as usize;
    let mut samples = 0usize;
    let mut visible = 0usize;
    for y in (0..image.height()).step_by(step_y) {
        for x in (0..image.width()).step_by(step_x) {
            samples += 1;
            if image.get_pixel(x, y).0.iter().any(|channel| *channel > 24) {
                visible += 1;
            }
        }
    }
    visible.saturating_mul(100) > samples
}

pub(super) fn stop_child(child: &mut Child) {
    let pid = child.id() as i32;
    unsafe {
        libc::kill(-pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut reaped = false;
    loop {
        if !reaped {
            reaped = child.try_wait().ok().flatten().is_some();
        }
        if reaped && !process_group_exists(pid) {
            return;
        }
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
    let _ = child.wait();
}

fn process_group_exists(pid: i32) -> bool {
    if unsafe { libc::kill(-pid, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().kind() == std::io::ErrorKind::PermissionDenied
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_capture_generation_cannot_publish_frames_or_errors() {
        let frame_size = (super::super::WIDTH * super::super::HEIGHT * 3) as usize;
        let frames = Arc::new(Mutex::new(Frames::default()));
        frames.lock().unwrap().epoch = 1;
        read_frames(
            std::io::Cursor::new(vec![17; frame_size]),
            frames.clone(),
            Instant::now(),
            0,
        );
        let state = frames.lock().unwrap();
        assert!(state.current.is_none());
        assert!(state.error.is_none());
    }

    #[test]
    fn zoom_crops_the_region_at_full_resolution_and_rejects_bad_regions() {
        let rgb = vec![90; (super::super::WIDTH * super::super::HEIGHT * 3) as usize];
        let zoomed = zoom(
            &rgb,
            &serde_json::json!({"x":0.5,"y":0.5,"width":0.25,"height":0.25}),
        )
        .unwrap();
        assert_eq!(zoomed["imageWidth"], 1280);
        assert_eq!(zoomed["imageHeight"], 800);
        assert_eq!(zoomed["region"]["x"], 0.5);
        let error = |region: serde_json::Value| zoom(&rgb, &region).err().unwrap_or_default();
        assert!(
            error(serde_json::json!({"x":0.9,"y":0.0,"width":0.5,"height":0.5})).contains("inside")
        );
        assert!(
            error(serde_json::json!({"x":0.0,"y":0.0,"width":0.001,"height":0.5})).contains("0.02")
        );
        assert!(error(serde_json::json!({"x":0.0,"y":0.0})).contains("{x, y, width, height}"));
    }

    #[test]
    fn labelled_draws_numbered_boxes_and_rejects_bad_labels() {
        use base64::Engine as _;
        let frame = vec![255u8; (super::super::WIDTH * super::super::HEIGHT * 3) as usize];
        let labels = serde_json::json!([
            {"x": 0.25, "y": 0.5, "width": 0.25, "height": 0.125},
            {"x": 0.0, "y": 0.0, "width": 0.1, "height": 0.1}
        ]);
        let value = super::labelled(&frame, &labels).unwrap();
        assert_eq!(value["labels"], 2);
        let jpeg = base64::engine::general_purpose::STANDARD
            .decode(value["jpeg"].as_str().unwrap())
            .unwrap();
        let image = image::load_from_memory(&jpeg).unwrap().to_rgb8();
        assert_eq!(
            image.dimensions(),
            (super::super::WIDTH, super::super::HEIGHT)
        );
        let magenta = |x: u32, y: u32| {
            let pixel = image.get_pixel(x, y).0;
            pixel[0] > 150 && pixel[1] < 90 && pixel[2] > 60
        };
        // The first box is magenta on its edge, its tag sits above it, and
        // its inside is untouched.
        assert!(magenta(400, 400));
        assert!(magenta(321, 450));
        assert!(magenta(321, 390));
        assert!(
            image
                .get_pixel(480, 450)
                .0
                .iter()
                .all(|channel| *channel > 200)
        );
        // The second box touches the top edge, so its tag is drawn inside.
        let blue = image.get_pixel(1, 50).0;
        assert!(blue[2] > 150 && blue[0] < 90, "{blue:?}");

        assert!(super::labelled(&frame, &serde_json::json!([])).is_err());
        assert!(
            super::labelled(
                &frame,
                &serde_json::json!([{"x": 2, "y": 0, "width": 0.1, "height": 0.1}])
            )
            .unwrap_err()
            .contains("labels[0].x")
        );
        let too_many = vec![
            serde_json::json!({"x": 0, "y": 0, "width": 0.1, "height": 0.1});
            super::MAX_LABELS + 1
        ];
        assert!(super::labelled(&frame, &serde_json::json!(too_many)).is_err());
    }

    #[test]
    fn raw_reader_keeps_latest_complete_frame_and_jpeg_is_lazy() {
        let frame_size = (super::super::WIDTH * super::super::HEIGHT * 3) as usize;
        let mut input = vec![17; frame_size];
        input.extend(vec![91; frame_size]);
        input.extend([1, 2, 3]); // Partial third frame must not replace the second.
        let frames = Arc::new(Mutex::new(Frames::default()));
        read_frames(
            std::io::Cursor::new(input),
            frames.clone(),
            Instant::now(),
            0,
        );
        let frame = frames.lock().unwrap().current.clone().unwrap();
        assert_eq!(frame.seq, 2);
        assert!(frame.rgb.iter().all(|pixel| *pixel == 91));
        assert!(frame.jpeg.get().is_none());
        assert!(!frame.jpeg().unwrap().is_empty());
        assert!(frame.jpeg.get().is_some());
    }

    #[test]
    fn raw_reader_continues_sequence_and_damage_after_a_capture_restart() {
        let frame_size = (super::super::WIDTH * super::super::HEIGHT * 3) as usize;
        let frames = Arc::new(Mutex::new(Frames::default()));
        let started = Instant::now();
        read_frames(
            std::io::Cursor::new(vec![17; frame_size]),
            frames.clone(),
            started,
            0,
        );
        read_frames(
            std::io::Cursor::new(vec![17; frame_size]),
            frames.clone(),
            started,
            0,
        );
        read_frames(
            std::io::Cursor::new(vec![91; frame_size]),
            frames.clone(),
            started,
            0,
        );
        let frame = frames.lock().unwrap().current.clone().unwrap();
        assert_eq!(frame.seq, 3);
        assert_eq!(frame.content, 2);
    }

    #[test]
    fn startup_frame_gate_rejects_black_xvfb_buffer() {
        let mut image = image::RgbImage::from_pixel(1280, 800, image::Rgb([0, 0, 0]));
        assert!(!has_visible_desktop_pixels(&encode_jpeg(&image)));
        for y in 0..48 {
            for x in 0..1280 {
                image.put_pixel(x, y, image::Rgb([48, 48, 48]));
            }
        }
        assert!(has_visible_desktop_pixels(&encode_jpeg(&image)));
    }

    fn encode_jpeg(image: &image::RgbImage) -> Vec<u8> {
        let mut jpeg = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image.clone())
            .write_to(&mut jpeg, image::ImageFormat::Jpeg)
            .unwrap();
        jpeg.into_inner()
    }
}
