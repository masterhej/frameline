use std::fs;
use std::io;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::{Error, Result};

pub const GOPRO_USB_VENDOR_ID: &str = "2672";
pub const SYSFS_USB_DEVICES: &str = "/sys/bus/usb/devices";

/// USB device and CDC-NCM metadata discovered below sysfs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbCameraDevice {
    pub sysfs_path: PathBuf,
    pub id_product: Option<String>,
    pub interface: Option<String>,
    pub product: Option<String>,
    pub serial_number: Option<String>,
    pub power_control: Option<String>,
}

impl UsbCameraDevice {
    /// Resolve the live host-side IPv4 address and derive the camera control IP.
    pub fn resolve_network(&self) -> Result<UsbCameraNetwork> {
        let interface = self
            .interface
            .clone()
            .ok_or_else(|| Error::InvalidInput("GoPro USB device has no CDC-NCM net interface".into()))?;
        let host_ipv4 = interface_ipv4(&interface)?;
        let camera_ipv4 = camera_ip_from_host_ip(host_ipv4);
        Ok(UsbCameraNetwork {
            device: self.clone(),
            interface,
            host_ipv4,
            camera_ipv4,
        })
    }
}

/// Fully resolved USB network endpoint.
///
/// The camera control plane always uses the host prefix with final octet `.51`;
/// the host DHCP address itself may be `.50`, `.53`, or another address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbCameraNetwork {
    pub device: UsbCameraDevice,
    pub interface: String,
    pub host_ipv4: Ipv4Addr,
    pub camera_ipv4: Ipv4Addr,
}

impl UsbCameraNetwork {
    /// Create or activate a NetworkManager profile for this interface with
    /// `ipv4.never-default yes` so camera traffic never changes the host default route.
    pub fn ensure_nmcli_auto_connect(&self) -> Result<()> {
        ensure_nmcli_auto_connect(&self.interface)
    }
}

/// Scan the system sysfs USB device directory for GoPro devices (`idVendor == 2672`).
pub fn discover_devices() -> Result<Vec<UsbCameraDevice>> {
    discover_devices_in(Path::new(SYSFS_USB_DEVICES))
}

/// Testable implementation of the sysfs scan, rooted at a directory shaped like
/// `/sys/bus/usb/devices`.
pub fn discover_devices_in(sysfs_root: &Path) -> Result<Vec<UsbCameraDevice>> {
    let mut devices = Vec::new();
    let entries = match fs::read_dir(sysfs_root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(devices),
        Err(err) => return Err(err.into()),
    };

    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let vendor = match optional_trimmed(&path.join("idVendor"))? {
            Some(vendor) => vendor,
            None => continue,
        };
        if !vendor.eq_ignore_ascii_case(GOPRO_USB_VENDOR_ID) {
            continue;
        }

        devices.push(UsbCameraDevice {
            id_product: optional_trimmed(&path.join("idProduct"))?,
            interface: find_cdc_ncm_interface(&path),
            product: optional_trimmed(&path.join("product"))?,
            serial_number: optional_trimmed(&path.join("serial"))?,
            power_control: optional_trimmed(&path.join("power").join("control"))?,
            sysfs_path: path,
        });
    }
    devices.sort_by(|a, b| a.sysfs_path.cmp(&b.sysfs_path));
    Ok(devices)
}

/// Resolve all currently enumerable GoPro USB network endpoints.
///
/// Devices whose NetworkManager profile is still down (and therefore have no host
/// IPv4 yet) are omitted here but remain visible through [`discover_devices`].
pub fn discover_networks() -> Result<Vec<UsbCameraNetwork>> {
    let mut out = Vec::new();
    for device in discover_devices()? {
        if let Ok(network) = device.resolve_network() {
            out.push(network);
        }
    }
    Ok(out)
}

/// Compute the OpenGoPro camera address from the host USB-network address.
pub fn camera_ip_from_host_ip(host: Ipv4Addr) -> Ipv4Addr {
    let mut octets = host.octets();
    octets[3] = 51;
    Ipv4Addr::from(octets)
}

