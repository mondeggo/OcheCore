//! Native protocol types. Autodarts compatibility will live in a separate adapter.
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    net::IpAddr,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub mod board;

pub const CONFIG_VERSION: u32 = 1;
pub const DEFAULT_PORT: u16 = 5180;
pub const HISTORY_LIMIT: usize = 64;
/// Cameras needed to score: one camera sees a dart only as a line along its
/// shaft, so an impact needs lines from at least two. Configurations may hold
/// fewer (demo and control-only boards need none); setup asks for this many.
pub const MIN_SCORING_CAMERAS: usize = 2;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub schema_version: u32,
    pub board: Board,
    pub server: ServerConfig,
    pub detection: DetectionConfig,
    pub cameras: Vec<CameraConfig>,
    #[serde(default)]
    pub debug: DebugConfig,
}

/// Diagnostics kept on the daemon's machine; saving is off by default.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DebugConfig {
    /// Save each corrected dart, with the cameras' pictures and what the
    /// detector saw, to the `debug` folder beside the configuration.
    #[serde(default)]
    pub save_corrections: bool,
    /// Newest saved corrections to keep: one of [`KEEP_CORRECTIONS`], or 0 to
    /// keep them all (the folder then grows without limit).
    #[serde(default = "default_keep_corrections")]
    pub keep_corrections: u32,
}

/// Choices for [`DebugConfig::keep_corrections`]; 0 keeps all.
pub const KEEP_CORRECTIONS: [u32; 4] = [50, 100, 200, 0];

fn default_keep_corrections() -> u32 {
    200
}

