//! Automatic anchor detection from an empty-board frame.
//!
//! The double and treble rings are bands of alternating red and green segments.
//! Rays cast from the projected bull centre are images of board radii, because a
//! homography maps lines through the centre to lines through its image. Along
//! each ray the coloured bands give the four ring edges, and around each ring the
//! red/green changes give the radial wires. Each wire yields one anchor at the
//! middle of the double band and one at the middle of the treble band. Only the
//! orientation needs a hint: a pixel near the 20 segment, because the colour
//! pattern repeats every two segments.
//!
//! Colour thresholds were chosen from the 2026-10-29 `empty-calib-autowb`
//! recording under the board's light ring with auto white balance. They are not
//! validated for other lighting. Band middles are used instead of band edges:
//! on the recorded frames the classified bands were only about half their
//! nominal 8 mm width, consistent with JPEG chroma subsampling eroding colour at
//! the edges. Symmetric erosion cancels at the middle; asymmetric erosion and
//! deviations of the real board from the nominal radii remain in the residuals.

use std::f64::consts::TAU;

use oche_domain::board::{BoardDimensions, BoardPoint, SEGMENTS};
use oche_vision::image::RgbImage;
use oche_vision::mask::{Region, dilate, label};

use crate::{Correspondence, Fit, FitError, Homography, Pixel, Residuals};

const RAYS: usize = 1440;
const RAY_STEP: f64 = 0.5;
/// Dilation radii that bridge radial wires between coloured segments, tried in
/// turn. The first suits most views; a camera that sees the board at a steep
/// angle squeezes the far side of the double ring to a few pixels, where the
/// wires look wider than the segments around them, so wider bridges are tried
/// when the ring's colour boundaries are not all found.
const BRIDGES: [usize; 3] = [2, 3, 4];
/// Rays in a colour run shorter than this are treated as noise.
const MIN_ARC_RAYS: usize = 4;
const ITERATIONS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Colour {
    Red,
    Green,
}

