# `frameline` Implementation Plan

> **For Claude:** REQUIRED SUB-SKILL: Use superpowers:executing-plans, superpowers:subagent-driven-development, or superpowers:agent-teams-development to implement this plan. Ask the user which approach they prefer.

**Goal:** Build a ground-up, ultra-low-latency, broadcast-quality Linux GoPro HERO13 Black virtual webcam engine (`framelined`, `frameline` CLI, and optional zero-copy `obs-frameline.so` OBS 33 plugin) for non-systemd Linux (OpenRC + KDE Wayland + PipeWire 1.6 + AMD Navi 23 VA-API/Vulkan).

**Architecture:** Four dedicated non-Tokio OS threads (`Control`, `Ingest`, `Media/GPU`, `Output`) connected by bounded SPSC rings and a 1-slot generation-tagged latest-wins mailbox. In-process custom MPEG-TS/PES/NAL parser feeds low-delay `libavcodec` VA-API decode on the PCI-matched discrete GPU into a single fused Vulkan compute pass (`PTZ crop/rotate → VUI-aware BT.709 legalization → neighbor deband+dither → FidelityFX CAS`), publishing zero-copy linear DMA-BUF frames to `obs-frameline.so` and color-accurate MemFd NV12 frames to a permanent PipeWire `Video/Source` (`Camera`) node plus an optional `v4l2loopback` BT.709 mirror.

**Tech Stack:** Rust (2024 edition), C11 FFI shims (`libavcodec`, `libavutil`, `libswscale`, `libva`, `libva-drm`, `libpipewire-0.3`, `libgbm`, `libobs`), GLSL → SPIR-V (`glslc`, Vulkan 1.4), Linux V4L2/netlink/udev ioctls.

---

### Task 1: Cargo Workspace Scaffold & `frameline-frame` Core Contract

**Files:**
- Create: `Cargo.toml`
- Create: `crates/frameline-frame/Cargo.toml`
- Create: `crates/frameline-frame/src/lib.rs`
- Create: `crates/frameline-frame/src/color.rs`
- Create: `crates/frameline-frame/src/mailbox.rs`
- Create: `crates/frameline-frame/src/ipc.rs`
- Test: `crates/frameline-frame/tests/contract.rs`

**Step 1: Write Cargo workspace manifest and `frameline-frame` contract tests**

Create root `Cargo.toml` listing workspace members (`crates/frameline-frame`, `crates/frameline-ts`, `crates/frameline-proto`, `crates/frameline-media`, `crates/frameline-pipewire`, `crates/frameline-v4l2`, `crates/framelined`, `crates/frameline`, starting with `frameline-frame` and adding each crate as its task lands).

Write failing tests in `crates/frameline-frame/tests/contract.rs` verifying:
- `Mailbox<T>` is capacity-1 latest-wins: publishing sequence 1 then 2 before take returns sequence 2 and drops/releases sequence 1 without blocking.
- Stale generation rejection: incrementing `generation` causes `Mailbox::publish` with an older generation to reject and release the frame immediately.
- `Colorimetry::from_vui(full_range, primaries, transfer, matrix)` maps GoPro's unspecified-matrix full-range (`yuvj420p`) cleanly to `InputColor::JpegBt601Full` and preserves explicit `BT.709` tags.
- `GradeParams::validate()` clamps digital zoom to `[1.0, 1.4]`, CAS strength to `[0.0, 1.0]`, and rejects invalid rotation angles.
- IPC JSON round-trip for `ControlRequest` (`Status`, `SetGrade`, `SetPrivacy`, `SetLens`, `Shutdown`) and `ControlResponse`.

**Step 2: Run test to verify it fails**

Run: `cargo test -p frameline-frame`
Expected: FAIL (modules not implemented yet).

**Step 3: Implement `frameline-frame` types**

Implement `VideoInfo`, `PixelFormat` (`Nv12`, `Yuy2`, `Bgrx`), `Colorimetry`, `DmaBufPlane`, `FrameMeta { generation, seq, pts_90k, rx_ns, ready_ns, color }`, `SlateKind` (`Disconnected`, `Waking`, `Privacy`, `Thermal`, `Fault`), `GradeParams`, lock-free/atomic `Mailbox<T>`, and `ipc` message structs.

