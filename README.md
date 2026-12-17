# gpcast

`gpcast` turns a USB-connected GoPro HERO13 Black into a low-latency Linux camera for OBS Studio, PipeWire Camera applications, and optional `v4l2loopback` consumers. It is designed for an unprivileged KDE Wayland user session and does not require systemd.

## Build

Rust 2024, a C compiler, `pkg-config`, FFmpeg/libva development headers, Vulkan headers, `glslc`, and PipeWire development headers are required for the full workspace.

```sh
cargo build --release -p gpcastd -p gpcast
```

For the CLI alone:

```sh
cargo build --release -p gpcast
```

Install the binaries into the system path used by the packaging files:

```sh
sudo install -Dm755 target/release/gpcast /usr/bin/gpcast
sudo install -Dm755 target/release/gpcastd /usr/bin/gpcastd
```

If only the CLI was built, install just the `gpcast` line. Run a direct hardware probe before configuring the daemon:

```sh
gpcast probe --protocol both --duration 5 --json
```

## Camera setup

1. Connect the HERO13 Black over USB. The camera uses USB CDC-NCM; the host receives an IPv4 address on the camera subnet and the camera control endpoint is the subnet address ending in `.51`.
2. Do not hardcode the host address: it may not end in `.50`. `gpcast` discovers the interface address dynamically.
3. Install the udev rule to disable USB autosuspend for GoPro vendor ID `2672`:

   ```sh
   sudo install -m 0644 packaging/99-gpcast.rules /etc/udev/rules.d/99-gpcast.rules
   sudo udevadm control --reload
   sudo udevadm trigger
   ```

4. If the interface is down, create or activate a NetworkManager profile with `ipv4.never-default yes`; the camera network must never replace the host default route.

### GoPro Labs tips

GoPro Labs firmware exposes power and wake behaviors that can make USB webcam startup feel faster. In particular, evaluate `EVBS` and `WAKE=2` with `gpcast probe --json` on the exact camera firmware in use. Treat these settings as power-policy changes: verify cold start, warm `/stop` to `/start` latency, battery drain, and thermal behavior before relying on them.

## Daemon startup

For KDE autostart, install the desktop entry:

```sh
install -Dm644 packaging/gpcast.desktop ~/.config/autostart/gpcast.desktop
```

For an OpenRC user service, copy the template into the user service directory and enable it. The exact user-service command layout can vary by distribution; on a conventional OpenRC user setup:

```sh
install -Dm755 packaging/gpcast-openrc-user ~/.config/rc/init.d/gpcastd
rc-update --user add gpcastd default
rc-service --user gpcastd start
```

The daemon control socket is `$XDG_RUNTIME_DIR/gpcast.sock` (`/tmp/gpcast.sock` only when `XDG_RUNTIME_DIR` is unset).

## PipeWire Camera

The daemon publishes a persistent PipeWire camera node named for the GoPro. It uses fixed 1920x1080 NV12 at 30 fps with explicit BT.709 color tags. In OBS, add the stock **PipeWire Camera** source and select the GoPro camera. In browsers on Wayland, use the normal camera/screen-share permission dialog and select the GoPro camera.

The universal PipeWire path intentionally uses memory-file buffers rather than DMA-BUF negotiation. This favors compatibility with stock OBS, Firefox, Chromium, and portal-based applications.

## Zero-copy OBS plugin

Build and install the optional OBS plugin into the user plugin directory:

```sh
make -C obs
make -C obs install-user
```

Restart OBS, then add the `gpcast` source. The plugin receives linear DMA-BUF frames over the daemon's user socket and imports them directly as OBS textures, avoiding the PipeWire memory-copy path. The PipeWire camera remains available simultaneously for other applications.

## Optional v4l2loopback mirror

Applications that only understand V4L2 can use an optional loopback mirror:

```sh
sudo modprobe v4l2loopback video_nr=10 card_label="GoPro HERO13 Black" exclusive_caps=1
```

When the module is present, the daemon writes BT.709-tagged frames to the loopback device and tracks client usage. Run `gpcast doctor` to confirm discovery. The PipeWire camera is the preferred output; use loopback only for compatibility.

## CLI reference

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

`probe` talks to the camera directly without the daemon. It reports camera identity, firmware, battery and thermal state, startup/access-unit/IDR latency, exact SPS dimensions and VUI colorimetry, B-frame presence, GOP and IDR indices, measured bitrate and frame rate, corrupt access units, and warm restart latency. It always attempts a final webcam stop. With `--protocol both --save-h264 capture.h264`, the files are suffixed as `capture.h264.rtsp` and `capture.h264.ts`.

`set` accepts grading options `--zoom`, `--pan-x`, `--pan-y`, `--rotate`, `--mirror`, `--deband`, `--cas`, `--exposure`, `--contrast`, `--saturation`, and `--full-range-yuv`, plus camera options `--fov`, `--res`, `--protocol`, `--antiflicker`, and `--always-on`. Grading changes are merged with the daemon's current values, so only the fields passed on the command line change.

`doctor` checks GPU render nodes, the PipeWire socket, daemon IPC, the user OBS plugin, optional v4l2loopback sysfs state, and GoPro USB networking including autosuspend and HTTP reachability.