fn classify([r, g, b]: [u8; 3]) -> Option<Colour> {
    let (r, g, b) = (i32::from(r), i32::from(g), i32::from(b));
    // The ratio test keeps tinted whites such as (246, 175, 183) out of red.
    if r >= 90 && r - g.max(b) >= 60 && 2 * g.max(b) <= r {
        Some(Colour::Red)
    } else if g >= 70 && g - r >= 50 && g >= b {
        Some(Colour::Green)
    } else {
        None
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DetectedAnchor {
    pub name: String,
    pub correspondence: Correspondence,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Detection {
    pub centre: Pixel,
    pub anchors: Vec<DetectedAnchor>,
    pub fit: Fit,
    /// Treble anchors checked against a fit made from double anchors only.
    pub treble_holdout: Residuals,
    /// How much of the double ring, in degrees around the bull, runs out of
    /// the picture (see [`out_of_frame_degrees`]).
    pub out_of_frame_deg: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DetectError {
    RingsNotFound(&'static str),
    Boundaries {
        ring: &'static str,
        found: usize,
    },
    /// The double ring runs out of the picture over this many degrees, which
    /// is why its colour boundaries could not all be found.
    OutOfFrame {
        degrees: f64,
    },
    HintNotNearRing,
    Fit(FitError),
}

impl std::fmt::Display for DetectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RingsNotFound(what) => write!(f, "could not find the {what}"),
            Self::Boundaries { ring, found } => {
                write!(
                    f,
                    "found {found} colour boundaries on the {ring} ring, expected 20"
                )
            }
            Self::OutOfFrame { degrees } => write!(
                f,
                "the double ring runs out of the picture over about {degrees:.0}° of its circle; aim the camera so the whole board is in view"
            ),
            Self::HintNotNearRing => f.write_str("no red double segment near the 20 hint"),
            Self::Fit(error) => write!(f, "fit failed: {error}"),
        }
    }
}

impl std::error::Error for DetectError {}

pub fn detect(
    image: &RgbImage,
    hint_20: Pixel,
    board: &BoardDimensions,
) -> Result<Detection, DetectError> {
    let colours: Vec<Option<Colour>> = image
        .data
        .chunks_exact(3)
        .map(|p| classify([p[0], p[1], p[2]]))
        .collect();
    let mut first = None;
    for bridge in BRIDGES {
        match detect_bridged(image, &colours, bridge, hint_20, board) {
            Ok(detection) => return Ok(detection),
            // Only missing boundaries can come from wires left unbridged; the
            // first attempt's error is reported if no bridge finds them all.
            Err(error @ DetectError::Boundaries { .. }) => {
                first.get_or_insert(error);
            }
            Err(error) => return Err(first.unwrap_or(error)),
        }
    }
    Err(first.expect("at least one bridge"))
}

fn detect_bridged(
    image: &RgbImage,
    colours: &[Option<Colour>],
    bridge: usize,
    hint_20: Pixel,
    board: &BoardDimensions,
) -> Result<Detection, DetectError> {
    let components = Components::label(image.width, image.height, colours, bridge);
    let (double, treble, mut centre) = components.rings()?;

    let mut result = None;
    for _ in 0..ITERATIONS {
        let rays = cast(image, colours, &components, centre, double, treble);
        let out_of_frame = out_of_frame_degrees(&rays);
        let anchors = anchors_from_rays(&rays, centre, hint_20, board).map_err(|e| match e {
            DetectError::Boundaries { .. } if out_of_frame > 0.0 => DetectError::OutOfFrame {
                degrees: out_of_frame,
            },
            e => e,
        })?;
        let points: Vec<_> = anchors.iter().map(|a| a.correspondence).collect();
        let fit = Homography::fit(&points).map_err(DetectError::Fit)?;
        let next = fit
            .homography
            .to_image(BoardPoint::new(0.0, 0.0))
            .ok_or(DetectError::Fit(FitError::Degenerate))?;
        let moved = (next.x - centre.x).hypot(next.y - centre.y);
        result = Some((anchors, fit, out_of_frame));
        centre = next;
        if moved < 0.05 {
            break;
        }
    }
    let (anchors, fit, out_of_frame_deg) = result.expect("at least one iteration");
    let doubles: Vec<_> = anchors
        .iter()
        .filter(|a| a.name.starts_with("double"))
        .map(|a| a.correspondence)
        .collect();
    let trebles: Vec<_> = anchors
        .iter()
        .filter(|a| a.name.starts_with("treble"))
        .map(|a| a.correspondence)
        .collect();
    let treble_holdout = Homography::fit(&doubles)
        .map_err(DetectError::Fit)?
        .homography
        .residuals(&trebles);
    Ok(Detection {
        centre,
        anchors,
        fit,
        treble_holdout,
        out_of_frame_deg,
    })
}

struct Components {
    width: usize,
    labels: Vec<u32>,
    regions: Vec<Region>,
}

impl Components {
    /// Labels the colour mask after dilation bridges the radial wires.
    fn label(width: usize, height: usize, colours: &[Option<Colour>], bridge: usize) -> Self {
        let coloured: Vec<bool> = colours.iter().map(Option::is_some).collect();
        let (labels, regions) = label(&dilate(&coloured, width, height, bridge), width);
        Self {
            width,
            labels,
            regions,
        }
    }

    fn at(&self, x: usize, y: usize) -> u32 {
        self.labels[y * self.width + x]
    }

    /// Double ring, treble ring, and the bull centroid.
    fn rings(&self) -> Result<(u32, u32, Pixel), DetectError> {
        let double = self
            .regions
            .iter()
            .max_by_key(|r| r.bbox_area())
            .ok_or(DetectError::RingsNotFound("double ring"))?;
        let treble = self
            .regions
            .iter()
            .filter(|r| r.label != double.label && r.inside(double))
            .max_by_key(|r| r.count)
            .ok_or(DetectError::RingsNotFound("treble ring"))?;
        let target = treble.centroid();
        let distance = |r: &Region| {
            let c = r.centroid();
            (c.0 - target.0).hypot(c.1 - target.1)
        };
        let bull = self
            .regions
            .iter()
            .filter(|r| r.label != treble.label && r.inside(treble))
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))
            .ok_or(DetectError::RingsNotFound("bull"))?;
        let (x, y) = bull.centroid();
        Ok((double.label, treble.label, Pixel::new(x, y)))
    }
}

/// Inner and outer edge distance along a ray and the band's majority colour.
#[derive(Debug, Clone, Copy)]
struct Band {
    inner: f64,
    outer: f64,
    colour: Colour,
}

