<p align="center">
  <img src="docs/assets/banner.png" alt="Frameline — Zero-Copy Linux Webcam Engine for GoPro HERO13 Black" width="100%">
</p>

<p align="center">
  <a href="https://github.com/masterhej/frameline/releases/latest"><img src="https://img.shields.io/github/v/release/masterhej/frameline?style=for-the-badge&color=38bdf8&label=Download" alt="Latest Release"></a>
  <img src="https://img.shields.io/badge/Rust-2024-0f172a?style=for-the-badge&logo=rust&logoColor=38bdf8" alt="Rust 2024">
  <img src="https://img.shields.io/badge/Vulkan-1.2%2B%20Compute-0f172a?style=for-the-badge&logo=vulkan&logoColor=38bdf8" alt="Vulkan 1.2+ Compute">
  <img src="https://img.shields.io/badge/PipeWire-Native%20Camera-0f172a?style=for-the-badge&color=1e293b" alt="PipeWire Native">
  <img src="https://img.shields.io/badge/OBS%20Studio-Zero--Copy%20DMA--BUF-0f172a?style=for-the-badge&logo=obsstudio&logoColor=38bdf8" alt="OBS Studio Zero-Copy">
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-0f172a?style=for-the-badge&color=22c55e" alt="MIT License"></a>
</p>

<p align="center">
  <strong>A ground-up, zero-copy Linux virtual webcam engine for the GoPro HERO13 Black.</strong><br>
  Hardware VA-API decode · Fused Vulkan 1.2+ deband &amp; AMD FidelityFX CAS · Native OBS Studio DMA-BUF plugin · Permanent PipeWire camera · Automatic V4L2/Discord mirroring.
</p>

---

## Why Frameline?

Most Linux GoPro webcam tools are thin shell wrappers around `ffmpeg` and `v4l2loopback`: they burn CPU decoding H.264, get blocked by desktop firewalls on inbound UDP `:8554`, leak crushed/washed full-range `yuvj420p` levels into OBS, hijack your default route over USB Ethernet, and leave your camera running hot when no app is watching.

**Frameline** replaces the entire stack from first principles in Rust, C, and GLSL Vulkan compute:

| Measured Metric (HERO13 Black + AMD RX 6600M) | Result |
|---|---|
| **Decode + Vulkan Grade Latency** | **`6.92 ms` p50** / **`7.68 ms` p95** (1080p VA-API + Deband + FidelityFX CAS + BT.709 + DMA-BUF) |
| **Cold Boot → First Live Frame** | **`3.07 s`** (zero retries, automatic IDLE reset + RTSP/TCP) |
| **Stream Stability** | **`29.97 fps` locked** · **`0` dropped frames** · **`0` corrupt access units** · exact GOP = 10 |
| **OBS Studio GPU Path** | **True zero-copy** linear `XR24` DMA-BUF FD import (`SCM_RIGHTS`) directly into OBS textures |
| **Portable Release Size** | **`~1.0 MB`** self-contained bundle (daemon + CLI + desktop app + OBS plugin + installer) |

---

## One-Click Install

