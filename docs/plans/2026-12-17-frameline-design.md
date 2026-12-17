# `frameline` — Ground-Up Linux GoPro HERO13 Black Virtual Webcam Engine Design

## 1. Goals & Hardware Envelope

`frameline` turns a USB-connected **GoPro HERO13 Black** into a broadcast-grade, low-latency Linux webcam engineered specifically for **OBS Studio 33+**, modern Wayland browsers (Firefox/Chromium via PipeWire Camera portal), and legacy V4L2 apps (Discord/Zoom via optional `v4l2loopback`), running unprivileged in a non-systemd (Artix/OpenRC + KDE Wayland) user session.

### Verified Camera Envelope (HERO13 Black USB Webcam)
- **Transport:** USB CDC-NCM (`172.2X.1YZ.51:8080`, USB VID `0x2672`), Open GoPro HTTP API 2.0 (`/gopro/webcam/start?res=12&fov=4&port=8554&protocol=TS|RTSP`, `/stop`, `/exit`, `/preview`, `/status`, `/version`, `/gopro/camera/control/wired_usb?p=0`, `/gopro/camera/keep_alive`, `/gopro/camera/state`, `/gopro/camera/setting`).
- **Stream ceiling:** Up to **1080p @ 30 fps**, H.264 (~6 Mbps typical), video-only. (Higher framerate/resolution clean feed physically requires HDMI capture hardware.)
- **Empirical probe targets (Slice 1 — `frameline probe`):** Exact SPS/VUI colorimetry (`video_full_range_flag`, matrix, primaries, transfer), B-frame presence, GOP/IDR interval, measured bitrate, RTSP vs UDP-TS startup/jitter, `/preview` vs `/stop` wake latency and geometry, Anti-Flicker (`setting=134`), HyperSmooth (`setting=135`), and GoPro Labs `EVBS` / `WAKE=2` behavior.

### Verified Host Platform Realities
- **OBS Studio 33.0.3 `OBS PipeWire Camera` (`pipewire-camera-source`)** registers `OBS_SOURCE_ASYNC_VIDEO`, which explicitly disables `SPA_DATA_DmaBuf` in `linux-pipewire/pipewire.c` and negotiates SHM (`MemPtr`/`MemFd`).
- Therefore, **true zero-copy GPU import into OBS** is delivered via a tiny optional synchronous OBS plugin (`obs/obs-frameline.c` using `OBS_SOURCE_VIDEO | OBS_SOURCE_CUSTOM_DRAW` and `gs_texture_create_from_dmabuf` over a Unix socket with `SCM_RIGHTS`), while the **universal PipeWire Camera node** advertises **MemFd NV12** (with explicit BT.709 colorimetry and zero DMA-BUF modifier pitfalls) so stock OBS, Firefox, and Chromium all work simultaneously out of the box.
- **Dual-GPU selection:** Systems with both a discrete GPU (e.g., AMD Radeon RX 6600M Navi 23 on `/dev/dri/renderD128`) and an iGPU (e.g., Cezanne Vega on `/dev/dri/renderD129`) must select the DRM render node deterministically by PCI device ID / compositor match rather than hardcoding `renderD128`.

---

## 2. System Architecture & Threading Model

Single unprivileged daemon (`framelined`) + CLI (`frameline`) + tiny optional OBS plugin (`obs-frameline.so`). No Tokio runtime on the hot path; four dedicated OS threads own their resources exclusively with bounded lock-free handoffs:

| Thread | Ownership | Blocks On | Output |
| :--- | :--- | :--- | :--- |
| **T0 Control** | Single owner of camera + output state machines, `libudev`/netlink (`2672`), serialized OpenGoPro HTTP client (3 s keep-alive, telemetry), Unix-socket IPC (`$XDG_RUNTIME_DIR/frameline.sock`) | `poll()` on udev, IPC, timerfd | Control commands to T1–T3 |
| **T1 Ingest (RX)** | Pre-bound UDP `:8554` socket (`SO_RCVBUF` 4 MiB, `recvmmsg` ×32, `SO_TIMESTAMPNS`), custom MPEG-TS / PES / Annex-B NAL + SPS VUI parser, optional raw AU tap | `recvmmsg()` | Bounded SPSC ring (8 slots) of `AccessUnit` (capped at 512 KiB) |
| **T2 Media / GPU** | PCI-matched DRM render node, `libavcodec` H.264 VA-API decode (`thread_count=1`, `AV_CODEC_FLAG_LOW_DELAY`, `AV_CODEC_FLAG2_FAST`), single fused Vulkan compute pass (`shaders/grade.comp`) with VA-API VPP fallback, 4-slot linear DMA-BUF pool | Ring pop | 1-slot latest-wins **MAILBOX** per output + `SCM_RIGHTS` broadcast to `obs-frameline.so` |
| **T3 Output / Graph** | `pw_thread_loop`, permanent PipeWire `Video/Source` (`media.role=Camera`) MemFd stream, `pw_link` consumer counter, optional `v4l2loopback` writer (`POLLPRI` usage watcher) | `pw_thread_loop` / wake event | Queued PipeWire buffers + V4L2 frames + preallocated status slates |