**Step 4: Run test to verify it passes**

Run: `cargo test -p frameline-frame`
Expected: PASS (all contract unit tests green).

**Step 5: Commit**

```bash
git add Cargo.toml crates/frameline-frame
git commit -m "feat(frame): scaffold workspace and core frame, colorimetry, mailbox, and IPC contracts"
```

---

### Task 2: `frameline-ts` Pure-Rust MPEG-TS / PES / Annex-B NAL & SPS VUI Parser

**Files:**
- Create: `crates/frameline-ts/Cargo.toml`
- Create: `crates/frameline-ts/src/lib.rs`
- Create: `crates/frameline-ts/src/ts.rs`
- Create: `crates/frameline-ts/src/h264.rs`
- Create: `crates/frameline-ts/src/sps.rs`
- Test: `crates/frameline-ts/tests/demux_and_sps.rs`

**Step 1: Write failing tests with synthetic MPEG-TS + H.264 Annex-B fixtures**

Write tests in `crates/frameline-ts/tests/demux_and_sps.rs` covering:
- Syncing on `0x47`, parsing PAT (PID `0x0000`) → PMT → discovering H.264 video PID (`stream_type == 0x1B`), discarding audio/private PIDs cleanly.
- Reassembling multi-packet PES on `payload_unit_start_indicator` (PUSI) with 33-bit PTS extraction and wrap-around handling.
- Detecting continuity-counter gaps (mod 16) and flagging the affected `AccessUnit` as `corrupt = true` so the decoder drops until next clean IDR.
- Scanning Annex-B start codes (`00 00 01` / `00 00 00 01`), caching latest SPS (NAL type 7) and PPS (NAL type 8), flagging IDR (NAL type 5), and detecting B-slices (slice_type 1 or 6).
- Exp-Golomb SPS + VUI parser extracting `width`, `height`, `chroma_format_idc`, `bit_depth`, `max_num_ref_frames`, `video_full_range_flag`, `colour_primaries`, `transfer_characteristics`, `matrix_coefficients`, and `max_num_reorder_frames`.
- Enforcing 512 KiB `AccessUnit` size ceiling without panicking or growing unbounded.

**Step 2: Run test to verify it fails**

Run: `cargo test -p frameline-ts`
Expected: FAIL.

**Step 3: Implement `frameline-ts`**

Implement zero-allocation packet feeding (`TsDemuxer::push_datagram(&mut self, bytes: &[u8], rx_ns: u64)`), PAT/PMT/PES state machine, Annex-B splitter, SPS/PPS cache, and Exp-Golomb VUI bitreader in ~300–450 LOC pure Rust with zero external C dependencies.

**Step 4: Run test to verify it passes**

Run: `cargo test -p frameline-ts`
Expected: PASS.

**Step 5: Commit**

```bash
git add Cargo.toml crates/frameline-ts
git commit -m "feat(ts): add pure-Rust MPEG-TS/PES demuxer, Annex-B AU assembler, and SPS VUI parser"
```

---

### Task 3: `frameline-proto` OpenGoPro HTTP 2.0 Client, USB/NCM Discovery & Live `frameline probe`

**Files:**
- Create: `crates/frameline-proto/Cargo.toml`
- Create: `crates/frameline-proto/src/lib.rs`
- Create: `crates/frameline-proto/src/usb.rs`
- Create: `crates/frameline-proto/src/http.rs`
- Create: `crates/frameline-proto/src/state.rs`
- Create: `crates/frameline/Cargo.toml`
- Create: `crates/frameline/src/main.rs`
- Create: `crates/frameline/src/probe.rs`
- Test: `crates/frameline-proto/tests/proto.rs`

**Step 1: Write failing unit tests for OpenGoPro wire contracts**

Write tests in `crates/frameline-proto/tests/proto.rs` (using a local loopback `TcpListener` mock GoPro HTTP server):
- Ordered query parameters: `/gopro/webcam/start?res=12&fov=4&port=8554&protocol=TS` preserves exact parameter order required by OpenGoPro spec.
- `start_webcam` sequence: sends `wired_usb?p=0`, reads `/gopro/webcam/status`, applies single start-stop reset if status is `IDLE` (1), sends `/gopro/webcam/start`, retries up to 3× on HTTP 500 + `{"error":4}` (`ErrCannotCapture`), and polls status until streaming.
- Parses `/gopro/camera/state` JSON for battery percentage, charging/USB power status, overheating warning (`status 6`), system busy (`status 8`), and encoding (`status 10`).
- Derives GoPro IP `172.2X.1YZ.51` from host CDC-NCM `/24` IPv4 interface address and binds HTTP client socket explicitly to the host NCM IPv4 address.

