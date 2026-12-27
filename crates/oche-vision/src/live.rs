//! Streaming dart detection over analysed frames from every camera.
//!
//! A camera is still when its downsampled frame barely changes from the
//! previous one. Once every camera has been still for a minimum time, the most
//! recent still frames are averaged into a reference and compared with the
//! previous reference. The largest changed region per camera gives a shaft
//! line on the board, the lines are fused, and the change is reported as an
//! arrival or a removal. The first still scene is taken as the empty board.
//!
//! With the board's dimensions ([`Detector::check_occupancy`]), each still
//! scene is also judged on its own (see [`crate::occupancy`]): the first scene
//! becomes the empty board only when every camera sees it empty, an "arrival"
//! that leaves an empty board empty is dismissed (exposure or lighting
//! settling, not a dart), and a removal empties the board when every camera
//! sees it empty. Before any of that, a camera that cannot see the board's
//! segments (light off) stops the judging until every camera sees them again.
//!
//! The thresholds are the ones validated on the 2026-10-29 recordings at
//! 10 analyses per second; they are starting values, not tuned limits.

use std::collections::VecDeque;
use std::time::Instant;

use oche_domain::board::{BoardDimensions, BoardLine, BoardPoint};

use crate::compensate::{CompensateOptions, DartMove, compensate};
use crate::mask::{
    Axis, GrayImage, RansacOptions, ShaftFit, dilate, flight_and_tip, join_aligned, label,
    line_ends, narrow_points, principal_axis, ransac_lines, remove_thin, shaft_axis,
};
use crate::occupancy::{Cells, OccupancySettings, View};
use crate::{
    Abstention, FusionLimits, Impact, LineObservation, TipObservation, fuse_lines, fuse_with_tips,
};

/// Maps an image line through two pixels onto the board plane.
pub trait LineMapper: Send + Sync {
    fn line_to_board(&self, a: (f64, f64), b: (f64, f64)) -> Option<BoardLine>;
    /// The board-plane point (mm) a pixel looks at, or `None` when its ray
    /// does not meet the board plane in front of the camera.
    fn pixel_to_board(&self, pixel: (f64, f64)) -> Option<(f64, f64)>;
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    /// Only pixels whose board-plane point lies within this radius (mm) are
    /// watched; the rest of each frame is blanked before anything else, so
    /// people and things moving beside the board neither keep the scene from
    /// settling nor become the "dart". A dart's flight stands off the board and
    /// projects onto the plane outside the board, so this is wider than the
    /// board. 0 watches the whole frame, as does a camera without a mapping.
    pub watch_radius_mm: f64,
    /// Only pixels within this radius (mm) decide whether the scene moves,
    /// while the watched radius above still finds the dart, flight and all.
    /// 0 uses the watched radius: a flight projects far outside the board and
    /// keeps swinging after the dart lands, and must settle before the scene
    /// is judged (see [`MOTION_RADIUS_MM`]).
    pub motion_radius_mm: f64,
    pub motion_factor: usize,
    pub motion_threshold: u8,
    /// Changed fraction of the downsampled frame below which a camera is still.
    pub still_fraction: f64,
    pub min_still_seconds: f64,
    /// Still frames averaged into a reference.
    pub reference_frames: usize,
    pub change_threshold: u8,
    pub min_region: usize,
    /// Move the darts already on the board to where the new scene shows them
    /// before looking for the new dart (see [`crate::compensate`]): a nudged
    /// dart then leaves no outline.
    pub compensate_moves: bool,
    /// Largest translation (px) and rotation (degrees) searched per old dart.
    pub move_search_px: i64,
    pub move_max_deg: f64,
    /// Lines narrower than `2 * radius + 1` px are removed from the fresh mask
    /// (see [`crate::mask::remove_thin`]); 0 disables it.
    pub fresh_open_radius: usize,
    /// Removed pixels within this distance of a solid shape are kept, so thin
    /// junctions of the new dart (shaft to flight) are not cut.
    pub fresh_reconnect_px: usize,
    /// Apply that filter only within this distance of old-dart pixels (their
    /// displaced edges are what it removes); 0 applies it everywhere.
    pub thin_near_old_px: usize,
    /// Choose the dart's pieces by a line instead of by size: the line covering
    /// the most length over all fresh pixels is found first, and every group it
    /// passes through with at least `line_select_min_px` pixels is kept.
    /// Otherwise, or when no line is found, the largest group is kept (plus
    /// `join_aligned`).
    pub select_by_line: bool,
    pub line_select_min_px: usize,
    /// Also take groups that continue the chosen one along the dart's line
    /// (see [`crate::mask::join_aligned`]).
    pub join_aligned: bool,
    pub join_max_gap_px: f64,
    pub join_max_offset_px: f64,
    /// Candidate lines per camera from sequential RANSAC on the chosen region
    /// without its flight. When the cameras' main lines disagree, the fusion
    /// tries these and keeps the combination that agrees best. 0: off.
    pub line_candidates: usize,
    /// A shaft fit whose midpoints scatter more than this (RMS, px) likely
    /// mixes two things (the dart and a stray piece); the alternatives are then
    /// tried even when the cameras' main lines agree.
    pub poor_fit_rms_px: f64,
    /// Dilation radius used only to group mask pieces into one region.
    pub group_radius: usize,
    pub min_elongation: f64,
    /// Slices wider than this multiple of the narrow-quartile width are flight.
    pub max_width_ratio: f64,
    pub min_slices: usize,
    pub line_sigma_mm: f64,
    /// Uncertainty of a principal-axis line used when no shaft fit exists.
    pub fallback_sigma_mm: f64,
    /// Uncertainty along its line of where a camera sees the dart end, for
    /// the impact with tip points (see [`crate::fuse_with_tips`]). A starting
    /// value, not yet measured on the recordings.
    pub tip_sigma_mm: f64,
    pub limits: FusionLimits,
    /// A camera sees an empty board when the pixels still differing from the
    /// last empty board are at most this share of what the visit's arrivals
    /// changed. Darts leave holes, so an exact match is never expected. The
    /// board is empty when most cameras agree.
    pub empty_ratio: f64,
    /// Changed fraction above which a change is a disturbance (lighting, a
    /// moved camera, a large object) rather than darts.
    pub disturbance_fraction: f64,
    /// Whether a still scene shows an empty board, used once the detector
    /// knows the board's dimensions.
    pub occupancy: OccupancySettings,
}

/// Changes this far past the double's outer wire count as on the board; beyond
/// it, thin changes are taken for the surround shifting (see [`change`]).
pub const OFF_BOARD_MARGIN_MM: f64 = 10.0;

/// Default for [`Settings::watch_radius_mm`].
pub const WATCH_RADIUS_MM: f64 = 450.0;
/// Default for [`Settings::motion_radius_mm`]: 0, the watched radius. Judging
/// motion within the board and 2 cm (190 mm, in 0.1.18) can let the scene
/// settle while a flight, which projects well outside the board, still swings;
/// on the installed board 6 of 42 darts then came out uncertain (see
/// `docs/discovery.md`).
pub const MOTION_RADIUS_MM: f64 = 0.0;

impl Default for Settings {
    fn default() -> Self {
        Self {
            watch_radius_mm: WATCH_RADIUS_MM,
            motion_radius_mm: MOTION_RADIUS_MM,
            motion_factor: 4,
            motion_threshold: 15,
            still_fraction: 0.0005,
            min_still_seconds: 1.0,
            reference_frames: 5,
            change_threshold: 30,
            min_region: 80,
            compensate_moves: true,
            move_search_px: 5,
            move_max_deg: 3.0,
            fresh_open_radius: 1,
            fresh_reconnect_px: 3,
            thin_near_old_px: 8,
            select_by_line: true,
            line_select_min_px: 20,
            join_aligned: true,
            join_max_gap_px: 40.0,
            join_max_offset_px: 6.0,
            line_candidates: 2,
            poor_fit_rms_px: 3.0,
            group_radius: 4,
            min_elongation: 3.0,
            max_width_ratio: 2.0,
            min_slices: 20,
            line_sigma_mm: 2.0,
            fallback_sigma_mm: 4.0,
            tip_sigma_mm: 3.0,
            limits: FusionLimits {
                min_angle_deg: 10.0,
                max_residual_sigma: 3.0,
            },
            empty_ratio: 0.25,
            disturbance_fraction: 0.05,
            occupancy: OccupancySettings::default(),
        }
    }
}

