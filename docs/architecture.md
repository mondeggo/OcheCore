# Control foundation decisions

Date: 2026-10-29

Controls and terminal interfaces can be implemented and verified before recordings
are available. Hardware discovery gates capture/calibration, scoring validation,
and compatibility claims; it does not gate the native control foundation.

- **Rust 1.90.0 / edition 2024:** pinned toolchain and committed lockfile. Builds
  use `--locked`; runtime performs no downloads.
- **Four crates:** domain owns validated configuration/wire types; engine owns
  persistence/serialized state; API owns HTTP/SSE; CLI owns both terminal clients.
  Future vision backends feed the engine independently of terminal/network code.
- **Axum/Tokio:** bounded admission and one command mutex. Persistent file I/O
  runs on blocking workers. Subscriber streams never hold the engine lock.
- **Native port 5180:** separate from Autodarts' 3180, with a nod to the maximum
  three-dart score of 180. Selected on 2026-10-29 after checking the
  [IANA service registry](https://www.iana.org/assignments/service-names-port-numbers/service-names-port-numbers.csv),
  where 5180 was unassigned. Saved ports and explicit overrides remain supported.
- **Ratatui/Crossterm:** keyboard navigation, responsive network worker, bounded
  request channel, and terminal restoration. Two screens group controls and all
  settings in Board, with a separate scrollable Events history. Mouse capture routes clicks through
  the same commands and configuration editor as the keyboard. Click targets are
  rebuilt from each rendered layout; modal editors block background clicks and
  disconnected controls cannot submit changes. Image support can be added later.
- **Browser UI:** plain HTML, CSS and JavaScript in `crates/oche-api/ui`, embedded
  in the binary with `include_bytes!` and served by the daemon on its API port, so
  there is no build step, no extra dependency, nothing to install beside the
  binary, and nothing loaded from the Internet. Pages use only the native API:
  snapshots from the event stream (plus a two-second status poll for camera FPS and
  motion, which publish no events), commands and config changes. A
  Content-Security-Policy limits pages to their own scripts, styles and snapshots.
  The browser keeps only per-viewer conveniences such as the chosen calibration
  method.
- **TOML/UUID/atomic files:** schema version 1, board ID generated once, validated
  atomic replacement with file/directory sync, and a separate lifetime lock file.
  Native UUIDs do not predetermine a future compatibility adapter's representation.
- **Explicit initialization:** `init` (also `config init`) collects validated
  settings before saving; `--defaults` enables unattended provisioning. `run`
  automatically sets up missing configuration: a TTY gets the wizard;
  non-interactive startup saves defaults with an explanatory log,
  then both paths start the daemon. `--init-bind` only seeds new configuration.
  Existing or invalid files are never silently replaced. `config reset` uses
  the same exclusive lock and atomic save, requires confirmation or `--yes`, and deliberately generates a
  new board ID. Cancelling or invalid input cannot partially replace settings.
- **Explicit demo mode:** every throw is synthetic. Control-only mode reports unknown
  occupancy and unavailable capture/calibration/vision. Camera modes are requested
  configuration, not verified hardware capabilities.
- **Static musl releases:** Linux AMD64/ARM64 executables without a host glibc
  requirement. The non-root Docker image packages the tested executable and
  license notices with a writable data volume.
- **Camera discovery:** `linux-video` 0.1.1 (MIT) wraps Linux V4L2 ioctls with
  safe Rust APIs. No workspace unsafe code, bindgen, external executable, or native
  library is added. The daemon queries capabilities/formats/sizes/intervals without
  setting formats or streaming. Inspection of the
  [library source](https://github.com/katyo/linux-video-rs) and the
  [kernel interval contract](https://cdn.kernel.org/doc/html/latest/userspace-api/media/v4l/vidioc-enum-frameintervals.html)
  informed this boundary. Prefer by-path, then by-id, then the video node. Worker,
  cache, and iteration bounds are independent of the command lock. Fractional FPS
  and ranged modes are not selectable yet; live hardware verification is pending.
- **Manual corrections:** existing throws only, guarded by session and revision.
  They preserve physical occupancy and synthetic provenance. Device dropdowns and
  corrections share the compact Board screen; debug information stays in Events.
- **Native boundaries:** workspace crates forbid unsafe Rust. Dependencies still
  call OS APIs for networking, terminal control, random IDs, and file locking.
  `fs2` and `tempfile` isolate locking/atomic-file operations; `linux-video`
  isolates the V4L2 discovery ioctl boundary. Musl is the release
  C runtime; there is no OpenCV, camera SDK, or decoder FFI yet.
- **Autodarts board state (2026-11-05):** `oche-autodarts` translates native
  events into the states of one captured Autodarts 2.1.1 session, without I/O,
  so a contract test can replay that capture through the engine. One
  translator task in `oche-api` serves polls and sockets from the same state.
  The capture's client (Oche) reads `/api/events` as a WebSocket, so axum's
  `ws` feature is enabled; it adds `tokio-tungstenite` 0.29 and `sha1`, all
  MIT or Apache-2.0, and no native code. The routes share the native listener
  rather than taking Autodarts' port 3180, so clients point their board URL at
  OcheCore's port.

- **Board geometry (`oche-domain::board`):** millimetres, bull at the origin,
  +y toward 20. Nominal radii come from the
  [WDF approved-equipment specification](https://site.dartswdf.com/rules/approved-by-wdf/):
  double outer edge 170.0 mm, treble 107.4 mm, ring inside width 8.0 mm, bull and
  outer-bull inside diameters 12.7 and 31.8 mm. An older 1995 WDF text gives a
  107.0 mm treble. Boundaries are zero-width circles and radials at wire
  centres, so since 2026-11-05 the nominal treble and double are 9.7 mm wide
  between centres (8.0 mm inside plus one wire, as the installed board measured
  in [discovery](discovery.md); 8.0 mm before). Every hit reports its distance to
  the nearest wire so callers can treat near-wire impacts as ambiguous.
  Calibration measures each board's radii from this start.
- **Calibration (`oche-calibration`):** per-camera image-to-board homography by
  normalized DLT from named anchors (bull plus radial-wire crossings on the four
  ring boundaries). Rejects fewer than four points, non-finite input, rank
  deficiency, and points on both sides of the vanishing line; reports per-point
  residuals in millimetres for fitted and held-out anchors. The 9x9 symmetric
  eigen solve is a small in-crate Jacobi routine, so no linear-algebra dependency
  was added.
- **Lens (`oche-calibration::Lens`, 2026-12-13):** one radial coefficient per
  camera: a pixel's offset from the image centre is scaled by `1 + k·r²`, with
  `r` over the image width, before the homography (`CameraMap`). The centre is
  fixed at the image centre, as the Autodarts 3.0 calibration also assumes; one
  coefficient cannot locate it from the board alone. `k` is fitted in the wire
  refinement as a ninth parameter per view, from every camera's start of 0; it
  is estimated from the board, so no camera model is assumed. A `|k|` above
  0.5 (an eighth of the radius at a side edge) is refused as a failed fit. On
  synthetic renders with `k = 0.12`, leaving the lens out raised the wire RMS
  only from 0.14 to 0.18 mm, yet mapped points were off by up to 0.47 mm
  instead of 0.07 mm and the treble radii came out 0.7 mm too large: wire RMS
  hardly shows distortion, the measured radii do. Without distortion the fit
  finds `|k| < 0.01`. Not yet run on the recordings, which were not at hand;
  `oche-replay calibrate --no-lens` compares the two fits.
- **Calibration checks:** a double ring that runs out of the picture is
  reported as such (`DetectError::OutOfFrame`, with its extent in degrees)
  instead of as missing colour boundaries; rays that leave the picture where the
  ring would continue are counted, so no tuned threshold is involved. A camera
  is refused when its colour-band treble anchors miss a fit made on the double
  anchors alone by more than 5 mm RMS (`MAX_TREBLE_HOLDOUT_MM`): the rings were
  then probably mistaken for one another, and the wire fit would lock onto the
  wrong wires. The three cameras of the 2026-10-29 recording gave 1.86 to 2.25
  mm (see [discovery](discovery.md)). Both ideas came from comparing with the
  Autodarts 3.0 calibration; nothing of its code is used.
- **Line fusion (`oche-vision`):** a shaft mapped through a homography gives a
  board line through the impact, not a point. Lines from at least two distinct
  cameras are intersected by weighted least squares with a covariance ellipse.
  It abstains when lines are too close to parallel. Three lines can detect
  disagreement but cannot attribute it, so a view is rejected only when at
  least three consistent views remain; otherwise it abstains. With exactly
  two lines, agreement is reported as unverified. `FusionLimits` has no
  `Default`; the live detector uses 10° and 3σ, chosen on the recordings.
- **Tip points (`oche-vision`, trial, 2026-12-13):** the visible end of a dart
  touches the board, so the homography maps it to the impact without any
  camera pose. Per camera, the two ends of the changed pixels within 4 px of the
  fitted line are found (the mean of the pixels within 1 px of each extreme);
  a visible flight picks the far end, otherwise the end nearer the lines'
  impact is taken, because the other end stands off the board and maps far
  beyond it. Each tip enters the line solve as a line across its own camera's
  line (σ 3 mm, a starting value), so it only adds the position along that
  line and a two-camera impact becomes over-determined. Tips are less trusted
  than lines (a dark steel point on a black segment hides the true end): a
  tip beyond 3σ is dropped first, and when none is left or the lines then
  disagree, the lines' result stands. Tips never place a dart the lines
  abstain on. The idea came from comparing with the Autodarts 3.0 detector's
  `tip_point` stage (an end point along the dart axis, refined to a sub-pixel
  mean); nothing of its code is used. Both impacts are computed for every
  arrival and `detection.tip_points` chooses the reported one, so the two can
  be compared live (`MethodComparison`) and in `oche-replay`. Not yet replayed
  on the recordings: synthetic tests only.
- **Anchor detection (`oche-calibration::detect`):** from one empty-board frame,
  segments red/green pixels, bridges radial wires by dilation, identifies the
  double ring, treble ring, and bull as connected regions, and casts 1440 rays
  from the projected centre. Rays through the centre are images of board radii,
  so red/green changes along each band locate the radial wires. Anchors are the
  middles of the double and treble bands at each wire (40 per camera); band
  edges were rejected because colour classification eroded each band to roughly
  half its nominal width on real frames. A pixel near the 20 resolves the
  two-segment colour symmetry. The centre is re-estimated from the fit until it
  moves less than 0.05 px. Thresholds come from one lighting setup.
- **Board measurement (`oche-calibration::refine`):** colour-detected mappings
  are refined against wire centres. Each view is resampled in board polar
  coordinates; ring wires are found as bright luminance ridges beside black
  singles, radial wires as ridges inside the coloured bands. A ridge peak is the
  wire centre, so wire width does not bias the boundary. All views and the ring
  radii are fitted together by Levenberg-Marquardt with outlier trimming; the
  double's outer wire stays at 170 mm to fix scale. The measured radii replace
  the WDF nominal values for scoring. Dart scoring and fusion use shaft centre
  lines from slice edge midpoints, excluding the flight.
- **Dart line extraction (`oche-vision::live`, `::compensate`, `::mask`):** a
  new dart often nudges the darts already on the board, which then show up as
  thin outlines and hide the new dart where it crosses them. Per camera and
  arrival: (1) each old dart (pixels of the previous scene that differ from the
  empty board) is moved as one rigid body, by the rotation (up to 3°) and
  translation (up to 5 px) that best explains the new scene, and the newly
  covered pixels are taken against that corrected scene; (2) within 8 px of
  old-dart pixels, lines narrower than 3 px are removed from that mask, keeping
  pixels within 3 px of solid shapes (elsewhere a thin piece can only be the new
  dart seen from afar); (3) the dart's pieces are the groups on the line
  covering the most length over all newly covered pixels (RANSAC scored by
  covered length, so a long thin dart beats a short fat flight); (4) the shaft
  centre line is fitted with the flight set aside; (5) sequential RANSAC on the
  shaft and barrel gives up to two alternative lines, which the fusion tries
  when the main lines disagree or a shaft fit scatters by more than 3 px RMS,
  taking a combination only when three cameras then agree. The extra work is
  about 110 ms per arrival for three 1280x720 cameras in `oche-replay` on a
  desktop (measured 2026-10-31; not yet measured on a Pi). Developed against a
  Python prototype; see the grouped-dart evidence in `docs/discovery.md`.
- **JPEG decoding (`oche-vision::image`):** `zune-jpeg` 0.5.15 with `zune-core`
  0.5.3 (MIT OR Apache-2.0 OR Zlib), pure Rust. Its SIMD paths use `unsafe`
  for platform intrinsics inside the dependency; workspace crates remain
  `unsafe`-free. Frame sides are capped at 4096 px. Chosen over
  `jpeg-decoder` for active maintenance; decode cost on the Pi is not yet
  measured. Only development tools depend on it so far.
- **Replay tooling (`oche-replay`):** reads discovery recordings (`camN.mjpeg`
  plus `v4l2-ctl --verbose` logs) and provides `info`, `frame`, `probe`, and
  `calibrate` commands. Overlays are written as uncompressed PNG by a small
  in-crate encoder. Development use only; not packaged in releases.
- **Exploratory dart analysis (`oche-replay darts`):** offline only. Motion at
  10 Hz on 4x-downsampled luma finds still periods common to all cameras; five
  averaged frames represent each period. Consecutive periods are differenced,
  pieces within 4 px are grouped, and the largest group's principal axis (flight
  included) becomes a board line. Arrival versus removal compares each change
  with the first, empty, still period. All thresholds are exploratory defaults
  in `darts::Settings`, not validated values. Live processing, partial-takeout
  logic, and robust shaft fitting are not implemented.

- **Live pipeline (`oche-capture`, `oche-vision::live`, `oche-engine::live`):**
  `run` defaults to live mode. While the board is running, a supervisor keeps
  one capture thread per assigned camera and one detector thread; stop,
  standby, or any change to camera settings, detection speed, or calibration
  closes and reopens them. Capture threads dequeue every frame but decode only
  frames due for analysis, directly to luminance (9.5 ms per 1280x720 frame on
  a Pi 4 core against 21.5 ms for RGB plus conversion, measured 2026-10-30), and
  hand them over through a bounded queue that drops when full. Without a
  configured exposure, a capture thread lets the camera's automatics run for
  1.5 s, then fixes exposure and gain (`oche-capture::tune`, a few tenths of a
  second more) and reports the camera streaming only then; the log names the
  setting and warns when the room is too dark for it;
  it tunes again when the board stays far brighter or darker for 3 s, as when a
  light is switched. Detection speed
  presets map to 3/5/10/15/30 analyses per second per camera; the default 10 is
  about a third of one Pi 4 core for three cameras. The engine lock is never
  held during capture, decoding, or calibration. `oche-replay darts` replays
  recordings through the same detector at the same rate.
- **Takeout:** darts leave holes, so the board counts as empty when a majority
  of cameras still differ from the last empty board by at most 25% of the
  pixels this visit's arrivals changed; the empty reference restarts after
  each takeout. References refresh when motion starts so lighting drift during
  long pauses is not counted. These rules were set on the 2026-10-29 sessions.
- **Occupancy (`oche-vision::occupancy`):** with every camera calibrated, each
  still scene is also judged on its own: through the calibration, every pixel
  belongs to a scoring cell (segment and ring, singles split in three, minus
  2 mm along the wires), and pixels departing from their cell's median luma by
  more than 40 cover a board area per camera. Above 50 mm² in any camera the
  board is not empty. Because each frame is compared with itself, exposure and
  white balance cancel out. The first scene becomes the empty board only when
  it reads empty (else `board_not_empty`), an arrival that leaves an empty
  board reading empty is dismissed as `scene_disturbed`, and this verdict
  decides whether a takeout emptied the board. A black frame is also uniform,
  so first each camera must see the board: the 10th and 90th percentiles of
  its cell medians must lie at least 50 apart (light and dark segments). If
  any camera does not, nothing is judged (`board_not_visible`, activity
  `TOO DARK`) and the next scene every camera sees is judged as the first.
  Until the board reads visible and empty, the still scene is judged again
  after each stillness wait without needing movement, since cameras that
  have just been switched on or relit settle without moving; only a changed
  verdict is reported.
  With a camera uncalibrated, the pixel-count rules above apply alone.
  Evidence is in `docs/discovery.md`.

Standby changes the control lifecycle only; speed presets have no processing
effect until capture/vision exists. The Autodarts board state is served but not
advertised (`autodarts_compatibility: false`) until unchanged-client tests exist. These limits are visible
in both the UI and API.

- **Detection alternatives not chosen:** an adaptive background model (OpenCV's
  MOG2 or KNN) could replace plain frame differences under changing light, but it
  must not absorb a stationary dart into the background and so imply a removal;
  a learned tip/keypoint model in the style of
  [DeepDarts](https://arxiv.org/abs/2105.09880) could help one camera or hard
  cases, but needs labelled images from these cameras, geometric validation and
  an offline, licence-reviewed model. Neither is implemented; both would be
  measured on the replay corpus against the current method first.

## Oche terminal integration reference

Inspection of Oche's published `main` branch on 2026-10-29 shows that its
[service wrapper](https://github.com/mondeggo/oche/blob/8706ad2e0c42f5877a21f170a5b548941477ee70/app/services/autodarts.py)
starts `autodarts run`. Its process manager stops that subprocess using SIGTERM,
with a forced kill after a timeout. Its
[terminal wrapper](https://github.com/mondeggo/oche/blob/8706ad2e0c42f5877a21f170a5b548941477ee70/app/services/autodarts_terminal.py)
launches `autodarts remote -H 127.0.0.1` in a separate PTY. The browser's
xterm.js terminal forwards input through a WebSocket, including mouse reports
when the TUI enables them.

OcheCore follows the same daemon/client separation with `oche-core run` and
`oche-core remote -H 127.0.0.1 --port 5180`. Its TUI Start/Stop commands change
board activity inside the running daemon; a supervisor controls the process
itself. This documents the integration pattern; Oche's Autodarts-specific routes
have not been changed to launch OcheCore.