**Step 2: Run test to verify it fails**

Run: `cargo test -p frameline-proto`
Expected: FAIL.

**Step 3: Implement `frameline-proto` and `frameline probe` CLI**

- Implement sysfs/udev GoPro VID `0x2672` CDC-NCM interface enumeration, host IPv4 lookup, autosuspend check, and source-IP-bound blocking HTTP client.
- Implement `frameline probe` subcommand:
  1. Discovers plugged-in HERO13 Black, reads `/gopro/camera/info`, `/gopro/webcam/version`, `/gopro/camera/state`.
  2. Pre-binds UDP `:8554` (`SO_RCVBUF = 4 MiB`), starts `res=12&fov=4&port=8554&protocol=TS`, captures 3 s via `frameline-ts`, optionally saves fixture `.ts` (`--save-ts`), and logs structured JSON: **time-to-first-packet, time-to-first-IDR, exact SPS/VUI fields, B-frames, GOP interval, measured Mbps, continuity gaps, inter-AU jitter**.
  3. Runs `/stop` → `/start` warm-restart measurement.
  4. Optionally probes `/preview` (`--probe-preview`), `protocol=RTSP` (`--probe-rtsp`), and Anti-Flicker / HyperSmooth readback.

**Step 4: Run unit tests and live hardware probe**

Run: `cargo test -p frameline-proto && cargo build -p frameline`
Run (once HERO13 is powered on over USB data cable): `cargo run -p frameline -- probe --save-ts hero13-sample.ts`
Expected: Unit tests PASS; live probe prints empirical HERO13 JSON report and saves a real `.ts` fixture for Task 4.

**Step 5: Commit**

```bash
git add Cargo.toml crates/frameline-proto crates/frameline
git commit -m "feat(proto,cli): add OpenGoPro HTTP 2.0 client, USB CDC-NCM discovery, and frameline probe"
```

---

### Task 4: `frameline-media` GPU Selector, `libavcodec` VA-API Decode & Fused Vulkan Compute Grade

**Files:**
- Create: `shaders/grade.comp`
- Create: `crates/frameline-media/Cargo.toml`
- Create: `crates/frameline-media/build.rs`
- Create: `crates/frameline-media/ffi/decode_va.c`
- Create: `crates/frameline-media/ffi/decode_va.h`
- Create: `crates/frameline-media/src/lib.rs`
- Create: `crates/frameline-media/src/gpu.rs`
- Create: `crates/frameline-media/src/decode.rs`
- Create: `crates/frameline-media/src/vulkan_grade.rs`
- Create: `crates/frameline-media/src/dmabuf_ipc.rs`
- Test: `crates/frameline-media/tests/pipeline.rs`

**Step 1: Write failing tests for GPU matching, color legalization, and decode-to-grade pipeline**

Write tests in `crates/frameline-media/tests/pipeline.rs`:
- PCI render-node selector identifies discrete Navi 23 (`/dev/dri/renderD128`) vs Cezanne iGPU (`/dev/dri/renderD129`) deterministically by PCI class/vendor/device rather than hardcoded index.
- Synthetic full-range `yuvj420p` black/white ramp and SMPTE bar frame run through `grade.comp` verifies limited-range BT.709 Y lands cleanly in `[16, 235]` (no shadow crush, no double conversion) and BGRx lands cleanly in `[0, 255]`.
- Decoding a real or synthetic Annex-B H.264 stream with `thread_count=1`, `AV_CODEC_FLAG_LOW_DELAY`, `AV_CODEC_FLAG2_FAST` produces output frames with decode+grade p95 < 10 ms and zero VA surface leaks across 120 frames.

**Step 2: Run test to verify it fails**

Run: `cargo test -p frameline-media`
Expected: FAIL.

**Step 3: Implement `frameline-media` and `shaders/grade.comp`**

