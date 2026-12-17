use std::collections::BTreeMap;

use frameline_frame::CameraTelemetry;
use serde_json::Value;

use crate::error::{Error, Result};

pub const STATUS_OVERHEAT: u32 = 6;
pub const STATUS_BUSY: u32 = 8;
pub const STATUS_ENCODING: u32 = 10;
pub const STATUS_BATTERY_PERCENT: u32 = 70;
pub const STATUS_USB_CONNECTED: u32 = 115;
pub const STATUS_USB_CONTROLLED: u32 = 116;

/// Parsed `/gopro/camera/state` response.
///
/// Open GoPro encodes status and setting IDs as decimal string keys. Numeric maps
/// are retained verbatim so callers can inspect IDs that are not yet modeled here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraState {
    pub status: BTreeMap<String, i64>,
    pub settings: BTreeMap<String, i64>,
}

impl CameraState {
    pub fn from_json(value: &Value) -> Result<Self> {
        let root = value
            .as_object()
            .ok_or(Error::MissingField("state object"))?;
        let status = parse_numeric_map(root.get("status"), "status")?;
        let settings = parse_numeric_map(root.get("settings"), "settings")?;
        Ok(Self { status, settings })
    }

    pub fn status_value(&self, id: u32) -> Option<i64> {
        self.status.get(&id.to_string()).copied()
    }

    pub fn setting_value(&self, id: u32) -> Option<i64> {
        self.settings.get(&id.to_string()).copied()
    }

    /// Status 70: battery percentage.
    pub fn battery_percent(&self) -> Option<u8> {
        self.status_value(STATUS_BATTERY_PERCENT)
            .and_then(|value| u8::try_from(value).ok())
            .filter(|value| *value <= 100)
    }

    /// Status 6: nonzero while the camera is overheating.
    pub fn overheating(&self) -> bool {
        self.status_value(STATUS_OVERHEAT).is_some_and(|v| v != 0)
    }

    /// Status 8: nonzero while the camera system is busy.
    pub fn system_busy(&self) -> bool {
        self.status_value(STATUS_BUSY).is_some_and(|v| v != 0)
    }

    /// Status 10: nonzero while video encoding is active.
    pub fn encoding(&self) -> bool {
        self.status_value(STATUS_ENCODING).is_some_and(|v| v != 0)
    }

    /// Status 115: nonzero while USB power/data is connected.
    pub fn usb_power_connected(&self) -> bool {
        self.status_value(STATUS_USB_CONNECTED)
            .is_some_and(|v| v != 0)
    }

    /// Status 116: nonzero while USB control is active.
    pub fn usb_controlled(&self) -> bool {
        self.status_value(STATUS_USB_CONTROLLED)
            .is_some_and(|v| v != 0)
    }

    /// Convert camera state into the shared daemon telemetry representation.
    pub fn telemetry(&self) -> CameraTelemetry {
        CameraTelemetry {
            battery_percent: self.battery_percent(),
            usb_power_connected: self.usb_power_connected(),
            overheating: self.overheating(),
            system_busy: self.system_busy(),
            ..CameraTelemetry::default()
        }
    }
}

/// Parsed `/gopro/camera/info` response with the original JSON preserved.
#[derive(Debug, Clone, PartialEq)]
pub struct CameraInfo {
    pub model_name: Option<String>,
    pub firmware_version: Option<String>,
    pub serial_number: Option<String>,
    pub raw: Value,
}

impl CameraInfo {
    pub fn from_json(value: Value) -> Self {
        let model_name = find_string(
            &value,
            &["model_name", "model", "camera_model", "camera_name"],
        );
        let firmware_version = find_string(
            &value,
            &["firmware_version", "firmware", "version", "software_version"],
        );
        let serial_number = find_string(
            &value,
            &["serial_number", "serial", "camera_serial_number"],
        );
        Self {
            model_name,
            firmware_version,
            serial_number,
            raw: value,
        }
    }
}

pub(crate) fn json_value_as_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_u64().and_then(|v| i64::try_from(v).ok()))
            .or_else(|| number.as_f64().map(|v| v as i64)),
        Value::Bool(v) => Some(i64::from(*v)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn parse_numeric_map(value: Option<&Value>, field: &'static str) -> Result<BTreeMap<String, i64>> {
    let Some(value) = value else {
        return Err(Error::MissingField(field));
    };
    let object = value.as_object().ok_or(Error::MissingField(field))?;
    let mut out = BTreeMap::new();
    for (key, value) in object {
        if let Some(number) = json_value_as_i64(value) {
            out.insert(key.clone(), number);
        }
    }
    Ok(out)
}

fn find_string(value: &Value, keys: &[&str]) -> Option<String> {
    match value {
        Value::Object(map) => {
            for key in keys {
                if let Some(found) = map.get(*key).and_then(Value::as_str) {
                    return Some(found.to_string());
                }
            }
            map.values().find_map(|nested| find_string(nested, keys))
        }
        Value::Array(items) => items.iter().find_map(|nested| find_string(nested, keys)),
        _ => None,
    }
}
