//! Exposure and gain chosen by OcheCore rather than by the camera.
//!
//! Detection compares still frames, so a camera that adjusts itself makes the
//! board look different when a player walks by. When no exposure is
//! configured, each camera first runs its own automatics for a moment (many
//! cameras only find their white balance while their automatic exposure runs,
//! and keep it once the exposure is set by hand), then gets the longest
//! exposure that cannot flicker under mains lighting and still fits in one
//! frame (30 ms at 30 FPS on 50 Hz): the longer the light gathers, the less
//! gain is needed and the cleaner the picture. Gain is then searched until the
//! middle of the picture is as bright as the camera's own automatic exposure
//! made it, from the lowest gain, aiming through the last two settings tried
//! (at most five settings for any light in the tests). Only a board too bright at
//! the lowest gain shortens the exposure. A room too dark for the highest gain
//! is reported, since only more light helps there.
//!
//! The UVC exposure unit is 100 µs by the specification, but some sensors use
//! their own: the HBV OV2710 behind the Autodarts DIY cameras counts 50 µs
//! (found by IteraThor's SUIT, MIT licence, and confirmed on the reference Pi:
//! 650 still streams 30 FPS). [`exposure_unit_us`] lists such models.
//!
//! Measured on the reference Pi (2026-12-27, three OV2710 cameras in a dim
//! room, middle of the picture): the cameras' own setting gave brightness 110
//! with a temporal noise of 2.4 grey levels; 30 ms with gain 16 gives the same
//! brightness with 1.3. The white sisal then clips in the sensor, as it does
//! with the cameras' own setting; darts are judged on the dark segments too,
//! which need the light most.

/// The brightness aimed for in the middle of the picture, 0–255.
pub const TARGET: f64 = 115.0;
/// Close enough to the target to stop searching.
pub const TOLERANCE: f64 = 10.0;
/// Pixels this bright are clipped; more than [`MAX_CLIPPED`] of them is too bright.
pub const CLIPPED: u8 = 250;
pub const MAX_CLIPPED: f64 = 0.02;
/// The most settings tried before keeping the best one seen.
const MAX_STEPS: u32 = 20;

/// Exposure and gain, in the camera's own units.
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
    /// The camera's exposure unit in µs (see [`exposure_unit_us`]).
    pub unit_us: u32,
}

/// The exposure unit of a camera model, by USB vendor and product: 100 µs as
/// UVC specifies, except for sensors known to count their own.
pub fn exposure_unit_us(vendor: u16, product: u16) -> u32 {
    match (vendor, product) {
        // HBV OV2710 (Autodarts DIY Cam), Realtek RTS5842 bridge.
        (0x0bdc, 0x2710) => 50,
        _ => 100,
    }
}