### Data Flow

```text
HERO13 Black (USB CDC-NCM .51)
  │  UDP :8554 (bound BEFORE /gopro/webcam/start; HTTP bound to host .50)
  ▼
[T1 Ingest] Custom TS/PES/NAL parser + SPS/PPS cache + SPS VUI inspector
  ├──(extension seam: compressed AU tap for v1.1 lossless .mkv)
  ▼
[T2 GPU (PCI-matched Navi 23)]
  libavcodec VA-API decode (NV12)
  ──► Fused Vulkan Compute Pass (shaders/grade.comp, ~0.5 ms):
        1. Digital PTZ crop (≤1.4×) / rotate / mirror
        2. VUI-aware BT.709 colorimetry legalization (fixes full-range yuvj420p crush)
        3. 1-pass neighbor deband + ordered dither (BEFORE sharpen to prevent halos)
        4. Mild AMD FidelityFX CAS sharpening
        5. Linear DMA-BUF output (BGRx/NV12)
  ──► 4-slot bounded surface pool + 1-slot MAILBOX (generation-tagged)
        ├──► [OBS Fast Path: obs-frameline.so]
        │      Unix socket SCM_RIGHTS linear DMA-BUF → gs_texture_create_from_dmabuf
        │      (OBS_SOURCE_VIDEO: zero-copy GPU texture, no async queue)
        ▼
[T3 Output] Single linear NV12 readback (~3.1 MB)
  ├──► [Primary: PipeWire Camera Node "GoPro HERO13 Black"]
  │      media.class=Video/Source, media.role=Camera, immutable 1920×1080 NV12 MemFd
  │      Explicit SPA BT.709 colorMatrix/colorRange/transferFunction/colorPrimaries
  └──► [Optional Mirror: v4l2loopback /dev/video*]
         Same NV12/YU12/YUYV bytes + explicit V4L2_COLORSPACE_REC709,
         V4L2_YCBCR_ENC_709, V4L2_QUANTIZATION_LIM_RANGE, V4L2_XFER_FUNC_709
```

---

## 3. Orthogonal State Machines, Colorimetry & Reliability

### Orthogonal Camera & Publication State Machines
- **Camera FSM:** `Absent → NetUp → Ready → Starting → WaitIdr → Live → Stopping → Ready` (with `Recovering` and `Cooling` branches).
- **Output FSM:** `Disconnected | Waking | Live | Privacy | Thermal | Fault`.
- **Generation counter:** Monotonically incremented on unplug, restart, decoder reset, or privacy toggle; any in-flight frame from an older generation is immediately dropped.

### On-Demand Wake, Privacy & Thermal Safety
- **Consumer counting:** Active consumers = (actual PipeWire `pw_link` count attached to our output node) + (active `obs-frameline.so` client sockets) + (`v4l2loopback` `V4L2_EVENT_PRI_CLIENT_USAGE` via `POLLPRI` > 0) + (explicit recording request). Relying solely on `PW_STREAM_STATE_STREAMING` is avoided because WirePlumber/portal probes can trigger false wakes.
- **Debounce & idle policy:** 400 ms wake debounce; 15–20 s grace timer after last consumer leaves before `/gopro/webcam/stop`; `/gopro/webcam/exit` only on extended idle (10 min), thermal fault, or daemon shutdown. (`/gopro/webcam/preview` warm standby is gated behind empirical `frameline probe` measurements.)
- **True privacy:** Privacy immediately swaps to the preallocated `Privacy` slate, increments generation, and issues `/gopro/webcam/stop` so the camera hardware stops streaming.
- **Thermal & battery protection:** Serialized HTTP client polls `/gopro/camera/state` every 2 s (yielding immediately to start/stop commands) and sends `/gopro/camera/keep_alive` every 3 s; thermal warnings transition to `Cooling` + `Thermal` slate.
- **OpenGoPro HERO13 quirks handled:** Bind UDP `:8554` before `/start`; send `wired_usb?p=0` before webcam commands; detect post-plug `IDLE` quirk and apply single start-stop reset only when needed; retry `error=4` (`ErrCannotCapture`) with bounded backoff; verify real UDP video arrival rather than trusting HTTP status alone.