- `build.rs`: compiles `shaders/grade.comp` → SPIR-V via `glslc` (checked at build time) and compiles `ffi/decode_va.c` with `pkg-config` flags for `libavcodec`, `libavutil`, `libswscale`, `libva`, `libva-drm`, `gbm`.
- `ffi/decode_va.c`: initializes `AVCodecContext` (H.264 VA-API hwaccel on chosen DRM render FD, `thread_count=1`, `AV_CODEC_FLAG_LOW_DELAY`, `AV_CODEC_FLAG2_FAST`), exports decoded `AVDRMFrameDescriptor` (`DRM_PRIME_2`), and provides CPU fallback decoder + `libswscale` reference path.
- `shaders/grade.comp`: single fused Vulkan compute shader:
  1. Digital PTZ crop (`zoom <= 1.4`) + rotate/mirror UV transform.
  2. VUI-aware YUV→linear/display RGB BT.709 colorimetry legalization (handles JPEG BT.601 full-range `yuvj420p` cleanly).
  3. 1-pass neighbor threshold deband + ordered dither **before** sharpening.
  4. MIT AMD FidelityFX CAS sharpening (`cas_strength` uniform, default `0.45`).
  5. Writes linear `BGRx` DMA-BUF (for `obs-frameline.so`) and limited-BT.709 `NV12` staging buffer (for PipeWire MemFd / V4L2).
- `dmabuf_ipc.rs`: Unix domain socket (`$XDG_RUNTIME_DIR/frameline-dmabuf.sock`) sending linear `BGRx` DMA-BUF plane FDs + `{width, height, stride, modifier, seq, generation}` via `SCM_RIGHTS` with nonblocking drop-if-busy semantics.

**Step 4: Run tests to verify pass and measure GPU timings**

Run: `cargo test -p frameline-media -- --nocapture`
Expected: PASS; color ramp assertions pass and per-frame decode+grade latency prints < 10 ms.

**Step 5: Commit**

```bash
git add Cargo.toml shaders/grade.comp crates/frameline-media
git commit -m "feat(media): add PCI GPU matcher, low-delay VA-API decode, fused Vulkan deband+CAS grade, and DMA-BUF IPC"
```

---

### Task 5: `frameline-pipewire` Permanent MemFd Camera Node & Slate Engine

**Files:**
- Create: `crates/frameline-pipewire/Cargo.toml`
- Create: `crates/frameline-pipewire/build.rs`
- Create: `crates/frameline-pipewire/ffi/pw_shim.c`
- Create: `crates/frameline-pipewire/ffi/pw_shim.h`
- Create: `crates/frameline-pipewire/src/lib.rs`
- Create: `crates/frameline-pipewire/src/slate.rs`
- Test: `crates/frameline-pipewire/tests/pipewire_node.rs`

**Step 1: Write failing tests for slate rendering and PipeWire node lifecycle**

Write tests in `crates/frameline-pipewire/tests/pipewire_node.rs`:
- Preallocated `1920×1080` NV12 slates (`Disconnected`, `Waking`, `Privacy`, `Thermal`, `Fault`) have exact size `1920 * 1080 * 3 / 2`, limited-range BT.709 luminance bounds, and distinct visual banners.
- Integration test (runnable on live PipeWire session): creates a temporary PipeWire node (`media.class=Video/Source`, `media.role=Camera`, MemFd NV12 with explicit `SPA_VIDEO_COLOR_MATRIX_BT709`, `SPA_VIDEO_COLOR_RANGE_LIMITED`, `SPA_VIDEO_TRANSFER_BT709`, `SPA_VIDEO_COLOR_PRIMARIES_BT709`), verifies WirePlumber registers it, emits slate frames, and shuts down cleanly without leaks.

**Step 2: Run test to verify it fails**

Run: `cargo test -p frameline-pipewire`
Expected: FAIL.

**Step 3: Implement `frameline-pipewire`**

- `ffi/pw_shim.c`: wraps `pw_thread_loop`, `pw_context`, `pw_core`, `pw_registry` (tracking real `pw_link` objects whose `link.output.node == our_node_id` for accurate consumer counts!), and `pw_stream` (`PW_DIRECTION_OUTPUT`, `SPA_DATA_MemFd` only — avoiding browser DMA-BUF modifier failures — fixed `1920×1080` NV12 format with explicit BT.709 SPA video info, `pw_stream_trigger_process()` on fresh frame arrival).
- `slate.rs`: pure-Rust bitmap font + dark slate renderer writing crisp status banners directly into preallocated NV12 buffers.
- 400 ms debounce wrapper around link-count transitions (`0 → >0` and `>0 → 0`).