struct Ray {
    angle: f64,
    double: Option<Band>,
    treble: Option<Band>,
    /// Distance at which the ray leaves the picture.
    exit: f64,
}

/// A ray is cut when it leaves the picture within this distance (px) of
/// where the double ring ends along it.
const CUT_MARGIN: f64 = 2.0;

/// Degrees of the double ring that run out of the picture: rays whose band
/// reaches the picture's edge, or that leave the picture before the ring
/// would end, judged from the nearest rays on either side that saw it. A ring
/// fully in view gives 0, so no tuned threshold is involved.
fn out_of_frame_degrees(rays: &[Ray]) -> f64 {
    let n = rays.len();
    let outer: Vec<Option<f64>> = rays.iter().map(|r| r.double.map(|b| b.outer)).collect();
    if outer.iter().all(Option::is_none) {
        return 0.0;
    }
    let nearest = |i: usize, step: isize| {
        (1..n).find_map(|d| {
            let j = (i as isize + step * d as isize).rem_euclid(n as isize) as usize;
            outer[j].map(|o| (d as f64, o))
        })
    };
    let cut = (0..n)
        .filter(|&i| {
            let ends = match outer[i] {
                Some(o) => o,
                None => {
                    let (Some((da, a)), Some((db, b))) = (nearest(i, -1), nearest(i, 1)) else {
                        return false;
                    };
                    // Where the ring would end here, between its neighbours.
                    a + (b - a) * da / (da + db)
                }
            };
            rays[i].exit <= ends + CUT_MARGIN
        })
        .count();
    cut as f64 * 360.0 / n as f64
}

fn cast(
    image: &RgbImage,
    colours: &[Option<Colour>],
    components: &Components,
    centre: Pixel,
    double: u32,
    treble: u32,
) -> Vec<Ray> {
    let reach = (image.width as f64).hypot(image.height as f64);
    (0..RAYS)
        .map(|i| {
            let angle = TAU * i as f64 / RAYS as f64;
            let (sin, cos) = angle.sin_cos();
            let mut bands = [(double, None::<(f64, f64, i32)>), (treble, None)];
            let mut s = 0.0;
            while s < reach {
                let (x, y) = ((centre.x + cos * s).round(), (centre.y + sin * s).round());
                if x < 0.0 || y < 0.0 || x >= image.width as f64 || y >= image.height as f64 {
                    break;
                }
                let (x, y) = (x as usize, y as usize);
                let label = components.at(x, y);
                if let Some(colour) = colours[y * image.width + x] {
                    for (target, band) in &mut bands {
                        if label == *target {
                            let vote = if colour == Colour::Red { 1 } else { -1 };
                            let entry = band.get_or_insert((s, s, 0));
                            entry.1 = s;
                            entry.2 += vote;
                        }
                    }
                }
                s += RAY_STEP;
            }
            let finish = |band: Option<(f64, f64, i32)>| {
                band.filter(|b| b.2 != 0).map(|(inner, outer, votes)| Band {
                    // Edges lie halfway between the last outside and first inside sample.
                    inner: inner - RAY_STEP / 2.0,
                    outer: outer + RAY_STEP / 2.0,
                    colour: if votes > 0 {
                        Colour::Red
                    } else {
                        Colour::Green
                    },
                })
            };
            Ray {
                angle,
                double: finish(bands[0].1),
                treble: finish(bands[1].1),
                exit: s,
            }
        })
        .collect()
}

/// Colour boundary between consecutive rays `before` and `after` of one ring.
#[derive(Debug, Clone, Copy)]
struct Boundary {
    angle: f64,
    inner: f64,
    outer: f64,
    /// Colour of the arc that starts here and runs clockwise.
    next: Colour,
}

