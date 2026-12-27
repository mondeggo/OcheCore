//! Camera capture: one thread per camera streaming MJPG over V4L2.
//!
//! Each thread dequeues every frame (cheap) but decodes only the frames due
//! for analysis, straight to luminance, and hands them over through a bounded
//! channel. A full channel drops the sample rather than blocking capture. The
//! latest JPEG is kept for calibration. Errors are reported in the camera
//! status and the device is reopened after a pause.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use oche_domain::{CameraState, CameraStatus};
use oche_vision::mask::GrayImage;

pub mod tune;

/// What to open and how often to analyse it.
#[derive(Debug, Clone, PartialEq)]
pub struct CameraSpec {
    pub slot: u8,
    pub device: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Manual exposure in the camera's units (100 µs by UVC, 50 µs on the OV2710); `None` lets [`tune`] choose exposure and gain.
    pub exposure: Option<u32>,
    pub analysis_hz: u32,
}

/// One analysed frame.
pub struct Sample {
    pub slot: u8,
    /// Kernel monotonic time at the start of exposure, in seconds.
    pub timestamp: f64,
    pub luma: GrayImage,
}

struct Shared {
    status: Mutex<CameraStatus>,
    latest_jpeg: Mutex<Option<Vec<u8>>>,
    stop: AtomicBool,
    /// When the last frame arrived, while the camera streams.
    last_frame: Mutex<Option<Instant>>,
}

/// A streaming camera silent this long has stopped: it is reported as an error,
/// so the board goes on with the others (see [`Camera::status`]).
pub const SILENT: Duration = Duration::from_secs(2);
/// How long a restart waits for a capture thread before leaving it behind: a
/// camera that hangs inside the driver never returns from its read.
const JOIN_WAIT: Duration = Duration::from_secs(1);

/// A running capture thread; stops and joins on drop.
pub struct Camera {
    spec: CameraSpec,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Camera {
    pub fn start(spec: CameraSpec, samples: SyncSender<Sample>) -> Self {
        let shared = Arc::new(Shared {
            status: Mutex::new(CameraStatus {
                slot: spec.slot,
                state: CameraState::Starting,
                fps: 0.0,
                error: None,
            }),
            latest_jpeg: Mutex::new(None),
            stop: AtomicBool::new(false),
            last_frame: Mutex::new(None),
        });
        let thread = {
            let (spec, shared) = (spec.clone(), shared.clone());
            std::thread::Builder::new()
                .name(format!("camera-{}", spec.slot))
                .spawn(move || run(&spec, &shared, &samples))
                .ok()
        };
        if thread.is_none() {
            set_error(&shared, "could not start the capture thread".into());
        }
        Self {
            spec,
            shared,
            thread,
        }
    }

    pub fn spec(&self) -> &CameraSpec {
        &self.spec
    }

    pub fn status(&self) -> CameraStatus {
        let mut status = self
            .shared
            .status
            .lock()
            .map(|s| s.clone())
            .unwrap_or(CameraStatus {
                slot: self.spec.slot,
                state: CameraState::Error,
                fps: 0.0,
                error: Some("status unavailable".into()),
            });
        // A camera stuck inside the driver cannot report it itself.
        let silent = self
            .shared
            .last_frame
            .lock()
            .ok()
            .and_then(|last| *last)
            .is_some_and(|last| last.elapsed() > SILENT);
        if status.state == CameraState::Streaming && silent {
            status.state = CameraState::Error;
            status.fps = 0.0;
            status.error = Some("no picture for 2 s: the camera stopped sending".into());
        }
        status
    }

    pub fn latest_jpeg(&self) -> Option<Vec<u8>> {
        self.shared.latest_jpeg.lock().ok()?.clone()
    }

    /// A handle that reads this camera's latest JPEG from another thread.
    pub fn frames(&self) -> FrameSource {
        FrameSource {
            slot: self.spec.slot,
            shared: self.shared.clone(),
        }
    }
}

/// Reads a camera's latest JPEG; see [`Camera::frames`].
#[derive(Clone)]
pub struct FrameSource {
    slot: u8,
    shared: Arc<Shared>,
}

impl FrameSource {
    pub fn slot(&self) -> u8 {
        self.slot
    }