impl Limits {
    /// The longest exposure that fits in a frame and lasts whole light cycles.
    pub fn steady_exposure(&self) -> i32 {
        let unit = self.unit_us.max(1) as i32;
        let frame = 1_000_000 / self.fps.max(1) as i32 / unit;
        let longest = frame.min(self.exposure.1);
        // Light pulses twice per mains cycle.
        let cycle = match self.mains_hz {
            60 => 1_000_000 / 120 / unit,
            _ => 1_000_000 / 100 / unit,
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

    /// The brightness to steer by: a clipped picture counts as fully bright.
    fn effective(&self) -> f64 {
        if self.clipped > MAX_CLIPPED {
            f64::from(u8::MAX)
        } else {
            self.mean
        }
    }

    /// Negative when too dark, positive when too bright, zero when close enough.
    fn error(&self) -> f64 {
        let off = self.effective() - TARGET;
        if off.abs() <= TOLERANCE { 0.0 } else { off }
    }
}

/// Which setting is being searched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Knob {
    Gain,
    Exposure,
}

/// The setting kept, and how the room's light suited it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tuned {
    pub setting: Setting,
    pub light: Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Light {
    Fine,
    /// Still dark at the longest steady exposure and the highest gain.
    TooDark,
    /// Still bright at the shortest exposure and the lowest gain.
    TooBright,
}

/// A search over gain at the steady exposure, then over exposure at the
/// lowest gain if the board is still too bright. Feed it the brightness of
/// each setting it asks for until it is done.
#[derive(Debug, Clone)]
pub struct Tuner {
    limits: Limits,
    knob: Knob,
    /// The values left to try, inclusive.
    low: i32,
    high: i32,
    /// The last two values tried, with their brightness.
    last: [Option<(i32, f64)>; 2],
    /// Settings in a row that came out on the same side of the target.
    same_side: u32,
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
            last: [None; 2],
            same_side: 0,
            // The lowest gain first: a bright room goes straight to the
            // exposure, a dim one gives the search its first point.
            trying: Setting {
                exposure,
                gain: low,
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
    pub fn measured(&mut self, seen: Brightness) -> Option<Tuned> {
        self.steps += 1;
        let error = seen.error();
        if self.best.is_none_or(|(best, _)| error.abs() < best.abs()) {
            self.best = Some((error, self.trying));
        }
        if error == 0.0 || self.steps >= MAX_STEPS {
            return self.done();
        }
        let value = match self.knob {
            Knob::Gain => self.trying.gain,
            Knob::Exposure => self.trying.exposure,
        };
        // Inclusive bounds, so the lowest and highest settings get tried too.
        let side_kept = self.last[1]
            .is_some_and(|(_, before)| (before < TARGET) == (seen.effective() < TARGET));
        self.same_side = if side_kept { self.same_side + 1 } else { 0 };
        self.last = [self.last[1], Some((value, seen.effective()))];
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
                self.last = [None, Some((self.trying.exposure, seen.effective()))];
                self.same_side = 0;
                if self.low <= self.high {
                    // Brightness roughly follows exposure: a first guess in proportion.
                    let guess =
                        f64::from(self.trying.exposure) * TARGET / seen.effective().max(1.0);
                    self.trying = Setting {
                        exposure: (guess.round() as i32).clamp(self.low, self.high),
                        gain: self.limits.gain.0,
                    };
                    return None;
                }
            }
            return self.done();
        }
        // Brightness grows smoothly with gain and exposure: aim through the
        // last two settings, within the values left. Halve the range instead
        // when that keeps landing on the same side, so the search always ends.
        let aimed = match self.last {
            [Some((v0, m0)), Some((v1, m1))]
                if v0 != v1 && (m1 - m0) / f64::from(v1 - v0) > 0.0 =>
            {
                let at = f64::from(v1) + (TARGET - m1) * f64::from(v1 - v0) / (m1 - m0);
                Some((at.round() as i32).clamp(self.low, self.high))
            }
            _ => None,
        };
        let next = match aimed {
            Some(at) if self.same_side < 2 => at,
            _ => midpoint(self.low, self.high),
        };
        match self.knob {
            Knob::Gain => self.trying.gain = next,
            Knob::Exposure => self.trying.exposure = next,
        }
        None
    }

    fn done(&self) -> Option<Tuned> {
        let (error, setting) = self.best?;
        let light = if error < 0.0 && setting.gain >= self.limits.gain.1 {
            Light::TooDark
        } else if error > 0.0
            && setting.gain <= self.limits.gain.0
            && setting.exposure <= self.limits.exposure.0
        {
            Light::TooBright
        } else {
            Light::Fine
        };
        Some(Tuned { setting, light })
    }
}

/// The camera's sharpening, which also sharpens the noise: one step down
/// (15 % of its range) when the gain is past half its range, its default
/// otherwise. Measured on the reference cameras at 30 ms and gain 32,
/// sharpness 40, 20 and 0 gave noise 1.9, 1.5 and 1.05, but at 0 the wires
/// and the dart tips blur, so it is never turned off.
pub fn sharpness(gain: i32, gains: (i32, i32), range: (i32, i32), default: i32) -> i32 {
    let past_half = gain - gains.0 > (gains.1 - gains.0) / 2;
    if past_half {
        let step = ((f64::from(range.1 - range.0) * 0.15).round() as i32).max(1);
        (default - step).max(range.0)
    } else {
        default
    }
}

