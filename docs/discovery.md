# M0 discovery and implementation inputs

This checklist turns the [roadmap](roadmap.md) into collectable
inputs. An empty item means unknown, not unsupported. Record dates, software
versions, and the source of evidence when filling it in.

## Current evidence

As of 2026-10-29:

- The repository implements the native service, CLI, TUI, configuration, identity,
  event stream, and synthetic demo mode. Recordings are not a prerequisite for
  this foundation. Capture, calibration, vision, and verified Autodarts
  compatibility remain later work.
- The roadmap includes supplied Autodarts CLI help. The operator-provided HTTP
  host was reachable during discovery; its Oche Supervisor page and
  `GET /autodarts/status` both reported Autodarts **2.0.2**, installed and running
  in headless mode. This is a supervisor report; direct binary version output
  and the board HTTP/WebSocket contract still need verification.
- The roadmap refers to `raspy-darts` and cameras with duplicate serial numbers;
  no hardware inventory or connection details have been verified here.
- Rust 1.90.0, Cargo, rustfmt, and Clippy are installed on the development host;
  the repository pins the toolchain and commits its resolved dependencies.
- Linux device/mode discovery is implemented using query-only V4L2 calls. This
  development host has no video devices; dropdown tests use explicitly synthetic
  fixtures. Verification on the board hardware is still needed.
