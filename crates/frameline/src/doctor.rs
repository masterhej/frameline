use std::fs;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use frameline_frame::ControlRequest;
use frameline_media::GpuSelector;
use frameline_proto::{GoProClient, camera_ip_from_host_ip, discover_devices, interface_ipv4};

use crate::ipc;

pub fn run(socket: Option<PathBuf>) -> Result<(), String> {
    println!("frameline doctor");
    check_gpus();
    check_pipewire_socket();
    match crate::cli::resolve_socket(socket) {
        Ok(socket) => check_ipc_socket(&socket),
        Err(err) => println!("\nframelined IPC skipped because {err}"),
    }
    check_obs_plugin();
    check_v4l2loopback();
    check_gopro_usb();
    Ok(())
}

fn check_gpus() {
    println!("\nGPUs:");
    match GpuSelector::enumerate() {
        Ok(gpus) if gpus.is_empty() => println!("  missing: no PCI DRM render nodes found"),
        Ok(gpus) => {
            for gpu in gpus {
                println!(
                    "  ok: {} pci={} vendor={:#06x} device={:#06x} vram={} MiB",
                    gpu.render_node.display(),
                    gpu.pci_address,
                    gpu.vendor,
                    gpu.device,
                    gpu.vram_bytes / (1024 * 1024)
                );
            }
        }
        Err(err) => println!("  error: failed to enumerate PCI GPUs: {err}"),
    }
}

fn check_pipewire_socket() {
    println!("\nPipeWire:");
    let Some(runtime) = non_empty_env("XDG_RUNTIME_DIR") else {
        println!("  missing: XDG_RUNTIME_DIR is unset");
        return;
    };
    let path = runtime.join("pipewire-0");
    match fs::metadata(&path) {
        Ok(metadata) if metadata.file_type().is_socket() => {
            println!("  ok: $XDG_RUNTIME_DIR/pipewire-0 is a socket")
        }
        Ok(_) => println!("  warning: $XDG_RUNTIME_DIR/pipewire-0 exists but is not a socket"),
        Err(err) => println!("  missing: $XDG_RUNTIME_DIR/pipewire-0 ({err})"),
    }
}

fn check_ipc_socket(socket: &Path) {
    println!("\nframelined IPC:");
    match fs::symlink_metadata(socket) {
        Ok(metadata) if metadata.file_type().is_socket() => {
            println!("  socket: present at {}", socket.display());
        }
        Ok(_) => {
            println!("  warning: {} exists but is not a socket", socket.display());
            return;
        }
        Err(err) => {
            println!("  missing: {} ({err})", socket.display());
            return;
        }
    }

    match ipc::request(socket, &ControlRequest::Status) {
        Ok(frameline_frame::ControlResponse::Status { status }) => println!(
            "  ok: daemon camera={} output={} privacy={} protocol={:?}",
            status.camera_state, status.output_state, status.privacy, status.protocol
        ),
        Ok(frameline_frame::ControlResponse::Ack { message }) => {
            println!("  warning: unexpected ack response: {message}")
        }
        Ok(frameline_frame::ControlResponse::Error { message }) => {
            println!("  error: daemon rejected status request: {message}")
        }
        Err(err) => println!("  error: status round-trip failed: {err}"),
    }
}

fn check_obs_plugin() {
    println!("\nOBS plugin:");
    let Some(path) = obs_plugin_path() else {
        println!("  skipped: neither XDG_CONFIG_HOME nor HOME is set");
        return;
    };
    match fs::metadata(&path) {
        Ok(metadata) if metadata.is_file() => {
            println!("  ok: {} ({} bytes)", path.display(), metadata.len())
        }
        Ok(_) => println!("  warning: {} exists but is not a file", path.display()),
        Err(err) => println!("  missing: {} ({err})", path.display()),
    }
}

fn obs_plugin_path() -> Option<PathBuf> {
    let config = non_empty_env("XDG_CONFIG_HOME")
        .or_else(|| non_empty_env("HOME").map(|home| home.join(".config")))?;
    Some(
        config
            .join("obs-studio")
            .join("plugins")
            .join("obs-frameline")
            .join("bin")
            .join("64bit")
            .join("obs-frameline.so"),
    )
}

