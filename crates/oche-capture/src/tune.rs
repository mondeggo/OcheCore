//! Exposure and gain chosen by OcheCore rather than by the camera.
//!
//! Detection compares still frames, so a camera that adjusts itself makes the
//! board look different when a player walks by. When no exposure is
//! configured, each camera gets the longest exposure that cannot flicker
//! under mains lighting and still fits in one frame (30 ms at 30 FPS on
//! 50 Hz): the longer the light gathers, the less gain is needed and the
//! cleaner the picture. Gain is then searched by bisection until the middle
//! of the picture is as bright as the camera's own automatic exposure made it.
//! Only a board too bright at the lowest gain shortens the exposure.
//!
//! Measured on the reference Pi (2026-12-27, three HBVCAM cameras in a dim
//! room): the camera's own setting gave brightness 110 with temporal noise
//! 2.4 grey levels; 30 ms with the gain found here gives the same brightness
//! with about 1.8, a third more signal for the same noise.

/// The brightness aimed for in the middle of the picture, 0–255.
pub const TARGET: f64 = 115.0;
/// Close enough to the target to stop searching.
pub const TOLERANCE: f64 = 10.0;
/// Pixels this bright are clipped; more than [`MAX_CLIPPED`] of them is too bright.
pub const CLIPPED: u8 = 250;
pub const MAX_CLIPPED: f64 = 0.02;
/// The most settings tried before keeping the best one seen.
const MAX_STEPS: u32 = 20;

/// Exposure in 100 µs units and gain, in the camera's own units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Setting {
    pub exposure: i32,
    pub gain: i32,
}

/// What a camera allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub exposure: (i32, i32),
    pub gain: (i32, i32),
    pub fps: u32,
    /// Mains frequency, for exposures that are whole light cycles; 0 when unknown.
    pub mains_hz: u32,
}

impl Limits {
    /// The longest exposure that fits in a frame and lasts whole light cycles.
    pub fn steady_exposure(&self) -> i32 {
        let frame = 10_000 / self.fps.max(1) as i32;
        let longest = frame.min(self.exposure.1);
        let cycle = match self.mains_hz {
            60 => 10_000 / 120,
            _ => 10_000 / 100,
        };
        let whole = longest / cycle * cycle;
        if whole >= self.exposure.0 && whole > 0 {
            whole
        } else {
            longest.max(self.exposure.0)
        }
    }
}

/// How bright a picture is in its middle half, where the board is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Brightness {
    pub mean: f64,
    /// Share of the middle that is clipped white.
    pub clipped: f64,
}

impl Brightness {
    /// Measures the middle half of a luminance image, every other pixel.
    pub fn of(width: usize, height: usize, data: &[u8]) -> Option<Self> {
        let (x0, x1, y0, y1) = (width / 4, 3 * width / 4, height / 4, 3 * height / 4);
        let (mut sum, mut count, mut clipped) = (0u64, 0u64, 0u64);
        for y in (y0..y1).step_by(2) {
            let row = data.get(y * width + x0..y * width + x1)?;
            for &v in row.iter().step_by(2) {
                sum += u64::from(v);
                count += 1;
                clipped += u64::from(v >= CLIPPED);
            }
        }
        (count > 0).then(|| Self {
            mean: sum as f64 / count as f64,
            clipped: clipped as f64 / count as f64,
        })
    }

    /// Negative when too dark, positive when too bright, zero when close enough.
    fn error(&self) -> f64 {
        if self.clipped > MAX_CLIPPED {
            return f64::from(u8::MAX);
        }
        let off = self.mean - TARGET;
        if off.abs() <= TOLERANCE { 0.0 } else { off }
    }
}

/// Which setting is being searched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Knob {
    Gain,
    Exposure,
}

/// A bisection over gain at the steady exposure, then over exposure at the
/// lowest gain if the board is still too bright. Feed it the brightness of
/// each setting it asks for until it is done.
#[derive(Debug, Clone)]
pub struct Tuner {
    limits: Limits,
    knob: Knob,
    low: i32,
    high: i32,
    trying: Setting,
    best: Option<(f64, Setting)>,
    steps: u32,
}

impl Tuner {
    pub fn new(limits: Limits) -> Self {
        let (low, high) = limits.gain;
        let exposure = limits.steady_exposure();
        Self {
            limits,
            knob: Knob::Gain,
            low,
            high,
            trying: Setting {
                exposure,
                gain: midpoint(low, high),
            },
            best: None,
            steps: 0,
        }
    }

    /// The setting to measure next.
    pub fn trying(&self) -> Setting {
        self.trying
    }

    /// Takes the brightness seen with [`Self::trying`]; returns the setting to
    /// keep once the search is over.
    pub fn measured(&mut self, seen: Brightness) -> Option<Setting> {
        self.steps += 1;
        let error = seen.error();
        if self.best.is_none_or(|(best, _)| error.abs() < best.abs()) {
            self.best = Some((error, self.trying));
        }
        if error == 0.0 || self.steps >= MAX_STEPS {
            return self.best.map(|(_, setting)| setting);
        }
        let value = match self.knob {
            Knob::Gain => self.trying.gain,
            Knob::Exposure => self.trying.exposure,
        };
        // Inclusive bounds, so the lowest and highest settings get tried too.
        if error < 0.0 {
            self.low = value + 1;
        } else {
            self.high = value - 1;
        }
        if self.low > self.high {
            // Too bright even at the lowest gain: shorten the exposure.
            if self.knob == Knob::Gain && self.high < self.limits.gain.0 {
                self.knob = Knob::Exposure;
                self.low = self.limits.exposure.0;
                self.high = self.trying.exposure - 1;
                if self.low <= self.high {
                    self.trying = Setting {
                        exposure: midpoint(self.low, self.high),
                        gain: self.limits.gain.0,
                    };
                    return None;
                }
            }
            return self.best.map(|(_, setting)| setting);
        }
        let next = midpoint(self.low, self.high);
        match self.knob {
            Knob::Gain => self.trying.gain = next,
            Knob::Exposure => self.trying.exposure = next,
        }
        None
    }
}