- Board host inventory (operator's Raspberry Pi, read locally on 2026-10-29):
  Raspberry Pi 4 Model B Rev 1.1, Debian 13 (trixie), kernel 6.18.50+rpt-rpi-v8
  aarch64, 3.7 GiB RAM, 4 cores. Three cameras report the card name
  "Autodarts DIY Cam" and sit on USB ports 1.1, 1.2, and 1.4 of one 480 Mbit/s
  hub. Each exposes `video-index0` (capture) and `video-index1` under
  `/dev/v4l/by-path`. `v4l2-ctl --list-formats-ext` lists only MJPG, at
  1920x1080, 1280x1024, 1280x960, 1280x720, 848x480, and 800x600 with 10–30 FPS,
  plus 160x120. Controls include manual exposure (2–1250, units of 100 µs),
  gain, and auto/manual white balance at 2800–6500 K.
- Capture observations on that host, 1280x720 MJPG at 30 FPS on all three
  cameras with `v4l2-ctl` streaming: delivered 29.98 FPS per camera with
  kernel-monotonic start-of-exposure timestamps. Writing all three streams
  (about 5.4 MB/s) directly to the SD card lost about 11% of frames in
  simultaneous bursts; recording into RAM (`/dev/shm`) lost none in 5 s and 90 s
  sessions. The SD card is the suspected cause; this is not yet measured.
- Under the board's LED light ring, every manual white-balance temperature
  tested (4600, 5500, 6500 K) produced a magenta or orange cast, and turning
  auto white balance off reverts to the stored manual temperature instead of
  holding the auto result. Auto white balance with manual exposure 100 and gain 64
  gave neutral images. Control values reset when a camera re-enumerates, so the
  capture service must apply them at start.
- Recordings and human labels exist outside Git (see below). No calibration
  data, accuracy measurements, or third-party compatibility test results are
  present.

## Inputs from the operator

| Input | What to supply or establish | Why it is needed |
| --- | --- | --- |
| Board access | Target host, SSH user/access method, or locally collected reports; do not commit credentials | Inventory and test the actual installation |
| Autodarts version | Exact output of `autodarts --version` and installation source | Select the protocol profile |
| Client integrations | Names, versions/commits, source or reproducible client setup, and connection configuration | Identify the API behavior that must remain compatible |
| Hardware | CPU, RAM, architecture, OS/kernel, camera count/models, supported modes, and USB topology | Choose capture settings and measure resource limits |
| Camera data | Timestamped sessions for each available camera count, capture settings, and independent labels | Develop and evaluate calibration, detection, and removal |
| Product priorities | One-camera coverage versus abstention, acceptable manual calibration effort, and desired latency/resource limits | Resolve tradeoffs and set measured release gates |

HTTP access is established. SSH access, the target machine's inventory, and the
installed Oche source revision remain unknown. The host address and raw responses
are intentionally kept out of version control;
the evidence above records the relevant paths and sanitized observations. Only
HTTP GET requests were used; no service controls were invoked.

Board access can replace manually collecting many of these items. Use only the
available camera count in test claims; four-camera verification requires four
physical cameras.

## Hardware and software inventory

Run available read-only commands on the board machine and save a sanitized report
outside Git first. Missing commands are discovery gaps; do not interrupt the
running installation just to gather this report.

```sh
autodarts --version
uname -a
cat /etc/os-release
lscpu
free -h
lsusb
lsusb -t
v4l2-ctl --list-devices
ls -l /dev/v4l/by-id /dev/v4l/by-path
```

For each actual capture node found by enumeration, inspect supported formats:

```sh
v4l2-ctl --device /dev/videoN --list-formats-ext
```

Replace `/dev/videoN` with the enumerated node; it is a placeholder, not a stable
camera assignment. Record persistent topology paths, actual capture capabilities,
requested/negotiated modes, and shared USB links. Plan capture/decode benchmarks
when the operator can release the devices from the current service.

- [ ] Save a reproducible hardware/software report.
- [ ] Benchmark YUYV and MJPEG capture/decode for the available camera counts.
- [ ] Record delivered FPS, CPU/RSS, drops, frame age/skew, and USB failures.
- [x] Choose and pin the Rust toolchain and initial dependencies; document FFI.
  See [engineering decisions](architecture.md).

## Compatibility evidence

The roadmap's candidate routes are discovery leads. Verify the installed service
and client code before treating any route or payload as a contract.

| Integration | Version/commit | Autodarts profile | Fixtures | Verification |
| --- | --- | --- | --- | --- |
| Oche | `mondeggo/oche` `effb625` (0.3.0) | Autodarts 2.1.1 local `board.state` | `crates/oche-autodarts/tests/fixtures` | Contract test; unchanged client not yet run, and its local-game parser does not read the observed throws (below) |
| Additional clients | To identify | Unknown | Missing | Untested |

Local board-state capture (2026-11-05). Oche's opt-in raw recorder saved
`autodarts-20261105T181739178120Z-48906701.jsonl`: 263 states in 6.3 minutes
from the installed Autodarts board (its local page at port 3180 showed
v2.1.1 the same day), 18 visits and 53 darts, read by Oche's
`LocalBoardConnection` (`app/core/board/local.py` at `effb625`). That client
reads `GET /api/state` once as a baseline, then `WS /api/events?type=state`
packets `{"type":"state","data":{...}}`, polling `GET /api/state` again after
2 s without a message, which is why the file repeats a state every 2 s. Its 123
distinct states, with times relative to the first, are the fixture. Observed:

- Every state has exactly `connected`, `event`, `running`, `status`, `throws`
  (always present, `[]` when empty), keys in alphabetical order. `connected`
  and `running` were always `true`.
- Throws are flat objects: `bed` (`SingleInner`, `Triple`, `SingleOuter`,
  `Double`), `bouncer` and `failed` (always `false`), `coordsX`/`coordsY`,
  `method` (`UnanimousCam` for 47 of the 53 darts, `Cam+1` for 5, `BestCam`
  for 1), `multiplier`, `segmentName` (`S20`, `T1`, `D10`), `segmentNumber`.
  There is no `numThrows` and no nested `segment`/`coords` object.
- Coordinates are fractions of 170 mm on OcheCore's axes (+x toward 6, +y toward
  20): triples lie at 98–106 mm, doubles at 167–168 mm, inner singles at 64–94 mm
  and outer singles at 107–156 mm.
- A visit: `throwDetected`/`throw` with one and two darts, `throwDetected`/`takeout`
  with three, then `takeoutStarted`/`takeoutInProgress` with the darts still
  listed, then `takeoutFinished`/`throw` with none. One visit was taken out
  after two darts the same way. `takeoutStarted` came 0.66–4.27 s before
  `takeoutFinished` (14 of 18 visits under 1.8 s).
- `manualReset`/`throw` with no darts followed `takeoutFinished` 2.02–2.12 s
  later after 16 takeouts and 8.6 s later once. Oche sends no reset; the second
  capture below suggests Autodarts resets by itself.