/// How long a camera's own automatics run before the search.
pub const SETTLE_SECONDS: f64 = 1.5;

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

    /// A camera like the reference ones (measured 2026-12-27): brightness
    /// grows with gain by a factor (1 + gain / 51), and in proportion to
    /// exposure. `light` is the brightness at 30 ms without gain.
    fn camera(light: f64) -> impl Fn(Setting) -> Brightness {
        move |s: Setting| {
            let mean = light * f64::from(s.exposure) / 600.0 * (1.0 + f64::from(s.gain) / 51.0);
            Brightness {
                mean: mean.min(255.0),
                clipped: if mean > 240.0 { 0.5 } else { 0.0 },
            }
        }
    }

    /// The reference cameras: an OV2710 counting exposure in 50 µs.
    fn reference() -> Limits {
        Limits {
            exposure: (2, 1250),
            gain: (0, 128),
            fps: 30,
            mains_hz: 50,
            unit_us: exposure_unit_us(0x0bdc, 0x2710),
        }
    }

    fn tune(limits: Limits, see: impl Fn(Setting) -> Brightness) -> (Tuned, u32) {
        let mut tuner = Tuner::new(limits);
        for step in 1..=MAX_STEPS {
            if let Some(kept) = tuner.measured(see(tuner.trying())) {
                return (kept, step);
            }
        }
        panic!("the search did not end");
    }

    fn on_target(seen: Brightness) -> bool {
        (seen.mean - TARGET).abs() <= TOLERANCE
    }

    #[test]
    fn the_exposure_lasts_whole_light_cycles_within_a_frame() {
        assert_eq!(reference().steady_exposure(), 600, "30 ms in 50 µs units");
        let uvc = Limits {
            unit_us: exposure_unit_us(0x046d, 0x0825),
            ..reference()
        };
        assert_eq!(uvc.steady_exposure(), 300, "30 ms in 100 µs units");
        let sixty = Limits {
            mains_hz: 60,
            ..uvc
        };
        assert_eq!(sixty.steady_exposure(), 332, "four 8.3 ms cycles");
        let fast = Limits { fps: 60, ..uvc };
        assert_eq!(fast.steady_exposure(), 100);
        let short = Limits {
            exposure: (2, 150),
            ..uvc
        };
        assert_eq!(short.steady_exposure(), 100);
    }

    #[test]
    fn a_dim_room_is_brightened_with_gain_at_the_longest_steady_exposure() {
        // The reference room: brightness 85 at 30 ms without gain.
        let (kept, steps) = tune(reference(), camera(85.0));
        assert_eq!(kept.setting.exposure, 600);
        assert_eq!(kept.light, Light::Fine);
        let seen = camera(85.0)(kept.setting);
        assert!(on_target(seen), "{seen:?} with {kept:?}");
        assert!(steps <= 4, "{steps} steps");
    }

    #[test]
    fn the_search_interpolates_once_the_target_is_bracketed() {
        for light in [30.0, 50.0, 70.0, 95.0, 110.0] {
            let (kept, steps) = tune(reference(), camera(light));
            assert!(on_target(camera(light)(kept.setting)), "{light}: {kept:?}");
            assert!(steps <= 5, "{light}: {steps} steps");
        }
    }

    #[test]
    fn every_light_ends_in_a_few_steps_on_target_or_reported() {
        let mut most = 0;
        for light in (2..=800).step_by(3).map(f64::from) {
            let (kept, steps) = tune(reference(), camera(light));
            most = most.max(steps);
            match kept.light {
                Light::Fine => assert!(on_target(camera(light)(kept.setting)), "{light}: {kept:?}"),
                Light::TooDark => assert!(light < 35.0, "{light}: {kept:?}"),
                Light::TooBright => panic!("{light}: {kept:?}"),
            }
        }
        assert!(most <= 5, "{most} steps at most");
    }

    #[test]
    fn a_bright_room_shortens_the_exposure_at_the_lowest_gain() {
        let (kept, _) = tune(reference(), camera(400.0));
        assert_eq!(kept.setting.gain, 0);
        assert!(kept.setting.exposure < 600);
        assert_eq!(kept.light, Light::Fine);
        let seen = camera(400.0)(kept.setting);
        assert!(on_target(seen), "{seen:?} with {kept:?}");
    }

    #[test]
    fn a_room_too_dark_for_any_gain_keeps_the_brightest_setting_and_says_so() {
        let (kept, _) = tune(reference(), camera(10.0));
        assert_eq!(
            kept,
            Tuned {
                setting: Setting {
                    exposure: 600,
                    gain: 128
                },
                light: Light::TooDark,
            }
        );
    }

    #[test]
    fn a_room_just_too_bright_at_the_lowest_gain_tries_it() {
        // 135 at gain 0: only a shorter exposure reaches the target.
        let (kept, _) = tune(reference(), camera(135.0));
        assert_eq!(kept.setting.gain, 0);
        let seen = camera(135.0)(kept.setting);
        assert!(on_target(seen), "{seen:?} with {kept:?}");
    }

    #[test]
    fn sharpening_steps_down_only_at_high_gain() {
        assert_eq!(sharpness(16, (0, 128), (0, 100), 40), 40);
        assert_eq!(sharpness(64, (0, 128), (0, 100), 40), 40);
        assert_eq!(sharpness(100, (0, 128), (0, 100), 40), 25);
        assert_eq!(sharpness(128, (0, 128), (0, 10), 1), 0);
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
