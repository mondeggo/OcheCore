//! Offline tools for recorded sessions. Development use only; not shipped.

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use oche_calibration::Pixel;
use oche_calibration::detect::detect;
use oche_calibration::{CameraMap, Lens, refine};
use oche_domain::board::{BoardDimensions, BoardPoint};
use oche_replay::{darts, open_session, png};
use oche_vision::image::RgbImage;
use oche_vision::live::Event;
use oche_vision::mask::GrayImage;
use oche_vision::occupancy::{Cells, OccupancySettings};

const WIRE: [u8; 3] = [255, 230, 0];
const ANCHOR: [u8; 3] = [0, 255, 255];
const TWENTY: [u8; 3] = [255, 0, 255];

/// Draws the measured board model over the frame: wire centres in yellow,
/// the wire points used by the fit in cyan, and a magenta dot in the middle
/// of S20.
fn overlay(
    mut image: RgbImage,
    mapping: &CameraMap,
    refinement: &refine::Refinement,
    view: usize,
    board: &BoardDimensions,
) -> RgbImage {
    for point in refinement.points.iter().filter(|p| p.view == view) {
        image.set(
            point.pixel.x.round() as i64,
            point.pixel.y.round() as i64,
            ANCHOR,
        );
    }
    let mut plot = |point: BoardPoint, colour: [u8; 3]| {
        if let Some(p) = mapping.to_image(point) {
            image.set(p.x.round() as i64, p.y.round() as i64, colour);
        }
    };
    for radius in board.radii() {
        for step in 0..3600 {
            plot(
                BoardPoint::polar_cw_from_top(radius, step as f64 / 10.0),
                WIRE,
            );
        }
    }
    for boundary in 0..20 {
        let degrees = 18.0 * (boundary as f64 + 0.5);
        let mut radius = board.outer_bull;
        while radius <= board.double_outer {
            plot(BoardPoint::polar_cw_from_top(radius, degrees), WIRE);
            radius += 0.25;
        }
    }
    for dy in -40..=40 {
        for dx in -40..=40 {
            if dx * dx + dy * dy <= 1600 {
                plot(
                    BoardPoint::new(f64::from(dx) / 10.0, 135.0 + f64::from(dy) / 10.0),
                    TWENTY,
                );
            }
        }
    }
    image
}

#[derive(Parser)]
#[command(name = "oche-replay", about = "Inspect recorded OcheCore sessions")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List cameras, frame counts, drops, and durations.
    Info { session: PathBuf },
    /// Decode one frame per camera to PNG.
    Frame {
        session: PathBuf,
        /// Driver sequence number; the nearest recorded frame is used.
        #[arg(long, default_value_t = 1)]
        seq: u64,
        #[arg(long)]
        out: PathBuf,
    },
    /// Detect ring anchors per camera, fit board mappings, and write overlays.
    Calibrate {
        session: PathBuf,
        #[arg(long, default_value_t = 1)]
        seq: u64,
        /// Pixel near the 20 segment per camera, as camera=x,y.
        #[arg(long = "hint", required = true, value_parser = parse_hint)]
        hints: Vec<(u8, (f64, f64))>,
        #[arg(long)]
        out: PathBuf,
        /// Leave every lens distortion-free, as before the lens was modelled,
        /// to compare the board and wire fit with and without it.
        #[arg(long)]
        no_lens: bool,
    },
    /// Replay a session through the live detector, using a calibration report
    /// from `calibrate`.
    Darts {
        session: PathBuf,
        #[arg(long)]
        calibration: PathBuf,
        #[arg(long)]
        out: PathBuf,
        /// Analyses per second per camera, as the daemon's detection speed.
        #[arg(long, default_value_t = 10)]
        hz: u32,
        /// Write uncompressed overlay PNGs for each arrival (about 2.6 MB each).
        #[arg(long)]
        overlays: bool,
        /// Watched radius around the board in mm (0: the whole frame); the
        /// detector's default when omitted.
        #[arg(long)]
        watch_radius_mm: Option<f64>,
        /// Do not judge each still scene's occupancy on the board (the
        /// detector before that check).
        #[arg(long)]
        no_occupancy: bool,
    },
    /// Print each camera's outlying board area (mm²) and board contrast at
    /// regular times: how far a frame is from an empty board, and whether the
    /// camera can see the board (see `oche_vision::occupancy`).
    Occupancy {
        session: PathBuf,
        #[arg(long)]
        calibration: PathBuf,
        /// Seconds between samples.
        #[arg(long, default_value_t = 0.5)]
        every: f64,
    },
    /// Time JPEG decoding and luma conversion on recorded frames.
    Bench {
        session: PathBuf,
        #[arg(long, default_value_t = 1)]
        camera: u8,
        #[arg(long, default_value_t = 90)]
        frames: usize,
    },
    /// Print RGB values of one camera's frame at the given pixels.
    Probe {
        session: PathBuf,
        #[arg(long)]
        camera: u8,
        #[arg(long, default_value_t = 1)]
        seq: u64,
        /// Pixels as x,y.
        #[arg(required = true, value_parser = parse_pixel)]
        pixels: Vec<(f64, f64)>,
    },
}