- 15 times, a visit's first dart was listed while `event` still read
  `manualReset`, and the next message, 0.5–40 ms later, renamed it
  `throwDetected`.

Second capture, the same evening: `autodarts-20261105T220437178595Z-9bc003b4.jsonl`,
137 states in 2.6 minutes, 82 of them distinct (the second fixture), with 12
takeouts and 31 darts, aimed at the bull and outside the board:

- An outer bull is `{"bed":"Single","multiplier":1,"segmentName":"25",
  "segmentNumber":25}`, a bullseye `{"bed":"Double","multiplier":2,
  "segmentName":"Bull","segmentNumber":25}`, with coordinates like any dart.
  A bullseye was listed 6.8 mm from the centre, so Autodarts' bull wire lies
  beyond 6.8 mm on this board; OcheCore measured it at 6.83 mm.
- A miss is `{"bed":"Outside","multiplier":0,"segmentName":"M15",
  "segmentNumber":15}`, named after the segment it landed beside, with its
  coordinates (173–200 mm from the centre).
- Three visits were taken out after one dart, with the same
  `takeoutStarted`/`takeoutFinished` pair as after three.
- `manualReset` again followed `takeoutFinished` after 2.04–2.17 s, 12 times.
  Oche's app code (`mondeggo/oche`) never calls a reset route, so Autodarts
  resets by itself. Once, a bull listed 2 s after a takeout was cleared by that
  reset and three more darts followed, so it was a detection that Autodarts
  discarded; the contract test leaves it out.
- The first dart of a visit was again listed under the previous event first.

Not in the captures, so still open: bounce-outs and `failed`
darts; stop, start, calibration and camera failure; partial takeout; WebSocket
initial messages, other packet types and reconnects; other routes. Oche's
local-game parser (`LocalGames.parse_board`) requires `numThrows` and nested
`segment`/`coords`, so it rejects every state above with darts as an
inconsistent throw count; fixing that belongs in Oche.

- [ ] Inventory routes, methods, headers, payloads, status codes, and errors.
- [ ] Capture WebSocket handshake, subscriptions, initial state, event order,
  disconnection, and reconnect behavior.
- [ ] Capture start, stop, reset, calibration success/failure, three throws,
  early/partial/completed takeout, and camera failure. Three throws, early and
  completed takeout and the visit reset are captured (2026-11-05).
- [ ] Capture a bull, a double bull, a miss and a bounce-out. Bulls, bullseyes
  and misses are captured (2026-11-05); a bounce-out is not.
- [ ] Establish coordinates, score encoding, board ID, null semantics,
  authentication, previews, discovery, and heartbeat requirements. Coordinates
  and single/treble/double encoding are established (2026-11-05).
- [x] Sanitize captures and document provenance before adding fixtures to Git.
- [ ] Create contract tests and a reproducible unchanged-client integration run.
  The contract test exists; the unchanged-client run does not.

## Replay corpus and calibration

Keep bulk footage under ignored `recordings/` or in external storage. Each session
needs camera identities/settings, timestamps and synchronization limits, calibration
version, lighting/placement notes, and independently measured impact/event labels.

Sessions recorded on 2026-10-29 with all three cameras (1280x720 MJPG 30 FPS),
stored outside Git with per-frame timestamp logs and a `meta.txt` of devices,
controls, and lighting:

| Session | Content | Labels |
| --- | --- | --- |
| `first-visit` | Light ring off, several visits and takeouts, ~11% dropped frames | None; debug only |
| `empty-calib-ring-on` | 5 s empty board, fixed 5500 K (magenta cast) | Not applicable |
| `visit1-labelled` | Four visits incl. bounce-outs with re-throws, a dart outside the scoring area, and a flight occluding one camera; fixed 5500 K | Thrower's visit labels typed after the session; singles do not record inner/outer |
| `empty-calib-autowb` | 5 s empty board, auto white balance | Not applicable |

First automatic calibration (2026-10-29, `oche-replay calibrate` on frame 100 of
`empty-calib-autowb`, WDF nominal radii, no lens model, hints at the printed 20):