/// Return the first IPv4 address assigned to `interface` using `getifaddrs(3)`.
pub fn interface_ipv4(interface: &str) -> Result<Ipv4Addr> {
    if interface.is_empty() || interface.len() >= libc::IFNAMSIZ {
        return Err(Error::InvalidInput(format!(
            "invalid network interface name {interface:?}"
        )));
    }

    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `head` is valid writable memory; getifaddrs initializes it on success.
    let rc = unsafe { libc::getifaddrs(&mut head) };
    if rc != 0 {
        return Err(io::Error::last_os_error().into());
    }
    let guard = IfAddrsGuard(head);

    let mut cursor = guard.0;
    while !cursor.is_null() {
        // SAFETY: `cursor` is part of the live getifaddrs linked list.
        let ifa = unsafe { &*cursor };
        if !ifa.ifa_addr.is_null() {
            // SAFETY: `ifa_addr` is a valid sockaddr while the list is alive.
            let family = unsafe { (*ifa.ifa_addr).sa_family } as i32;
            if family == libc::AF_INET {
                // SAFETY: The interface name returned by getifaddrs is NUL-terminated.
                let name = unsafe { std::ffi::CStr::from_ptr(ifa.ifa_name) };
                if name.to_bytes() == interface.as_bytes() {
                    // SAFETY: The address family was checked before the cast.
                    let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                    let octets = sin.sin_addr.s_addr.to_ne_bytes();
                    let ip = Ipv4Addr::from(octets);
                    if !ip.is_unspecified() {
                        return Ok(ip);
                    }
                }
            }
        }
        cursor = ifa.ifa_next;
    }

    Err(Error::NoIpv4Address(interface.to_string()))
}

struct IfAddrsGuard(*mut libc::ifaddrs);

impl Drop for IfAddrsGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: This list was allocated by getifaddrs and is freed exactly once.
            unsafe { libc::freeifaddrs(self.0) };
        }
    }
}

fn optional_trimmed(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text.trim().to_string())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn driver_name(interface_path: &Path) -> Option<String> {
    let target = fs::read_link(interface_path.join("driver")).ok()?;
    target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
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
            if let Ok(net_entries) = fs::read_dir(&path) {
                if let Some(iface) = net_entries.flatten().next() {
                    out.push((
                        iface.file_name().to_string_lossy().into_owned(),
                        driver_name(dir),
                    ));
                }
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

fn find_cdc_ncm_interface(device_path: &Path) -> Option<String> {
    let mut candidates = Vec::new();
    collect_net_candidates(device_path, 4, &mut candidates);
    candidates
        .iter()
        .find(|(_, driver)| driver.as_deref() == Some("cdc_ncm"))
        .or_else(|| candidates.first())
        .map(|(iface, _)| iface.clone())
}

fn nmcli_output(args: &[&str]) -> Result<std::process::Output> {
    Command::new("nmcli")
        .args(args)
        .output()
        .map_err(|err| Error::Nmcli(format!("failed to execute nmcli: {err}")))
}

fn require_nmcli_success(action: &str, output: std::process::Output) -> Result<()> {
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let detail = if stderr.is_empty() { stdout } else { stderr };
    Err(Error::Nmcli(format!(
        "{action} failed with status {}: {detail}",
        output.status
    )))
}

/// Create or activate an idempotent NetworkManager profile named `frameline-<iface>`.
///
/// The profile uses DHCP and explicitly sets `ipv4.never-default yes`, preventing
/// the point-to-point camera network from replacing the host's default route.
pub fn ensure_nmcli_auto_connect(interface: &str) -> Result<()> {
    if interface.is_empty()
        || interface.len() >= libc::IFNAMSIZ
        || interface.chars().any(char::is_whitespace)
        || interface.contains('/')
    {
        return Err(Error::InvalidInput(format!(
            "invalid network interface name {interface:?}"
        )));
    }

    let connection = format!("frameline-{interface}");
    let exists = nmcli_output(&["connection", "show", &connection])?.status.success();
    if !exists {
        let output = nmcli_output(&[
            "connection",
            "add",
            "type",
            "ethernet",
            "ifname",
            interface,
            "con-name",
            &connection,
            "ipv4.method",
            "auto",
            "ipv4.never-default",
            "yes",
        ])?;
        require_nmcli_success("create NetworkManager connection", output)?;
    }

    let output = nmcli_output(&[
        "connection",
        "modify",
        &connection,
        "connection.interface-name",
        interface,
        "ipv4.method",
        "auto",
        "ipv4.never-default",
        "yes",
    ])?;
    require_nmcli_success("configure NetworkManager connection", output)?;

    let output = nmcli_output(&nmcli_connection_up_args(&connection))?;
    require_nmcli_success("activate NetworkManager connection", output)
}

fn nmcli_connection_up_args(connection: &str) -> Vec<&str> {
    vec!["--wait", "10", "connection", "up", connection]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nmcli_connection_up_uses_bounded_wait() {
        assert_eq!(
            nmcli_connection_up_args("frameline-usbeth0"),
            ["--wait", "10", "connection", "up", "frameline-usbeth0"]
        );
    }
}
