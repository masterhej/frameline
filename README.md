<p align="center">
  <img src="docs/assets/banner.png" alt="Frameline — Zero-Copy Linux Webcam Engine for GoPro HERO13 Black" width="100%">
</p>

<p align="center">
  <a href="https://github.com/masterhej/frameline/releases/latest"><img src="https://img.shields.io/github/v/release/masterhej/frameline?style=for-the-badge&color=38bdf8&label=Download" alt="Latest Release"></a>
  <img src="https://img.shields.io/badge/Rust-2024-0f172a?style=for-the-badge&logo=rust&logoColor=38bdf8" alt="Rust 2024">
  <img src="https://img.shields.io/badge/Vulkan-1.2%2B%20Compute-0f172a?style=for-the-badge&logo=vulkan&logoColor=38bdf8" alt="Vulkan 1.2+ Compute">
  <img src="https://img.shields.io/badge/PipeWire-Native%20Camera-0f172a?style=for-the-badge&color=1e293b" alt="PipeWire Native">
  <img src="https://img.shields.io/badge/OBS%20Studio-Zero--Copy%20DMA--BUF-0f172a?style=for-the-badge&logo=obsstudio&logoColor=38bdf8" alt="OBS Studio Zero-Copy">
  <a href="#desktop-controls"><img src="https://img.shields.io/badge/Desktop-Nuski-0f172a?style=for-the-badge&color=38bdf8" alt="Nuski desktop UI"></a>
</p>

# Frameline

Use a **GoPro HERO13 Black as a 1080p webcam on Linux**. Connect it over USB, then choose the camera in your browser, video call or OBS scene. Frameline publishes a PipeWire camera, includes a zero-copy OBS Studio source and can mirror the feed to V4L2 for apps such as Discord.