| Camera | Anchors | Fit RMS / max | Trebles vs doubles-only fit, RMS / max |
| --- | --- | --- | --- |
| 1 | 40 | 1.29 / 2.56 mm | 1.90 / 3.27 mm |
| 2 | 40 | 1.42 / 2.99 mm | 2.25 / 3.78 mm |
| 3 | 40 | 1.24 / 2.76 mm | 1.86 / 3.48 mm |

All three overlays place S20 next to the printed 20. Residuals are mostly a
radial bias repeated on every camera: double-band middles map about 0.8 mm
outside their nominal radius and treble-band middles about 1.3 mm inside, with
about 0.7 mm scatter. Either the installed board's ring radii differ from the
WDF nominal values or colour erosion differs between the rings. Measuring the
board will separate the two. These are fit statistics against detected anchors,
not independent physical holdout points or scoring accuracy.

First exploratory dart analysis (2026-10-29, `oche-replay darts` on
`visit1-labelled` with the calibration above). Still periods common to all
cameras separate arrivals; each arrival's change mask is grouped, its principal
axis mapped to a board line, and lines fused (sigma 2 mm, minimum angle 10°,
residual limit 3 sigma):

| Visit | Thrower's labels | Fused result (cameras used) |
| --- | --- | --- |
| 1 | T1, 11, 20 | T1 (3), S11 (2), S20 (3) |
| 2 | 18, 20, T1 | S18 (3), S20 (3), T1 (2) |
| 3 | miss, 8, miss picked up, 5 | MISS 186 mm below centre (2), S8 (3), abstained ill-conditioned then reversed by pickup, S5 (3) |
| 4 | 13, miss picked up, 25, 1 | S13 (3), no change seen, SB (2), S1 (3) |

All 12 fused results agree with the labels; the bounce-out abstained. Where
three cameras were fused, lines agreed within 0.1–1.9 mm. This is not an
accuracy result: the session is small, it was used while developing the method
(grouping of mask pieces was added after inspecting its failures), labels for
singles do not record the ring, and no impact lies near a wire. Earlier
cameras-off-axis failures in the 20/5 area came from fitting only the flight.

Held-out check (2026-10-29, `visit2-heldout`, 180 s, auto white balance). Labels
with inner/outer rings were written before analysis; commit `d996f16` ran
unchanged with the `empty-calib-autowb` calibration. Only visits 1–6 fit in the
recording; visits 7–8 were thrown after it ended.

| Visit | Labels | Fused result |
| --- | --- | --- |
| 1 | T1, T10, 25 | T1, T10, SB (1.1 mm from the bull wire) |
| 2 | 4, 5, T12 | S4, S5, T12 |
| 3 | outer 18, outer 12, D20 | outer S18, outer S12, D20 |
| 4 | T3, outer 19, inner 19 | **inner S3, 3.4 mm inside the treble**, outer S19, inner S19 |
| 5 | outer 13, miss, D13 | outer S13, MISS (181 mm), D13 |
| 6 | inner 15, inner 15, inner 10 | inner S15, inner S15, inner S10 |

17 of 18 recorded darts match including the ring; one T3 was scored as S3, and
nothing abstained. Every fused result used at least two cameras and 16 used
three. The miss lies on the side expected from the known calibration bias
(treble anchors mapping about 1.3 mm inward) and from fitting axes that include
the flight. Eighteen darts from one thrower and board do not establish an
accuracy rate.

Each 180 s three-camera session uses about 1.4 GB; uncompressed debug overlays
add about 2.6 MB per image. Saving overlays filled the 15 GB SD card once, so
keep recordings and debug output on larger external storage.

Board measured from `empty-calib-autowb` (2026-10-30, wire centres, double
outer wire fixed at 170 mm, all three cameras fitted jointly; each camera alone
agrees within about 0.1 mm):

| Wire | WDF nominal | Measured |
| --- | --- | --- |
| Inner bull | 6.35 | 6.83 |
| Outer bull | 15.90 | 16.34 |
| Treble inner | 99.40 | 96.41 |
| Treble outer | 107.40 | 106.15 |
| Double inner | 162.00 | 160.35 |
| Double outer | 170.00 | 170.00 (scale) |

