use std::fs;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use frameline_proto::{camera_ip_from_host_ip, discover_devices_in};

struct TempTree(PathBuf);

impl TempTree {
    fn new() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "frameline-proto-discovery-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
#[test]
fn sysfs_discovery_finds_gopro_cdc_ncm_metadata() {
    use std::os::unix::fs::symlink;

    let temp = TempTree::new();
    let device = temp.0.join("1-2");
    let usb_interface = device.join("1-2:1.0");
    fs::create_dir_all(usb_interface.join("net").join("usbeth0")).unwrap();
    fs::create_dir_all(device.join("power")).unwrap();
    fs::write(device.join("idVendor"), "2672\n").unwrap();
    fs::write(device.join("idProduct"), "0059\n").unwrap();
    fs::write(device.join("product"), "HERO13 Black\n").unwrap();
    fs::write(device.join("serial"), "C3500000000000\n").unwrap();
    fs::write(device.join("power").join("control"), "on\n").unwrap();
    symlink("../cdc_ncm", usb_interface.join("driver")).unwrap();

    let devices = discover_devices_in(&temp.0).unwrap();
    assert_eq!(devices.len(), 1);
    let device = &devices[0];
    assert_eq!(device.id_product.as_deref(), Some("0059"));
    assert_eq!(device.interface.as_deref(), Some("usbeth0"));
    assert_eq!(device.product.as_deref(), Some("HERO13 Black"));
    assert_eq!(device.serial_number.as_deref(), Some("C3500000000000"));
    assert_eq!(device.power_control.as_deref(), Some("on"));
}

#[cfg(unix)]
#[test]
fn sysfs_discovery_ignores_non_gopro_vendor_ids() {
    let temp = TempTree::new();
    let device = temp.0.join("1-9");
    fs::create_dir_all(&device).unwrap();
    fs::write(device.join("idVendor"), "046d\n").unwrap();

    assert!(discover_devices_in(&temp.0).unwrap().is_empty());
}

#[test]
fn camera_ip_replaces_only_final_host_octet() {
    assert_eq!(
        camera_ip_from_host_ip(Ipv4Addr::new(172, 29, 151, 53)),
        Ipv4Addr::new(172, 29, 151, 51)
    );
    assert_eq!(
        camera_ip_from_host_ip(Ipv4Addr::new(172, 29, 151, 50)),
        Ipv4Addr::new(172, 29, 151, 51)
    );
}