### Download a prebuilt release (recommended)
1. Download **`frameline-linux-x86_64.tar.gz`** from [**Releases**](https://github.com/masterhej/frameline/releases/latest).
2. Extract the archive.
3. **Double-click `Install Frameline.desktop`** (or run `./install.sh`).

### Or install from source
```sh
git clone https://github.com/masterhej/frameline.git
cd frameline
./install.sh
```

### Everything handled automatically in one click
- Installs `frameline`, `framelined`, and the **Frameline** desktop control app (`frameline-ui`) into `~/.local/bin/` (compiling automatically only if prebuilt binaries are absent).
- Installs the native zero-copy OBS Studio plugin (`obs-frameline.so`) into `~/.config/obs-studio/plugins/obs-frameline/bin/64bit/` (cleaning up any legacy incompatible Flatpak copies).
- Installs a custom icon, Start Menu app entry (**Frameline**, with right-click quick actions), and universal login autostart (`~/.config/autostart/frameline.desktop` — works on KDE, GNOME, Hyprland, Sway, and non-systemd/OpenRC desktops).
- Prompts **once** via your native desktop password dialog (`pkexec`, or `sudo` in a terminal) to install `v4l2loopback` across **Arch/Artix** (`pacman`), **Debian/Ubuntu** (`apt`), **Fedora** (`dnf`), and **openSUSE** (`zypper`), configure persistent boot autoload (OpenRC & systemd), and install the GoPro USB autosuspend udev rule. Canceling still leaves PipeWire Camera and OBS Zero-Copy fully operational.
- Starts `framelined` immediately in **on-demand mode**: automatically configures USB networking (`ipv4.never-default yes`), wakes the HERO13 when an app opens the camera, and stops it 15 s after the last consumer closes.

To uninstall cleanly at any time:
```sh
./install.sh --uninstall
```

---

## Screenshots

### Desktop Control Panel & One-Click Setup
Native dark-mode controls (KDE `kdialog` / GNOME `zenity`) with live telemetry, instant Privacy Shutter, zero-restart framing/CAS presets, and one-click V4L2/Discord enablement:

<p align="center">
  <img src="docs/assets/screenshot-ui.png" alt="Frameline Desktop Control Panel and One-Click Installer" width="95%">
</p>

### Live CLI Diagnostics, Telemetry & Hardware Probe
Real output from `frameline doctor`, `frameline status`, zero-restart `frameline set`, `frameline probe`, and `frameline privacy`:

<p align="center">
  <img src="docs/assets/screenshot-cli.png" alt="Frameline CLI diagnostics, live status, and HERO13 Black probe" width="95%">
</p>

### Built-In Studio-Range BT.709 Slates
Preallocated, crisp 1080p NV12 slates keep OBS, PipeWire, and Discord smoothly fed while waking, in privacy mode, cooling down, or unplugged — zero frozen last-frame leaks:

<p align="center">
  <img src="docs/assets/screenshot-slates.png" alt="Frameline built-in studio BT.709 NV12 status slates" width="95%">
</p>

---

## How Frameline Compares

| Feature | **Frameline** | `darkodemic/gpwebcam` | `gopro_as_webcam_on_linux` | DIY `ffmpeg` + `v4l2loopback` |
|---|---|---|---|---|
| **Works Behind Host Firewalls** | **Yes** — RTSP/TCP `track0` default (no inbound UDP `:8554` holes needed); UDP TS optional | No — inbound UDP `:8554` only | No — inbound UDP `:8554` only | Manual firewall rules required |
| **HERO13 Black RTSP/PES Wire Support** | **Native pure-Rust** single-packet & FU-A `orig_type=0` PES depacketizer | Fails / hangs on HERO13 RTSP | Not supported | Fails on HERO13 RTSP `track1` hang |
| **Video Decode** | **Hardware VA-API** (discrete GPU auto-selected) with clean fallback | CPU `ffmpeg` | CPU `ffmpeg` | Manual `ffmpeg` flags |
| **Image Enhancement Pipeline** | **Fused Vulkan 1.2+ compute**: VUI BT.709 full→limited legalization, 1-pass neighbor deband+dither, **AMD FidelityFX CAS** sharpening | None (raw compressed feed; full-range `yuvj420p` mismatch) | None | Manual filtergraph (CPU-heavy) |
| **Zero-Copy OBS Studio Plugin** | **Yes** — native synchronous `obs-frameline.so` (`SOCK_SEQPACKET` + `SCM_RIGHTS` DMA-BUF → GPU texture, visibility-aware demand) | No (V4L2 CPU copy) | No (V4L2 CPU copy) | No |
| **Permanent PipeWire Camera** | **Yes** — native `Video/Source` `media.role=Camera` with explicit BT.709 SPA tags & `pw_link` demand | No (V4L2 only) | No (V4L2 only) | No |
| **Discord / Legacy V4L2 Support** | **Yes** — automatic hot-attaching BT.709 `v4l2loopback` mirror + `POLLPRI` wake | Yes (manual `modprobe`) | Yes (manual `modprobe`) | Manual setup |
| **On-Demand Wake & Thermal Protection** | **Yes** — 400 ms wake debounce, 15 s idle stop, 10 m `/exit`, live `/camera/state` overheat lockout | Partial (manual start/stop) | Manual start/stop | Always streaming until killed |
| **Hardware Privacy Shutter** | **Yes** — monotonic generation invalidation, instant Privacy slate, physically stops camera | No | No | No |
| **Live PTZ, Rotate, Mirror & Grading** | **Yes** — zero-restart GPU shader updates (`frameline set` / GUI presets) | No | No | Requires full pipeline restart |
| **USB Network Safety** | **Automatic** dynamic `<subnet>.51` discovery + `ipv4.never-default yes` (never hijacks internet) | Hardcoded `.50` assumptions on some setups | Manual `nmcli` / `dhclient` | Manual |
| **Init / Distro Support** | **systemd-free** (OpenRC, Artix, Arch, Debian/Ubuntu, Fedora, openSUSE) | Linux scripts | Debian/Arch scripts | Manual |
| **Install Experience** | **One-click desktop installer** + 1 MB prebuilt bundle + Start Menu app | CLI / manual dependencies | CLI script | Manual |

---

## Architecture

<p align="center">
  <img src="docs/assets/architecture.png" alt="Frameline Zero-Copy Pipeline Architecture" width="95%">
</p>

Frameline runs as a deterministic **5-thread, non-Tokio** native daemon (`framelined`) with monotonic generation fences and a serialized live-output publication gate so stale frames can never leak past a privacy toggle, thermal lockout, or camera restart:

- **T0 Control (`crates/framelined/src/control.rs`)**: Discovers GoPro USB VID `2672` (`cdc_ncm`) via sysfs, auto-configures NetworkManager (`ipv4.never-default yes`), and serializes all Open GoPro HTTP 2.0 calls (8 s read timeout, IDLE start-stop workaround, `error=4` retries, HERO13 NTSC/PAL anti-flicker fallback, fair 2.5 s keep-alive and 2 s thermal/battery polling, confirmed camera stop recovery).
- **T1 Ingest (`crates/frameline-ts`)**: Pure-Rust nonblocking RTSP/TCP interleaved client (`track0` only, bypassing the HERO13 `track1` AAC hang) with RFC 6184 + HERO13 PES stripping (`00 00 01 E0` single-packet and FU-A byte-0 reconstruction), optional pre-bound UDP MPEG-TS demuxer, and an Exp-Golomb SPS VUI parser feeding a bounded 8-slot latest-wins access-unit queue with IDR backlog flushing.
- **T2 GPU Engine (`crates/frameline-media`, `shaders/grade.comp`)**: Auto-selects the highest-ranked discrete PCI render node across AMD, Intel, and NVIDIA GPUs, decodes H.264 via libavcodec VA-API, and dispatches a single fused Vulkan 1.2+ compute shader performing PTZ/rotate/mirror, left-cosited chroma interpolation, VUI-aware BT.709 legalization, neighbor deband, MIT AMD FidelityFX CAS, and final Bayer dither — outputting both a linear `XR24` DMA-BUF FD over `SOCK_SEQPACKET` + `SO_PEERCRED` for `obs-frameline.so` and cached studio-range BT.709 NV12 into a lock-free `Mailbox<GradedFrame>`.
- **T3 Output (`crates/frameline-pipewire`, `crates/frameline-v4l2`)**: Publishes the permanent 1080p30 BT.709 PipeWire camera node (`frameline-hero13`) with `pw_link` consumer tracking and continuous health recovery, hot-attaches to `v4l2loopback` (`/dev/video*`) with `POLLPRI` client-usage tracking whenever present, and drives periodically refreshed studio slates whenever not live.
- **T4 IPC (`crates/framelined/src/ipc.rs`)**: Dedicated `poll(2)` thread serving nonblocking JSON-line IPC at `$XDG_RUNTIME_DIR/frameline.sock` (`0600` permissions + `SO_PEERCRED` UID verification) so `frameline privacy` and `frameline status` stay sub-millisecond even while camera HTTP requests are in flight.

### Workspace Crates

| Path | Role |
|---|---|
| [`crates/frameline-frame`](crates/frameline-frame) | Shared video contracts, VUI colorimetry, latest-wins `Mailbox<T>`, 48-byte `FRM1` `DmaBufWireMsg`, IPC schema |
| [`crates/frameline-ts`](crates/frameline-ts) | Pure-Rust RTSP/TCP client, HERO13 RTP/PES depacketizer, MPEG-TS demuxer, Exp-Golomb SPS VUI parser |
| [`crates/frameline-proto`](crates/frameline-proto) | USB VID `2672` sysfs discovery, local-IP-bound HTTP/1.1 Open GoPro 2.0 client, telemetry parser |
| [`crates/frameline-media`](crates/frameline-media) | Cross-vendor PCI GPU selector, VA-API H.264 decode, Vulkan 1.2+ compute runner (`shaders/grade.comp`), `SOCK_SEQPACKET` + `SO_PEERCRED` DMA-BUF broadcaster |
| [`crates/frameline-pipewire`](crates/frameline-pipewire) | Permanent MemFd BT.709 PipeWire camera node, `pw_link` consumer tracker, 400 ms debouncer, health monitor, NV12 slates |
| [`crates/frameline-v4l2`](crates/frameline-v4l2) | BT.709 `v4l2loopback` mirror writer (0.12.x & 0.13+) and `POLLPRI` `V4L2_EVENT_PRI_CLIENT_USAGE` watcher |
| [`obs/obs-frameline.c`](obs/obs-frameline.c) | Native synchronous OBS Studio 33 source importing linear `XR24` DMA-BUF FDs over `SOCK_SEQPACKET` with visibility-aware demand and clean slate clears |
| [`crates/framelined`](crates/framelined) | 5-thread daemon with orthogonal camera/output FSMs, thermal lockout, privacy publication gate, dedicated Unix IPC |
| [`crates/frameline`](crates/frameline) | CLI (`status`, `watch`, `set`, `privacy`, `probe`, `doctor`, `stop`) |

---

## Using in OBS Studio, Browsers, and Discord

- **OBS Studio (Zero-Copy GPU — lowest latency):** Add Source → **`GoPro HERO13 (Frameline Zero-Copy)`**.
- **OBS Studio / Firefox / Chromium / Zoom (PipeWire):** Choose **`GoPro HERO13 Black`** in the PipeWire / portal camera picker.
- **Discord & legacy V4L2 apps:** Choose **`GoPro HERO13 Black`** (`/dev/video*`) once `v4l2loopback` is enabled (handled automatically by the one-click installer or from the **Frameline** app menu → *Enable V4L2 (Discord) & USB Rule*).
- **Desktop App:** Open **Frameline** from your application menu (or right-click its launcher for instant **Privacy Shutter On**, **Privacy Shutter Off**, **Enable V4L2**, **Restart**, or **Stop**).

---

## CLI Reference

```text
frameline status [--json] [--socket PATH]
frameline watch [--interval SECS] [--socket PATH]
frameline set [OPTIONS] [--socket PATH]
frameline privacy [on|off|toggle] [--socket PATH]
frameline probe [--protocol rtsp|ts|both] [--duration SECS]
                [--save-h264 PATH] [--probe-preview] [--force]
                [--socket PATH] [--json]
frameline doctor [--socket PATH]
frameline stop [--socket PATH]
```

### Live zero-restart grading examples
```sh
# Crisp studio look with slight zoom & exposure lift (zero camera restart)
frameline set --zoom 1.15 --cas 0.50 --deband 0.45 --exposure 0.15

# Mirror flip for webcam calls or 90-degree vertical framing
frameline set --mirror on
frameline set --rotate 90

# Instant privacy shutter (stops camera sensor and shows Privacy slate)
frameline privacy toggle

# Direct hardware & bitstream probe (works without daemon running)
frameline probe --protocol rtsp --duration 5 --json
```

---

## Building From Source & Creating a Release Bundle

### Build requirements
Rust 2024, a C compiler, `pkg-config`, FFmpeg (`libavcodec`, `libavutil`) & `libva` development headers, `glslc`, PipeWire (`libpipewire-0.3`) development headers, and OBS Studio headers (`libobs`, optional — only needed for `obs-frameline.so`). Fallback Vulkan 1.4 C headers are bundled in `crates/frameline-media/ffi/include/vulkan/`.

```sh
make            # Build release binaries + obs/obs-frameline.so
make test       # Run all 186 workspace unit & integration tests
make install    # Run the one-click installer locally
make bundle     # Build dist/frameline-linux-x86_64.tar.gz portable one-click archive
```

### OpenRC User Service (Optional Alternative to Desktop Autostart)
```sh
install -Dm755 packaging/frameline-openrc-user ~/.config/rc/init.d/framelined
rc-update --user add framelined default
rc-service --user framelined start
```

### GoPro Labs Notes
GoPro Labs firmware exposes power and wake flags (`EVBS`, `WAKE=2`) that can further reduce USB wake latency. Evaluate changes with `frameline probe --json` to verify startup timing, battery draw, and thermals on your exact firmware.

---

## License

Licensed under the [MIT License](LICENSE). Contrast Adaptive Sharpening in [`shaders/grade.comp`](shaders/grade.comp) is derived from AMD FidelityFX CAS (MIT; notice included in [`LICENSE-CAS`](LICENSE-CAS)). Bundled fallback Vulkan headers in `crates/frameline-media/ffi/include/vulkan/` are Apache-2.0 (Khronos Group).