**Step 4: Run tests to verify pass**

Run: `cargo test -p frameline-pipewire -- --nocapture`
Expected: PASS.

**Step 5: Commit**

```bash
git add Cargo.toml crates/frameline-pipewire
git commit -m "feat(pipewire): add permanent MemFd BT.709 PipeWire camera node, link-count tracker, and slates"
```

---

### Task 6: `frameline-v4l2` Optional `v4l2loopback` BT.709 Mirror & `POLLPRI` Watcher

**Files:**
- Create: `crates/frameline-v4l2/Cargo.toml`
- Create: `crates/frameline-v4l2/src/lib.rs`
- Test: `crates/frameline-v4l2/tests/v4l2_format.rs`

**Step 1: Write failing unit tests for V4L2 struct layouts & graceful missing-device behavior**

Write tests in `crates/frameline-v4l2/tests/v4l2_format.rs`:
- Verify `sizeof(v4l2_format) == 208`, `sizeof(v4l2_event) == 136`, `VIDIOC_S_FMT`, `VIDIOC_SUBSCRIBE_EVENT`, `VIDIOC_DQEVENT`, and `V4L2_EVENT_PRI_CLIENT_USAGE` (`0x08000000 + 0x08E00000 + 1`) match Linux x86_64 kernel headers.
- Verify `V4l2Mirror::open_by_label("GoPro HERO13 Black")` returns `Ok(None)` cleanly when `/dev/video*` or `v4l2loopback` is absent.

**Step 2: Run test to verify it fails**

Run: `cargo test -p frameline-v4l2`
Expected: FAIL.

**Step 3: Implement `frameline-v4l2`**

- Discover loopback device by sysfs `/sys/class/video4linux/*/name` or explicit `/dev/videoN`.
- Issue `VIDIOC_S_FMT` with `V4L2_PIX_FMT_NV12` (or `YU12`/`YUYV` fallback), explicitly populating `colorspace = V4L2_COLORSPACE_REC709`, `ycbcr_enc = V4L2_YCBCR_ENC_709`, `quantization = V4L2_QUANTIZATION_LIM_RANGE`, `xfer_func = V4L2_XFER_FUNC_709`, and `priv = V4L2_PIX_FMT_PRIV_MAGIC`.
- Subscribe to `V4L2_EVENT_PRI_CLIENT_USAGE` with `V4L2_EVENT_SUB_FL_SEND_INITIAL` and report consumer active state via `POLLPRI` + `VIDIOC_DQEVENT`.

**Step 4: Run tests to verify pass**

Run: `cargo test -p frameline-v4l2`
Expected: PASS.

**Step 5: Commit**

```bash
git add Cargo.toml crates/frameline-v4l2
git commit -m "feat(v4l2): add optional BT.709 v4l2loopback mirror and POLLPRI usage watcher"
```

---

### Task 7: `obs/obs-frameline.c` Native Zero-Copy Synchronous OBS 33 Plugin

**Files:**
- Create: `obs/obs-frameline.c`
- Create: `obs/Makefile`

**Step 1: Verify OBS 33 graphics header signature for `gs_texture_create_from_dmabuf`**

Inspect `/usr/include/obs/graphics/graphics.h` for exact `gs_texture_create_from_dmabuf` parameters and register `obs_source_info` with `.id = "frameline-source"`, `.type = OBS_SOURCE_TYPE_INPUT`, `.output_flags = OBS_SOURCE_VIDEO | OBS_SOURCE_CUSTOM_DRAW`.

**Step 2: Implement `obs/obs-frameline.c` and `obs/Makefile`**