### Colorimetry Invariant
- Parse live SPS VUI (`video_full_range_flag`, `matrix_coefficients`, `colour_primaries`, `transfer_characteristics`). If full-range with unspecified matrix (`yuvj420p`), decode input as JPEG BT.601 full-range.
- Convert in a single high-precision GPU pass to **limited-range BT.709** (for NV12/YUYV outputs) and **full-range BT.709** (for BGRx/RGBA outputs), tagging every SPA and V4L2 header identically so both color-managed apps and tag-ignoring browsers/Electron apps render true shadows and skin tones.

### Glitch-Free Slates
- Output format (`1920×1080`, 30 fps, fixed stride) is immutable for the daemon's lifetime.
- Preallocated slates (`Disconnected`, `Starting`, `Privacy`, `Thermal`, `Fault`) emit at 5 fps whenever not `Live`, switching to the first decoded IDR within one frame with zero PipeWire/V4L2 renegotiation.

---

## 4. Workspace Layout, Packaging & V1 Scope Cuts

### Crate & Component Boundaries
- `crates/frameline-frame` — shared `VideoInfo`, `Colorimetry`, `FrameSlot`, `GradeParams`, and IPC message types
- `crates/frameline-proto` — OpenGoPro HTTP 2.0 client, state/thermal parser, USB/NCM interface discovery
- `crates/frameline-ts` — pure Rust MPEG-TS / PES / Annex-B NAL + SPS VUI parser (unit-tested & fuzzable)
- `crates/frameline-media` — PCI GPU selector, thin C-FFI to `libavcodec` VA-API decode, Vulkan compute grade (`shaders/grade.comp`), VA-API VPP fallback, linear DMA-BUF pool + `SCM_RIGHTS` server
- `crates/frameline-pipewire` — PipeWire `Video/Source` (`Camera`) MemFd stream, `pw_link` consumer tracker, slate generator
- `crates/frameline-v4l2` — optional `v4l2loopback` BT.709 writer and `POLLPRI` usage watcher
- `crates/framelined` — 4-thread daemon, orthogonal FSMs, Unix IPC server
- `crates/frameline` — CLI (`probe`, `status`, `doctor`, `set`, `privacy`, `watch`)
- `obs/obs-frameline.c` — standalone synchronous OBS 33 plugin (`obs-frameline.so`)
- `packaging/` — XDG autostart `.desktop` / OpenRC user-service template + optional udev rule (`99-frameline.rules` disabling USB autosuspend for VID `2672`)

### Deliberate V1 Cuts (Behind Clean Seams)
- **Deferred:** BLE remote wake (`WakeProvider` seam), lossless `.mkv` AU recorder (`AuTap` seam), desktop tray applet (CLI + Unix IPC first), temporal denoise / 3D LUT file loading (uniform/texture extension in `grade.comp`), custom RTSP ingest (only promoted if `frameline probe` proves it beats TS), PipeWire DMA-BUF advertisement (avoids browser modifier black-screen traps), audio muxing.

### Verification Strategy
1. **Unit & fixture tests (no camera required):** Synthetic MPEG-TS/H.264 fixtures for `frameline-ts`, SPS VUI bit-level tests, color-ramp / bar verification for BT.709 conversion (zero double-range shift), mailbox & generation-drop concurrency tests, synthetic PipeWire camera validation in OBS + Firefox + Chromium.
2. **Hardware validation (`frameline probe`):** Live HERO13 JSON report covering SPS VUI, bitrate, GOP/IDR length, B-frames, warm/cold wake latency, `/preview` behavior, RTSP vs TS comparison, and Anti-Flicker / HyperSmooth readback.
3. **End-to-end latency & stress verification:** Millisecond-clock glass-to-glass measurement comparing `frameline` PipeWire vs `obs-frameline.so` DMA-BUF, plus USB unplug/replug, privacy toggle, and slow-consumer backpressure tests.