fn boundaries(rays: &[Ray], pick: impl Fn(&Ray) -> Option<Band>) -> Vec<Boundary> {
    let valid: Vec<(f64, Band)> = rays
        .iter()
        .filter_map(|r| pick(r).map(|b| (r.angle, b)))
        .collect();
    if valid.is_empty() {
        return Vec::new();
    }
    // Merge short runs into their neighbours so isolated misclassifications do
    // not create boundaries.
    let mut colours: Vec<Colour> = valid.iter().map(|(_, b)| b.colour).collect();
    let n = colours.len();
    for _ in 0..3 {
        let runs = runs(&colours);
        if runs.len() < 2 {
            break;
        }
        for (start, len) in &runs {
            if *len < MIN_ARC_RAYS {
                let before = colours[(start + n - 1) % n];
                for k in 0..*len {
                    colours[(start + k) % n] = before;
                }
            }
        }
    }
    runs(&colours)
        .into_iter()
        .map(|(start, _)| {
            let (a0, b0) = valid[(start + n - 1) % n];
            let (a1, b1) = valid[start];
            let span = (a1 - a0).rem_euclid(TAU);
            Boundary {
                angle: (a0 + span / 2.0).rem_euclid(TAU),
                inner: (b0.inner + b1.inner) / 2.0,
                outer: (b0.outer + b1.outer) / 2.0,
                next: colours[start],
            }
        })
        .collect()
}

/// Circular runs as (start, length); a run starts where the colour changes.
fn runs(colours: &[Colour]) -> Vec<(usize, usize)> {
    let n = colours.len();
    let starts: Vec<usize> = (0..n)
        .filter(|&i| colours[i] != colours[(i + n - 1) % n])
        .collect();
    starts
        .iter()
        .enumerate()
        .map(|(k, &start)| {
            let end = starts[(k + 1) % starts.len()];
            (start, (end + n - start - 1) % n + 1)
        })
        .collect()
}

fn angle_distance(a: f64, b: f64) -> f64 {
    let d = (a - b).rem_euclid(TAU);
    d.min(TAU - d)
}