Since 2026-11-05 the nominal board (`BoardDimensions::wdf`) uses 9.7 mm
between wire centres for the treble and double (treble inner 97.70, double
inner 160.30), after these measurements; the column above is the earlier 8.0 mm
nominal. Calibration measures every radius from that start, so a calibrated
board scores as before; the change was not replayed on the recordings.

Wire-fit residuals are 0.2-0.3 mm RMS per camera (about 2000 ring and 540
radial points each), against 1.2 mm for the colour-band fit. With the measured
board and shaft-line fitting, all 12 results in `visit1-labelled` and all 18
recorded darts in `visit2-heldout` match the labels, including the T3 that the
nominal board scored as S3. Both sessions informed development, so these are no
longer held-out results. Three-camera line agreement is 0.14 and 0.23 mm RMS.

Grouped darts (2026-10-30 `visit3-grouped` and `visit4-grouped`, 22 single-dart
arrivals each; a visit3 arrival where three darts landed without the board
settling is excluded). The operator confirmed six results by eye (visit3: S10,
S10, S15; visit4: S10, S13, S10, two of them darts lying flat against an old
dart) and did not dispute the rest, which are detector outputs rather than
independent labels. Replayed with `oche-replay darts` at 10 Hz and a fresh
calibration per session, the detector before the dart line extraction above
gave 18/22 and 19/22 of these results (in visit3 all three confirmed darts and
one more were wrong or abstained; in visit4 it abstained on three, two of them
confirmed); with it, 22/22 in both, all fused from three agreeing cameras.
visit3 was used to develop the method and visit4 to check it, so neither is a
held-out accuracy measurement. Replayed the same way, `visit1-labelled` and
the 18 recorded darts of `visit2-heldout` still match all their labels (12/12,
18/18); the first version of this change abstained on the visit2 D20, which
one camera sees only 1-2 px wide, until the thin-line removal was limited to
the neighbourhood of old darts.

Watched radius (2026-11-02). Movement beside the board could keep the scene from
settling or be taken as the new dart, giving `?` throws, because the detector
compared whole frames. Each camera's frames are now blanked outside a radius
around the bull on the board plane, through its calibration, before anything
else (`Settings::watch_radius_mm`). Flights stand off the board and project onto
the plane well outside it, so the radius was chosen by replaying all four
sessions above at 10 Hz against the unmasked detector, event by event: at 200,
250, 300 and 350 mm some arrivals changed (visit3 got a wrong T19 at 200 and
300 mm; visit2 changed 13 events at 200 mm), while 400, 450 and 500 mm left every
event of all four sessions identical (65 arrivals; visit3 and visit4 22/22 of
their results). The default is 450 mm. These recordings contain no movement
beside the board, so they show the mask costs nothing on them, not how well it
removes such movement; a synthetic test covers that. Anything moving within
450 mm of the bull on the board plane, which includes the board's surround and
part of the wall around it, is still watched.

Empty board read as occupied, and motion beside the board (2026-12-25).
On the installed board (0.1.17, calibrated the day before with the lens), the
board stayed "not empty" on an empty board after every start, so no dart was
ever scored: `oche-replay occupancy` on frames sampled from the board (about
5 per second per camera over 90 s) measured 483-691 mm² on camera 2 against
0-9 mm² on the others. The outlying pixels lay along the double ring's inner
edge on the far side of that camera, where the steep view makes one pixel span
several millimetres: a pixel or two of calibration error there put the ring's
edge outside the 2 mm wire margin, and each such pixel weighs a large area.
Wires are now also skipped within 2.5 of the pixel's own sizes
(`OccupancySettings::wire_margin_px`): 0 mm² in every camera on those empty
frames (2.0 px still left 23-49 mm²), while the visit's first dart still
measured 100, 1414 and 364 mm². Replaying the frames, the detector before the
change waited on "not empty" throughout; after it, it took the empty board, the
three darts and their removal. Separately, motion is now judged only within
190 mm of the bull (`Settings::motion_radius_mm`), the board and 2 cm, while
the dart is still found within the 450 mm watched radius: the surround, the
wall and players' shadows on them no longer keep the scene from settling. That
radius is not replayed on the four recorded sessions (not on this machine);
the 90 s of board frames gave the same three darts with it. It was undone in
0.1.19: playing on 0.1.18, 6 of 42 darts in six minutes came out uncertain
("cameras disagree", 27-111 sigma, and once nearly parallel lines); in three
of them one camera changed 17 000-23 000 px against the others' 2 000-9 000. A
flight projects well outside the board on these views, so with motion judged
within 190 mm the scene can settle while it still swings; that is the likely
cause, not a measured one (no pictures were saved). The default is the watched
radius again; the setting stays for testing.

