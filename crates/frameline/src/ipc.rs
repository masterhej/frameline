use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use frameline_frame::{ControlRequest, ControlResponse};
use thiserror::Error;

const IPC_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Error)]
pub enum IpcError {
    #[error("IPC I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to serialize control request: {0}")]
    Serialize(serde_json::Error),
    #[error("daemon closed the control socket without a response")]
    EmptyResponse,
    #[error("failed to deserialize control response: {0}")]
    Deserialize(serde_json::Error),
}

fn runtime_socket(dir: Option<std::ffi::OsString>) -> Result<PathBuf, String> {
    dir.filter(|dir| !dir.is_empty())
        .map(|dir| PathBuf::from(dir).join("frameline.sock"))
        .ok_or_else(|| "XDG_RUNTIME_DIR is unset, specify --socket PATH".to_owned())
}

pub fn default_socket_path() -> Result<PathBuf, String> {
    runtime_socket(std::env::var_os("XDG_RUNTIME_DIR"))
}

/// Send one newline-delimited JSON request and read one newline-delimited response.
pub fn request(
    socket: &std::path::Path,
    request: &ControlRequest,
) -> Result<ControlResponse, IpcError> {
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(IPC_TIMEOUT))?;
    stream.set_write_timeout(Some(IPC_TIMEOUT))?;

    let mut line = serde_json::to_string(request).map_err(IpcError::Serialize)?;
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    stream.flush()?;

    let mut reader = BufReader::new(stream.try_clone()?);
    let mut response_line = String::new();
    if reader.read_line(&mut response_line)? == 0 {
        return Err(IpcError::EmptyResponse);
    }
    serde_json::from_str(response_line.trim_end()).map_err(IpcError::Deserialize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;

    use frameline_frame::{
        AntiFlicker, CameraTelemetry, DaemonStatus, GradeParams, StreamProtocol, WebcamFov,
        WebcamRes,
    };

    #[test]
    fn missing_or_empty_runtime_has_no_default_socket() {
        assert!(runtime_socket(None).unwrap_err().contains("--socket"));
        assert!(runtime_socket(Some("".into())).is_err());
        assert_eq!(
            runtime_socket(Some("run".into())).unwrap(),
            PathBuf::from("run/frameline.sock")
        );
    }

    static NEXT_SOCKET: AtomicU64 = AtomicU64::new(0);

    fn test_socket_path() -> PathBuf {
        let seq = NEXT_SOCKET.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "frameline-cli-test-{}-{}-{seq}.sock",
            std::process::id(),
            frameline_frame::monotonic_ns()
        ))
    }

    fn sample_status() -> DaemonStatus {
        DaemonStatus {
            camera_state: "streaming".to_string(),
            output_state: "active".to_string(),
            active_slate: None,
            generation: 7,
            pipewire_consumers: 1,
            obs_plugin_consumers: 1,
            v4l2_consumers: 0,
            privacy: false,
            always_on: true,
            protocol: StreamProtocol::Rtsp,
            res: WebcamRes::P1080,
            fov: WebcamFov::Linear,
            anti_flicker: AntiFlicker::Hz60,
            gpu_device: Some("renderD128".to_string()),
            backend: "vulkan".to_string(),
            grade: GradeParams::default(),
            telemetry: CameraTelemetry::default(),
            stats: Default::default(),
        }
    }

    fn serve_one(
        path: PathBuf,
        expected: ControlRequest,
        response: ControlResponse,
    ) -> thread::JoinHandle<()> {
        let listener = UnixListener::bind(path).unwrap();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            let received: ControlRequest = serde_json::from_str(line.trim_end()).unwrap();
            assert_eq!(received, expected);
            let mut out = serde_json::to_string(&response).unwrap();
            out.push('\n');
            stream.write_all(out.as_bytes()).unwrap();
        })
    }

    fn roundtrip(request: ControlRequest, response: ControlResponse) {
        let path = test_socket_path();
        let server = serve_one(path.clone(), request.clone(), response.clone());
        let received = request_once_for_test(&path, &request);
        assert_eq!(received, response);
        server.join().unwrap();
        let _ = std::fs::remove_file(path);
    }

    fn request_once_for_test(path: &std::path::Path, req: &ControlRequest) -> ControlResponse {
        request(path, req).unwrap()
    }

    #[test]
    fn unix_socket_roundtrips_status_privacy_set_and_stop() {
        roundtrip(
            ControlRequest::Status,
            ControlResponse::Status {
                status: sample_status(),
            },
        );
        roundtrip(
            ControlRequest::SetPrivacy { enabled: true },
            ControlResponse::Ack {
                message: "privacy enabled".to_string(),
            },
        );
        roundtrip(
            ControlRequest::TogglePrivacy,
            ControlResponse::Ack {
                message: "privacy toggled".to_string(),
            },
        );
        roundtrip(
            ControlRequest::SetGrade {
                params: GradeParams {
                    zoom: 1.2,
                    pan_x: -0.2,
                    rotate_deg: 90,
                    mirror: true,
                    ..GradeParams::default()
                },
            },
            ControlResponse::Ack {
                message: "grade updated".to_string(),
            },
        );
        roundtrip(
            ControlRequest::SetCamera {
                res: Some(WebcamRes::P1080),
                fov: Some(WebcamFov::Linear),
                protocol: Some(StreamProtocol::Ts),
                anti_flicker: Some(AntiFlicker::Hz50),
            },
            ControlResponse::Ack {
                message: "camera updated".to_string(),
            },
        );
        roundtrip(
            ControlRequest::Shutdown,
            ControlResponse::Ack {
                message: "shutting down".to_string(),
            },
        );
    }

    #[test]
    fn malformed_response_is_reported() {
        let path = test_socket_path();
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.write_all(b"not-json\n").unwrap();
        });
        assert!(matches!(
            request(&path, &ControlRequest::Status),
            Err(IpcError::Deserialize(_))
        ));
        server.join().unwrap();
        let _ = std::fs::remove_file(path);
    }
}