fn anchors_from_rays(
    rays: &[Ray],
    centre: Pixel,
    hint: Pixel,
    board: &BoardDimensions,
) -> Result<Vec<DetectedAnchor>, DetectError> {
    let doubles = boundaries(rays, |r| r.double);
    let trebles = boundaries(rays, |r| r.treble);
    for (ring, found) in [("double", doubles.len()), ("treble", trebles.len())] {
        if found != 20 {
            return Err(DetectError::Boundaries { ring, found });
        }
    }
    // The 20 arc is the red double arc whose middle is nearest the hint.
    let arc_middle = |list: &[Boundary], k: usize| {
        let (a, b) = (list[k], list[(k + 1) % 20]);
        let span = (b.angle - a.angle).rem_euclid(TAU);
        (a.angle + span / 2.0).rem_euclid(TAU)
    };
    let twenty = (0..20)
        .filter(|&k| doubles[k].next == Colour::Red)
        .min_by(|&a, &b| {
            let point = |k: usize| {
                let angle = arc_middle(&doubles, k);
                let s = (doubles[k].inner + doubles[k].outer) / 2.0;
                (centre.x + angle.cos() * s - hint.x).hypot(centre.y + angle.sin() * s - hint.y)
            };
            point(a).total_cmp(&point(b))
        })
        .ok_or(DetectError::HintNotNearRing)?;
    let twenty_angle = arc_middle(&doubles, twenty);
    let treble_twenty = (0..20)
        .filter(|&k| trebles[k].next == Colour::Red)
        .min_by(|&a, &b| {
            angle_distance(arc_middle(&trebles, a), twenty_angle)
                .total_cmp(&angle_distance(arc_middle(&trebles, b), twenty_angle))
        })
        .ok_or(DetectError::RingsNotFound("treble 20"))?;

    let mut anchors = Vec::with_capacity(40);
    for (ring, list, first, radius) in [
        (
            "double",
            &doubles,
            twenty,
            (board.double_inner + board.double_outer) / 2.0,
        ),
        (
            "treble",
            &trebles,
            treble_twenty,
            (board.treble_inner + board.treble_outer) / 2.0,
        ),
    ] {
        for k in 0..20 {
            // Arc `first` runs from boundary 5/20 to 20/1, so boundary `k`
            // (between SEGMENTS[k] and SEGMENTS[k + 1]) starts arc first + k + 1.
            let boundary = list[(first + k + 1) % 20];
            let (sin, cos) = boundary.angle.sin_cos();
            let s = (boundary.inner + boundary.outer) / 2.0;
            anchors.push(DetectedAnchor {
                name: format!("{ring}_mid:{}/{}", SEGMENTS[k], SEGMENTS[(k + 1) % 20]),
                correspondence: Correspondence {
                    image: Pixel::new(centre.x + cos * s, centre.y + sin * s),
                    board: BoardPoint::polar_cw_from_top(radius, 18.0 * (k as f64 + 0.5)),
                },
            });
        }
    }
    Ok(anchors)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::multiply;
    use oche_domain::board::Ring;

    /// Renders a synthetic board through a perspective mapping, colouring only
    /// the treble/double bands and bulls as the real board does.
    fn render(image_to_board: &Homography, rotation_deg: f64) -> RgbImage {
        let board = BoardDimensions::wdf();
        let mut image = RgbImage::new(640, 400);
        for y in 0..image.height {
            for x in 0..image.width {
                let Some(p) = image_to_board.to_board(Pixel::new(x as f64, y as f64)) else {
                    continue;
                };
                // Rotate the board within the image to exercise the hint.
                let (sin, cos) = rotation_deg.to_radians().sin_cos();
                let p = BoardPoint::new(p.x * cos - p.y * sin, p.x * sin + p.y * cos);
                let hit = board.hit(p);
                let index = hit
                    .segment
                    .and_then(|s| SEGMENTS.iter().position(|&v| v == s));
                let colour = match (hit.ring, index) {
                    (Ring::InnerBull, _) => [200, 20, 40],
                    (Ring::OuterBull, _) => [10, 150, 110],
                    (Ring::Treble | Ring::Double, Some(i)) if i.is_multiple_of(2) => [200, 20, 40],
                    (Ring::Treble | Ring::Double, Some(_)) => [10, 150, 110],
                    (Ring::InnerSingle | Ring::OuterSingle, Some(i)) if i.is_multiple_of(2) => {
                        [20, 20, 25]
                    }
                    (Ring::InnerSingle | Ring::OuterSingle, Some(_)) => [185, 190, 190],
                    _ => [30, 30, 30],
                };
                image.data[(y * image.width + x) * 3..][..3].copy_from_slice(&colour);
            }
        }
        image
    }

    fn camera() -> Homography {
        // Image → board for a mildly oblique view centred at (320, 200).
        let points: Vec<_> = [
            ((320.0, 200.0), (0.0, 0.0)),
            ((520.0, 205.0), (180.0, 0.0)),
            ((315.0, 60.0), (0.0, 180.0)),
            ((125.0, 195.0), (-180.0, 0.0)),
            ((325.0, 360.0), (0.0, -180.0)),
            ((470.0, 90.0), (127.0, 127.0)),
        ]
        .iter()
        .map(|&((ix, iy), (bx, by))| Correspondence {
            image: Pixel::new(ix, iy),
            board: BoardPoint::new(bx, by),
        })
        .collect();
        Homography::fit(&points).unwrap().homography
    }

    #[test]
    fn detects_all_anchors_on_a_synthetic_perspective_board() {
        let mapping = camera();
        let image = render(&mapping, 0.0);
        let hint = mapping.to_image(BoardPoint::new(0.0, 190.0)).unwrap();
        let detection = detect(&image, hint, &BoardDimensions::wdf()).unwrap();
        assert_eq!(detection.anchors.len(), 40);
        // Pixel quantization limits accuracy; 1 px is about 1 mm here.
        assert!(
            detection.fit.residuals.rms_mm < 1.5,
            "{:?}",
            detection.fit.residuals.rms_mm
        );
        assert!(
            detection.treble_holdout.rms_mm < 2.5,
            "{:?}",
            detection.treble_holdout.rms_mm
        );
        let bull = mapping.to_image(BoardPoint::new(0.0, 0.0)).unwrap();
        assert!((detection.centre.x - bull.x).hypot(detection.centre.y - bull.y) < 1.5);
        let twenty = detection
            .fit
            .homography
            .to_board(mapping.to_image(BoardPoint::new(0.0, 140.0)).unwrap())
            .unwrap();
        assert_eq!(BoardDimensions::wdf().hit(twenty).label(), "S20");
    }

    #[test]
    fn a_board_partly_out_of_the_picture_is_reported_as_such() {
        let mapping = camera();
        let whole = detect(
            &render(&mapping, 0.0),
            mapping.to_image(BoardPoint::new(0.0, 190.0)).unwrap(),
            &BoardDimensions::wdf(),
        )
        .unwrap();
        assert_eq!(whole.out_of_frame_deg, 0.0);
        // The same view moved 170 px to the right: the double ring (about
        // 190 px from the bull) runs past the 640 px picture over some 75°,
        // while the treble ring (about 120 px) stays in view.
        let shifted = Homography::from_matrix(multiply(
            &mapping.matrix(),
            &[[1.0, 0.0, -170.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        ))
        .unwrap();
        let hint = shifted.to_image(BoardPoint::new(0.0, 190.0)).unwrap();
        match detect(&render(&shifted, 0.0), hint, &BoardDimensions::wdf()) {
            Err(DetectError::OutOfFrame { degrees }) => {
                assert!(degrees > 30.0 && degrees < 180.0, "{degrees}");
            }
            other => panic!("expected OutOfFrame, got {other:?}"),
        }
    }

    #[test]
    fn hint_selects_orientation_among_repeating_colours() {
        let mapping = camera();
        // Rotate the printed board by two segments; 20 now sits where 18 was.
        let image = render(&mapping, 36.0);
        let hint = mapping
            .to_image(BoardPoint::polar_cw_from_top(190.0, 36.0))
            .unwrap();
        let detection = detect(&image, hint, &BoardDimensions::wdf()).unwrap();
        let probe = mapping
            .to_image(BoardPoint::polar_cw_from_top(140.0, 36.0))
            .unwrap();
        let mapped = detection.fit.homography.to_board(probe).unwrap();
        assert_eq!(BoardDimensions::wdf().hit(mapped).label(), "S20");
    }

    #[test]
    fn wide_wires_on_a_squeezed_ring_are_bridged() {
        let mapping = camera();
        let mut image = render(&mapping, 0.0);
        // Thicken three neighbouring radial wires on the double ring to 7 px,
        // as a steep view makes the far side's wires look: two segments are
        // cut off from the rest of the ring at the first bridge.
        for wire in [-27.0, -9.0, 9.0] {
            let inner = mapping
                .to_image(BoardPoint::polar_cw_from_top(150.0, wire))
                .unwrap();
            let outer = mapping
                .to_image(BoardPoint::polar_cw_from_top(180.0, wire))
                .unwrap();
            let (dx, dy) = (outer.x - inner.x, outer.y - inner.y);
            let length = dx.hypot(dy);
            for y in 0..image.height {
                for x in 0..image.width {
                    let (px, py) = (x as f64 - inner.x, y as f64 - inner.y);
                    let along = (px * dx + py * dy) / length;
                    let across = (px * dy - py * dx).abs() / length;
                    if (0.0..=length).contains(&along) && across <= 3.5 {
                        image.data[(y * image.width + x) * 3..][..3].copy_from_slice(&[30, 30, 30]);
                    }
                }
            }
        }
        let colours: Vec<_> = image
            .data
            .chunks_exact(3)
            .map(|p| classify([p[0], p[1], p[2]]))
            .collect();
        let hint = mapping.to_image(BoardPoint::new(0.0, 190.0)).unwrap();
        let board = BoardDimensions::wdf();
        assert!(matches!(
            detect_bridged(&image, &colours, BRIDGES[0], hint, &board),
            Err(DetectError::Boundaries { .. })
        ));
        let detection = detect(&image, hint, &board).unwrap();
        assert_eq!(detection.anchors.len(), 40);
        assert!(
            detection.fit.residuals.rms_mm < 1.5,
            "{:?}",
            detection.fit.residuals.rms_mm
        );
    }

    #[test]
    fn colour_classes_match_recorded_samples() {
        // Samples from the 2026-10-29 recordings, auto and fixed 5500 K white balance.
        for red in [[171, 27, 50], [234, 0, 9], [100, 9, 18]] {
            assert_eq!(classify(red), Some(Colour::Red), "{red:?}");
        }
        for green in [[0, 156, 112], [17, 110, 100], [46, 148, 109]] {
            assert_eq!(classify(green), Some(Colour::Green), "{green:?}");
        }
        for other in [
            [180, 190, 191],
            [246, 175, 183],
            [47, 0, 6],
            [20, 19, 25],
            [122, 99, 91],
        ] {
            assert_eq!(classify(other), None, "{other:?}");
        }
    }

    #[test]
    fn missing_rings_are_reported() {
        let blank = RgbImage::new(64, 64);
        assert!(matches!(
            detect(&blank, Pixel::new(0.0, 0.0), &BoardDimensions::wdf()),
            Err(DetectError::RingsNotFound(_))
        ));
    }
}