First dart off the board (2026-12-25). On the installed board, misses were
sometimes never reported. When a visit's first dart lands, the board was empty
and the empty-board check looks only at the scoring cells; a dart in the
surround leaves them uniform, so the change was dismissed as the board merely
looking different (exposure settling). Darts after the first are judged against
a non-empty scene and were reported. A change on an empty board is now a dart
when the cameras' lines meet off the board (beyond the double's outer wire);
lines that do not meet are still dismissed, so an uneven change of light stays
a non-event. A dart that bounces out leaves nothing to see and is still not
reported; Oche can add it by hand.

Surround edge taken for the dart (2026-12-25). A dart in the 4, plainly on the
board, was reported as a miss 250 mm away with all three lines agreeing. Replayed
from its saved pictures (`debug/…-dart1-MISS-to-S4`), cameras 1 and 2 had fitted
their line not to the dart but to the outer edge of the foam surround: the
surround moves when a dart lands, and its edge leaves a long strip one or two
pixels wide that beat the dart in the longest-line search. Off the board (10 mm
past the double's outer wire), thin changes are now always dropped, as they were
already next to old darts; the dart then came out S4 at (95.8, 82.6) mm against
the correction's (97.2, 80.4), and the afternoon's recorded throws were
unchanged.

Arrival time (2026-12-25). From the first motion to `throw_accepted`, seven
darts took 1.2-2.4 s (median about 1.5 s); Oche showed each about 0.1 s later and
the caller queued its call within another 0.1 s. Replayed on a desktop
(i7-8700), analysing an arrival took 140-185 ms, most of it in each camera's
mask filtering over the whole frame, camera after camera; a Raspberry Pi 4 is
several times slower. The cameras are now analysed in parallel: 70-105 ms on the
same desktop, same results. Not yet measured on the Pi. Then, in 0.1.22:
the mask filtering and grouping work only on the window where something changed
(0.3-9 ms per camera instead of about 22), the still frames are averaged
image by image and each camera on its own thread (16 ms before), and the
throw's event is published before anything is written: the accuracy count is
written after the event and no longer synced to the card, and a correction's
pictures are written on their own thread. An arrival then took 52-58 ms on the
desktop (about 100 ms with two darts already in), against 140-185 ms in 0.1.20.

One camera's drift kept the board "not empty" (2026-12-26). On 0.1.22, after
the darts were pulled, the board stayed "clear the board" through a restart.
On the empty board, camera 2 measured 151 mm² against 0 for the others: the dark
line of a radial wire in an outer single, a few pixels from where its
calibration (a day old) put it, as if the board or the camera had moved a
little. The first still scene and a takeout now count the board as occupied
only when most cameras see something, as the empty-board decision after a
takeout already did with pixel counts; those frames then gave the empty board,
and the afternoon's recorded throws were unchanged.

Second look at views that disagree (2026-12-26). A dart in the double 8 came
out uncertain live ("cameras disagree", 13.9 sigma; camera 3 changed 722 px with
a poor shaft fit), yet its saved pictures replay to D8 at (-150.2, -73.8) mm
against the correction's (-150.7, -72.7). The saved "after" pictures are taken
when the dart is reported, a little later than the frames it was judged on, and
in camera 3 the tip is behind the dart's own flight. A dart a camera sees small
can move too few pixels to count as motion, so the scene settles while it still
swings there. When the views disagree, the detector now restores the previous
scene and judges the dart once more after the still time on fresh frames; only
then is it reported uncertain. That adds the still time (0.3 s at very_high) to
uncertain darts only. In 0.1.25, a review found two ways it could go wrong:
anything moving before the second look (the next dart, a hand at the takeout)
dropped the first look, so the next settle could merge two darts or turn a dart
into a takeout. The first look is now kept and reported as it was as soon as
anything moves before the second; and the 0.1.23 majority rule had also been
deciding whether a visit's first dart was "nothing landed", so a dart plain in
one camera only could be dropped: that decision is back to any camera.

Scoring delay (2026-11-06). OcheCore 0.1.6 on the installed board, speed
`very_high` (30 Hz), waited 1.0 s of stillness at every speed. Polling the
snapshot's `motion` flag every 50 ms and following `/api/v1/events` from the LAN,
11 darts took 1.56-2.65 s (median 1.69 s) from the first motion to
`throw_accepted`. The snapshot reports the scene still only together with the
event, so the remaining ~0.7 s of settling and processing cannot be split from
this. The waits now depend on the speed (1.0, 0.8, 0.5, 0.4, 0.3 s from
`very_low` to `very_high`; `default` was 1.0 s); not yet replayed on the
recordings or measured again on the board.

Occupancy from cell uniformity (2026-11-09). On a board, OcheCore took the
first still scene after the cameras opened as the empty board while they
were still adjusting, then counted the difference as a dart that could never
be taken out. Through each camera's calibration every pixel belongs to a
scoring cell (bulls; per segment the treble, the double, and each single area
split in three radially; 2 mm along every wire left out); on an empty board a
cell is nearly uniform, so pixels whose luma departs from their cell's median
by more than 40 measure what lies on it, as board area after removing
1-pixel specks (`oche_vision::occupancy`). The still periods of the four dart
sessions were found by plain frame differencing (99 periods) and labelled
empty or not by eye from per-camera crops (30 empty, 69 with darts). These
labels were made during this analysis, not by the thrower, and visit3 and
visit4 have no thrower labels to check them against. `oche-replay occupancy`
sampled every 0.25 s; samples within a labelled period (0.3 s margins):

| Scenes | Samples | Outlying area, best camera |
| --- | --- | --- |
| Empty, calibrated (four sessions and `empty-calib-ring-on`) | 315 | 0 mm² in every camera |
| Empty, `empty-calib-autowb` with the visit1 calibration (made 9 minutes earlier) | 20 | at most 37 mm² |
| Darts present | 869 | at least 155 mm² |

The limit is 50 mm² in any camera. In 7 of 213 occupied frames checked by the
first prototype only one camera exceeded 300 mm², so any camera decides.
Synthetic changes to empty frames measured in a prototype (gain 0.5-1.8, colour
casts, a 0.6-1.2 brightness gradient, noise) left every cell uniform;
calibrations shifted by up to 2 mm or turned by 1° added at most 11 mm²,
3 mm up to 362 mm². These recordings used manual exposure and show no settling
after the cameras open, so the startup failure itself is not in them. With the
check, `oche-replay darts` gave the same events, impacts, and takeout results
as before on all four sessions (visit1 has an uncalibrated camera and keeps the
old rules); `--no-occupancy` reproduces the previous output byte for byte.
One board, one set of green-flighted darts, and the light ring are all these
recordings contain, and the method was developed on them.

Board visibility (2026-11-09). With the room light off, OcheCore 0.1.9 on the
installed board reported ready while its cameras saw nothing: auto exposure on
all three, their snapshots had luma 0-1 over the whole board, and a black frame
is as uniform in every cell as an empty board. The spread of a camera's cell
medians (90th minus 10th percentile, light against dark segments) was 0-1 on
those three snapshots and 179-186 on a lit frame of each camera in
`visit2-heldout`. A camera now sees the board at 50 or more; dim light between
the two is not measured, so the limit is a starting value.

- [ ] Record the board's cameras at a few light levels (light ring only, room
  light only, dimmed) to place the visibility limit.