fn parse_pixel(text: &str) -> Result<(f64, f64), String> {
    let (x, y) = text.split_once(',').ok_or("use x,y")?;
    Ok((
        x.trim().parse().map_err(|_| "invalid x")?,
        y.trim().parse().map_err(|_| "invalid y")?,
    ))
}

fn parse_hint(text: &str) -> Result<(u8, (f64, f64)), String> {
    let (camera, pixel) = text.split_once('=').ok_or("use camera=x,y")?;
    Ok((
        camera.trim().parse().map_err(|_| "invalid camera")?,
        parse_pixel(pixel)?,
    ))
}

fn decode(session: &std::path::Path, camera: u8, seq: u64) -> Result<RgbImage> {
    let recording = open_session(session)?
        .into_iter()
        .find(|c| c.camera == camera)
        .with_context(|| format!("no cam{camera} in session"))?;
    let frame = recording.nearest(seq).context("empty recording")?;
    RgbImage::decode_jpeg(&recording.read(frame)?)
        .map_err(anyhow::Error::msg)
        .with_context(|| format!("decoding cam{camera} seq {}", frame.seq))
}

/// The measured board and each camera's lens and homography from a
/// `calibrate` report; reports written before the lens have none.
fn load_calibration(
    path: &std::path::Path,
) -> Result<(BoardDimensions, std::collections::BTreeMap<u8, CameraMap>)> {
    let report: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    let board: BoardDimensions = serde_json::from_value(report["board"].clone())
        .context("calibration report lacks a board")?;
    let mut maps = std::collections::BTreeMap::new();
    for entry in report["cameras"]
        .as_array()
        .context("calibration report lacks cameras")?
    {
        if let (Some(camera), Some(h)) = (entry["camera"].as_u64(), entry.get("homography")) {
            let lens = match entry.get("lens") {
                Some(lens) => serde_json::from_value(lens.clone())?,
                None => Lens::none(1, 1),
            };
            maps.insert(
                camera as u8,
                CameraMap::new(serde_json::from_value(h.clone())?, lens),
            );
        }
    }
    Ok((board, maps))
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Info { session } => {
            for camera in open_session(&session)? {
                let (first, last) = (camera.frames.first(), camera.frames.last());
                let duration = first
                    .zip(last)
                    .map_or(0.0, |(a, b)| b.timestamp - a.timestamp);
                println!(
                    "cam{}: {} frames, {} dropped, {duration:.2} s",
                    camera.camera,
                    camera.frames.len(),
                    camera.dropped()
                );
            }
        }
        Command::Frame { session, seq, out } => {
            fs::create_dir_all(&out)?;
            for camera in open_session(&session)? {
                let frame = camera.nearest(seq).context("empty recording")?;
                let image = RgbImage::decode_jpeg(&camera.read(frame)?)
                    .map_err(anyhow::Error::msg)
                    .with_context(|| format!("decoding cam{} seq {}", camera.camera, frame.seq))?;
                let path = out.join(format!("cam{}-seq{}.png", camera.camera, frame.seq));
                fs::write(&path, png::encode(&image))?;
                println!("{}", path.display());
            }
        }
        Command::Calibrate {
            session,
            seq,
            hints,
            out,
            no_lens,
        } => {
            fs::create_dir_all(&out)?;
            let nominal = BoardDimensions::wdf();
            let mut detected = Vec::new();
            for (camera, (x, y)) in hints {
                let image = decode(&session, camera, seq)?;
                match detect(&image, Pixel::new(x, y), &nominal) {
                    Ok(detection) => {
                        let fit = &detection.fit.residuals;
                        println!(
                            "cam{camera}: colour detection {} anchors, fit rms {:.2} mm, trebles vs doubles-only fit {:.2} mm, ring out of the picture {:.0}°",
                            detection.anchors.len(),
                            fit.rms_mm,
                            detection.treble_holdout.rms_mm,
                            detection.out_of_frame_deg
                        );
                        detected.push((camera, image, detection));
                    }
                    Err(error) => println!("cam{camera}: colour detection failed: {error}"),
                }
            }
            anyhow::ensure!(!detected.is_empty(), "no camera could be detected");

            // Measure the board's wire radii and refine every camera together,
            // then each camera alone as a consistency check on the radii.
            let grays: Vec<_> = detected.iter().map(|(_, image, _)| image.luma()).collect();
            let views: Vec<_> = grays
                .iter()
                .zip(&detected)
                .map(|(gray, (_, _, d))| (gray, d.fit.homography))
                .collect();
            let settings = refine::Settings {
                fit_lens: !no_lens,
                ..refine::Settings::default()
            };
            let joint = refine::refine(&views, &nominal, &settings).map_err(anyhow::Error::msg)?;
            let format_radii = |radii: [f64; 6]| {
                radii
                    .iter()
                    .map(|r| format!("{r:7.2}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            println!(
                "ring radii (mm):    {}",
                refine::RINGS
                    .map(|n| format!("{:>7}", &n[..n.len().min(7)]))
                    .join(" ")
            );
            println!("  WDF nominal       {}", format_radii(nominal.radii()));
            println!("  measured, joint   {}", format_radii(joint.board.radii()));
            let mut singles = Vec::new();
            for (i, (camera, _, _)) in detected.iter().enumerate() {
                match refine::refine(&views[i..i + 1], &nominal, &settings) {
                    Ok(single) => {
                        println!(
                            "  cam{camera} alone       {}",
                            format_radii(single.board.radii())
                        );
                        singles.push(serde_json::json!({"camera": camera, "board": single.board}));
                    }
                    Err(error) => println!("  cam{camera} alone: {error}"),
                }
            }
            let mut cameras = Vec::new();
            for (i, (camera, image, detection)) in detected.into_iter().enumerate() {
                let fit = &joint.views[i];
                let mapping = joint.maps[i];
                println!(
                    "cam{camera}: wire rms by ring {} mm ({} points); radial rms {:.2} mm ({} points); lens k {:.4}",
                    fit.ring_rms_mm
                        .iter()
                        .map(|r| format!("{r:.2}"))
                        .collect::<Vec<_>>()
                        .join("/"),
                    fit.ring_points.iter().sum::<usize>(),
                    fit.radial_rms_mm,
                    fit.radial_points,
                    mapping.lens.k
                );
                let path = out.join(format!("cam{camera}-overlay.png"));
                fs::write(
                    &path,
                    png::encode(&overlay(image, &mapping, &joint, i, &joint.board)),
                )?;
                println!("  {}", path.display());
                cameras.push(serde_json::json!({
                    "camera": camera,
                    "homography": mapping.homography,
                    "lens": mapping.lens,
                    "colour_homography": detection.fit.homography,
                    "colour_fit_rms_mm": detection.fit.residuals.rms_mm,
                    "treble_holdout_rms_mm": detection.treble_holdout.rms_mm,
                    "out_of_frame_deg": detection.out_of_frame_deg,
                    "wire_ring_rms_mm": fit.ring_rms_mm,
                    "wire_ring_points": fit.ring_points,
                    "wire_radial_rms_mm": fit.radial_rms_mm,
                    "wire_radial_points": fit.radial_points,
                }));
            }
            let report = serde_json::json!({
                "board": joint.board,
                "scale": format!("{} fixed at {} mm", refine::RINGS[settings.fixed_ring], nominal.radii()[settings.fixed_ring]),
                "single_camera_boards": singles,
                "cameras": cameras,
            });
            let path = out.join("calibration.json");
            fs::write(&path, serde_json::to_vec_pretty(&report)?)?;
            println!("{}", path.display());
        }
        Command::Darts {
            session,
            calibration,
            out,
            hz,
            overlays,
            watch_radius_mm,
            no_occupancy,
        } => {
            fs::create_dir_all(&out)?;
            let (board, homographies) = load_calibration(&calibration)?;
            let cameras = open_session(&session)?;
            let origin = cameras[0].frames[0].timestamp;
            let mut settings = oche_vision::live::Settings::default();
            if let Some(radius) = watch_radius_mm {
                settings.watch_radius_mm = radius;
            }
            let checked = (!no_occupancy).then_some(board);
            let events = darts::analyse(&cameras, &homographies, hz, settings, checked)?;
            let areas = |occupancy: &[(u8, f64)]| {
                occupancy
                    .iter()
                    .map(|(slot, area)| format!("cam{slot} {area:.0}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            for (n, event) in events.iter().enumerate() {
                match event {
                    Event::Baseline { timestamp } => {
                        println!(
                            "event {n}: {:.2} s baseline (empty board)",
                            timestamp - origin
                        )
                    }
                    Event::NotEmpty {
                        timestamp,
                        occupancy,
                    } => println!(
                        "event {n}: {:.2} s not empty; outlying mm² {}",
                        timestamp - origin,
                        areas(occupancy)
                    ),
                    Event::Disturbance { timestamp } => {
                        println!("event {n}: {:.2} s disturbance", timestamp - origin)
                    }
                    Event::Blind { timestamp, cameras } => println!(
                        "event {n}: {:.2} s not visible; contrast {}",
                        timestamp - origin,
                        cameras
                            .iter()
                            .map(|(slot, contrast)| format!("cam{slot} {contrast}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    Event::Dismissed {
                        timestamp,
                        changes,
                        occupancy,
                    } => {
                        println!(
                            "event {n}: {:.2} s dismissed, board still empty; outlying mm² {}",
                            timestamp - origin,
                            areas(occupancy)
                        );
                        darts::print_changes(changes);
                    }
                    Event::Removal {
                        timestamp,
                        changes,
                        empty,
                        remaining,
                        added,
                        occupancy,
                    } => {
                        println!(
                            "event {n}: {:.2} s removal, board {}; px left {:?} of {:?} added by the visit{}",
                            timestamp - origin,
                            if *empty { "empty" } else { "not empty" },
                            remaining,
                            added,
                            occupancy
                                .as_deref()
                                .map_or(String::new(), |o| format!("; outlying mm² {}", areas(o)))
                        );
                        darts::print_changes(changes);
                    }
                    Event::Arrival {
                        timestamp,
                        changes,
                        impact,
                        tips,
                        tip_micros,
                    } => {
                        println!("event {n}: {:.2} s arrival", timestamp - origin);
                        darts::print_changes(changes);
                        match impact {
                            Ok(i) => println!(
                                "  impact {}; sigma {:.1}/{:.1} mm; cameras {:?} rejected {:?} checked {}",
                                darts::describe(i.point, &board),
                                i.semi_axes_mm.0,
                                i.semi_axes_mm.1,
                                i.cameras,
                                i.rejected_cameras,
                                i.consistency_checked
                            ),
                            Err(a) => println!("  abstained: {a:?}"),
                        }
                        // The same dart with tip points, for comparing the
                        // two methods against the session's labels.
                        match tips {
                            Ok(i) if !i.tip_cameras.is_empty() => println!(
                                "  with tip points {}; sigma {:.1}/{:.1} mm; tips from cameras {:?}; +{tip_micros} µs",
                                darts::describe(i.point, &board),
                                i.semi_axes_mm.0,
                                i.semi_axes_mm.1,
                                i.tip_cameras
                            ),
                            Ok(_) => println!(
                                "  with tip points: no tip agreed, same as the lines; +{tip_micros} µs"
                            ),
                            Err(_) => println!("  with tip points: abstained as well"),
                        }
                        let point = impact.as_ref().ok().map(|i| i.point);
                        if let Some(point) = point {
                            for line in changes.iter().filter_map(|c| c.line) {
                                println!(
                                    "    cam{} line residual {:.1} mm",
                                    line.camera,
                                    line.line.distance(point)
                                );
                            }
                        }
                        if overlays {
                            for c in changes {
                                if let Some(image) =
                                    darts::overlay(c, homographies.get(&c.slot), point)
                                {
                                    fs::write(
                                        out.join(format!("event{n:02}-cam{}.png", c.slot)),
                                        png::encode(&image),
                                    )?;
                                }
                            }
                        }
                    }
                }
            }
        }
        Command::Occupancy {
            session,
            calibration,
            every,
        } => {
            anyhow::ensure!(every > 0.0, "--every must be positive");
            let (board, homographies) = load_calibration(&calibration)?;
            let cameras: Vec<_> = open_session(&session)?
                .into_iter()
                .filter(|c| homographies.contains_key(&c.camera))
                .collect();
            anyhow::ensure!(!cameras.is_empty(), "no calibrated camera in the session");
            let origin = cameras
                .iter()
                .filter_map(|c| c.frames.first())
                .map(|f| f.timestamp)
                .fold(f64::INFINITY, f64::min);
            let end = cameras
                .iter()
                .filter_map(|c| c.frames.last())
                .map(|f| f.timestamp)
                .fold(f64::INFINITY, f64::min);
            let settings = OccupancySettings::default();
            let mut cells: Vec<Option<Cells>> = cameras.iter().map(|_| None).collect();
            println!(
                "time_s {}",
                cameras
                    .iter()
                    .map(|c| format!("cam{0}_mm2 cam{0}_contrast", c.camera))
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            let mut t = origin;
            while t <= end {
                let mut row = vec![format!("{:.2}", t - origin)];
                for (camera, cells) in cameras.iter().zip(cells.iter_mut()) {
                    let frame = camera
                        .frames
                        .iter()
                        .min_by(|a, b| (a.timestamp - t).abs().total_cmp(&(b.timestamp - t).abs()))
                        .context("empty recording")?;
                    let image =
                        GrayImage::decode_jpeg(&camera.read(frame)?).map_err(anyhow::Error::msg)?;
                    if !cells.as_ref().is_some_and(|c| c.fits(&image)) {
                        *cells = Some(Cells::new(
                            &homographies[&camera.camera],
                            &board,
                            image.width,
                            image.height,
                            &settings,
                        ));
                    }
                    let view = cells.as_ref().and_then(|c| c.judge(&image, &settings));
                    row.push(view.map_or("- -".into(), |v| {
                        format!("{:.0} {}", v.outlying_mm2, v.contrast)
                    }));
                }
                println!("{}", row.join(" "));
                t += every;
            }
        }
        Command::Bench {
            session,
            camera,
            frames,
        } => {
            let recording = open_session(&session)?
                .into_iter()
                .find(|c| c.camera == camera)
                .with_context(|| format!("no cam{camera} in session"))?;
            let chosen: Vec<_> = recording.frames.iter().take(frames).collect();
            let bytes: Vec<Vec<u8>> = chosen
                .iter()
                .map(|f| recording.read(f))
                .collect::<Result<_>>()?;
            let start = std::time::Instant::now();
            let mut decoded = Vec::with_capacity(bytes.len());
            for b in &bytes {
                decoded.push(RgbImage::decode_jpeg(b).map_err(anyhow::Error::msg)?);
            }
            let decode = start.elapsed();
            let start = std::time::Instant::now();
            for image in &decoded {
                std::hint::black_box(image.luma().downsample(4));
            }
            let luma = start.elapsed();
            let start = std::time::Instant::now();
            for b in &bytes {
                std::hint::black_box(
                    oche_vision::mask::GrayImage::decode_jpeg(b).map_err(anyhow::Error::msg)?,
                );
            }
            let gray = start.elapsed();
            let n = bytes.len().max(1) as f64;
            println!(
                "{} frames, one thread: RGB decode {:.1} ms, luma+downsample {:.1} ms, \
                 direct luma decode {:.1} ms per frame",
                bytes.len(),
                decode.as_secs_f64() * 1000.0 / n,
                luma.as_secs_f64() * 1000.0 / n,
                gray.as_secs_f64() * 1000.0 / n
            );
        }
        Command::Probe {
            session,
            camera,
            seq,
            pixels,
        } => {
            let image = decode(&session, camera, seq)?;
            for (x, y) in pixels {
                println!("{x},{y}: {:?}", image.sample(x, y));
            }
        }
    }
    Ok(())
}