    pub fn latest_jpeg(&self) -> Option<Vec<u8>> {
        self.shared.latest_jpeg.lock().ok()?.clone()
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            // A thread stuck in the driver is left behind rather than joined, or
            // the restart that drops it would hang with it; it ends on its own
            // once the read returns and it sees the stop flag.
            let deadline = Instant::now() + JOIN_WAIT;
            while !thread.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if thread.is_finished() {
                let _ = thread.join();
            } else {
                eprintln!(
                    "Camera {} did not stop within {} s; leaving its capture thread behind",
                    self.spec.slot,
                    JOIN_WAIT.as_secs()
                );
            }
        }
    }
}

fn set_error(shared: &Shared, message: String) {
    if let Ok(mut status) = shared.status.lock() {
        status.state = CameraState::Error;
        status.fps = 0.0;
        status.error = Some(message);
    }
}

fn run(spec: &CameraSpec, shared: &Shared, samples: &SyncSender<Sample>) {
    while !shared.stop.load(Ordering::Relaxed) {
        if let Err(message) = stream(spec, shared, samples) {
            set_error(shared, message);
        }
        // Reopen after a pause; check the stop flag often so shutdown is quick.
        let resume = Instant::now() + Duration::from_secs(2);
        while Instant::now() < resume && !shared.stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    if let Ok(mut status) = shared.status.lock() {
        status.state = CameraState::Off;
        status.fps = 0.0;
    }
}

/// Decides which frames to analyse and tracks delivered FPS.
struct Pacer {
    period: f64,
    next_due: f64,
    window_start: Option<f64>,
    window_frames: u32,
}

impl Pacer {
    fn new(analysis_hz: u32) -> Self {
        Self {
            period: 1.0 / f64::from(analysis_hz.max(1)),
            next_due: f64::NEG_INFINITY,
            window_start: None,
            window_frames: 0,
        }
    }

    /// Whether the frame at `timestamp` should be analysed.
    fn due(&mut self, timestamp: f64) -> bool {
        if timestamp + 1e-3 < self.next_due {
            return false;
        }
        // Stay on the grid unless we fell behind by more than one period.
        self.next_due = if timestamp - self.next_due > self.period {
            timestamp + self.period
        } else {
            self.next_due + self.period
        };
        true
    }

    /// Delivered FPS once a two-second window completes.
    fn frame(&mut self, timestamp: f64) -> Option<f64> {
        let start = *self.window_start.get_or_insert(timestamp);
        self.window_frames += 1;
        let elapsed = timestamp - start;
        (elapsed >= 2.0).then(|| {
            let fps = f64::from(self.window_frames - 1) / elapsed;
            self.window_start = Some(timestamp);
            self.window_frames = 1;
            fps
        })
    }
}

#[cfg(not(target_os = "linux"))]
fn stream(_: &CameraSpec, _: &Shared, _: &SyncSender<Sample>) -> Result<(), String> {
    Err("camera capture requires Linux V4L2".into())
}

#[cfg(target_os = "linux")]
fn stream(spec: &CameraSpec, shared: &Shared, samples: &SyncSender<Sample>) -> Result<(), String> {
    use linux_video::Device;
    use linux_video::types::*;

    if spec.device.is_empty() {
        return Err("no device selected for this slot".into());
    }
    let device =
        Device::open(&spec.device).map_err(|e| format!("cannot open {}: {e}", spec.device))?;

    let mut format = device
        .format(BufferType::VideoCapture)
        .map_err(|e| format!("cannot read format: {e}"))?;
    {
        let pix = format
            .try_mut::<PixFormat>()
            .ok_or("device does not report a single-plane capture format")?;
        pix.set_width(spec.width);
        pix.set_height(spec.height);
        pix.set_pixel_format(FourCc::Mjpeg);
    }
    device
        .set_format(&mut format)
        .map_err(|e| format!("cannot set {}x{} MJPG: {e}", spec.width, spec.height))?;
    let pix = format.try_ref::<PixFormat>().ok_or("format changed type")?;
    if pix.width() != spec.width
        || pix.height() != spec.height
        || pix.pixel_format() != FourCc::Mjpeg
    {
        return Err(format!(
            "camera negotiated {}x{} {} instead of {}x{} MJPG",
            pix.width(),
            pix.height(),
            pix.pixel_format(),
            spec.width,
            spec.height
        ));
    }

    let mut param = device
        .param(BufferType::VideoCapture)
        .map_err(|e| format!("cannot read frame rate: {e}"))?;
    if let Some(capture) = param.try_mut::<CaptureParm>() {
        let mut interval = capture.time_per_frame();
        interval.set_numerator(1);
        interval.set_denominator(spec.fps);
        capture.set_time_per_frame(interval);
        device
            .set_param(&mut param)
            .map_err(|e| format!("cannot set {} FPS: {e}", spec.fps))?;
    }

    // Exposure and white balance are best effort: not every camera has them.
    let set = |id: CtrlId, apply: &dyn Fn(&mut Value<&linux_video::Control>)| -> bool {
        if let Ok(control) = device.control(id) {
            let mut value = Value::from(&control);
            if device.get_control(&mut value).is_ok() {
                apply(&mut value);
                return device.set_control(&value).is_ok();
            }
        }
        false
    };
    let set_int = |id: CtrlId, to: i32| {
        set(id, &|v| {
            if let Some(value) = v.try_mut::<i32>() {
                *value = to;
            }
        })
    };
    let set_menu = |id: CtrlId, to: u32| {
        set(id, &|v| {
            if let Some(value) = v.try_mut::<u32>() {
                *value = to;
            }
        })
    };
    let range = |id: CtrlId| {
        device
            .control(id)
            .ok()
            .map(|c| (c.min() as i32, c.max() as i32))
    };
    // Without a configured exposure, OcheCore picks exposure and gain itself
    // (see `tune`), unless the camera lacks the controls for it.
    let limits = match (
        spec.exposure,
        range(CtrlId::ExposureAbsolute),
        range(CtrlId::Gain),
    ) {
        (None, Some(exposure), Some(gain)) if gain.0 < gain.1 => {
            let mains_hz = device
                .control(CtrlId::PowerLineFrequency)
                .ok()
                .and_then(|control| {
                    let mut value = Value::from(&control);
                    device.get_control(&mut value).ok()?;
                    value.try_ref::<u32>().copied()
                })
                .map_or(0, |mode| match mode {
                    1 => 50,
                    2 => 60,
                    _ => 0,
                });
            let unit_us = usb_id(&spec.device).map_or(100, |(vendor, product)| {
                tune::exposure_unit_us(vendor, product)
            });
            Some(tune::Limits {
                exposure,
                gain,
                fps: spec.fps,
                mains_hz,
                unit_us,
            })
        }
        _ => None,
    };
    let manual = limits.is_some() || spec.exposure.is_some();
    let by_hand = || {
        let ok = set_menu(CtrlId::ExposureAuto, 1);
        // A fixed frame rate: the camera must not lengthen frames in the dark.
        set(CtrlId::ExposureAutoPriority, &|v| {
            if let Some(on) = v.try_mut::<bool>() {
                *on = false;
            }
        });
        ok
    };
    let mut tuned = manual && by_hand();
    if let (true, Some(exposure)) = (tuned, spec.exposure) {
        set_int(CtrlId::ExposureAbsolute, exposure as i32);
        tuned = false;
    }
    let limits = limits.filter(|_| tuned);
    if spec.exposure.is_none() {
        // The camera's own, until (and unless) the search takes over.
        set_menu(CtrlId::ExposureAuto, 3); // aperture priority
    }
    let sharpening = device
        .control(CtrlId::Sharpness)
        .ok()
        .map(|c| ((c.min() as i32, c.max() as i32), c.default() as i32));
    let apply = |setting: tune::Setting| {
        set_int(CtrlId::ExposureAbsolute, setting.exposure);
        set_int(CtrlId::Gain, setting.gain);
    };
    // Frames the camera's own automatics run before a search, so that its
    // white balance settles; see `tune`.
    let own_frames = (f64::from(spec.fps) * tune::SETTLE_SECONDS).ceil() as u32;
    set(CtrlId::AutoWhiteBalance, &|v| {
        if let Some(on) = v.try_mut::<bool>() {
            *on = true;
        }
    });

    let mut tuner = limits.map(tune::Tuner::new);
    // Frames left to the camera's own automatics before the search.
    let mut own = if tuner.is_some() { own_frames } else { 0 };
    // Frames still showing the previous setting after a change.
    let mut settling = SETTLE_FRAMES;
    // Since when the board has looked far brighter or darker than tuned.
    let mut drifting: Option<f64> = None;

    let stream = device
        .stream::<In, Mmap>(ContentType::Video, 4)
        .map_err(|e| format!("cannot start streaming: {e}"))?;
    let mut pacer = Pacer::new(spec.analysis_hz.min(spec.fps));
    if let Ok(mut status) = shared.status.lock() {
        status.state = CameraState::Starting;
        status.error = None;
    }
    while !shared.stop.load(Ordering::Relaxed) {
        let buffer = stream.next().map_err(|e| format!("capture stopped: {e}"))?;
        if let Ok(mut last) = shared.last_frame.lock() {
            *last = Some(Instant::now());
        }
        let buffer = buffer.lock();
        let timestamp = buffer.timestamp::<Duration>().as_secs_f64();
        let jpeg: &[u8] = buffer.as_ref();
        if let Ok(mut latest) = shared.latest_jpeg.lock() {
            let latest = latest.get_or_insert_with(Vec::new);
            latest.clear();
            latest.extend_from_slice(jpeg);
        }
        let fps = pacer.frame(timestamp);
        if own > 0 {
            own -= 1;
            if own == 0
                && let Some(search) = &tuner
            {
                by_hand();
                apply(search.trying());
                settling = SETTLE_FRAMES;
            }
            continue;
        }
        if settling > 0 {
            settling -= 1;
            continue;
        }
        if let Some(search) = &mut tuner {
            // Nothing is analysed while the setting is searched: the camera is
            // still starting, and the picture changes with every step.
            let Some(seen) = GrayImage::decode_jpeg(jpeg)
                .ok()
                .and_then(|luma| tune::Brightness::of(luma.width, luma.height, &luma.data))
            else {
                continue;
            };
            match search.measured(seen) {
                Some(tune::Tuned { setting, light }) => {
                    apply(setting);
                    let limits = limits.unwrap_or_else(|| unreachable!("searching needs limits"));
                    if let Some((range, default)) = sharpening {
                        set_int(
                            CtrlId::Sharpness,
                            tune::sharpness(setting.gain, limits.gain, range, default),
                        );
                    }
                    eprintln!(
                        "Camera {}: exposure {:.1} ms, gain {} of {}, brightness {:.0}{}",
                        spec.slot,
                        f64::from(setting.exposure) * f64::from(limits.unit_us) / 1000.0,
                        setting.gain,
                        limits.gain.1,
                        seen.mean,
                        match light {
                            tune::Light::Fine => "",
                            tune::Light::TooDark => {
                                "; still dark at the longest exposure and the highest gain: more light on the board helps"
                            }
                            tune::Light::TooBright => "; still bright at the shortest exposure",
                        }
                    );
                    tuner = None;
                }
                None => apply(search.trying()),
            }
            settling = SETTLE_FRAMES;
            continue;
        }
        if let Some(fps) = fps
            && let Ok(mut status) = shared.status.lock()
        {
            status.state = CameraState::Streaming;
            status.fps = fps;
            status.error = None;
        }
        if pacer.due(timestamp) {
            // A corrupt frame is skipped; the next one is due soon.
            if let Ok(luma) = GrayImage::decode_jpeg(jpeg) {
                if let Some(limits) = limits {
                    // A light switched on or off: search the setting again.
                    let far = tune::Brightness::of(luma.width, luma.height, &luma.data)
                        .is_some_and(|seen| tune::drifted(seen.mean));
                    drifting = far.then(|| drifting.unwrap_or(timestamp));
                    if drifting.is_some_and(|since| timestamp - since >= tune::DRIFT_SECONDS) {
                        // The camera's own automatics first, for its white balance.
                        set_menu(CtrlId::ExposureAuto, 3);
                        tuner = Some(tune::Tuner::new(limits));
                        own = own_frames;
                        drifting = None;
                        continue;
                    }
                }
                match samples.try_send(Sample {
                    slot: spec.slot,
                    timestamp,
                    luma,
                }) {
                    Ok(()) | Err(TrySendError::Full(_)) => {}
                    Err(TrySendError::Disconnected(_)) => return Ok(()),
                }
            }
        }
    }
    Ok(())
}

/// A camera's USB vendor and product, from sysfs.
#[cfg(target_os = "linux")]
fn usb_id(device: &str) -> Option<(u16, u16)> {
    let node = std::fs::canonicalize(device).ok()?;
    let name = node.file_name()?.to_str()?;
    let interface = std::fs::canonicalize(format!("/sys/class/video4linux/{name}/device")).ok()?;
    let usb = interface.parent()?;
    let read = |file: &str| {
        let text = std::fs::read_to_string(usb.join(file)).ok()?;
        u16::from_str_radix(text.trim(), 16).ok()
    };
    Some((read("idVendor")?, read("idProduct")?))
}

/// Frames skipped after a change of exposure or gain, which a camera applies
/// one or two frames late.
#[cfg(target_os = "linux")]
const SETTLE_FRAMES: u32 = 4;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pacer_selects_frames_at_the_analysis_rate() {
        let mut pacer = Pacer::new(10);
        let chosen = (0..90).filter(|i| pacer.due(f64::from(*i) / 30.0)).count();
        assert_eq!(chosen, 30, "3 s at 30 FPS analysed at 10 Hz");
    }

    #[test]
    fn pacer_recovers_after_a_gap_without_a_burst() {
        let mut pacer = Pacer::new(10);
        assert!(pacer.due(0.0));
        assert!(pacer.due(5.0), "first frame after a long gap");
        assert!(!pacer.due(5.033));
        assert!(pacer.due(5.1));
    }

    #[test]
    fn pacer_reports_delivered_fps_every_two_seconds() {
        let mut pacer = Pacer::new(10);
        let reports: Vec<f64> = (0..=150)
            .filter_map(|i| pacer.frame(f64::from(i) / 30.0))
            .collect();
        assert_eq!(reports.len(), 2);
        assert!((reports[0] - 30.0).abs() < 0.01);
    }

    #[test]
    fn missing_device_reports_an_error_status() {
        let (tx, _rx) = std::sync::mpsc::sync_channel(1);
        let camera = Camera::start(
            CameraSpec {
                slot: 2,
                device: String::new(),
                width: 640,
                height: 480,
                fps: 30,
                exposure: None,
                analysis_hz: 10,
            },
            tx,
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        while camera.status().state != CameraState::Error && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let status = camera.status();
        assert_eq!(status.state, CameraState::Error);
        assert!(status.error.unwrap().contains("no device"));
    }
}