- [ ] Record the cameras opening on an empty board with the daemon's defaults
  (auto exposure) to measure how long they take to settle and confirm the
  occupancy check on it.
- [ ] Record movement beside the board (people passing, a hand on the wall) to
  measure the watched radius on real disturbances.
- [ ] Confirm the measured radii with a ruler (treble inner wire diameter
  about 192.8 mm on this board).
- [ ] Record more held-out labelled sessions, including grouped darts and
  partial takeout.
- [ ] Record empty board, single throws, three-dart visits, grouped darts,
  wire-adjacent impacts, hands, early/partial/full takeout, and lighting changes.
- [ ] Include bounced/falling darts, vibrating shafts, and occlusion where possible.
- [ ] Define a physical labeling method and label uncertainty, particularly at wires.
- [ ] Collect lens/board calibration references and independent holdout points.
- [ ] Keep held-out sessions separate from tuning data.

## Decisions and gates

Resolve these from the collected evidence and operator priorities:

- [ ] Exact compatibility profile and clients required for the first release.
- [x] One-camera acceptance/abstention policy: scoring needs at least two
  calibrated cameras, and setup asks for two to four (2026-11-02).
- [x] Initial calibration workflow: the wire grid is fitted automatically; the 20
  comes from one dart at D20 or from turning colours on screen (browser UI).
