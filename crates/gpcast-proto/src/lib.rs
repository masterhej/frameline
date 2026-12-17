//! Open GoPro HTTP 2.0 protocol support for USB-attached GoPro cameras.
//!
//! This crate intentionally uses only blocking standard-library I/O. Camera control
//! is serialized by the daemon's control thread, so a small exact HTTP/1.1 client is
//! preferable to pulling in an asynchronous HTTP stack.

pub mod client;
pub mod discovery;
pub mod error;
pub mod http;
pub mod state;

pub use client::{GoProClient, HyperSmooth, WEBCAM_STATUS_IDLE};
pub use discovery::{
    GOPRO_USB_VENDOR_ID, UsbCameraDevice, UsbCameraNetwork, camera_ip_from_host_ip,
    discover_devices, discover_devices_in, discover_networks, ensure_nmcli_auto_connect,
    interface_ipv4,
};
pub use error::{Error, Result};
pub use http::{BlockingHttpClient, HttpResponse};
pub use state::{CameraInfo, CameraState};