fn check_v4l2loopback() {
    println!("\nv4l2loopback:");
    let sysfs = Path::new("/sys/class/video4linux");
    match fs::read_dir(sysfs) {
        Ok(entries) => {
            let mut loopbacks = Vec::new();
            for entry in entries.flatten() {
                let name = fs::read_to_string(entry.path().join("name")).unwrap_or_default();
                let normalized = name.trim().to_ascii_lowercase();
                if normalized.contains("v4l2loopback")
                    || normalized.starts_with("dummy video device")
                    || normalized.starts_with("gopro")
                {
                    loopbacks.push(format!(
                        "{} ({})",
                        entry.file_name().to_string_lossy(),
                        name.trim()
                    ));
                }
            }
            if loopbacks.is_empty() {
                println!("  optional: no loopback-shaped sysfs video node found");
            } else {
                println!("  sysfs: {}", loopbacks.join(", "));
            }
        }
        Err(err) => println!("  optional: sysfs scan unavailable: {err}"),
    }
    match frameline_v4l2::discover_device() {
        Ok(Some(path)) => println!("  ok: first usable loopback device is {}", path.display()),
        Ok(None) => println!("  optional: module absent or no usable loopback device"),
        Err(err) => println!("  warning: loopback discovery error: {err}"),
    }
}

fn check_gopro_usb() {
    println!("\nGoPro USB and HTTP:");
    let devices = match discover_devices() {
        Ok(devices) => devices,
        Err(err) => {
            println!("  error: USB discovery failed: {err}");
            return;
        }
    };
    if devices.is_empty() {
        println!("  missing: no USB device with GoPro vendor ID 2672");
        return;
    }

    for device in devices {
        println!(
            "  usb: product={} idProduct={} serial={}",
            device.product.as_deref().unwrap_or("unknown"),
            device.id_product.as_deref().unwrap_or("unknown"),
            device.serial_number.as_deref().unwrap_or("unknown")
        );
        match device.power_control.as_deref() {
            Some("on") => println!("  autosuspend: disabled (power/control=on)"),
            Some(other) => println!("  autosuspend: power/control={other}"),
            None => println!("  autosuspend: power/control unavailable"),
        }

        let interface = cdc_ncm_interface(&device.sysfs_path).or(device.interface.clone());
        let Some(interface) = interface else {
            println!("  cdc_ncm: missing network interface");
            continue;
        };
        match interface_ipv4(&interface) {
            Ok(host_ip) => {
                let camera_ip = camera_ip_from_host_ip(host_ip);
                println!("  cdc_ncm: interface={interface} host-ipv4={host_ip} camera={camera_ip}");
                let started = Instant::now();
                let client = GoProClient::new(camera_ip, host_ip);
                match client.camera_info() {
                    Ok(info) => println!(
                        "  http: reachable in {:.1} ms (model={}, firmware={})",
                        started.elapsed().as_secs_f64() * 1_000.0,
                        info.model_name.as_deref().unwrap_or("unknown"),
                        info.firmware_version.as_deref().unwrap_or("unknown")
                    ),
                    Err(err) => println!("  http: camera control port unreachable: {err}"),
                }
            }
            Err(err) => println!("  cdc_ncm: interface={interface} has no IPv4 address: {err}"),
        }
    }
}

fn cdc_ncm_interface(device_path: &Path) -> Option<String> {
    let mut candidates = Vec::new();
    collect_net_candidates(device_path, 4, &mut candidates);
    candidates
        .iter()
        .find(|(_, driver)| driver.as_deref() == Some("cdc_ncm"))
        .map(|(interface, _)| interface.clone())
}

fn collect_net_candidates(dir: &Path, depth: usize, out: &mut Vec<(String, Option<String>)>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "net" {
            if let Ok(net_entries) = fs::read_dir(&path)
                && let Some(interface) = net_entries.flatten().next()
            {
                out.push((
                    interface.file_name().to_string_lossy().into_owned(),
                    driver_name(dir),
                ));
            }
            continue;
        }
        if matches!(name.as_str(), "driver" | "subsystem" | "device") {
            continue;
        }
        if path.is_dir() {
            collect_net_candidates(&path, depth - 1, out);
        }
    }
}

fn driver_name(interface_path: &Path) -> Option<String> {
    let target = fs::read_link(interface_path.join("driver")).ok()?;
    target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

fn non_empty_env(name: &str) -> Option<PathBuf> {
    let value = std::env::var_os(name)?;
    if value.is_empty() {
        None
    } else {
        Some(PathBuf::from(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obs_plugin_path_uses_user_config_shape() {
        let Some(path) = obs_plugin_path() else {
            return;
        };
        let text = path.to_string_lossy();
        assert!(text.ends_with("obs-studio/plugins/obs-frameline/bin/64bit/obs-frameline.so"));
    }
}
