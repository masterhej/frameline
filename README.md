# gpcast

`gpcast` turns a USB-connected GoPro HERO13 Black into a low-latency 1080p30 Linux webcam with hardware VA-API decode, fused Vulkan compute debanding + AMD FidelityFX CAS sharpening, zero-copy OBS Studio DMA-BUF integration, permanent PipeWire Camera support, and automatic `v4l2loopback` mirroring for Discord and legacy V4L2 apps.

## One-Click Install

### From a downloaded release bundle (`gpcast-linux-x86_64.tar.gz`)
1. Extract the archive.
2. Double-click **`Install GoPro Webcam.desktop`** (or run `./install.sh`).

### From a source checkout
```sh
./install.sh
```
*(Or build a redistributable one-click release tarball with `make bundle`, producing `dist/gpcast-linux-x86_64.tar.gz`.)*

### What the one-click installer sets up automatically
- Installs `gpcast`, `gpcastd`, and the **GoPro Webcam (gpcast)** desktop control app (`gpcast-ui`) to `~/.local/bin/` (building from source automatically if prebuilt binaries are absent).
- Builds and installs the zero-copy OBS Studio plugin (`obs-gpcast.so`) into your native and Flatpak OBS user plugin directories.
- Installs a custom icon, Start Menu app entry (`GoPro Webcam (gpcast)` with quick actions), and universal login autostart (`~/.config/autostart/gpcast.desktop`).
- Prompts once via your desktop password dialog (`pkexec`, or `sudo` in a terminal) to install `v4l2loopback` across Arch/Artix (`pacman`), Debian/Ubuntu (`apt`), Fedora (`dnf`), and openSUSE (`zypper`), enable persistent boot autoload (OpenRC and systemd), and install the GoPro USB autosuspend udev rule (`packaging/99-gpcast.rules`). Canceling that prompt still leaves PipeWire Camera and OBS Zero-Copy fully working.
- Starts `gpcastd` immediately in on-demand mode: USB networking (`ipv4.never-default yes`) is configured automatically via NetworkManager, `v4l2loopback` hot-attaches automatically whenever loaded, and the camera wakes when an app opens it and stops 15 s after the last consumer closes.

To remove all user-installed files later:
```sh
./install.sh --uninstall
```

## Using in OBS Studio, Browsers, and Discord

- **OBS Studio (zero-copy GPU):** Add Source → **`GoPro HERO13 (gpcast Zero-Copy)`** (imports the GPU DMA-BUF texture directly with zero CPU frame copy).
- **OBS Studio / Firefox / Chromium / Zoom (PipeWire):** Select **`GoPro HERO13 Black`** in the PipeWire / desktop portal camera chooser (1920×1080 NV12, 30 fps, explicit BT.709 colorimetry).
- **Discord & legacy V4L2 apps:** Select **`GoPro HERO13 Black`** (`/dev/video*`) once `v4l2loopback` is enabled.
- **Desktop controls:** Open **`GoPro Webcam (gpcast)`** from your application menu (or right-click it for quick Privacy Shutter / Enable V4L2 / Restart / Stop actions).

## Build Requirements (Source Builds Only)

Rust 2024, a C compiler, `pkg-config`, FFmpeg/libva development headers, `glslc`, PipeWire development headers, and OBS Studio headers (for `obs/obs-gpcast.so`). Vulkan 1.4 headers are bundled in `crates/gpcast-media/ffi/include/vulkan/` as a fallback when system headers are absent.

```sh
make            # Build release binaries + OBS zero-copy plugin
make test       # Run full workspace test suite
make install    # Run ./install.sh
make bundle     # Create dist/gpcast-linux-x86_64.tar.gz one-click release archive
```

## Camera & Network Details

- Connect the HERO13 Black over USB (`cdc_ncm`). `gpcastd` automatically detects the GoPro USB interface (VID `2672`), creates/activates a `gpcast-<iface>` NetworkManager profile with `ipv4.never-default yes` (so your internet default route is never hijacked; pass `--no-nmcli` to disable), and derives the camera control endpoint `<subnet>.51` dynamically.
- Default transport is RTSP over TCP (`track0` interleaved), which works without opening host UDP firewall ports. Optional UDP MPEG-TS (`--protocol ts`, port 8554) is also supported.
- **GoPro Labs tips:** GoPro Labs firmware exposes power and wake behaviors (`EVBS`, `WAKE=2`) that can further improve USB startup; verify cold start, warm restart, battery drain, and thermal behavior with `gpcast probe --json`.

## OpenRC User Service (Optional Alternative to Desktop Autostart)

If you prefer an OpenRC user service instead of `~/.config/autostart/gpcast.desktop`:

```sh
install -Dm755 packaging/gpcast-openrc-user ~/.config/rc/init.d/gpcastd
rc-update --user add gpcastd default
rc-service --user gpcastd start
```

## CLI Reference

```text
gpcast probe [--protocol rtsp|ts|both] [--duration SECS]
             [--save-h264 PATH] [--probe-preview] [--json]
gpcast status [--json] [--socket PATH]
gpcast watch [--interval SECS] [--socket PATH]
gpcast set [OPTIONS] [--socket PATH]
gpcast privacy [on|off|toggle] [--socket PATH]
gpcast stop [--socket PATH]
gpcast doctor [--socket PATH]
```

- `probe`: Talks to the camera directly without the daemon and reports identity, firmware, battery/thermal state, startup/IDR latency, SPS dimensions and VUI colorimetry, GOP structure, measured bitrate/fps, corrupt AUs, warm restart latency, and clean final stop.
- `set`: Live zero-restart grading (`--zoom`, `--pan-x`, `--pan-y`, `--rotate`, `--mirror`, `--deband`, `--cas`, `--exposure`, `--contrast`, `--saturation`, `--full-range-yuv`) and camera controls (`--fov`, `--res`, `--protocol`, `--antiflicker`, `--always-on`).
- `privacy`: Immediately displays the privacy slate and stops the camera sensor (`on` / `off` / `toggle`).
- `doctor`: Verifies GPU render nodes, PipeWire socket, daemon IPC, OBS plugin, optional `v4l2loopback`, and GoPro USB/HTTP reachability.