fn midpoint(low: i32, high: i32) -> i32 {
    low + (high - low) / 2
}

/// A board this far off the target for [`DRIFT_SECONDS`] has had its light
/// changed, and is tuned again.
pub fn drifted(mean: f64) -> bool {
    !(TARGET * 0.5..=TARGET * 1.7).contains(&mean)
}
pub const DRIFT_SECONDS: f64 = 3.0;

#[cfg(test)]
mod tests {
    use super::*;

    /// A camera like the reference ones: dark at gain 0, brighter with gain
    /// by a factor (1 + gain / 51), in proportion to exposure.
    fn camera(light: f64) -> impl Fn(Setting) -> Brightness {
        move |s: Setting| {
            let mean = light * f64::from(s.exposure) / 300.0 * (1.0 + f64::from(s.gain) / 51.0);
            Brightness {
                mean: mean.min(255.0),
                clipped: if mean > 240.0 { 0.5 } else { 0.0 },
            }
        }
    }

    fn reference() -> Limits {
        Limits {
            exposure: (2, 1250),
            gain: (0, 128),
            fps: 30,
            mains_hz: 50,
        }
    }

    fn tune(limits: Limits, see: impl Fn(Setting) -> Brightness) -> (Setting, u32) {
        let mut tuner = Tuner::new(limits);
        for step in 1..=MAX_STEPS {
            if let Some(kept) = tuner.measured(see(tuner.trying())) {
                return (kept, step);
            }
        }
        panic!("the search did not end");
    }

    #[test]
    fn the_exposure_lasts_whole_light_cycles_within_a_frame() {
        assert_eq!(reference().steady_exposure(), 300, "30 ms at 30 FPS, 50 Hz");
        let sixty = Limits {
            mains_hz: 60,
            ..reference()
        };
        assert_eq!(sixty.steady_exposure(), 332, "four 8.3 ms cycles");
        let fast = Limits {
            fps: 60,
            ..reference()
        };
        assert_eq!(fast.steady_exposure(), 100);
        let short = Limits {
            exposure: (2, 150),
            ..reference()
        };
        assert_eq!(short.steady_exposure(), 100);
    }

    #[test]
    fn a_dim_room_is_brightened_with_gain_at_the_longest_steady_exposure() {
        // The reference room: brightness 65 at 30 ms without gain.
        let (kept, steps) = tune(reference(), camera(65.0));
        assert_eq!(kept.exposure, 300);
        let seen = camera(65.0)(kept);
        assert!(
            (seen.mean - TARGET).abs() <= TOLERANCE,
            "{seen:?} with {kept:?}"
        );
        assert!(steps <= 8, "{steps} steps");
    }

    #[test]
    fn a_bright_room_shortens_the_exposure_at_the_lowest_gain() {
        let (kept, _) = tune(reference(), camera(400.0));
        assert_eq!(kept.gain, 0);
        assert!(kept.exposure < 300);
        let seen = camera(400.0)(kept);
        assert!(
            (seen.mean - TARGET).abs() <= TOLERANCE,
            "{seen:?} with {kept:?}"
        );
    }

    #[test]
    fn a_room_too_dark_for_any_gain_keeps_the_brightest_setting() {
        let (kept, _) = tune(reference(), camera(10.0));
        assert_eq!(
            kept,
            Setting {
                exposure: 300,
                gain: 128
            }
        );
    }

    #[test]
    fn a_room_just_too_bright_at_the_lowest_gain_tries_it() {
        // 135 at gain 0: only a shorter exposure reaches the target.
        let (kept, _) = tune(reference(), camera(135.0));
        assert_eq!(kept.gain, 0);
        let seen = camera(135.0)(kept);
        assert!(
            (seen.mean - TARGET).abs() <= TOLERANCE,
            "{seen:?} with {kept:?}"
        );
    }

    #[test]
    fn clipped_whites_count_as_too_bright() {
        let seen = Brightness {
            mean: 110.0,
            clipped: 0.1,
        };
        assert!(seen.error() > 0.0);
    }

    #[test]
    fn brightness_is_measured_in_the_middle_of_the_picture() {
        let (width, height) = (8, 8);
        let mut data = vec![0u8; width * height];
        for y in 2..6 {
            for x in 2..6 {
                data[y * width + x] = 200;
            }
        }
        let seen = Brightness::of(width, height, &data).unwrap();
        assert_eq!(seen.mean, 200.0);
        assert_eq!(seen.clipped, 0.0);
    }

    #[test]
    fn only_a_large_change_of_light_counts_as_drift() {
        assert!(!drifted(TARGET));
        assert!(!drifted(80.0));
        assert!(!drifted(170.0));
        assert!(drifted(40.0));
        assert!(drifted(230.0));
    }
}