- [ ] Numerical calibration, accuracy, coverage, CPU/RAM, and latency budgets per
  camera count, with a defined measurement method.

M0 exits when the hardware report, baseline measurements, compatibility matrix,
dependency decision, and replay corpus are reproducible. M1's native foundation
is implemented independently; its compatibility exit still requires an unchanged
target client to receive a synthetic visit, observe takeout, and reconnect correctly.

Camera noise and exposure (2026-12-27). On the installed board, with the room
dim and the light ring on, the cameras' own aperture-priority exposure gave a
middle-of-picture brightness of 110 with a temporal noise of 2.4 grey levels
(standard deviation over four snapshots). Manual settings on all three cameras:

| Exposure | Gain 0 | Gain 32 | Gain 64 |
|---|---|---|---|
| 10 ms | 34 / 1.0 | 59 / 1.7 | 83 / 2.3 |
| 20 ms | 55 / 1.4 | 90 / 2.0 | 125 / 2.4 |
| 30 ms | 67 / 1.3 | 108 / 1.8 | 146 / 2.2 |

(brightness / noise, mean of the three cameras). Brightness grows with gain by
about (1 + gain / 51); noise grows with it, so the longest exposure needs the
least gain: 30 ms and gain 32 reach the camera's brightness with a quarter less
noise, a third more signal per grey level of noise. OcheCore now fixes such a
setting itself when a camera starts (`oche-capture::tune`), which also stops the
picture changing when someone walks by. The Autodarts client exposes exposure,
gain, brightness and contrast as settings but shows no automatic search.

Correction and follow-up (2026-12-27). The cameras are HBV OV2710 (USB
0bdc:2710), whose exposure unit is 50 µs, not the 100 µs of UVC (found by
IteraThor's SUIT; confirmed here: 650 still streams 30 FPS). The exposures in
the table above are therefore 5, 10 and 15 ms. At gain 0 the white sisal clips
in the sensor at an output of 127 from 12.5 ms on (p97 of the middle: 92 at 5 ms,
111 at 7.5 ms, 125 at 10 ms, 127 beyond). At 30 ms without gain the middle reads
85 with noise 1.1; with gain 16, 110 with noise 1.3, against 110 and 2.4 for the
cameras' own setting, which also clips the whites (p97 250). Frame-mean
variation at 1 ms and gain 128 was 0.003 (SUIT treats 0.03 as flicker), so this
room's light does not flicker; OcheCore still keeps whole 10 ms cycles. Camera
sharpness 40, 20 and 0 (at 15 ms, gain 32) gave noise 1.9, 1.5 and 1.05, but at
0 the wires and dart tips blur visibly; sharpness is lowered one step only past
half the gain range (AutoGlow 2's rule).

SUIT calibrates these cameras differently: the longest exposure that keeps the
white sisal at 92 % of the sensor ceiling, then digital gain to white 232,
which matches the cameras and keeps the whites unclipped. In this room that
means about 8.5 ms and twice the gain, for the same noise as the cameras' own
setting in the dark segments, where darts are hardest to see; OcheCore keeps
the longer exposure. SUIT also raises the cameras' MJPEG quality through a
vendor extension unit (writes to camera RAM at firmware-specific addresses);
not adopted.