impl Default for DebugConfig {
    fn default() -> Self {
        Self {
            save_corrections: false,
            keep_corrections: default_keep_corrections(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Board {
    pub id: Uuid,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    pub bind: IpAddr,
    pub port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DetectionConfig {
    pub speed: Speed,
    /// Zero disables standby. Status polling does not count as activity.
    pub standby_seconds: u64,
    /// Score darts with each camera's tip point as well as its dart line.
    /// Both are worked out for every dart either way, and compared in
    /// [`Accuracy::methods`]; this chooses the one reported.
    #[serde(default)]
    pub tip_points: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Speed {
    VeryLow,
    Low,
    Default,
    High,
    VeryHigh,
}

impl Speed {
    pub const ALL: [Self; 5] = [
        Self::VeryLow,
        Self::Low,
        Self::Default,
        Self::High,
        Self::VeryHigh,
    ];

    /// Frames analysed per second per camera, capped by the camera's FPS.
    /// Decoding one 1280x720 frame took about 17 ms on a Raspberry Pi 4 core
    /// (measured 2026-10-30), so the default of 10 per camera costs roughly
    /// half a core with three cameras.
    pub fn analysis_hz(self) -> u32 {
        match self {
            Self::VeryLow => 3,
            Self::Low => 5,
            Self::Default => 10,
            Self::High => 15,
            Self::VeryHigh => 30,
        }
    }

    /// How long every camera must be still before a scene is scored. A dart
    /// is reported this long after it stops moving, so this, not the analysis
    /// rate, sets most of the delay: with 1.0 s at every speed, the installed
    /// board took a median 1.69 s from first motion to score over 11 darts
    /// (2026-11-06). Waiting shorter scores sooner but risks taking a pause (a
    /// hand stopping during takeout, a flight still settling) for a new scene.
    /// Each wait still holds about five analysed frames, the reference
    /// average. Not yet replayed on the recordings.
    pub fn still_seconds(self) -> f64 {
        match self {
            Self::VeryLow => 1.0,
            Self::Low => 0.8,
            Self::Default => 0.5,
            Self::High => 0.4,
            Self::VeryHigh => 0.3,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::VeryLow => "very_low",
            Self::Low => "low",
            Self::Default => "default",
            Self::High => "high",
            Self::VeryHigh => "very_high",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CameraConfig {
    pub slot: u8,
    /// A requested persistent device path, not a verified capture assignment.
    pub device: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub rotation: u16,
    /// Manual exposure in the camera's units (100 µs by UVC, 50 µs on the HBV OV2710); `None` lets OcheCore fix exposure and
    /// gain when the camera starts. Detection compares frames, so a fixed
    /// exposure avoids false changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exposure: Option<u32>,
    /// Pixel near the 20 segment, which orients the first calibration. Later
    /// calibrations reuse the previous orientation when this is unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<[f64; 2]>,
}

impl CameraConfig {
    pub fn new(slot: u8) -> Self {
        Self {
            slot,
            device: String::new(),
            width: 1280,
            height: 720,
            fps: 30,
            rotation: 0,
            exposure: None,
            hint: None,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_VERSION,
            board: Board {
                id: Uuid::new_v4(),
                name: "My dartboard".into(),
            },
            server: ServerConfig {
                bind: IpAddr::from([127, 0, 0, 1]),
                port: DEFAULT_PORT,
            },
            detection: DetectionConfig {
                speed: Speed::Default,
                standby_seconds: 900,
                tip_points: false,
            },
            cameras: (1..=MIN_SCORING_CAMERAS as u8)
                .map(CameraConfig::new)
                .collect(),
            debug: DebugConfig::default(),
        }
    }
}

impl Config {
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != CONFIG_VERSION {
            return Err(format!(
                "unsupported configuration schema {}; expected {CONFIG_VERSION}",
                self.schema_version
            ));
        }
        if self.board.id.is_nil() {
            return Err("board.id must not be nil".into());
        }
        if self.board.name.trim().is_empty()
            || self.board.name.chars().count() > 80
            || self.board.name.chars().any(char::is_control)
        {
            return Err("board.name must contain 1–80 printable characters".into());
        }
        if self.server.port == 0 {
            return Err("server.port must be between 1 and 65535".into());
        }
        if ![0, 300, 600, 900, 1800, 3600].contains(&self.detection.standby_seconds) {
            return Err("detection.standby_seconds must be 0, 300, 600, 900, 1800, or 3600".into());
        }
        if !KEEP_CORRECTIONS.contains(&self.debug.keep_corrections) {
            return Err("debug.keep_corrections must be 50, 100, 200, or all (0)".into());
        }
        if !(1..=4).contains(&self.cameras.len()) {
            return Err("configure between one and four camera slots".into());
        }
        let mut devices = HashSet::new();
        for (index, camera) in self.cameras.iter().enumerate() {
            if camera.slot as usize != index + 1 {
                return Err("camera slots must be contiguous and ordered from 1".into());
            }
            if camera.device.len() > 512 || camera.device.chars().any(char::is_control) {
                return Err("camera device must be a printable path of at most 512 bytes".into());
            }
            if !camera.device.is_empty() && !devices.insert(&camera.device) {
                return Err("the same device path cannot be assigned to multiple slots".into());
            }
            if camera.width == 0
                || camera.height == 0
                || camera.width > 8192
                || camera.height > 8192
                || !(1..=240).contains(&camera.fps)
            {
                return Err(
                    "camera dimensions must be 1–8192 and FPS 1–240 (requested modes only)".into(),
                );
            }
            if ![0, 90, 180, 270].contains(&camera.rotation) {
                return Err("camera rotation must be 0, 90, 180, or 270".into());
            }
            if camera.exposure.is_some_and(|e| !(2..=10_000).contains(&e)) {
                return Err(
                    "camera exposure must be auto or 2–10000 (the camera's units, usually 100 µs)"
                        .into(),
                );
            }
            // Not bounded by the resolution: changing the resolution must not make
            // an otherwise valid configuration unsavable.
            if camera
                .hint
                .is_some_and(|[x, y]| !(x.is_finite() && y.is_finite() && x >= 0.0 && y >= 0.0))
            {
                return Err("camera hint must be a pixel position x,y".into());
            }
        }
        Ok(())
    }

    /// Build a validated candidate; never mutate the live configuration on error.
    pub fn changed(&self, change: &ConfigChange) -> Result<Self, String> {
        let mut next = self.clone();
        let value = change.value.as_str();
        match change.key.as_str() {
            "board.name" => next.board.name = value.trim().into(),
            "server.bind" => {
                next.server.bind = value.parse().map_err(|_| "invalid IP listen address")?
            }
            "server.port" => next.server.port = value.parse().map_err(|_| "invalid port")?,
            "detection.speed" => {
                next.detection.speed = Speed::ALL
                    .into_iter()
                    .find(|s| s.as_str() == value)
                    .ok_or("unknown speed preset")?
            }
            "debug.keep_corrections" => {
                next.debug.keep_corrections = match value.trim() {
                    "all" => 0,
                    v => v.parse().map_err(|_| "use 50, 100, 200 or all")?,
                }
            }
            "debug.save_corrections" => next.debug.save_corrections = switch(value)?,
            "detection.tip_points" => next.detection.tip_points = switch(value)?,
            "detection.standby_seconds" => {
                next.detection.standby_seconds =
                    value.parse().map_err(|_| "invalid standby timeout")?
            }
            "cameras.count" => {
                let count: usize = value.parse().map_err(|_| "invalid camera count")?;
                if !(1..=4).contains(&count) {
                    return Err("camera count must be 1–4".into());
                }
                next.cameras.resize_with(count, || CameraConfig::new(1));
                for (index, camera) in next.cameras.iter_mut().enumerate() {
                    camera.slot = index as u8 + 1;
                }
            }
            key if key.starts_with("cameras.") => {
                let parts: Vec<_> = key.split('.').collect();
                if parts.len() != 3 {
                    return Err("use cameras.<slot>.<field>".into());
                }
                let slot: usize = parts[1].parse().map_err(|_| "invalid camera slot")?;
                let camera = slot
                    .checked_sub(1)
                    .and_then(|i| next.cameras.get_mut(i))
                    .ok_or("camera slot is not configured")?;
                match parts[2] {
                    "device" => camera.device = value.into(),
                    "width" => camera.width = value.parse().map_err(|_| "invalid width")?,
                    "height" => camera.height = value.parse().map_err(|_| "invalid height")?,
                    "resolution" => {
                        let (width, height) = value.split_once('x').ok_or("use WIDTHxHEIGHT")?;
                        camera.width = width.parse().map_err(|_| "invalid width")?;
                        camera.height = height.parse().map_err(|_| "invalid height")?;
                    }
                    "fps" => camera.fps = value.parse().map_err(|_| "invalid FPS")?,
                    "rotation" => {
                        camera.rotation = value.parse().map_err(|_| "invalid rotation")?
                    }
                    "exposure" => {
                        camera.exposure = match value.trim() {
                            "" | "auto" => None,
                            v => Some(v.parse().map_err(|_| "use auto or a number")?),
                        }
                    }
                    "hint" => {
                        camera.hint = match value.trim() {
                            "" | "none" => None,
                            v => {
                                let (x, y) = v.split_once(',').ok_or("use x,y in pixels")?;
                                Some([
                                    x.trim().parse().map_err(|_| "invalid hint x")?,
                                    y.trim().parse().map_err(|_| "invalid hint y")?,
                                ])
                            }
                        }
                    }
                    _ => return Err("unknown camera field".into()),
                }
            }
            _ => return Err("unknown or read-only configuration key".into()),
        }
        next.validate()?;
        Ok(next)
    }
}

/// An on/off setting's value.
fn switch(value: &str) -> Result<bool, String> {
    match value.trim() {
        "true" | "on" | "1" => Ok(true),
        "false" | "off" | "0" => Ok(false),
        _ => Err("use true or false".into()),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigChange {
    pub key: String,
    pub value: String,
    /// Optional optimistic concurrency check for interactive editors.
    pub expected_revision: Option<u64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ServiceState {
    Stopped,
    Running,
    Standby,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Controls only; cameras are never opened.
    ControlOnly,
    Demo,
    /// Cameras are captured while running and darts are detected when calibrated.
    Live,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SceneState {
    Unknown,
    Empty,
    DartsPresent,
    PartialTakeout,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Throw {
    pub label: String,
    pub score: u16,
    pub synthetic: bool,
    #[serde(default)]
    pub corrected: bool,
    /// A dart was seen but its position could not be determined reliably;
    /// it scores 0 until corrected.
    #[serde(default)]
    pub uncertain: bool,
    /// Why the position could not be determined, with what each camera saw.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncertainty: Option<String>,
    /// Where the dart is on the board plane (mm, +y toward the 20): where the
    /// detector placed it, or where a correction put it. `None` when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<[f64; 2]>,
}

impl Throw {
    pub fn synthetic(label: &str) -> Result<Self, String> {
        let label = label.trim().to_uppercase();
        let score = match label.as_str() {
            "MISS" => 0,
            "SB" => 25,
            "DB" => 50,
            _ => {
                let (prefix, rest) = label
                    .split_at_checked(1)
                    .ok_or("use S1–S20, D1–D20, T1–T20, SB, DB, or MISS")?;
                let multiplier = match prefix {
                    "S" => 1,
                    "D" => 2,
                    "T" => 3,
                    _ => return Err("invalid dart label".into()),
                };
                let segment: u16 = rest.parse().map_err(|_| "invalid dart segment")?;
                if !(1..=20).contains(&segment) {
                    return Err("dart segment must be 1–20".into());
                }
                segment * multiplier
            }
        };
        Ok(Self {
            label,
            score,
            synthetic: true,
            corrected: false,
            uncertain: false,
            uncertainty: None,
            position: None,
        })
    }
}

/// How the live detector's darts fared since the counter was last reset: each
/// one it reported is right, corrected to another label, or uncertain (`?`).
/// Synthetic darts never count.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Accuracy {
    /// Darts the detector reported, including uncertain ones.
    pub darts: u64,
    /// Of those, darts an operator corrected to a different label.
    pub corrected: u64,
    /// Of those, darts reported as uncertain (`?`).
    pub uncertain: u64,
    /// When counting started; 0 when unknown.
    pub since_unix_ms: u64,
    /// The same darts as scored by the dart lines alone and with tip points.
    #[serde(default)]
    pub methods: MethodComparison,
}

/// How the live detector's darts would have scored by each method, whichever
/// one was reported. A dart counts once its visit ends (takeout or reset),
/// when no more corrections can come: its true label is then the reported
/// one, or the operator's correction. The operator only sees the reported
/// method's label, so an error both methods make alike goes unnoticed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MethodComparison {
    /// Darts whose true label is known.
    pub darts: u64,
    /// Of those, darts the dart lines alone scored right.
    pub lines_right: u64,
    /// Of those, darts the lines with tip points scored right.
    pub tips_right: u64,
    /// Of those, darts the two methods scored differently.
    pub disagreed: u64,
    /// Uncertain darts left uncorrected: the true label is unknown, so they
    /// are not in `darts`.
    pub unjudged: u64,
    /// Time the tip points added, summed over `timed` darts, in microseconds.
    pub tip_micros: u64,
    pub timed: u64,
}

impl MethodComparison {
    /// Whole percentages of `darts` each method scored right, lines first.
    pub fn percents(&self) -> Option<(u64, u64)> {
        let percent = |right: u64| (right * 200 + self.darts) / (self.darts * 2);
        (self.darts > 0).then(|| (percent(self.lines_right), percent(self.tips_right)))
    }

    /// Mean time the tip points added per dart, in milliseconds.
    pub fn tip_ms(&self) -> Option<f64> {
        (self.timed > 0).then(|| self.tip_micros as f64 / self.timed as f64 / 1000.0)
    }

    /// One line, for example
    /// `lines 95% · with tip points 97% · of 60 darts · 3 disagreed · +0.04 ms`.
    pub fn summary(&self) -> String {
        let Some((lines, tips)) = self.percents() else {
            return "no finished visits yet".into();
        };
        let mut text = format!(
            "lines {lines}% · with tip points {tips}% · of {} darts · {} disagreed",
            self.darts, self.disagreed
        );
        if self.unjudged > 0 {
            text.push_str(&format!(" · {} uncertain left out", self.unjudged));
        }
        if let Some(ms) = self.tip_ms() {
            text.push_str(&format!(" · +{ms:.2} ms per dart"));
        }
        text
    }
}

impl Accuracy {
    pub fn starting_now() -> Self {
        Self {
            since_unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis().min(u64::MAX as u128) as u64),
            ..Self::default()
        }
    }

    /// Darts kept as the detector scored them.
    pub fn right(&self) -> u64 {
        self.darts.saturating_sub(self.corrected + self.uncertain)
    }

    /// Right darts as a whole percentage of all darts, halves rounded up as
    /// the browser UI rounds them; `None` before the first dart.
    pub fn percent(&self) -> Option<u64> {
        (self.darts > 0).then(|| (self.right() * 200 + self.darts) / (self.darts * 2))
    }

    /// One line, for example `95% · 57 of 60 right · 2 corrected · 1 uncertain`.
    pub fn summary(&self) -> String {
        match self.percent() {
            None => "no detected darts yet".into(),
            Some(percent) => format!(
                "{percent}% · {} of {} right · {} corrected · {} uncertain",
                self.right(),
                self.darts,
                self.corrected,
                self.uncertain
            ),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Start,
    Stop,
    Reset,
    Wake,
    DemoThrow {
        label: String,
        /// Where the synthetic dart landed (mm, +y toward the 20), when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        position: Option<[f64; 2]>,
    },
    DemoTakeout {
        remaining: u8,
    },
    Calibrate {
        camera: Option<u8>,
    },
    /// Remember the empty board before a dart is thrown at the 20.
    OrientBegin,
    /// Find that dart in every camera and store each camera's 20 hint.
    OrientFinish,
    CorrectThrow {
        dart: u8,
        label: String,
        expected_revision: u64,
        expected_session_id: Uuid,
        /// Where the dart really is (mm, +y toward the 20), when the operator
        /// pointed at it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        position: Option<[f64; 2]>,
    },
    /// Start the accuracy counter again from zero.
    ResetAccuracy,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CameraInventory {
    pub devices: Vec<CameraDevice>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CameraDevice {
    pub path: String,
    pub aliases: Vec<String>,
    pub name: String,
    pub modes: Vec<CameraMode>,
    pub error: Option<String>,
}

impl CameraDevice {
    pub fn matches(&self, path: &str) -> bool {
        self.path == path || self.aliases.iter().any(|alias| alias == path)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CameraMode {
    pub width: u32,
    pub height: u32,
    pub pixel_format: String,
    pub fps: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Capabilities {
    pub capture: bool,
    pub calibration: bool,
    pub vision: bool,
    pub autodarts_compatibility: bool,
    pub synthetic_input: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub api_version: u32,
    /// OcheCore's release version, such as `0.1.5`.
    #[serde(default)]
    pub version: String,
    pub config: Config,
    pub session_id: Uuid,
    pub revision: u64,
    pub sequence: u64,
    pub uptime_ms: u64,
    pub state: ServiceState,
    pub scene: SceneState,
    pub mode: Mode,
    pub throws: Vec<Throw>,
    /// Unknown until a capture backend can observe the board; simulated in demo.
    pub physical_darts: Option<u8>,
    pub capabilities: Capabilities,
    pub listening_on: String,
    pub restart_required: bool,
    /// The listen address is set outside OcheCore, by a container's port
    /// mapping, so `server.bind` and `server.port` are read only.
    #[serde(default)]
    pub listener_fixed: bool,
    #[serde(default)]
    pub cameras: Vec<CameraStatus>,
    #[serde(default)]
    pub calibration: Option<CalibrationRecord>,
    /// The cameras see movement: a hand, a thrown dart, or a scene still settling.
    #[serde(default)]
    pub motion: bool,
    #[serde(default)]
    pub accuracy: Accuracy,
    /// The daemon's own CPU and memory use; `None` where they cannot be read
    /// (outside Linux). Not published as an event.
    #[serde(default)]
    pub resources: Option<Resources>,
    /// Cameras that cannot see the board's segments (light off, lens
    /// covered); while any is listed nothing is judged and scene is unknown.
    #[serde(default)]
    pub blind_cameras: Vec<u8>,
}

/// What the daemon process uses, all its threads included.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Resources {
    /// CPU time over the last second as a percentage of one core, as `top`
    /// shows it: up to 400 on four cores. `None` until a second sample.
    pub cpu_percent: Option<f64>,
    /// Resident memory (RSS) in bytes.
    pub memory_bytes: u64,
}

/// How a consumer should present a [`BoardActivity`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityLevel {
    /// Nothing is running, by choice.
    Idle,
    /// Working or waiting for the scene to settle.
    Busy,
    /// Ready to score.
    Ready,
    /// Something needs the user's attention.
    Attention,
    /// Something is wrong.
    Problem,
}

/// What the board is doing, as a short label and an explanation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardActivity {
    pub level: ActivityLevel,
    pub label: &'static str,
    pub detail: String,
}

impl Snapshot {
    /// Camera slots that have a device but no way to find the 20: no stored
    /// hint and no calibration made with the current settings.
    pub fn cameras_needing_orientation(&self) -> Vec<u8> {
        self.config
            .cameras
            .iter()
            .filter(|c| !c.device.is_empty() && c.hint.is_none())
            .filter(|c| {
                self.calibration
                    .as_ref()
                    .is_none_or(|record| record.for_camera(c).is_none())
            })
            .map(|c| c.slot)
            .collect()
    }

    /// The board's state in the terms a player cares about, derived from the
    /// service state, camera status, calibration and scene.
    pub fn activity(&self) -> BoardActivity {
        let make = |level, label, detail: &str| BoardActivity {
            level,
            label,
            detail: detail.into(),
        };
        match self.mode {
            Mode::ControlOnly => {
                return make(
                    ActivityLevel::Idle,
                    "CONTROLS ONLY",
                    "cameras are not used in this mode",
                );
            }
            Mode::Demo => {}
            Mode::Live => {}
        }
        match self.state {
            ServiceState::Stopped => {
                return make(
                    ActivityLevel::Idle,
                    "STOPPED",
                    "press Start to open the cameras",
                );
            }
            ServiceState::Standby => {
                return make(
                    ActivityLevel::Idle,
                    "STANDBY",
                    "cameras are closed; press Wake",
                );
            }
            ServiceState::Running => {}
        }
        if self.mode == Mode::Live {
            let assigned: Vec<&CameraConfig> = self
                .config
                .cameras
                .iter()
                .filter(|c| !c.device.is_empty())
                .collect();
            if assigned.is_empty() {
                return make(
                    ActivityLevel::Attention,
                    "NEEDS SETUP",
                    "assign a device to each camera",
                );
            }
            for camera in &assigned {
                let status = self.cameras.iter().find(|s| s.slot == camera.slot);
                if let Some(status) = status.filter(|s| s.state == CameraState::Error) {
                    return BoardActivity {
                        level: ActivityLevel::Problem,
                        label: "ERROR",
                        detail: format!(
                            "camera {}: {}",
                            camera.slot,
                            status.error.as_deref().unwrap_or("unknown error")
                        ),
                    };
                }
            }
            for camera in &assigned {
                let streaming = self
                    .cameras
                    .iter()
                    .any(|s| s.slot == camera.slot && s.state == CameraState::Streaming);
                if !streaming {
                    return BoardActivity {
                        level: ActivityLevel::Busy,
                        label: "STARTING",
                        detail: format!("waiting for camera {}", camera.slot),
                    };
                }
            }
            if !self.cameras_needing_orientation().is_empty() {
                return make(
                    ActivityLevel::Attention,
                    "NEEDS SETUP",
                    "press Calibrate all; you will be asked to throw one dart at the 20",
                );
            }
            if !self.capabilities.calibration {
                return make(
                    ActivityLevel::Attention,
                    "NEEDS CALIBRATION",
                    "empty the board and press Calibrate all",
                );
            }
            if !self.capabilities.vision {
                return make(
                    ActivityLevel::Attention,
                    "NEEDS CALIBRATION",
                    "at least two calibrated cameras are needed to score",
                );
            }
            if self.motion {
                return make(
                    ActivityLevel::Busy,
                    "MOTION",
                    "waiting for the scene to settle",
                );
            }
            if !self.blind_cameras.is_empty() {
                let slots: Vec<String> = self.blind_cameras.iter().map(u8::to_string).collect();
                return BoardActivity {
                    level: ActivityLevel::Attention,
                    label: "TOO DARK",
                    detail: format!(
                        "camera {} cannot see the board; turn on the light",
                        slots.join(", ")
                    ),
                };
            }
        }
        let on_board = self
            .physical_darts
            .map_or(String::new(), |n| format!("{n} on the board"));
        match self.scene {
            SceneState::PartialTakeout => make(
                ActivityLevel::Busy,
                "TAKING OUT",
                "darts are being removed; finish clearing the board",
            ),
            SceneState::DartsPresent if self.throws.len() >= 3 => make(
                ActivityLevel::Attention,
                "TAKE OUT DARTS",
                "the visit is complete; remove the darts",
            ),
            // A reset clears the visit, not the board: the demo takes no
            // fourth dart until they are taken out.
            SceneState::DartsPresent
                if self.mode == Mode::Demo && self.physical_darts.unwrap_or(0) >= 3 =>
            {
                make(
                    ActivityLevel::Attention,
                    "TAKE OUT DARTS",
                    "three darts are still on the board; take them out",
                )
            }
            // Seen on the board but never thrown: the board was not empty when
            // the cameras started, and nothing counts until it is.
            SceneState::DartsPresent
                if self.mode == Mode::Live
                    && self.throws.is_empty()
                    && self.physical_darts.is_none() =>
            {
                make(
                    ActivityLevel::Attention,
                    "CLEAR THE BOARD",
                    "something is on the board; clear it to start scoring",
                )
            }
            SceneState::DartsPresent => BoardActivity {
                level: ActivityLevel::Ready,
                label: "READY",
                detail: on_board,
            },
            SceneState::Empty => make(ActivityLevel::Ready, "READY", "board empty"),
            SceneState::Unknown => make(
                ActivityLevel::Busy,
                "STARTING",
                "waiting for the first still scene",
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CameraState {
    Off,
    Starting,
    Streaming,
    Error,
}

/// Live state of one camera slot.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CameraStatus {
    pub slot: u8,
    pub state: CameraState,
    /// Delivered frames per second over the last few seconds.
    pub fps: f64,
    pub error: Option<String>,
}

pub const CALIBRATION_VERSION: u32 = 1;

/// Measured board and per-camera mappings, bound to the camera settings
/// they were made with.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CalibrationRecord {
    pub schema_version: u32,
    pub created_unix_ms: u64,
    /// Wire-centre radii in millimetres.
    pub board: board::BoardDimensions,
    pub cameras: Vec<CameraCalibration>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CameraCalibration {
    pub slot: u8,
    pub device: String,
    pub width: u32,
    pub height: u32,
    pub rotation: u16,
    /// Image-to-board homography, applied to pixels after `lens_k` has
    /// undistorted them (pixels to millimetres).
    pub to_board: [[f64; 3]; 3],
    /// RMS distance of detected wire points from the fitted board, in mm.
    pub wire_rms_mm: f64,
    pub wire_points: usize,
    /// Radial lens distortion: a pixel at radius `r` from the image centre,
    /// over the image width, is undistorted by scaling its offset by
    /// `1 + lens_k·r²` (`oche_calibration::Lens`). 0 for calibrations saved
    /// before the lens was modelled.
    #[serde(default)]
    pub lens_k: f64,
    /// RMS distance (mm) of the colour-band treble anchors from a fit made on
    /// the double anchors alone; see [`MAX_TREBLE_HOLDOUT_MM`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub treble_holdout_mm: Option<f64>,
}

/// Largest accepted [`CameraCalibration::lens_k`]: undistortion then moves the
/// middle of an image side edge by an eighth of its radius, far beyond any
/// lens seen so far. Larger means the fit went wrong.
pub const MAX_LENS_K: f64 = 0.5;

/// A calibration is refused when the colour-band treble anchors miss a
/// doubles-only fit by more than this RMS: the rings were then probably
/// misidentified. The three cameras of the 2026-10-29 recording gave 1.86 to
/// 2.25 mm (docs/discovery.md); this is over twice the worst of them.
pub const MAX_TREBLE_HOLDOUT_MM: f64 = 5.0;

impl CalibrationRecord {
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != CALIBRATION_VERSION {
            return Err(format!(
                "unsupported calibration schema {}; expected {CALIBRATION_VERSION}",
                self.schema_version
            ));
        }
        self.board.validate()?;
        if self.cameras.is_empty() || self.cameras.len() > 4 {
            return Err("calibration must cover one to four cameras".into());
        }
        if self.cameras.iter().any(|c| {
            c.to_board.iter().flatten().any(|v| !v.is_finite())
                || !c.wire_rms_mm.is_finite()
                || !c.lens_k.is_finite()
        }) {
            return Err("calibration contains non-finite values".into());
        }
        if let Some(camera) = self.cameras.iter().find(|c| c.lens_k.abs() > MAX_LENS_K) {
            return Err(format!(
                "camera {} lens distortion {:.3} is outside ±{MAX_LENS_K}",
                camera.slot, camera.lens_k
            ));
        }
        Ok(())
    }

    /// The calibration for a slot, if it still matches that camera's settings.
    pub fn for_camera(&self, camera: &CameraConfig) -> Option<&CameraCalibration> {
        self.cameras.iter().find(|c| {
            c.slot == camera.slot
                && c.device == camera.device
                && c.width == camera.width
                && c.height == camera.height
                && c.rotation == camera.rotation
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeEvent {
    pub kind: String,
    pub board_id: Uuid,
    pub session_id: Uuid,
    pub sequence: u64,
    pub unix_time_ms: u64,
    pub snapshot: Snapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    pub code: String,
    pub message: String,
}

#[cfg(test)]
mod tests {
    #[test]
    fn faster_speeds_wait_less_but_still_average_a_reference() {
        for pair in Speed::ALL.windows(2) {
            assert!(pair[1].analysis_hz() > pair[0].analysis_hz());
            assert!(pair[1].still_seconds() < pair[0].still_seconds());
        }
        // Frames analysed within the wait, against the five averaged into a
        // reference; the slowest speed analyses only 3 per second.
        for speed in Speed::ALL {
            let frames = speed.still_seconds() * f64::from(speed.analysis_hz());
            assert!(frames >= 3.0, "{speed:?}: {frames}");
        }
        for speed in [Speed::Default, Speed::High, Speed::VeryHigh] {
            assert!(speed.still_seconds() * f64::from(speed.analysis_hz()) >= 5.0);
        }
    }

    fn live_snapshot() -> Snapshot {
        let mut config = Config {
            cameras: (1..=2).map(CameraConfig::new).collect(),
            ..Config::default()
        };
        for camera in &mut config.cameras {
            camera.device = format!("/dev/video{}", camera.slot);
            camera.hint = Some([10.0, 10.0]);
        }
        Snapshot {
            api_version: 1,
            version: String::new(),
            config,
            session_id: Uuid::nil(),
            revision: 1,
            sequence: 0,
            uptime_ms: 0,
            state: ServiceState::Running,
            scene: SceneState::Empty,
            mode: Mode::Live,
            throws: vec![],
            physical_darts: Some(0),
            capabilities: Capabilities {
                capture: true,
                calibration: true,
                vision: true,
                autodarts_compatibility: false,
                synthetic_input: false,
            },
            listening_on: String::new(),
            restart_required: false,
            listener_fixed: false,
            cameras: (1..=2)
                .map(|slot| CameraStatus {
                    slot,
                    state: CameraState::Streaming,
                    fps: 30.0,
                    error: None,
                })
                .collect(),
            calibration: None,
            motion: false,
            accuracy: Accuracy::default(),
            resources: None,
            blind_cameras: Vec::new(),
        }
    }

    #[test]
    fn accuracy_counts_uncertain_darts_against_the_detector() {
        let none = Accuracy::default();
        assert_eq!(none.percent(), None);
        assert_eq!(none.summary(), "no detected darts yet");
        let some = Accuracy {
            darts: 60,
            corrected: 2,
            uncertain: 1,
            ..Accuracy::default()
        };
        assert_eq!(some.right(), 57);
        assert_eq!(some.percent(), Some(95));
        assert_eq!(
            some.summary(),
            "95% · 57 of 60 right · 2 corrected · 1 uncertain"
        );
        // 37 of 40 is 92.5%: rounded up, as the browser UI shows it.
        let half = Accuracy {
            darts: 40,
            corrected: 3,
            ..Accuracy::default()
        };
        assert_eq!(half.percent(), Some(93));
    }

    #[test]
    fn the_method_comparison_reads_as_one_line() {
        let none = MethodComparison::default();
        assert_eq!(none.percents(), None);
        assert_eq!(none.summary(), "no finished visits yet");
        let some = MethodComparison {
            darts: 40,
            lines_right: 37,
            tips_right: 39,
            disagreed: 3,
            unjudged: 1,
            tip_micros: 2_050,
            timed: 41,
        };
        assert_eq!(some.percents(), Some((93, 98)));
        assert_eq!(
            some.summary(),
            "lines 93% · with tip points 98% · of 40 darts · 3 disagreed · 1 uncertain left out · +0.05 ms per dart"
        );
    }

    #[test]
    fn tip_points_are_off_by_default_and_switch_like_other_settings() {
        let config = Config::default();
        assert!(!config.detection.tip_points);
        let change = |value: &str| ConfigChange {
            key: "detection.tip_points".into(),
            value: value.into(),
            expected_revision: None,
        };
        assert!(config.changed(&change("on")).unwrap().detection.tip_points);
        assert!(
            !config
                .changed(&change("false"))
                .unwrap()
                .detection
                .tip_points
        );
        assert!(config.changed(&change("maybe")).is_err());
    }

    #[test]
    fn activity_follows_the_board_from_stopped_to_ready_and_back() {
        let mut s = live_snapshot();
        assert_eq!(s.activity().label, "READY");
        s.motion = true;
        assert_eq!(s.activity().label, "MOTION");
        s.motion = false;
        s.scene = SceneState::DartsPresent;
        s.throws = vec![Throw::synthetic("S20").unwrap(); 3];
        assert_eq!(s.activity().label, "TAKE OUT DARTS");
        s.scene = SceneState::PartialTakeout;
        assert_eq!(s.activity().label, "TAKING OUT");
        s.scene = SceneState::Empty;
        s.cameras[1].state = CameraState::Error;
        s.cameras[1].error = Some("device missing".into());
        let activity = s.activity();
        assert_eq!(
            (activity.label, activity.level),
            ("ERROR", ActivityLevel::Problem)
        );
        assert!(activity.detail.contains("camera 2") && activity.detail.contains("device missing"));
        s.cameras[1].state = CameraState::Starting;
        assert_eq!(s.activity().label, "STARTING");
        s.state = ServiceState::Standby;
        assert_eq!(s.activity().label, "STANDBY");
        s.state = ServiceState::Stopped;
        assert_eq!(s.activity().label, "STOPPED");
    }

    #[test]
    fn a_full_demo_board_asks_for_takeout_after_a_visit_reset() {
        let mut s = live_snapshot();
        s.mode = Mode::Demo;
        s.scene = SceneState::DartsPresent;
        s.physical_darts = Some(3);
        assert_eq!(s.activity().label, "TAKE OUT DARTS");
        s.physical_darts = Some(2);
        assert_eq!(s.activity().label, "READY");
    }

    #[test]
    fn a_board_not_empty_at_start_asks_to_clear_it() {
        let mut s = live_snapshot();
        s.scene = SceneState::DartsPresent;
        s.physical_darts = None;
        let activity = s.activity();
        assert_eq!(
            (activity.label, activity.level),
            ("CLEAR THE BOARD", ActivityLevel::Attention)
        );
        // A thrown dart on a board whose count is unknown still scores.
        s.throws = vec![Throw::synthetic("S20").unwrap()];
        assert_eq!(s.activity().label, "READY");
    }

    #[test]
    fn a_board_the_cameras_cannot_see_is_not_ready() {
        let mut s = live_snapshot();
        s.blind_cameras = vec![1, 2, 3];
        let activity = s.activity();
        assert_eq!(
            (activity.label, activity.level),
            ("TOO DARK", ActivityLevel::Attention)
        );
        assert!(activity.detail.contains("1, 2, 3"));
        s.blind_cameras.clear();
        assert_eq!(s.activity().label, "READY");
    }

    #[test]
    fn missing_setup_is_reported_before_the_board_claims_to_be_ready() {
        let mut s = live_snapshot();
        s.config.cameras[0].hint = None;
        assert_eq!(s.cameras_needing_orientation(), [1]);
        assert_eq!(s.activity().label, "NEEDS SETUP");
        s.config.cameras[0].hint = Some([1.0, 1.0]);
        s.capabilities.calibration = false;
        assert_eq!(s.activity().label, "NEEDS CALIBRATION");
        s.config.cameras[0].device.clear();
        s.config.cameras[1].device.clear();
        assert_eq!(s.activity().label, "NEEDS SETUP");
    }
    use super::*;

    #[test]
    fn config_edits_preserve_identity_and_reject_invalid_candidates() {
        let initial = Config::default();
        let change = |key: &str, value: &str| ConfigChange {
            key: key.into(),
            value: value.into(),
            expected_revision: None,
        };
        let renamed = initial
            .changed(&change("board.name", "Club board"))
            .unwrap();
        assert_eq!(renamed.board.id, initial.board.id);
        assert!(initial.changed(&change("board.id", "new")).is_err());
        assert!(initial.changed(&change("cameras.count", "5")).is_err());
        assert!(initial.changed(&change("board.name", "\u{1b}[2J")).is_err());
        let two = initial
            .changed(&change("cameras.count", "2"))
            .unwrap()
            .changed(&change("cameras.1.device", "/dev/v4l/by-path/a"))
            .unwrap();
        assert!(
            two.changed(&change("cameras.2.device", "/dev/v4l/by-path/a"))
                .is_err()
        );
    }

    #[test]
    fn demo_labels_have_explicit_valid_scores() {
        for (label, score) in [("T20", 60), ("D1", 2), ("SB", 25), ("DB", 50), ("MISS", 0)] {
            assert_eq!(Throw::synthetic(label).unwrap().score, score);
        }
        for label in ["T21", "D0", "S25", "", "💡"] {
            assert!(Throw::synthetic(label).is_err());
        }
    }
}