**New in [v0.3.0](https://github.com/masterhej/frameline/releases/tag/v0.3.0)** · The native [Nuski](https://github.com/kuzkicom/nuski) panel puts the privacy shutter, live camera stats, framing and image controls in one window.

[Download for Linux x86_64](https://github.com/masterhej/frameline/releases/latest/download/frameline-linux-x86_64.tar.gz) · [SHA256SUMS.txt](https://github.com/masterhej/frameline/releases/latest/download/SHA256SUMS.txt) · [Build from source](#build-from-source) · [CLI reference](#cli-reference)

![Frameline’s Nuski panel showing the HERO13 status, shutter, framing, image tuning and connected apps with example telemetry](docs/assets/screenshot-ui.png)

## Install or upgrade

The prebuilt archive includes the Nuski desktop app. You need a Linux x86_64 desktop with PipeWire, **glibc 2.43 or newer**, a USB data cable and compatible [runtime libraries](#troubleshooting). **Finish any active calls or recordings before upgrading.** The installer stops and restarts the camera daemon.

1. Download the [Linux archive and checksum](https://github.com/masterhej/frameline/releases/latest) into the same folder.
2. Run the following commands there. Continue only if the checksum reports `OK`.

```sh
sha256sum -c SHA256SUMS.txt &&
tar -xzf frameline-linux-x86_64.tar.gz &&
cd frameline-linux-x86_64 &&
./install.sh
```

You can also double-click **Install Frameline.desktop** in the extracted folder. Run the installer as your usual user. The optional administrator step sets up `v4l2loopback` for V4L2 apps and a udev rule to disable USB autosuspend for the GoPro. Use `./install.sh --no-system` to skip this step and use PipeWire or native OBS.

The installer adds **Frameline** to your application menu, installs the OBS plugin for your account and starts `framelined` now and at login. It installs `frameline`, `framelined`, `frameline-ui` and `frameline-service` in `~/.local/bin/`. Run `./install.sh --uninstall` from the extracted folder to remove the user installation. This leaves system-wide drivers and rules in place.

## Connect your GoPro

1. Plug in the HERO13 Black over USB and power it on.
2. Open **Frameline** from the application menu or run `~/.local/bin/frameline-ui`.
3. Select the camera in the app where you want to use it.

| Application | What to select |
| --- | --- |
| Browser or video app using PipeWire | **GoPro HERO13 Black** in the camera picker |
| Native OBS Studio | **Sources → + → GoPro HERO13 Black (frameline zero-copy)**. Restart OBS after installing the plugin. |
| Discord or another V4L2 app | **GoPro HERO13 Black** under video devices after enabling `v4l2loopback` |

**Ready** with **Output Idle** means the GoPro is connected and waiting. In **On demand** mode, opening the panel alone leaves the camera idle. Opening the camera in a video app starts the stream. Frameline stops it 15 seconds after the last consumer disconnects. Choose **Always on** to keep it running between calls.

## Desktop controls

The panel refreshes once a second. The **Consumers** row shows how many PipeWire, OBS and V4L2 clients are using the camera.

- **Close shutter** stops the camera stream and shows a privacy slate. **Open shutter** resumes normal operation.
- Under **Camera settings**, rotate the image, mirror it horizontally or zoom from 1.00× to 1.40×.
- **Studio Crisp** centers the frame at 1.00×, resets exposure and color, and sets sharpness and debanding to 45%. **Close Framing** sets 1.20× zoom, 55% sharpness and 45% debanding.
- **Diagnostics** shows the camera state and hardware report. You can also restart or stop the daemon from the panel.

Right-click the app launcher for privacy, V4L2 setup and daemon actions where your desktop supports them. Run `frameline-ui --status` for a terminal report. This is also the default when no graphical display is available.

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| The panel cannot reach the daemon | Choose **Start daemon** or **Restart daemon**. Check `~/.local/state/frameline/framelined.log` and run `~/.local/bin/frameline doctor`. |
| The camera stays idle | Check the privacy shutter, open the camera in a video app and look for its consumer count in the panel. |
| Discord cannot find the camera | Run `./install.sh` again and enable V4L2 and USB setup. Once the system helper is installed, you can rerun it from **Set up V4L2 & USB**. |
| The OBS source is missing | The plugin installs into native OBS Studio’s user plugin directory and requires `libobs.so.30`. In Flatpak OBS, use the PipeWire camera if available. |
| The installer reports a missing shared library | The v0.3.0 bundle uses `libavcodec.so.63`, `libavutil.so.61`, `libva.so.2`, `libva-drm.so.2`, `libvulkan.so.1`, `libpipewire-0.3.so.0` and `libstdc++.so.6` with `GLIBCXX_3.4.35`. If your distribution ships different versions, [build from source](#build-from-source). |

## CLI reference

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

If `~/.local/bin` is on your `PATH`, you can adjust the active stream from a terminal. Run `frameline watch --interval 2` to monitor changes in a second terminal.

```sh
frameline status
frameline set --zoom 1.15 --cas 0.50 --deband 0.45 --exposure 0.15
frameline set --mirror on
frameline set --rotate 90
frameline privacy toggle
frameline doctor
```

Run `frameline --help` for the full list of options. For a direct five-second hardware and bitstream probe, stop the daemon first with `frameline stop`, run `frameline probe --protocol rtsp --duration 5 --json` and reopen the panel to start the daemon again.

<details>
<summary>Example status, diagnostics and probe output</summary>

![Frameline CLI diagnostics, live status and HERO13 Black probe](docs/assets/screenshot-cli.png)

</details>

## Build from source

### Build requirements

- **Desktop** — GNU Make, CMake 3.24 or newer, a C++20 compiler, a TrueType system font and a [Nuski source checkout](https://github.com/kuzkicom/nuski/tree/v1.4.1). The app supports Wayland and X11, with a software rendering fallback.
- **Camera engine** — Rust with edition 2024 support, a C compiler, `pkg-config` and development files for FFmpeg (`libavcodec` and `libavutil`), `libva`, `libva-drm` and `libpipewire-0.3`. Install the Vulkan development files and `glslc` for GPU image processing.
- **OBS plugin** — Install the `libobs` development files to build the plugin or create the full release bundle.

Clone both projects into the same parent directory. The v0.3.0 release uses Nuski v1.4.1.

```sh
git clone --depth 1 --branch v1.4.1 https://github.com/kuzkicom/nuski.git
git clone https://github.com/masterhej/frameline.git
cd frameline
export NUSKI_DIR="$PWD/../nuski"
make build
./run.sh
```

`NUSKI_DIR` points to the directory containing Nuski’s `CMakeLists.txt`. It defaults to `../../devtech/nuski` relative to Frameline. The build links Nuski statically into `target/release/frameline-ui`.

| Command | Result |
| --- | --- |
| `make build` | Build the CLI, daemon, desktop app and service helper |
| `make` | Also build `obs/obs-frameline.so` |
| `make ui` | Rebuild just the desktop app and helper |
| `make test-ui` | Exercise the panel controls and layout at multiple sizes and display scales without a camera or display |
| `make test` | Run the UI tests and Rust workspace tests |
| `./install.sh` | Build and install from this checkout |
| `make bundle` | Write the Linux archive and `SHA256SUMS.txt` to `dist/` |

To rebuild the desktop app from the prebuilt archive, run `make -C source ui NUSKI_DIR="$PWD/source/nuski"` in the extracted directory. Copy `source/target/release/frameline-ui` and `source/target/release/frameline-service` into `bin/` beside the CLI and daemon.

### OpenRC user service

If you prefer OpenRC, disable the Frameline login autostart entry before enabling the user service.

```sh
install -Dm755 packaging/frameline-openrc-user ~/.config/rc/init.d/framelined
rc-update --user add framelined default
rc-service --user framelined start
```

## Architecture

![Frameline video pipeline from GoPro to PipeWire, OBS and V4L2](docs/assets/architecture.png)

`framelined` runs five threads for camera control, video ingest, GPU processing, output and local commands. It discovers the GoPro over USB Ethernet and configures NetworkManager with `ipv4.never-default yes`. The default RTSP transport carries video over TCP, avoiding an inbound UDP firewall rule. MPEG-TS over UDP is also available.

The media engine decodes H.264 with VA-API. One Vulkan compute pass applies framing, BT.709 range conversion, debanding, AMD FidelityFX CAS sharpening and dithering. The native OBS plugin imports a linear `XR24` DMA-BUF directly as a texture. PipeWire and V4L2 receive studio-range NV12 frames. The daemon replaces live video with a status slate while the camera wakes, cools down, disconnects or enters privacy mode.

![Status slates for waking, privacy, cooling and a disconnected camera](docs/assets/screenshot-slates.png)

### Performance on a HERO13 Black and AMD RX 6600M

A 1080p test with VA-API and Vulkan measured **29.97 fps** and **3.07 seconds** from cold start to the first live frame. Decode and image processing took **6.92 ms** at the median and **7.68 ms** at the 95th percentile. These timings exclude the receiving app’s display latency. Use `frameline status` to check your own setup.

### Workspace components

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
| [`ui/`](ui/) | C++20 Nuski desktop panel and installer dialogs. Reads status from the daemon socket, uses the CLI for settings, and delegates service management to `frameline-service`. |
| [`crates/frameline`](crates/frameline) | CLI (`status`, `watch`, `set`, `privacy`, `probe`, `doctor`, `stop`) |

## License

Frameline’s own source is [MIT licensed](LICENSE). The desktop executable links [Nuski](https://github.com/kuzkicom/nuski), copyright © 2026 Cyber System Technologies LLC. Nuski offers GPL-3.0-only or commercial terms. The release script packages the combined `frameline-ui` executable under GPL-3.0-only with its buildable source and the framework license, Unicode license, and notices in `source/nuski/`. The Rust CLI, daemon, and OBS plugin do not link Nuski.

Contrast Adaptive Sharpening in [`shaders/grade.comp`](shaders/grade.comp) is derived from AMD FidelityFX CAS (MIT, notice included in [`LICENSE-CAS`](crates/frameline-media/LICENSE-CAS)). Bundled fallback Vulkan headers in `crates/frameline-media/ffi/include/vulkan/` are Apache-2.0 (Khronos Group).