/// What one camera saw change between two still scenes.
pub struct CameraChange {
    pub slot: u8,
    pub changed_pixels: usize,
    /// Of those, the pixels newly covered since the last scene: what the dart
    /// line is fitted to.
    pub fresh_pixels: usize,
    /// Positive when the new scene differs more from the empty board than the
    /// previous scene did, i.e. something arrived.
    pub arrival_score: f64,
    pub region: Option<(usize, Axis)>,
    pub shaft: Option<ShaftFit>,
    pub line: Option<LineObservation>,
    /// Two pixels on the fitted dart line, and the tip when a flight settled it,
    /// for drawing the detection over the frame.
    pub image_line: Option<[(f64, f64); 2]>,
    pub tip: Option<(f64, f64)>,
    /// Where the dart's end may touch the board, on the board plane: the end
    /// of the fitted line away from a visible flight, or both ends when no
    /// flight settles which one is the tip. Empty without a line or mapping.
    pub tip_candidates: Vec<BoardPoint>,
    /// Time spent finding `tip_candidates`, in microseconds.
    pub tip_micros: u64,
    /// How `line` was obtained.
    pub method: Option<LineMethod>,
    /// Other candidate lines, each with two image pixels on it, for the fusion
    /// to try when the cameras' main lines disagree.
    pub alternatives: Vec<([(f64, f64); 2], LineObservation)>,
    /// How the darts already on the board moved (see [`crate::compensate`]).
    pub moves: Vec<DartMove>,
    /// The change mask and new reference, kept only when requested.
    pub detail: Option<(Vec<bool>, GrayImage)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineMethod {
    /// Centre line of the barrel and shaft.
    Shaft,
    /// From a visible flight to the farthest changed pixel.
    Flight,
    /// Principal axis of the changed pixels, when nothing better exists.
    PrincipalAxis,
    /// A sequential RANSAC alternative the fusion preferred.
    Ransac,
}

/// Outlying board area (mm²) per camera slot; see [`crate::occupancy`].
pub type Occupancy = Vec<(u8, f64)>;

pub enum Event {
    /// The first still scene, taken as the empty board.
    Baseline { timestamp: f64 },
    /// The first still scene shows something on the board, so it is not taken
    /// as the empty board; the next still scene is judged again.
    NotEmpty {
        timestamp: f64,
        occupancy: Occupancy,
    },
    Arrival {
        timestamp: f64,
        changes: Vec<CameraChange>,
        /// From the cameras' lines alone.
        impact: Result<Impact, Abstention>,
        /// The same lines refined by the cameras' tip points (see
        /// [`fuse_tips`]); the consumer chooses which one to report.
        tips: Result<Impact, Abstention>,
        /// Time the tip points added, in microseconds.
        tip_micros: u64,
    },
    /// What looked like an arrival on an empty board, while every camera
    /// still sees the board empty: exposure or lighting settling, not a dart.
    /// The new scene becomes the empty board.
    Dismissed {
        timestamp: f64,
        changes: Vec<CameraChange>,
        occupancy: Occupancy,
    },
    Removal {
        timestamp: f64,
        changes: Vec<CameraChange>,
        /// Every camera now sees an empty board.
        empty: bool,
        /// Pixels per camera that still differ from the last empty board.
        remaining: Vec<usize>,
        /// Pixels per camera that this visit's arrivals changed.
        added: Vec<usize>,
        /// When known, what decided `empty` instead of those pixel counts.
        occupancy: Option<Occupancy>,
    },
    /// A large change that is not darts; the new scene is accepted silently.
    Disturbance { timestamp: f64 },
    /// These cameras cannot see the board (the light is off, a lens is
    /// covered), with the contrast each measured: nothing is judged, and the
    /// next still scene every camera sees is judged as the first one.
    Blind {
        timestamp: f64,
        cameras: Vec<(u8, u8)>,
    },
}

struct Camera {
    slot: u8,
    mapper: Option<Box<dyn LineMapper>>,
    /// Watched pixels for frames of this size, from the mapper.
    watched: Option<(usize, usize, Vec<bool>)>,
    /// Pixels on the board, out to [`OFF_BOARD_MARGIN_MM`] past the double, for
    /// their frame size (see [`change`]).
    on_board: Option<(usize, usize, Vec<bool>)>,
    /// Pixels of the downsampled frame that decide motion, for its size.
    moving: Option<(usize, usize, Vec<bool>)>,
    /// Scoring cells for frames of their size, from the mapper.
    cells: Option<Cells>,
    previous_small: Option<GrayImage>,
    still_since: Option<f64>,
    latest: f64,
    recent: VecDeque<GrayImage>,
    /// The last frame seen while moving, for a camera that stops sending before
    /// it is still again (see [`STALE_SECONDS`]).
    last: Option<GrayImage>,
}

/// A camera whose newest frame is this much older than the others' has stopped
/// sending (unplugged, or stuck in its driver): the scene settles and is judged
/// with the cameras still sending, so two of three cameras go on scoring.
pub const STALE_SECONDS: f64 = 1.0;

pub struct Detector {
    settings: Settings,
    cameras: Vec<Camera>,
    settled: bool,
    reference: Option<Vec<GrayImage>>,
    empty: Option<Vec<GrayImage>>,
    /// The settled scene is the empty board.
    scene_empty: bool,
    /// Pixels changed per camera by arrivals since the board was last empty.
    visit_pixels: Vec<usize>,
    keep_detail: bool,
    /// Judge each still scene's occupancy on this board.
    board: Option<BoardDimensions>,
    /// Why there is no empty board yet, as last reported.
    waiting: Option<Waiting>,
    /// When to judge the still scene again while waiting.
    rejudge_at: Option<f64>,
    /// The settled scene's dart was judged once already and the views disagreed.
    retried: bool,
    /// The first look at that dart, reported as it was if something moves
    /// before the second look (see [`Self::push`]).
    pending: Option<Pending>,
}

/// Why the detector has no empty board to compare with.
#[derive(Debug, Clone, PartialEq)]
enum Waiting {
    /// These cameras cannot see the board.
    Blind(Vec<u8>),
    /// Something is on the board.
    NotEmpty,
}

impl Camera {
    /// Sets pixels outside the watched radius to black, the same in every frame,
    /// so they never change.
    fn blank_unwatched(&mut self, luma: &mut GrayImage, radius_mm: f64) {
        let Some(mapper) = self.mapper.as_ref().filter(|_| radius_mm > 0.0) else {
            return;
        };
        let (width, height) = (luma.width, luma.height);
        if !matches!(&self.watched, Some((w, h, _)) if *w == width && *h == height) {
            let watched = (0..width * height)
                .map(|i| {
                    mapper
                        .pixel_to_board(((i % width) as f64, (i / width) as f64))
                        .is_some_and(|(x, y)| x.hypot(y) <= radius_mm)
                })
                .collect();
            self.watched = Some((width, height, watched));
        }
        if let Some((_, _, watched)) = &self.watched {
            for (pixel, watched) in luma.data.iter_mut().zip(watched) {
                if !watched {
                    *pixel = 0;
                }
            }
        }
    }
}

impl Camera {
    /// Remembers which pixels look at the board, out to `radius_mm`.
    fn map_board(&mut self, luma: &GrayImage, radius_mm: f64) {
        let Some(mapper) = self.mapper.as_ref() else {
            return;
        };
        let (width, height) = (luma.width, luma.height);
        if !matches!(&self.on_board, Some((w, h, _)) if *w == width && *h == height) {
            let on_board = (0..width * height)
                .map(|i| {
                    mapper
                        .pixel_to_board(((i % width) as f64, (i / width) as f64))
                        .is_some_and(|(x, y)| x.hypot(y) <= radius_mm)
                })
                .collect();
            self.on_board = Some((width, height, on_board));
        }
    }

    /// Sets pixels of the downsampled frame outside the motion radius to
    /// black, the same in every frame, so they never count as motion.
    fn blank_still(&mut self, small: &mut GrayImage, factor: usize, radius_mm: f64) {
        let Some(mapper) = self.mapper.as_ref().filter(|_| radius_mm > 0.0) else {
            return;
        };
        let (width, height) = (small.width, small.height);
        if !matches!(&self.moving, Some((w, h, _)) if *w == width && *h == height) {
            let centre = |i: usize| (i as f64 + 0.5) * factor as f64;
            let moving = (0..width * height)
                .map(|i| {
                    mapper
                        .pixel_to_board((centre(i % width), centre(i / width)))
                        .is_some_and(|(x, y)| x.hypot(y) <= radius_mm)
                })
                .collect();
            self.moving = Some((width, height, moving));
        }
        if let Some((_, _, moving)) = &self.moving {
            for (pixel, moving) in small.data.iter_mut().zip(moving) {
                if !moving {
                    *pixel = 0;
                }
            }
        }
    }
}

impl Detector {
    /// One entry per camera slot; a camera without a mapper still contributes
    /// to stillness and occupancy but not to impact estimation.
    pub fn new(cameras: Vec<(u8, Option<Box<dyn LineMapper>>)>, settings: Settings) -> Self {
        Self {
            settings,
            cameras: cameras
                .into_iter()
                .map(|(slot, mapper)| Camera {
                    slot,
                    mapper,
                    watched: None,
                    on_board: None,
                    moving: None,
                    cells: None,
                    previous_small: None,
                    still_since: None,
                    latest: f64::NEG_INFINITY,
                    recent: VecDeque::new(),
                    last: None,
                })
                .collect(),
            settled: false,
            reference: None,
            empty: None,
            scene_empty: false,
            visit_pixels: Vec::new(),
            keep_detail: false,
            board: None,
            waiting: None,
            rejudge_at: None,
            retried: false,
            pending: None,
        }
    }

    /// Records why the detector is waiting and when to look again; true when
    /// that differs from what was last reported.
    fn wait(&mut self, verdict: Waiting, timestamp: f64) -> bool {
        self.rejudge_at = Some(timestamp + self.settings.min_still_seconds);
        self.waiting.replace(verdict.clone()) != Some(verdict)
    }

    /// Keep masks and references in each change, for overlays.
    pub fn keep_detail(mut self) -> Self {
        self.keep_detail = true;
        self
    }

    /// Judge from every camera whether each still scene shows an empty board
    /// (see [`crate::occupancy`]). Takes effect only while every camera has a
    /// mapper.
    pub fn check_occupancy(mut self, board: BoardDimensions) -> Self {
        self.board = Some(board);
        self
    }

    /// What each camera sees of the board, or `None` when occupancy is not
    /// checked or some camera has no mapper.
    fn views(&mut self, scenes: &[GrayImage]) -> Option<Vec<(u8, View)>> {
        let board = self.board?;
        let settings = self.settings.occupancy;
        self.cameras
            .iter_mut()
            .zip(scenes)
            .map(|(camera, scene)| {
                let mapper = camera.mapper.as_deref()?;
                if !camera.cells.as_ref().is_some_and(|c| c.fits(scene)) {
                    camera.cells = Some(Cells::new(
                        mapper,
                        &board,
                        scene.width,
                        scene.height,
                        &settings,
                    ));
                }
                let view = camera.cells.as_ref()?.judge(scene, &settings)?;
                Some((camera.slot, view))
            })
            .collect()
    }

    /// No scene is settled: some camera still sees movement, or the cameras
    /// have not yet been still long enough.
    pub fn in_motion(&self) -> bool {
        // Waiting for a dart's second look is not motion: nothing moved.
        !self.settled && self.pending.is_none()
    }

    /// A dart's first look, reported as it was: its scene becomes the reference.
    fn report_pending(&mut self) -> Option<Event> {
        let first = self.pending.take()?;
        self.retried = false;
        self.reference = Some(first.reference);
        self.scene_empty = false;
        for (total, change) in self.visit_pixels.iter_mut().zip(&first.changes) {
            *total += change.changed_pixels;
        }
        Some(Event::Arrival {
            timestamp: first.timestamp,
            changes: first.changes,
            impact: first.impact,
            tips: first.tips,
            tip_micros: first.tip_micros,
        })
    }

    /// Take the next still scene as the empty board.
    pub fn reset_empty(&mut self) {
        self.retried = false;
        self.pending = None;
        self.reference = None;
        self.empty = None;
        self.scene_empty = false;
        self.visit_pixels.clear();
        self.settled = false;
        self.waiting = None;
        self.rejudge_at = None;
    }

    /// Replaces the settled references with each camera's latest still frames,
    /// so a change is measured against the scene just before it and slow
    /// lighting drift during long still periods does not count as change.
    fn refresh_references(&mut self) {
        let Some(reference) = self.reference.as_mut() else {
            return;
        };
        for (camera, image) in self.cameras.iter().zip(reference.iter_mut()) {
            if let Some(mean) = GrayImage::mean(&camera.recent.iter().collect::<Vec<_>>())
                && mean.width == image.width
                && mean.height == image.height
            {
                *image = mean;
            }
        }
        if self.scene_empty {
            self.empty = Some(reference.clone());
        }
    }