- Background reader thread connects to `$XDG_RUNTIME_DIR/frameline-dmabuf.sock` (auto-reconnecting on daemon restart), receives `SCM_RIGHTS` linear `BGRx` DMA-BUF FD + metadata (`width`, `height`, `stride`, `modifier`, `seq`).
- In `video_render()`, when `seq` advances, imports the new DMA-BUF FD via `gs_texture_create_from_dmabuf`, swaps the active `gs_texture_t*`, closes the superseded FD/texture, and draws with `obs_source_draw()`.
- Exposes OBS source properties (socket path override, optional zoom/CAS quick-link note) and installs cleanly into `~/.config/obs-studio/plugins/obs-frameline/bin/64bit/obs-frameline.so` via `make install-user`.

**Step 3: Compile and verify shared library symbols**

Run: `make -C obs && ldd obs/obs-frameline.so && nm -D obs/obs-frameline.so | grep obs_module_load`
Expected: Builds cleanly with `-Wall -Wextra -Werror` and exports `obs_module_load`.

**Step 4: Commit**

```bash
git add obs/obs-frameline.c obs/Makefile
git commit -m "feat(obs): add synchronous zero-copy DMA-BUF OBS Studio 33 plugin"
```

---

### Task 8: `framelined` 4-Thread Daemon, Full `frameline` CLI, Packaging & End-to-End Verification

**Files:**
- Create: `crates/framelined/Cargo.toml`
- Create: `crates/framelined/src/main.rs`
- Create: `crates/framelined/src/fsm.rs`
- Create: `crates/framelined/src/control.rs`
- Create: `crates/framelined/src/ingest.rs`
- Create: `crates/framelined/src/media.rs`
- Create: `crates/framelined/src/output.rs`
- Modify: `crates/frameline/src/main.rs`
- Create: `packaging/99-frameline.rules`
- Create: `packaging/frameline.desktop`
- Create: `packaging/frameline-openrc-user`
- Create: `README.md`
- Test: `crates/framelined/tests/fsm.rs`

**Step 1: Write failing FSM & integration tests**

Write tests in `crates/framelined/tests/fsm.rs` verifying:
- Orthogonal Camera FSM + Output FSM transitions (`Absent → NetUp → Ready → Starting → WaitIdr → Live → Stopping → Ready`).
- Privacy toggle increments `generation`, switches output immediately to `Privacy` slate, and commands camera `/stop`.
- Thermal warning transitions to `Cooling` + `Thermal` slate and refuses new starts until cooled.
- Consumer count `0 → 1` starts camera after 400 ms debounce; `1 → 0` stops camera after 15 s grace timer.

**Step 2: Run test to verify it fails**

Run: `cargo test -p framelined`
Expected: FAIL.

**Step 3: Wire `framelined`, full `frameline` CLI, and Artix/KDE packaging**

- Implement the 4 dedicated OS threads (`T0 Control`, `T1 Ingest`, `T2 Media/GPU`, `T3 Output`), Unix-socket control server (`$XDG_RUNTIME_DIR/frameline.sock`), and CLI subcommands:
  - `frameline probe` (live HERO13 telemetry & stream benchmark)
  - `frameline status` / `frameline watch` (live state, fps, bitrate, latency, battery, temperature, active consumers)
  - `frameline set --zoom 1.15 --cas 0.45 --deband 0.5 --rotate 0 --mirror false --fov linear --antiflicker 60hz`
  - `frameline privacy on|off|toggle`
  - `frameline doctor` (checks GPU/VA-API/Vulkan, PipeWire/WirePlumber/portal, OBS plugin, optional `v4l2loopback`, GoPro USB/NCM/autosuspend/firewall)
- Add `packaging/99-frameline.rules` (disable USB autosuspend for VID `2672`), `packaging/frameline.desktop` (KDE XDG autostart), `packaging/frameline-openrc-user` (OpenRC 0.64 user service), and concise `README.md`.

**Step 4: Run full workspace test suite, synthetic smoke test, and live HERO13 + OBS verification**

Run: `cargo test --workspace && make -C obs`
Run: `cargo run -p frameline -- doctor`
Run (with live HERO13 Black): `framelined` + verify camera appears in **OBS Studio** (`frameline` zero-copy plugin AND `OBS PipeWire Camera`) + Firefox/Chromium, verify color ramp & glass-to-glass latency, and verify unplug/replug + privacy toggle recovery.

**Step 5: Commit**

```bash
git add Cargo.toml crates/framelined crates/frameline packaging README.md
git commit -m "feat(daemon,cli): complete framelined 4-thread engine, control CLI, and OpenRC/KDE packaging"
```