    pub fn push(&mut self, slot: u8, timestamp: f64, mut luma: GrayImage) -> Option<Event> {
        let settings = self.settings;
        let board_radius = self
            .board
            .map_or(BoardDimensions::wdf().double_outer, |b| b.double_outer);
        let camera = self.cameras.iter_mut().find(|c| c.slot == slot)?;
        if timestamp <= camera.latest {
            return None;
        }
        camera.latest = timestamp;
        camera.blank_unwatched(&mut luma, settings.watch_radius_mm);
        camera.map_board(&luma, board_radius + OFF_BOARD_MARGIN_MM);
        let mut small = luma.downsample(settings.motion_factor);
        camera.blank_still(
            &mut small,
            settings.motion_factor,
            settings.motion_radius_mm,
        );
        let still = camera.previous_small.as_ref().is_some_and(|previous| {
            previous.width == small.width
                && previous.height == small.height
                && (previous
                    .changed(&small, settings.motion_threshold)
                    .iter()
                    .filter(|c| **c)
                    .count() as f64)
                    < settings.still_fraction * small.data.len() as f64
        });
        camera.previous_small = Some(small);
        if still {
            camera.still_since.get_or_insert(timestamp);
            camera.recent.push_back(luma);
            if camera.recent.len() > settings.reference_frames {
                camera.recent.pop_front();
            }
        } else {
            // The first motion after a settled scene: remember that scene as it
            // looked just now, before this camera's still frames are discarded.
            if self.settled {
                self.refresh_references();
                self.settled = false;
            }
            let camera = self.cameras.iter_mut().find(|c| c.slot == slot)?;
            camera.still_since = None;
            camera.recent.clear();
            camera.last = Some(luma);
            // Something moved while a dart waited for its second look, maybe the
            // next dart or a hand: the first look is reported as it was, and the
            // scene it saw becomes the reference, so no dart is lost or merged.
            return self.report_pending();
        }
        // Without an empty board, a still scene is judged again from time to
        // time: what first read as darts or darkness may have been the
        // cameras still adjusting, and nothing need move for that to pass.
        let rejudge = self.settled && self.rejudge_at.is_some_and(|at| timestamp >= at);
        let newest = self
            .cameras
            .iter()
            .map(|c| c.latest)
            .fold(f64::NEG_INFINITY, f64::max);
        let sending = |c: &Camera| newest - c.latest <= STALE_SECONDS;
        if !rejudge
            && (self.settled
                || !self.cameras.iter().all(|c| {
                    !sending(c)
                        || c.still_since
                            .is_some_and(|since| c.latest - since >= settings.min_still_seconds)
                }))
        {
            return None;
        }
        self.settled = true;
        // Each camera's still frames are averaged on its own thread.
        let reference: Vec<GrayImage> = std::thread::scope(|scope| {
            let workers: Vec<_> = self
                .cameras
                .iter()
                .map(|c| {
                    scope.spawn(move || {
                        // A camera that stopped sending keeps its last picture.
                        if c.recent.is_empty() {
                            c.last.clone()
                        } else {
                            GrayImage::mean(&c.recent.iter().collect::<Vec<_>>())
                        }
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().expect("averaging a camera's frames panicked"))
                .collect::<Option<_>>()
        })?;
        let timestamp = self
            .cameras
            .iter()
            .map(|c| c.latest)
            .fold(f64::NEG_INFINITY, f64::max);
        let views = self.views(&reference);
        if let Some(views) = &views {
            let blind: Vec<(u8, u8)> = views
                .iter()
                .filter(|(_, view)| !view.sees_board(&settings.occupancy))
                .map(|(slot, view)| (*slot, view.contrast))
                .collect();
            if !blind.is_empty() {
                // A dark view is even in every cell and would pass for an
                // empty board. Judge nothing, and once every camera sees the
                // board again start over from the board as it is then.
                self.reference = None;
                self.empty = None;
                self.scene_empty = false;
                self.visit_pixels.iter_mut().for_each(|p| *p = 0);
                let verdict = Waiting::Blind(blind.iter().map(|(slot, _)| *slot).collect());
                return self.wait(verdict, timestamp).then_some(Event::Blind {
                    timestamp,
                    cameras: blind,
                });
            }
        }
        let occupancy: Option<Occupancy> = views.map(|views| {
            views
                .into_iter()
                .map(|(slot, view)| (slot, view.outlying_mm2))
                .collect()
        });
        let limit = settings.occupancy.occupied_mm2;
        // Most cameras decide, as for an empty board after a takeout: a dart left
        // in the board shows in most views, while one camera alone that sees
        // something is usually a wire its calibration has drifted from (the
        // board or the camera moved a little), which would otherwise keep the
        // board "not empty" until a recalibration.
        let occupied = occupancy.as_ref().map(|o| {
            let seeing = o.iter().filter(|(_, area)| *area > limit).count();
            seeing * 2 > o.len()
        });
        if self.reference.is_none() && occupied == Some(true) {
            // Darts left in the board (or a hand) must not become part of the
            // empty board, or they would never be counted or taken out.
            return self
                .wait(Waiting::NotEmpty, timestamp)
                .then(|| Event::NotEmpty {
                    timestamp,
                    occupancy: occupancy.unwrap_or_default(),
                });
        }
        self.waiting = None;
        self.rejudge_at = None;
        let Some(before) = self.reference.replace(reference.clone()) else {
            self.empty = Some(reference);
            self.scene_empty = true;
            self.visit_pixels = vec![0; self.cameras.len()];
            return Some(Event::Baseline { timestamp });
        };
        let empty = self.empty.as_ref()?;
        if before
            .iter()
            .zip(&reference)
            .any(|(a, b)| a.width != b.width || a.height != b.height)
        {
            self.empty = Some(reference);
            self.scene_empty = true;
            self.visit_pixels = vec![0; self.cameras.len()];
            return Some(Event::Disturbance { timestamp });
        }
        // Each camera's change is analysed on its own thread: on a Raspberry Pi
        // the three together otherwise take most of the time from a settled
        // scene to the score.
        let keep_detail = self.keep_detail;
        let mut changes: Vec<CameraChange> = std::thread::scope(|scope| {
            let workers: Vec<_> = self
                .cameras
                .iter()
                .zip(before.iter().zip(&reference).zip(empty))
                .map(|(camera, ((before, after), empty))| {
                    scope
                        .spawn(move || change(camera, before, after, empty, &settings, keep_detail))
                })
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().expect("a camera's change analysis panicked"))
                .collect()
        });
        if changes
            .iter()
            .all(|c| c.changed_pixels < settings.min_region)
        {
            // A dart waiting for its second look is never dropped.
            return self.report_pending();
        }
        if changes.iter().zip(&reference).any(|(c, r)| {
            c.changed_pixels as f64 > settings.disturbance_fraction * r.data.len() as f64
        }) {
            if let Some(first) = self.report_pending() {
                return Some(first);
            }
            // After a large change, such as the light, the empty board no longer
            // looks like the board, and every later dart would differ from it
            // everywhere. The scene now, darts and all, takes its place: new darts
            // are what differs from it, and whether the board is empty is then
            // told by the scoring cells, as at a takeout.
            self.empty = Some(reference);
            if occupied == Some(false) {
                self.scene_empty = true;
                self.visit_pixels = vec![0; self.cameras.len()];
            }
            return Some(Event::Disturbance { timestamp });
        }
        let arrivals = changes.iter().filter(|c| c.arrival_score > 0.0).count();
        if arrivals * 2 > changes.len() {
            let impact = fuse_changes(&mut changes, &settings);
            // The scoring cells still look empty: either nothing landed (the
            // empty board only looks different, as when exposure settles after
            // the cameras open) or the visit's first dart missed the board,
            // where no cell looks. A miss shows as dart lines that meet off the
            // board; lines that do not meet are not enough to tell.
            let off_board = self.board.is_some_and(|board| {
                impact
                    .as_ref()
                    .is_ok_and(|impact| impact.point.radius() > board.double_outer)
            });
            // Any camera seeing something on the board keeps a first dart, which
            // may be plain in one view only (unlike the empty-board decisions,
            // where most cameras decide).
            let seen_by_any = occupancy
                .as_ref()
                .map(|o| o.iter().any(|(_, area)| *area > limit));
            if self.scene_empty && seen_by_any == Some(false) && !off_board {
                self.retried = false;
                self.pending = None;
                self.empty = Some(reference);
                return Some(Event::Dismissed {
                    timestamp,
                    changes,
                    occupancy: occupancy.unwrap_or_default(),
                });
            }
            let started = Instant::now();
            let tips = fuse_tips(&changes, &impact, &settings);
            let tip_micros = changes.iter().map(|c| c.tip_micros).sum::<u64>()
                + started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
            // Views that disagree are looked at once more on fresh frames: a
            // dart a camera sees small moves too few pixels to count as motion,
            // so the scene can settle while it still swings in that view.
            if impact.is_err() && !self.retried {
                self.retried = true;
                self.pending = Some(Pending {
                    reference,
                    timestamp,
                    changes,
                    impact,
                    tips,
                    tip_micros,
                });
                self.reference = Some(before);
                self.settled = false;
                for camera in &mut self.cameras {
                    camera.still_since = None;
                    camera.recent.clear();
                }
                return None;
            }
            self.retried = false;
            self.pending = None;
            self.scene_empty = false;
            for (total, change) in self.visit_pixels.iter_mut().zip(&changes) {
                *total += change.changed_pixels;
            }
            return Some(Event::Arrival {
                timestamp,
                changes,
                impact,
                tips,
                tip_micros,
            });
        }
        let remaining: Vec<usize> = reference
            .iter()
            .zip(empty)
            .map(|(r, e)| {
                r.changed(e, settings.change_threshold)
                    .iter()
                    .filter(|c| **c)
                    .count()
            })
            .collect();
        let added = self.visit_pixels.clone();
        // A majority decides: a camera that saw the visit's darts only small is
        // easily swayed by a shadow, while a dart left behind shows in most views.
        let empty_views = remaining
            .iter()
            .zip(&added)
            .filter(|(left, added)| **left as f64 <= settings.empty_ratio * **added as f64)
            .count();
        // Every camera seeing the board empty is direct evidence; the pixel
        // counts only compare with an empty board that may have drifted.
        let now_empty = occupied.map_or(empty_views * 2 > remaining.len(), |o| !o);
        if now_empty {
            // Restart from this board: earlier holes and lighting drift no
            // longer count against the next visit.
            self.empty = Some(reference);
            self.visit_pixels.iter_mut().for_each(|p| *p = 0);
        }
        self.scene_empty = now_empty;
        Some(Event::Removal {
            timestamp,
            changes,
            empty: now_empty,
            remaining,
            added,
            occupancy,
        })
    }
}

/// A dart's first look, kept while it waits for its second.
struct Pending {
    /// The scene the first look saw, with the dart.
    reference: Vec<GrayImage>,
    timestamp: f64,
    changes: Vec<CameraChange>,
    impact: Result<Impact, Abstention>,
    tips: Result<Impact, Abstention>,
    tip_micros: u64,
}

/// A rectangle of a frame: where something changed, widened by `reach`.
#[derive(Debug, Clone, Copy)]
struct Window {
    left: usize,
    top: usize,
    width: usize,
    height: usize,
}

impl Window {
    /// Around the set pixels of `mask`; empty when none is set.
    fn around(mask: &[bool], width: usize, height: usize, reach: usize) -> Self {
        let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
        for (i, _) in mask.iter().enumerate().filter(|(_, set)| **set) {
            let (x, y) = (i % width, i / width);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
        }
        if x0 == usize::MAX {
            return Self {
                left: 0,
                top: 0,
                width: 0,
                height: 0,
            };
        }
        let (left, top) = (x0.saturating_sub(reach), y0.saturating_sub(reach));
        let (right, bottom) = ((x1 + reach + 1).min(width), (y1 + reach + 1).min(height));
        Self {
            left,
            top,
            width: right - left,
            height: bottom - top,
        }
    }

    /// The window's values from a frame-sized buffer.
    fn crop<T: Copy>(&self, frame: &[T], frame_width: usize) -> Vec<T> {
        self.map(frame_width, |i| frame[i])
    }

    /// `value(i)` for each frame index `i` in the window, row by row.
    fn map<T>(&self, frame_width: usize, value: impl Fn(usize) -> T) -> Vec<T> {
        let mut out = Vec::with_capacity(self.width * self.height);
        for y in self.top..self.top + self.height {
            for x in self.left..self.left + self.width {
                out.push(value(y * frame_width + x));
            }
        }
        out
    }

    /// A frame-sized buffer with the window's values and `fill` elsewhere.
    fn uncrop<T: Copy>(
        &self,
        part: &[T],
        frame_width: usize,
        frame_height: usize,
        fill: T,
    ) -> Vec<T> {
        let mut out = vec![fill; frame_width * frame_height];
        for (row, y) in (self.top..self.top + self.height).enumerate() {
            let from = row * self.width;
            out[y * frame_width + self.left..y * frame_width + self.left + self.width]
                .copy_from_slice(&part[from..from + self.width]);
        }
        out
    }
}

fn change(
    camera: &Camera,
    before: &GrayImage,
    after: &GrayImage,
    empty: &GrayImage,
    settings: &Settings,
    keep_detail: bool,
) -> CameraChange {
    let s = settings;
    let (width, height) = (after.width, after.height);
    let threshold = s.change_threshold;
    let mask = before.changed(after, threshold);
    let changed_pixels = mask.iter().filter(|m| **m).count();
    let arrival_score = if changed_pixels == 0 {
        0.0
    } else {
        mask.iter()
            .enumerate()
            .filter(|(_, m)| **m)
            .map(|(i, _)| {
                f64::from(after.data[i].abs_diff(empty.data[i]))
                    - f64::from(before.data[i].abs_diff(empty.data[i]))
            })
            .sum::<f64>()
            / changed_pixels as f64
    };
    // Darts already on the board shift a little when a new one lands, and their
    // printed flights then change everywhere. Only pixels that now differ from
    // the empty board but did not in the reference scene belong to the new dart.
    let fresh_against = |reference: &GrayImage| -> Vec<bool> {
        (0..mask.len())
            .map(|i| {
                reference.data[i].abs_diff(after.data[i]) > threshold
                    && after.data[i].abs_diff(empty.data[i]) > threshold
                    && reference.data[i].abs_diff(empty.data[i]) <= threshold
            })
            .collect()
    };
    // Measure against the old scene with its darts moved to where they are
    // now, so their shift is not mistaken for the new dart.
    let mut moves = Vec::new();
    let mut raw_fresh = None;
    let mut corrected_scene = None;
    if s.compensate_moves && arrival_score > 0.0 {
        let (corrected, found) = compensate(
            before,
            after,
            empty,
            threshold,
            CompensateOptions {
                search_px: s.move_search_px,
                max_deg: s.move_max_deg,
                ..CompensateOptions::default()
            },
        );
        if !found.is_empty() {
            raw_fresh = Some(fresh_against(&corrected));
            moves = found;
            corrected_scene = Some(corrected);
        }
    }
    let raw_fresh = raw_fresh.unwrap_or_else(|| fresh_against(before));
    // The filtering and grouping below look only at the part of the frame where
    // something changed, widened by the reach of every step, instead of the
    // whole frame: on a Raspberry Pi that is most of the time from a settled
    // scene to the score. Within it the result is the same as on the frame.
    let reach =
        s.thin_near_old_px + s.group_radius + 2 * s.fresh_open_radius + s.fresh_reconnect_px + 4;
    let window = Window::around(&raw_fresh, width, height, reach);
    let crop = |mask: &[bool]| window.crop(mask, width);
    let raw_part = crop(&raw_fresh);
    // A nudged dart only uncovers or covers a sliver along its edges, while the
    // new dart is a solid silhouette: keep the second. Only next to old darts:
    // elsewhere a thin piece can only be the new dart, seen from afar.
    let mut fresh_part = remove_thin(
        &raw_part,
        window.width,
        window.height,
        s.fresh_open_radius,
        s.fresh_reconnect_px,
    );
    if s.thin_near_old_px > 0 {
        let reference = corrected_scene.as_ref().unwrap_or(before);
        let old = window.map(width, |i| {
            reference.data[i].abs_diff(empty.data[i]) > threshold
        });
        let near_old = dilate(&old, window.width, window.height, s.thin_near_old_px);
        // Off the board, thin changes are always dropped: when a dart lands, the
        // surround (the foam ring) shifts and its edge leaves a long thin strip
        // that would otherwise win the line search over the dart.
        let on_board = camera
            .on_board
            .as_ref()
            .filter(|(w, h, _)| *w == width && *h == height)
            .map(|(_, _, board)| crop(board));
        for (i, ((kept, raw), near)) in fresh_part
            .iter_mut()
            .zip(&raw_part)
            .zip(&near_old)
            .enumerate()
        {
            if !near && on_board.as_ref().is_none_or(|board| board[i]) {
                *kept = *raw;
            }
        }
    }
    let fresh = window.uncrop(&fresh_part, width, height, false);
    let fresh_pixels = fresh_part.iter().filter(|m| **m).count();
    // Group nearby pieces of one dart (flight, shaft, barrel) that small gaps
    // in the mask split apart, but fit only changed pixels.
    let grouped = dilate(&fresh_part, window.width, window.height, s.group_radius);
    let (labels_part, regions) = label(&grouped, window.width.max(1));
    let labels = window.uncrop(&labels_part, width, height, 0);
    let mut by_label: Vec<Vec<(f64, f64)>> = vec![Vec::new(); regions.len() + 1];
    let mut fresh_points: Vec<(u32, (f64, f64))> = Vec::with_capacity(fresh_pixels);
    for (i, _) in fresh.iter().enumerate().filter(|(_, f)| **f) {
        let point = ((i % width) as f64, (i / width) as f64);
        by_label[labels[i] as usize].push(point);
        fresh_points.push((labels[i], point));
    }
    let mut out = CameraChange {
        slot: camera.slot,
        changed_pixels,
        fresh_pixels,
        arrival_score,
        region: None,
        shaft: None,
        line: None,
        image_line: None,
        tip: None,
        tip_candidates: Vec::new(),
        tip_micros: 0,
        method: None,
        alternatives: Vec::new(),
        moves,
        detail: keep_detail.then(|| (fresh.clone(), after.clone())),
    };
    let mut chosen = regions
        .iter()
        .map(|r| (r.label, by_label[r.label as usize].len()))
        .filter(|(_, count)| *count >= s.min_region)
        .max_by_key(|(_, count)| *count)
        .map(|(label, _)| label);
    // The line covering the most length over all fresh pixels picks the dart's
    // pieces: a short fat flight seen edge-on would win by size alone and leave
    // the shaft and barrel out.
    let mut joined = None;
    let mut select_line = None;
    if s.select_by_line && fresh_pixels > 0 {
        let points: Vec<(f64, f64)> = fresh_points.iter().map(|(_, p)| *p).collect();
        let options = RansacOptions {
            by_length: true,
            min_inliers: s.min_region,
            ..RansacOptions::default()
        };
        if let Some(line) = ransac_lines(&points, 1, options).into_iter().next() {
            let (c, d) = (line.centre, line.direction);
            select_line = Some((c, d));
            let mut hits = vec![0usize; regions.len() + 1];
            for (label, p) in &fresh_points {
                if ((p.0 - c.0) * d.1 - (p.1 - c.1) * d.0).abs() <= 4.0 {
                    hits[*label as usize] += 1;
                }
            }
            let keep: Vec<u32> = (1..hits.len())
                .filter(|&g| hits[g] >= s.line_select_min_px)
                .map(|g| g as u32)
                .collect();
            let total: usize = keep.iter().map(|&g| by_label[g as usize].len()).sum();
            if !keep.is_empty() && total >= s.min_region {
                // The first group with the most pixels on the line leads.
                let main = keep.iter().copied().fold(keep[0], |best, g| {
                    if hits[g as usize] > hits[best as usize] {
                        g
                    } else {
                        best
                    }
                });
                chosen = Some(main);
                joined = Some(keep.into_iter().filter(|&g| g != main).collect::<Vec<_>>());
            }
        }
    }
    let Some(main) = chosen else {
        return out;
    };
    let joined = joined.unwrap_or_else(|| {
        if !s.join_aligned {
            return Vec::new();
        }
        let groups: Vec<(u32, Vec<(f64, f64)>)> = regions
            .iter()
            .filter(|r| r.label != main)
            .map(|r| (r.label, by_label[r.label as usize].clone()))
            .collect();
        join_aligned(
            &groups,
            &by_label[main as usize],
            s.join_max_gap_px,
            s.join_max_offset_px,
            25.0,
        )
    });
    let in_region = |label: u32| label == main || joined.contains(&label);
    let points: Vec<(f64, f64)> = fresh_points
        .iter()
        .filter(|(label, _)| in_region(*label))
        .map(|(_, p)| *p)
        .collect();
    let axis = principal_axis(points.iter().copied());
    out.region = axis.map(|axis| (points.len(), axis));
    // The line comes from the barrel and shaft centre line, which the flight
    // cannot pull; when too little shaft is visible, the principal axis is used
    // with a larger uncertainty so precise views dominate the fusion. Slices are
    // cut across the selection line when there is one: the pixels' own axis is
    // pulled by a flight, which tilts the slices.
    let elongated = |axis: &Axis| axis.spread.0 >= s.min_elongation * axis.spread.1.max(0.5);
    let long_axis = axis.filter(elongated);
    let orient = match (select_line, long_axis) {
        (Some((centroid, direction)), Some(axis)) => Some(Axis {
            centroid,
            direction,
            spread: axis.spread,
        }),
        _ => long_axis,
    };
    let mut shaft =
        orient.and_then(|axis| shaft_axis(&points, &axis, s.max_width_ratio, s.min_slices));
    // A flight in view (face-on, or overlapping other darts) makes the whole
    // silhouette fat, but the line from the flight to the farthest changed pixel
    // still follows the dart. It beats the principal axis, which the flight pulls.
    let grouped_pixels: Vec<(usize, usize)> = labels
        .iter()
        .enumerate()
        .filter(|(_, l)| **l != 0 && in_region(**l))
        .map(|(i, _)| (i % width, i / width))
        .collect();
    let flight = flight_and_tip(&points, &grouped_pixels);
    let outside_flight = |points: &[(f64, f64)]| -> Vec<(f64, f64)> {
        match &flight {
            Some((flight, _)) => points
                .iter()
                .filter(|p| !flight.covers(p.0, p.1, 3))
                .copied()
                .collect(),
            None => points.to_vec(),
        }
    };
    if shaft.is_none() && flight.is_some() {
        // The flight's pixels outnumber the shaft's, so the region as a whole
        // is not elongated; the shaft is still there once the flight is set aside.
        let rest = outside_flight(&points);
        if let Some(rest_axis) = principal_axis(rest.iter().copied()).filter(elongated) {
            shaft = shaft_axis(&rest, &rest_axis, s.max_width_ratio, s.min_slices);
        }
    }
    let flight_line = flight.as_ref().map(|(flight, tip)| {
        let (dx, dy) = (tip.0 - flight.centre.0, tip.1 - flight.centre.1);
        let length = dx.hypot(dy).max(1.0);
        (*tip, (dx / length, dy / length), s.fallback_sigma_mm)
    });
    let fitted = match (&shaft, flight_line, long_axis) {
        (Some(shaft), _, _) => Some((
            shaft.point,
            shaft.direction,
            s.line_sigma_mm,
            LineMethod::Shaft,
        )),
        (None, Some((point, direction, sigma)), _) => {
            Some((point, direction, sigma, LineMethod::Flight))
        }
        (None, None, Some(axis)) => Some((
            axis.centroid,
            axis.direction,
            s.fallback_sigma_mm,
            LineMethod::PrincipalAxis,
        )),
        (None, None, None) => None,
    };
    let mapper = camera.mapper.as_ref();
    if let Some(((cx, cy), (dx, dy), sigma_mm, method)) = fitted {
        out.image_line = Some([
            (cx - dx * 150.0, cy - dy * 150.0),
            (cx + dx * 150.0, cy + dy * 150.0),
        ]);
        out.method = Some(method);
        out.line = mapper
            .and_then(|m| m.line_to_board((cx, cy), (cx + dx * 50.0, cy + dy * 50.0)))
            .map(|line| LineObservation {
                camera: camera.slot,
                line,
                sigma_mm,
            });
        // The dart's visible end touches the board, so the calibration maps it
        // to the impact. Only pixels on the fitted line count: a stray piece
        // beside the dart must not become its end.
        let started = Instant::now();
        if let (Some(mapper), Some(_)) = (mapper, out.line)
            && let Some(ends) = line_ends(&points, (cx, cy), (dx, dy), 4.0)
        {
            let far_from_flight = flight.as_ref().map(|(flight, _)| {
                let distance =
                    |p: &(f64, f64)| (p.0 - flight.centre.0).hypot(p.1 - flight.centre.1);
                if distance(&ends[0]) > distance(&ends[1]) {
                    ends[0]
                } else {
                    ends[1]
                }
            });
            out.tip_candidates = far_from_flight
                .map_or(ends.to_vec(), |tip| vec![tip])
                .into_iter()
                .filter_map(|p| mapper.pixel_to_board(p))
                .map(|(x, y)| BoardPoint::new(x, y))
                .collect();
        }
        out.tip_micros = started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
    }
    // Alternatives: sequential RANSAC on the shaft and barrel alone (wide slices,
    // the flight even edge-on, left out as the shaft fit does), so two parallel
    // strips in one region give two lines instead of one fitted between them.
    if s.line_candidates > 0
        && let Some(mapper) = mapper
    {
        let mut rest = outside_flight(&points);
        let orient = match select_line {
            Some((centroid, direction)) => Some(Axis {
                centroid,
                direction,
                spread: (1.0, 0.0),
            }),
            None => principal_axis(rest.iter().copied()),
        };
        if let Some(axis) = orient {
            rest = narrow_points(&rest, &axis, s.max_width_ratio);
        }
        let options = RansacOptions {
            by_length: true,
            ..RansacOptions::default()
        };
        for line in ransac_lines(&rest, s.line_candidates, options) {
            let ((cx, cy), (dx, dy)) = (line.centre, line.direction);
            if let Some(board) = mapper.line_to_board((cx, cy), (cx + dx * 50.0, cy + dy * 50.0)) {
                out.alternatives.push((
                    [
                        (cx - dx * 150.0, cy - dy * 150.0),
                        (cx + dx * 150.0, cy + dy * 150.0),
                    ],
                    LineObservation {
                        camera: camera.slot,
                        line: board,
                        sigma_mm: s.line_sigma_mm,
                    },
                ));
            }
        }
    }
    out.tip = flight.map(|(_, tip)| tip);
    out.shaft = shaft;
    out
}

/// Fuses the cameras' lines. When the main lines do not all agree, or a
/// camera's shaft fit is poor (`Settings::poor_fit_rms_px`), every
/// combination of main and alternative lines is tried; a combination is only
/// taken when at least three cameras then agree (two lines always cross, so
/// they prove nothing), the one with the smallest residuals winning. The
/// cameras whose alternative was used get it as their line.
pub fn fuse_changes(
    changes: &mut [CameraChange],
    settings: &Settings,
) -> Result<Impact, Abstention> {
    let limits = settings.limits;
    let lines: Vec<LineObservation> = changes.iter().filter_map(|c| c.line).collect();
    let impact = fuse_lines(&lines, limits);
    let agrees = |i: &Impact| i.consistency_checked && i.rejected_cameras.is_empty();
    let poor_fit = changes.iter().any(|c| {
        c.method == Some(LineMethod::Shaft)
            && c.shaft
                .as_ref()
                .is_some_and(|s| s.rms_px > settings.poor_fit_rms_px)
    });
    if impact.as_ref().is_ok_and(agrees) && !poor_fit {
        return impact;
    }
    type Choice = (Option<usize>, Option<LineObservation>);
    let options: Vec<Vec<Choice>> = changes
        .iter()
        .map(|c| {
            let mut choices: Vec<Choice> = c.line.map(|l| (None, Some(l))).into_iter().collect();
            choices.extend(
                c.alternatives
                    .iter()
                    .enumerate()
                    .map(|(i, (_, obs))| (Some(i), Some(*obs))),
            );
            if choices.is_empty() {
                choices.push((None, None));
            }
            choices
        })
        .collect();
    if options.iter().filter(|o| o[0].1.is_some()).count() < 3
        || options.iter().all(|o| o.len() == 1)
    {
        return impact;
    }
    let mut best: Option<(f64, Impact, Vec<usize>)> = None;
    let mut pick = vec![0usize; options.len()];
    'combinations: loop {
        let used: Vec<LineObservation> = pick
            .iter()
            .zip(&options)
            .filter_map(|(&k, o)| o[k].1)
            .collect();
        if let Ok(result) = fuse_lines(&used, limits)
            && agrees(&result)
        {
            let chi2: f64 = used
                .iter()
                .map(|o| (o.line.distance(result.point) / o.sigma_mm).powi(2))
                .sum();
            if best.as_ref().is_none_or(|(b, _, _)| chi2 < *b) {
                best = Some((chi2, result, pick.clone()));
            }
        }
        // Next combination, the last camera varying fastest.
        let mut k = options.len();
        loop {
            if k == 0 {
                break 'combinations;
            }
            k -= 1;
            pick[k] += 1;
            if pick[k] < options[k].len() {
                break;
            }
            pick[k] = 0;
        }
    }
    let Some((_, result, pick)) = best else {
        return impact;
    };
    for (change, (&k, choices)) in changes.iter_mut().zip(pick.iter().zip(&options)) {
        if let Some(i) = choices[k].0 {
            let (image_line, observation) = change.alternatives[i];
            change.line = Some(observation);
            change.image_line = Some(image_line);
            change.method = Some(LineMethod::Ransac);
        }
    }
    Ok(result)
}

/// The lines' impact refined by each camera's tip (see
/// [`crate::fuse_with_tips`]). Where no flight settled which end of a dart is
/// its tip, the end nearer the lines' impact is taken: the other end stands
/// off the board and maps far beyond it. A camera whose line was replaced by
/// an alternative has no tip, since its ends were found along the old line.
pub fn fuse_tips(
    changes: &[CameraChange],
    lines_impact: &Result<Impact, Abstention>,
    settings: &Settings,
) -> Result<Impact, Abstention> {
    let Ok(base) = lines_impact else {
        return lines_impact.clone();
    };
    let tips: Vec<TipObservation> = changes
        .iter()
        .filter(|c| c.method != Some(LineMethod::Ransac))
        .filter_map(|c| {
            let point = c
                .tip_candidates
                .iter()
                .min_by(|a, b| a.distance(base.point).total_cmp(&b.distance(base.point)))?;
            Some(TipObservation {
                camera: c.slot,
                point: *point,
                sigma_mm: settings.tip_sigma_mm,
            })
        })
        .collect();
    let lines: Vec<LineObservation> = changes.iter().filter_map(|c| c.line).collect();
    fuse_with_tips(&lines, &tips, settings.limits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oche_domain::board::BoardPoint;

    /// Image pixel (x, y) is board point (x - 100, 100 - y) mm.
    struct Offset;

    impl LineMapper for Offset {
        fn line_to_board(&self, a: (f64, f64), b: (f64, f64)) -> Option<BoardLine> {
            BoardLine::through(
                BoardPoint::new(a.0 - 100.0, 100.0 - a.1),
                BoardPoint::new(b.0 - 100.0, 100.0 - b.1),
            )
        }

        fn pixel_to_board(&self, pixel: (f64, f64)) -> Option<(f64, f64)> {
            Some((pixel.0 - 100.0, 100.0 - pixel.1))
        }
    }

    type Segment = ((f64, f64), (f64, f64));

    fn frame(darts: &[Segment]) -> GrayImage {
        let (width, height) = (200, 200);
        let mut data = vec![120u8; width * height];
        for &((x0, y0), (x1, y1)) in darts {
            for step in 0..=400 {
                let t = f64::from(step) / 400.0;
                let (x, y) = (x0 + (x1 - x0) * t, y0 + (y1 - y0) * t);
                for dx in -1..=1 {
                    for dy in -1..=1 {
                        let (px, py) = (
                            (x.round() as i64 + dx) as usize,
                            (y.round() as i64 + dy) as usize,
                        );
                        data[py * width + px] = 20;
                    }
                }
            }
        }
        GrayImage {
            width,
            height,
            data,
        }
    }

    fn feed(detector: &mut Detector, t: &mut f64, image: &GrayImage, seconds: f64) -> Vec<Event> {
        let mut events = Vec::new();
        let end = *t + seconds;
        while *t < end {
            for slot in [1, 2] {
                if let Some(event) = detector.push(slot, *t, image.clone()) {
                    events.push(event);
                }
            }
            *t += 0.1;
        }
        events
    }

    /// A synthetic dart: a thin barrel from `tip` towards `flight`, ending in a
    /// solid square flight, as a flight seen face-on looks.
    fn flighted_frame(tip: (f64, f64), flight: (f64, f64)) -> GrayImage {
        let mut image = frame(&[(tip, flight)]);
        for y in (flight.1 as usize - 18)..(flight.1 as usize + 18) {
            for x in (flight.0 as usize - 18)..(flight.0 as usize + 18) {
                image.data[y * image.width + x] = 20;
            }
        }
        image
    }

    /// A small striped patch like a printed flight, `shift` px to the right.
    fn striped_flight(image: &mut GrayImage, left: usize, top: usize, shift: usize) {
        for y in top..top + 18 {
            for x in left..left + 18 {
                let stripe = ((x + shift) / 2).is_multiple_of(2);
                image.data[y * image.width + x] = if stripe { 20 } else { 235 };
            }
        }
    }

    #[test]
    fn movement_beside_the_board_is_not_watched() {
        // Someone moving in a corner of both views (board radius over 110 mm)
        // the whole time, while a dart lands at the bull (its flight within
        // 85 mm).
        let corner = |image: &mut GrayImage| {
            for y in 180..198 {
                for x in 180..198 {
                    image.data[y * image.width + x] = 240;
                }
            }
        };
        let scenes = [
            (frame(&[]), frame(&[])),
            (
                flighted_frame((100.0, 100.0), (140.0, 60.0)),
                flighted_frame((100.0, 100.0), (60.0, 60.0)),
            ),
        ];
        let run = |radius_mm: f64, motion_radius_mm: f64| -> Vec<Event> {
            let mut detector = Detector::new(
                vec![(1, Some(Box::new(Offset))), (2, Some(Box::new(Offset)))],
                Settings {
                    watch_radius_mm: radius_mm,
                    motion_radius_mm,
                    ..Settings::default()
                },
            );
            let (mut t, mut events) = (0.0, Vec::new());
            for (one, two) in &scenes {
                for step in 0..30 {
                    for (slot, image) in [(1, one), (2, two)] {
                        let mut image = image.clone();
                        if step % 2 == 0 {
                            corner(&mut image);
                        }
                        events.extend(detector.push(slot, t, image));
                    }
                    t += 0.1;
                }
            }
            events
        };
        let arrives = |events: Vec<Event>| {
            let [Event::Baseline { .. }, Event::Arrival { impact, .. }] = events.as_slice() else {
                panic!("expected a baseline and an arrival, got {}", events.len());
            };
            let point = impact.as_ref().expect("two lines through the bull").point;
            assert!(point.radius() < 3.0, "{point:?}");
        };
        arrives(run(90.0, 0.0));
        // Watching the whole frame, the movement keeps the scene from settling.
        assert!(run(0.0, 0.0).is_empty());
        // Watching the whole frame for the dart but judging motion only near
        // the board, the scene settles and the dart is found.
        arrives(run(0.0, 100.0));
    }

    #[test]
    fn a_neighbouring_dart_whose_flight_shifted_does_not_skew_the_new_dart() {
        let mut detector = Detector::new(
            vec![(1, Some(Box::new(Offset))), (2, Some(Box::new(Offset)))],
            Settings::default(),
        );
        let mut t = 0.0;
        let empty = frame(&[]);
        let _ = feed(&mut detector, &mut t, &empty, 2.0);
        // First dart: a striped flight on camera 1 where the next dart's tip will
        // land, and a plain dart far away on camera 2.
        let mut first_1 = empty.clone();
        striped_flight(&mut first_1, 88, 103, 0);
        let first_2 = frame(&[((30.0, 160.0), (60.0, 190.0))]);
        // Long enough for a second look at a dart the views disagree on.
        for _ in 0..30 {
            let _ = detector.push(1, t, first_1.clone());
            let _ = detector.push(2, t, first_2.clone());
            t += 0.1;
        }
        // Second dart: the first one's flight shifts one pixel on camera 1.
        let mut second_1 = flighted_frame((100.0, 100.0), (150.0, 40.0));
        striped_flight(&mut second_1, 88, 103, 1);
        let mut second_2 = flighted_frame((100.0, 100.0), (40.0, 30.0));
        for (x, y) in [(30, 160), (45, 175), (60, 190)] {
            second_2.data[y * 200 + x] = 20;
        }
        let mut events = Vec::new();
        let end = t + 3.0;
        while t < end {
            events.extend(detector.push(1, t, second_1.clone()));
            events.extend(detector.push(2, t, second_2.clone()));
            t += 0.1;
        }
        let [
            Event::Arrival {
                impact, changes, ..
            },
        ] = events.as_slice()
        else {
            panic!("expected one arrival, got {}", events.len());
        };
        // The tip is the new dart's, not the neighbour's far corner at (88, 121).
        let tip = changes[0].tip.expect("a flight is in view");
        assert!(
            (tip.0 - 100.0).abs() < 3.0 && (tip.1 - 100.0).abs() < 3.0,
            "{tip:?}"
        );
        let point = impact.as_ref().expect("two lines through the bull").point;
        assert!(point.x.abs() < 1.5 && point.y.abs() < 1.5, "{point:?}");
    }

    #[test]
    fn a_face_on_flight_still_gives_a_dart_line_through_the_tip() {
        let mut detector = Detector::new(
            vec![(1, Some(Box::new(Offset))), (2, Some(Box::new(Offset)))],
            Settings::default(),
        );
        let mut t = 0.0;
        let empty = frame(&[]);
        let _ = feed(&mut detector, &mut t, &empty, 2.0);
        // Both darts end in the bull at (100, 100); each has a 36 px flight.
        let dart_1 = flighted_frame((100.0, 100.0), (160.0, 40.0));
        let dart_2 = flighted_frame((100.0, 100.0), (40.0, 30.0));
        let mut events = Vec::new();
        let end = t + 2.0;
        while t < end {
            events.extend(detector.push(1, t, dart_1.clone()));
            events.extend(detector.push(2, t, dart_2.clone()));
            t += 0.1;
        }
        let [
            Event::Arrival {
                impact, changes, ..
            },
        ] = events.as_slice()
        else {
            panic!("expected one arrival");
        };
        assert!(changes.iter().all(|c| c.line.is_some() && c.tip.is_some()));
        let point = impact.as_ref().expect("two lines through the bull").point;
        assert!(point.x.abs() < 3.0 && point.y.abs() < 3.0, "{point:?}");
    }

    #[test]
    fn tip_points_cross_check_two_cameras() {
        let run = |dart_1: GrayImage, dart_2: GrayImage| {
            let mut detector = Detector::new(
                vec![(1, Some(Box::new(Offset))), (2, Some(Box::new(Offset)))],
                Settings::default(),
            );
            let mut t = 0.0;
            let _ = feed(&mut detector, &mut t, &frame(&[]), 2.0);
            let mut events = Vec::new();
            let end = t + 2.0;
            while t < end {
                events.extend(detector.push(1, t, dart_1.clone()));
                events.extend(detector.push(2, t, dart_2.clone()));
                t += 0.1;
            }
            let [Event::Arrival { impact, tips, .. }] = events.as_slice() else {
                panic!("expected one arrival");
            };
            let lines = impact.clone().expect("two lines through the bull");
            let tips = tips.clone().expect("the lines placed the dart");
            (lines, tips)
        };
        // Flights settle which end is the tip.
        let (lines, tips) = run(
            flighted_frame((100.0, 100.0), (160.0, 40.0)),
            flighted_frame((100.0, 100.0), (40.0, 30.0)),
        );
        assert!(!lines.consistency_checked && lines.tip_cameras.is_empty());
        assert!(tips.consistency_checked, "{tips:?}");
        assert_eq!(tips.tip_cameras, vec![1, 2]);
        assert!(tips.point.radius() < 3.0, "{:?}", tips.point);
        // Without flights, the end nearer the lines' impact is the tip.
        let (_, tips) = run(
            frame(&[((100.0, 100.0), (160.0, 40.0))]),
            frame(&[((100.0, 100.0), (40.0, 30.0))]),
        );
        assert_eq!(tips.tip_cameras, vec![1, 2]);
        assert!(tips.point.radius() < 3.0, "{:?}", tips.point);
    }

    #[test]
    fn baseline_arrival_and_takeout_follow_the_scene() {
        let mut detector = Detector::new(
            vec![(1, Some(Box::new(Offset))), (2, Some(Box::new(Offset)))],
            Settings::default(),
        );
        let mut t = 0.0;
        let empty = frame(&[]);
        let events = feed(&mut detector, &mut t, &empty, 2.0);
        assert!(matches!(events.as_slice(), [Event::Baseline { .. }]));
        assert!(
            feed(&mut detector, &mut t, &empty, 2.0).is_empty(),
            "no change, no event"
        );

        // Both cameras see the same synthetic dart through (100, 100) = bull,
        // but along different directions, so their lines cross at the bull.
        let mut detector2 = Detector::new(
            vec![(1, Some(Box::new(Offset))), (2, Some(Box::new(Offset)))],
            Settings::default(),
        );
        let mut t2 = 0.0;
        let _ = feed(&mut detector2, &mut t2, &empty, 2.0);
        let dart_1 = frame(&[((100.0, 100.0), (160.0, 40.0))]);
        let dart_2 = frame(&[((100.0, 100.0), (40.0, 30.0))]);
        let mut events = Vec::new();
        let end = t2 + 2.0;
        while t2 < end {
            events.extend(detector2.push(1, t2, dart_1.clone()));
            events.extend(detector2.push(2, t2, dart_2.clone()));
            t2 += 0.1;
        }
        let [Event::Arrival { impact, .. }] = events.as_slice() else {
            panic!("expected one arrival");
        };
        let point = impact.as_ref().expect("two crossing lines").point;
        assert!(point.radius() < 2.0, "{point:?}");

        let mut events = Vec::new();
        let end = t2 + 2.0;
        while t2 < end {
            events.extend(detector2.push(1, t2, empty.clone()));
            events.extend(detector2.push(2, t2, empty.clone()));
            t2 += 0.1;
        }
        assert!(matches!(
            events.as_slice(),
            [Event::Removal { empty: true, .. }]
        ));
    }

    fn board_detector(check: bool) -> Detector {
        use crate::occupancy::tests::Scaled;
        let detector = Detector::new(
            vec![(1, Some(Box::new(Scaled))), (2, Some(Box::new(Scaled)))],
            Settings::default(),
        );
        if check {
            detector.check_occupancy(BoardDimensions::wdf())
        } else {
            detector
        }
    }

    #[test]
    fn darts_left_in_the_board_do_not_become_the_empty_board() {
        use crate::occupancy::tests::board_frame;
        let board = BoardDimensions::wdf();
        let empty = board_frame(&board, 1.0);
        // A dart (barrel and flight) left in the board when the cameras open.
        let mut dart = empty.clone();
        for y in 40..70 {
            for x in 120..123 {
                dart.data[y * dart.width + x] = 120;
            }
        }
        let mut detector = board_detector(true);
        let mut t = 0.0;
        let events = feed(&mut detector, &mut t, &dart, 2.0);
        assert!(
            matches!(events.as_slice(), [Event::NotEmpty { occupancy, .. }]
                if occupancy.iter().all(|(_, area)| *area > 50.0)),
            "the board with a dart is not taken as empty"
        );
        let events = feed(&mut detector, &mut t, &empty, 2.0);
        assert!(
            matches!(events.as_slice(), [Event::Baseline { .. }]),
            "once the dart is out, the board is"
        );
    }

    #[test]
    fn a_board_that_read_not_empty_is_judged_again_without_motion() {
        use crate::occupancy::tests::board_frame;
        let board = BoardDimensions::wdf();
        let empty = board_frame(&board, 1.0);
        let mut marked = empty.clone();
        for y in 40..70 {
            for x in 120..123 {
                marked.data[y * marked.width + x] = 120;
            }
        }
        // What read as a dart fades too slowly to count as motion, as the
        // cameras' exposure settles after the light comes on.
        let blend = |a: f64| GrayImage {
            data: marked
                .data
                .iter()
                .zip(&empty.data)
                .map(|(m, e)| (f64::from(*m) * (1.0 - a) + f64::from(*e) * a).round() as u8)
                .collect(),
            ..empty.clone()
        };
        let mut detector = board_detector(true);
        let mut t = 0.0;
        let mut events = feed(&mut detector, &mut t, &marked, 1.5);
        for step in 1..=20 {
            events.extend(feed(
                &mut detector,
                &mut t,
                &blend(f64::from(step) / 20.0),
                0.2,
            ));
            assert!(!detector.in_motion(), "the fade is not motion");
        }
        events.extend(feed(&mut detector, &mut t, &empty, 2.0));
        assert!(
            matches!(
                events.as_slice(),
                [Event::NotEmpty { .. }, Event::Baseline { .. }]
            ),
            "reported once, then the empty board without anything moving"
        );
        assert!(!detector.in_motion());
    }

    #[test]
    fn a_board_in_the_dark_is_not_judged_until_the_light_returns() {
        use crate::occupancy::tests::board_frame;
        let board = BoardDimensions::wdf();
        let lit = board_frame(&board, 1.0);
        let dark = board_frame(&board, 0.006);
        let mut detector = board_detector(true);
        let mut t = 0.0;
        // Started in the dark: no empty board is taken.
        let events = feed(&mut detector, &mut t, &dark, 2.0);
        assert!(
            matches!(events.as_slice(), [Event::Blind { cameras, .. }]
                if cameras.iter().map(|(slot, _)| *slot).eq([1, 2])),
            "both cameras are blind"
        );
        let events = feed(&mut detector, &mut t, &lit, 2.0);
        assert!(matches!(events.as_slice(), [Event::Baseline { .. }]));
        // The light goes off again, and on: judged afresh, not as a change.
        let mut events = feed(&mut detector, &mut t, &dark, 2.0);
        events.extend(feed(&mut detector, &mut t, &lit, 2.0));
        assert!(
            matches!(
                events.as_slice(),
                [Event::Blind { .. }, Event::Baseline { .. }]
            ),
            "no dart, removal, or disturbance from the light"
        );
    }

    #[test]
    fn a_change_that_leaves_the_board_empty_is_dismissed() {
        use crate::occupancy::tests::{Scaled, board_frame};
        let board = BoardDimensions::wdf();
        let before = board_frame(&board, 1.0);
        // One segment's inner single brightens evenly, as when exposure or
        // white balance settles unevenly over the board after the cameras open.
        let mut after = before.clone();
        for (i, pixel) in after.data.iter_mut().enumerate() {
            let (x, y) = Scaled
                .pixel_to_board(((i % 200) as f64, (i / 200) as f64))
                .unwrap();
            let r = x.hypot(y);
            if r > board.outer_bull && r < board.treble_inner && x.abs() < 0.16 * y {
                *pixel = pixel.saturating_add(45);
            }
        }
        let run = |check: bool| {
            let mut detector = board_detector(check);
            let mut t = 0.0;
            let mut events = feed(&mut detector, &mut t, &before, 2.0);
            // Long enough for a second look at a change the views disagree on.
            events.extend(feed(&mut detector, &mut t, &after, 3.0));
            events
        };
        assert!(
            matches!(
                run(false).as_slice(),
                [Event::Baseline { .. }, Event::Arrival { .. }]
            ),
            "without the check the change counts as a dart"
        );
        assert!(
            matches!(run(true).as_slice(), [Event::Baseline { .. }, Event::Dismissed { occupancy, .. }]
                if occupancy.iter().all(|(_, area)| *area == 0.0)),
            "with it, the board is still empty"
        );
    }

    #[test]
    fn the_surround_shifting_off_the_board_does_not_hide_the_dart() {
        use crate::occupancy::tests::board_frame;
        let empty = board_frame(&BoardDimensions::wdf(), 1.0);
        // The dart, tip at (40, 40) mm (2 mm per pixel, the bull at (100, 100)),
        // and a one-pixel strip off the board, longer than the dart, where the
        // surround's edge moved when it landed.
        let draw =
            |image: &mut GrayImage, from: (f64, f64), to: (f64, f64), half: i64, value: u8| {
                for step in 0..=400 {
                    let t = f64::from(step) / 400.0;
                    let (x, y) = (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
                    for dx in -half..=half {
                        for dy in -half..=half {
                            let (px, py) = (
                                (x.round() as i64 + dx) as usize,
                                (y.round() as i64 + dy) as usize,
                            );
                            image.data[py * image.width + px] = value;
                        }
                    }
                }
            };
        let view = |flight: (f64, f64)| {
            let mut image = empty.clone();
            draw(&mut image, (120.0, 80.0), flight, 1, 240);
            draw(&mut image, (5.0, 160.0), (60.0, 198.0), 0, 250);
            image
        };
        let (one, two) = (view((150.0, 60.0)), view((90.0, 45.0)));
        let mut detector = board_detector(true);
        let mut t = 0.0;
        let mut events = feed(&mut detector, &mut t, &empty, 2.0);
        for _ in 0..20 {
            events.extend(detector.push(1, t, one.clone()));
            events.extend(detector.push(2, t, two.clone()));
            t += 0.1;
        }
        let [Event::Baseline { .. }, Event::Arrival { impact, .. }] = events.as_slice() else {
            panic!(
                "expected a baseline and an arrival, got {} events",
                events.len()
            );
        };
        let point = impact.as_ref().expect("both cameras see the dart").point;
        assert!((point.x - 40.0).hypot(point.y - 40.0) < 4.0, "{point:?}");
    }

    #[test]
    fn a_first_dart_off_the_board_is_a_dart_not_a_change_of_light() {
        use crate::occupancy::tests::board_frame;
        let board = BoardDimensions::wdf();
        let empty = board_frame(&board, 1.0);
        // A dart in the surround, beyond the double (2 mm per pixel, the bull at
        // (100, 100)): its tip at 233 mm, each camera seeing it from its own side.
        let dart = |flight: (f64, f64)| {
            let mut image = empty.clone();
            let tip = (185.0, 20.0);
            for step in 0..=200 {
                let t = f64::from(step) / 200.0;
                let (x, y) = (
                    tip.0 + (flight.0 - tip.0) * t,
                    tip.1 + (flight.1 - tip.1) * t,
                );
                for dx in -1..=1 {
                    for dy in -1..=1 {
                        let (px, py) = (
                            (x.round() as i64 + dx) as usize,
                            (y.round() as i64 + dy) as usize,
                        );
                        image.data[py * image.width + px] = 240;
                    }
                }
            }
            image
        };
        let (one, two) = (dart((195.0, 60.0)), dart((150.0, 5.0)));
        let mut detector = board_detector(true);
        let mut t = 0.0;
        let mut events = feed(&mut detector, &mut t, &empty, 2.0);
        for _ in 0..20 {
            events.extend(detector.push(1, t, one.clone()));
            events.extend(detector.push(2, t, two.clone()));
            t += 0.1;
        }
        let [Event::Baseline { .. }, Event::Arrival { impact, .. }] = events.as_slice() else {
            panic!(
                "expected a baseline and an arrival, got {} events",
                events.len()
            );
        };
        let point = impact.as_ref().expect("the lines meet at the tip").point;
        assert!(point.radius() > board.double_outer, "{point:?}");
    }

    #[test]
    fn one_camera_seeing_something_does_not_keep_the_board_from_being_empty() {
        use crate::occupancy::tests::{Scaled, board_frame};
        let empty = board_frame(&BoardDimensions::wdf(), 1.0);
        // Camera 1 sees a mark that stands out from the cells it covers, as a
        // wire its calibration drifted from would leave; cameras 2 and 3 see
        // the board empty.
        let mut marked = empty.clone();
        for y in 60..66 {
            for x in 118..140 {
                marked.data[y * marked.width + x] = 120;
            }
        }
        let run = |frames: [&GrayImage; 3]| {
            let mut detector = Detector::new(
                (1..=3)
                    .map(|slot| (slot, Some(Box::new(Scaled) as Box<dyn LineMapper>)))
                    .collect(),
                Settings::default(),
            )
            .check_occupancy(BoardDimensions::wdf());
            let mut events = Vec::new();
            let mut t = 0.0;
            for _ in 0..30 {
                for (slot, frame) in (1..=3).zip(frames) {
                    events.extend(detector.push(slot, t, frame.clone()));
                }
                t += 0.1;
            }
            events
        };
        assert!(matches!(
            run([&marked, &empty, &empty]).as_slice(),
            [Event::Baseline { .. }]
        ));
        // Seen by most cameras, it is something on the board.
        let seen = run([&marked, &marked, &empty]);
        assert!(
            matches!(seen.first(), Some(Event::NotEmpty { .. }))
                && !seen.iter().any(|e| matches!(e, Event::Baseline { .. })),
            "{} events",
            seen.len()
        );
    }

    /// A line from one pixel to another, `half` px thick either side.
    type Stroke = ((f64, f64), (f64, f64), i64);

    /// A board frame with dart-like lines drawn on it.
    fn darts_on_board(lines: &[Stroke]) -> GrayImage {
        use crate::occupancy::tests::board_frame;
        let mut image = board_frame(&BoardDimensions::wdf(), 1.0);
        for &(from, to, half) in lines {
            for step in 0..=400 {
                let t = f64::from(step) / 400.0;
                let (x, y) = (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
                for dx in -half..=half {
                    for dy in -half..=half {
                        let (px, py) = (
                            (x.round() as i64 + dx) as usize,
                            (y.round() as i64 + dy) as usize,
                        );
                        image.data[py * image.width + px] = 240;
                    }
                }
            }
        }
        image
    }

    fn three_board_cameras() -> Detector {
        use crate::occupancy::tests::Scaled;
        Detector::new(
            (1..=3)
                .map(|slot| (slot, Some(Box::new(Scaled) as Box<dyn LineMapper>)))
                .collect(),
            Settings::default(),
        )
        .check_occupancy(BoardDimensions::wdf())
    }

    fn feed_three(
        detector: &mut Detector,
        t: &mut f64,
        frames: [&GrayImage; 3],
        seconds: f64,
    ) -> Vec<Event> {
        let mut events = Vec::new();
        for _ in 0..(seconds * 10.0) as usize {
            for (slot, frame) in (1..=3).zip(frames) {
                events.extend(detector.push(slot, *t, frame.clone()));
            }
            *t += 0.1;
        }
        events
    }

    #[test]
    fn views_that_disagree_are_judged_again_before_being_reported() {
        let empty = darts_on_board(&[]);
        let tip = (120.0, 80.0);
        // Camera 3 sees the dart somewhere else: the views disagree.
        let views = [
            darts_on_board(&[(tip, (150.0, 60.0), 1)]),
            darts_on_board(&[(tip, (90.0, 45.0), 1)]),
            darts_on_board(&[((60.0, 120.0), (80.0, 150.0), 1)]),
        ];
        let mut detector = three_board_cameras();
        let mut t = 0.0;
        feed_three(&mut detector, &mut t, [&empty, &empty, &empty], 2.0);
        // The first look (after 1 s still) is not reported...
        let early = feed_three(
            &mut detector,
            &mut t,
            [&views[0], &views[1], &views[2]],
            1.5,
        );
        assert!(
            !early
                .iter()
                .any(|event| matches!(event, Event::Arrival { .. }))
        );
        // ...the second, on fresh frames a still time later, is, once.
        let late = feed_three(
            &mut detector,
            &mut t,
            [&views[0], &views[1], &views[2]],
            2.0,
        );
        let arrivals = late
            .iter()
            .filter(|event| matches!(event, Event::Arrival { impact: Err(_), .. }))
            .count();
        assert_eq!(arrivals, 1);
    }

    #[test]
    fn a_dart_landing_during_a_second_look_is_not_merged_with_the_first() {
        let empty = darts_on_board(&[]);
        let tip = (120.0, 80.0);
        // The first dart: camera 3 sees it somewhere else, so the views disagree.
        let first = [
            darts_on_board(&[(tip, (150.0, 60.0), 1)]),
            darts_on_board(&[(tip, (90.0, 45.0), 1)]),
            darts_on_board(&[((60.0, 120.0), (80.0, 150.0), 1)]),
        ];
        // Before the second look, the next dart lands at (70, 130) px.
        let next_tip = (70.0, 130.0);
        let second = [
            darts_on_board(&[(tip, (150.0, 60.0), 1), (next_tip, (40.0, 120.0), 1)]),
            darts_on_board(&[(tip, (90.0, 45.0), 1), (next_tip, (60.0, 165.0), 1)]),
            darts_on_board(&[
                ((60.0, 120.0), (80.0, 150.0), 1),
                (next_tip, (95.0, 150.0), 1),
            ]),
        ];
        let mut detector = three_board_cameras();
        let mut t = 0.0;
        let mut events = feed_three(&mut detector, &mut t, [&empty, &empty, &empty], 2.0);
        // Settled (1 s) but not yet looked at again (another 1 s) when it lands.
        events.extend(feed_three(
            &mut detector,
            &mut t,
            [&first[0], &first[1], &first[2]],
            1.5,
        ));
        events.extend(feed_three(
            &mut detector,
            &mut t,
            [&second[0], &second[1], &second[2]],
            3.0,
        ));
        let arrivals: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                Event::Arrival { impact, .. } => Some(impact),
                _ => None,
            })
            .collect();
        assert_eq!(arrivals.len(), 2, "each dart once");
        assert!(arrivals[0].is_err(), "the first look, reported as it was");
        let point = arrivals[1]
            .as_ref()
            .expect("the next dart on its own")
            .point;
        assert!((point.x - -60.0).hypot(point.y - -60.0) < 5.0, "{point:?}");
    }

    #[test]
    fn a_first_dart_one_camera_sees_on_the_board_is_kept() {
        let empty = darts_on_board(&[]);
        let tip = (120.0, 80.0);
        // Camera 1 sees a solid dart; cameras 2 and 3 a thin one, too thin for
        // the empty-board check but enough for their lines.
        let views = [
            darts_on_board(&[(tip, (150.0, 60.0), 1)]),
            darts_on_board(&[
                (tip, (90.0, 45.0), 0),
                ((tip.0 + 1.0, tip.1), (91.0, 45.0), 0),
            ]),
            darts_on_board(&[
                (tip, (125.0, 40.0), 0),
                ((tip.0 + 1.0, tip.1), (126.0, 40.0), 0),
            ]),
        ];
        let mut detector = three_board_cameras();
        let mut t = 0.0;
        let mut events = feed_three(&mut detector, &mut t, [&empty, &empty, &empty], 2.0);
        events.extend(feed_three(
            &mut detector,
            &mut t,
            [&views[0], &views[1], &views[2]],
            3.0,
        ));
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::Arrival { .. })),
            "{} events, none an arrival",
            events.len()
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::Dismissed { .. }))
        );
    }

    #[test]
    fn two_cameras_go_on_when_the_third_stops_sending() {
        let empty = darts_on_board(&[]);
        let tip = (120.0, 80.0);
        let views = [
            darts_on_board(&[(tip, (150.0, 60.0), 1)]),
            darts_on_board(&[(tip, (90.0, 45.0), 1)]),
            darts_on_board(&[(tip, (125.0, 40.0), 1)]),
        ];
        let mut detector = three_board_cameras();
        let mut t = 0.0;
        let mut events = feed_three(&mut detector, &mut t, [&empty, &empty, &empty], 2.0);
        // The dart lands; camera 3 sends one frame of it, moving, then nothing more.
        events.extend(detector.push(3, t, views[2].clone()));
        for _ in 0..30 {
            events.extend(detector.push(1, t, views[0].clone()));
            events.extend(detector.push(2, t, views[1].clone()));
            t += 0.1;
        }
        let impact = events
            .iter()
            .find_map(|event| match event {
                Event::Arrival { impact, .. } => Some(impact),
                _ => None,
            })
            .expect("the dart is reported");
        let point = impact.as_ref().expect("placed").point;
        assert!((point.x - 40.0).hypot(point.y - 40.0) < 4.0, "{point:?}");
    }

    #[test]
    fn a_change_of_light_with_darts_in_does_not_blind_the_visit() {
        // The light dims: everything darker, the darts still standing out.
        let dimmer = |image: GrayImage| GrayImage {
            data: image.data.iter().map(|p| p.saturating_sub(50)).collect(),
            ..image
        };
        let empty = darts_on_board(&[]);
        let (first, second) = ((120.0, 80.0), (70.0, 130.0));
        let one = [
            darts_on_board(&[(first, (150.0, 60.0), 1)]),
            darts_on_board(&[(first, (90.0, 45.0), 1)]),
            darts_on_board(&[(first, (125.0, 40.0), 1)]),
        ];
        let lit = one.clone().map(dimmer);
        let two = [
            dimmer(darts_on_board(&[
                (first, (150.0, 60.0), 1),
                (second, (40.0, 120.0), 1),
            ])),
            dimmer(darts_on_board(&[
                (first, (90.0, 45.0), 1),
                (second, (60.0, 165.0), 1),
            ])),
            dimmer(darts_on_board(&[
                (first, (125.0, 40.0), 1),
                (second, (95.0, 150.0), 1),
            ])),
        ];
        let mut detector = three_board_cameras();
        let mut t = 0.0;
        feed_three(&mut detector, &mut t, [&empty, &empty, &empty], 2.0);
        feed_three(&mut detector, &mut t, [&one[0], &one[1], &one[2]], 3.0);
        // The light changes with the first dart in, then the second dart lands.
        let lights = feed_three(&mut detector, &mut t, [&lit[0], &lit[1], &lit[2]], 3.0);
        assert!(
            lights
                .iter()
                .any(|event| matches!(event, Event::Disturbance { .. }))
        );
        let after = feed_three(&mut detector, &mut t, [&two[0], &two[1], &two[2]], 3.0);
        let impact = after
            .iter()
            .find_map(|event| match event {
                Event::Arrival { impact, .. } => Some(impact),
                _ => None,
            })
            .expect("the second dart is reported");
        let point = impact.as_ref().expect("and placed").point;
        assert!((point.x - -60.0).hypot(point.y - -60.0) < 5.0, "{point:?}");
    }

    #[test]
    fn a_shorter_still_time_settles_sooner() {
        let empty = frame(&[]);
        let settled_within = |min_still_seconds| {
            let settings = Settings {
                min_still_seconds,
                ..Settings::default()
            };
            let mut detector = Detector::new(vec![(1, None), (2, None)], settings);
            !feed(&mut detector, &mut 0.0, &empty, 0.8).is_empty()
        };
        assert!(settled_within(0.4));
        assert!(!settled_within(1.0));
    }

    #[test]
    fn motion_without_a_lasting_change_produces_nothing() {
        let mut detector = Detector::new(vec![(1, None)], Settings::default());
        let mut t = 0.0;
        let empty = frame(&[]);
        assert_eq!(feed(&mut detector, &mut t, &empty, 2.0).len(), 1);
        // A hand passes for a few frames, then the scene is unchanged.
        let hand = GrayImage {
            width: 200,
            height: 200,
            data: vec![60; 200 * 200],
        };
        let _ = feed(&mut detector, &mut t, &hand, 0.3);
        assert!(feed(&mut detector, &mut t, &empty, 2.0).is_empty());
    }

    #[test]
    fn a_large_lasting_change_is_a_disturbance() {
        let mut detector = Detector::new(vec![(1, None)], Settings::default());
        let mut t = 0.0;
        let _ = feed(&mut detector, &mut t, &frame(&[]), 2.0);
        let darker = GrayImage {
            width: 200,
            height: 200,
            data: vec![60; 200 * 200],
        };
        let events = feed(&mut detector, &mut t, &darker, 2.0);
        assert!(matches!(events.as_slice(), [Event::Disturbance { .. }]));
    }

    fn through(camera: u8, p: (f64, f64), q: (f64, f64)) -> LineObservation {
        LineObservation {
            camera,
            line: BoardLine::through(BoardPoint::new(p.0, p.1), BoardPoint::new(q.0, q.1)).unwrap(),
            sigma_mm: 2.0,
        }
    }

    fn observed(line: LineObservation, alternatives: &[LineObservation]) -> CameraChange {
        CameraChange {
            slot: line.camera,
            changed_pixels: 1000,
            fresh_pixels: 1000,
            arrival_score: 10.0,
            region: None,
            shaft: None,
            line: Some(line),
            image_line: None,
            tip: None,
            tip_candidates: Vec::new(),
            tip_micros: 0,
            method: Some(LineMethod::Shaft),
            alternatives: alternatives
                .iter()
                .map(|a| ([(0.0, 0.0), (1.0, 1.0)], *a))
                .collect(),
            moves: Vec::new(),
            detail: None,
        }
    }

    #[test]
    fn an_alternative_line_is_used_when_it_makes_three_cameras_agree() {
        let hit = (10.0, 20.0);
        let wrong = through(3, (40.0, 20.0), (140.0, 120.0)); // misses by ~21 mm
        let right = through(3, hit, (110.0, 120.0));
        let mut changes = vec![
            observed(through(1, hit, (110.0, 20.0)), &[]),
            observed(through(2, hit, (10.0, 120.0)), &[]),
            observed(wrong, &[right]),
        ];
        let impact =
            fuse_changes(&mut changes, &Settings::default()).expect("three agreeing lines");
        assert!(impact.consistency_checked && impact.rejected_cameras.is_empty());
        assert!((impact.point.x - hit.0).abs() < 0.5 && (impact.point.y - hit.1).abs() < 0.5);
        assert_eq!(changes[2].method, Some(LineMethod::Ransac));
        assert_eq!(changes[2].line, Some(right));
    }

    #[test]
    fn two_cameras_keep_their_main_lines() {
        let hit = (10.0, 20.0);
        let other = through(2, (50.0, 20.0), (50.0, 120.0));
        let mut changes = vec![
            observed(through(1, hit, (110.0, 20.0)), &[]),
            observed(through(2, hit, (10.0, 120.0)), &[other]),
        ];
        let impact = fuse_changes(&mut changes, &Settings::default()).unwrap();
        assert!((impact.point.x - hit.0).abs() < 0.5);
        assert_eq!(changes[1].method, Some(LineMethod::Shaft));
    }
}
