use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use frameline_frame::{AntiFlicker, StreamProtocol, WebcamFov, WebcamRes};
use frameline_proto::{Error, GoProClient, HyperSmooth};

struct MockServer {
    addr: SocketAddrV4,
    requests: Arc<Mutex<Vec<String>>>,
    handle: JoinHandle<()>,
}

impl MockServer {
    fn finish(self) -> Vec<String> {
        self.handle.join().expect("mock server thread panicked");
        self.requests.lock().unwrap().clone()
    }
}

fn spawn_mock(
    connections: usize,
    mut responder: impl FnMut(&str) -> String + Send + 'static,
) -> MockServer {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = match listener.local_addr().unwrap() {
        std::net::SocketAddr::V4(addr) => addr,
        std::net::SocketAddr::V6(_) => unreachable!("loopback listener is IPv4"),
    };
    let requests = Arc::new(Mutex::new(Vec::new()));
    let thread_requests = Arc::clone(&requests);
    let handle = std::thread::spawn(move || {
        for _ in 0..connections {
            let (mut stream, _) = listener.accept().expect("accept test connection");
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let request = read_request_head(&mut stream);
            thread_requests.lock().unwrap().push(request.clone());
            let response = responder(&request);
            stream.write_all(response.as_bytes()).unwrap();
        }
    });
    MockServer {
        addr,
        requests,
        handle,
    }
}

fn read_request_head(stream: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 2048];
    while !bytes.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut chunk).expect("read mock request");
        assert!(n > 0, "connection closed before HTTP headers completed");
        bytes.extend_from_slice(&chunk[..n]);
        assert!(bytes.len() < 16 * 1024, "test request too large");
    }
    String::from_utf8(bytes).unwrap()
}

fn request_lines(requests: &[String]) -> Vec<String> {
    requests
        .iter()
        .map(|request| request.lines().next().unwrap().to_string())
        .collect()
}

fn json_response(status: u16, reason: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn ok_json(body: &str) -> String {
    json_response(200, "OK", body)
}

fn client(server: &MockServer) -> GoProClient {
    GoProClient::with_camera_addr(server.addr, Ipv4Addr::LOCALHOST)
        .with_retry_backoff(Duration::ZERO)
        .with_connect_timeout(Duration::from_secs(1))
        .with_read_timeout(Duration::from_secs(1))
}

#[test]
fn rtsp_and_ts_start_paths_are_exactly_ordered() {
    let server = spawn_mock(4, |request| {
        let path = request.split_whitespace().nth(1).unwrap();
        match path {
            "/gopro/webcam/status" => ok_json("{\"error\":0,\"status\":0}"),
            "/gopro/webcam/start?res=12&fov=4&protocol=RTSP"
            | "/gopro/webcam/start?res=12&fov=4&port=8554&protocol=TS" => ok_json("{}"),
            _ => json_response(404, "Not Found", "{\"error\":1}"),
        }
    });

    let client = client(&server);
    client
        .start_webcam(WebcamRes::P1080, WebcamFov::Linear, StreamProtocol::Rtsp)
        .unwrap();
    client
        .start_webcam(WebcamRes::P1080, WebcamFov::Linear, StreamProtocol::Ts)
        .unwrap();

    assert_eq!(
        request_lines(&server.finish()),
        [
            "GET /gopro/webcam/status HTTP/1.1",
            "GET /gopro/webcam/start?res=12&fov=4&protocol=RTSP HTTP/1.1",
            "GET /gopro/webcam/status HTTP/1.1",
            "GET /gopro/webcam/start?res=12&fov=4&port=8554&protocol=TS HTTP/1.1",
        ]
    );
}

#[test]
fn idle_webcam_gets_one_start_stop_reset_before_real_start() {
    let server = spawn_mock(4, |request| {
        let path = request.split_whitespace().nth(1).unwrap();
        match path {
            "/gopro/webcam/status" => ok_json("{\n  \"error\": 0,\n  \"status\": 1\n}\n"),
            "/gopro/webcam/start?res=12&fov=4&protocol=RTSP" => ok_json("{\"error\":0}"),
            "/gopro/webcam/stop" => ok_json("{\"error\":0}"),
            _ => json_response(404, "Not Found", "{\"error\":1}"),
        }
    });

    client(&server)
        .start_webcam(WebcamRes::P1080, WebcamFov::Linear, StreamProtocol::Rtsp)
        .unwrap();

    assert_eq!(
        request_lines(&server.finish()),
        [
            "GET /gopro/webcam/status HTTP/1.1",
            "GET /gopro/webcam/start?res=12&fov=4&protocol=RTSP HTTP/1.1",
            "GET /gopro/webcam/stop HTTP/1.1",
            "GET /gopro/webcam/start?res=12&fov=4&protocol=RTSP HTTP/1.1",
        ]
    );
}

#[test]
fn cannot_capture_error_four_is_retried() {
    let mut starts = 0usize;
    let server = spawn_mock(3, move |request| {
        let path = request.split_whitespace().nth(1).unwrap();
        match path {
            "/gopro/webcam/status" => ok_json("{\"error\":0,\"status\":0}"),
            "/gopro/webcam/start?res=12&fov=4&protocol=RTSP" => {
                starts += 1;
                if starts == 1 {
                    json_response(500, "Internal Server Error", "{\n \"error\": 4\n}\n")
                } else {
                    ok_json("{\"error\":0}")
                }
            }
            _ => json_response(404, "Not Found", "{\"error\":1}"),
        }
    });

    client(&server)
        .start_webcam(WebcamRes::P1080, WebcamFov::Linear, StreamProtocol::Rtsp)
        .unwrap();

    let lines = request_lines(&server.finish());
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with("GET /gopro/webcam/start?"))
            .count(),
        2
    );
}

#[test]
fn cannot_capture_uses_initial_attempt_plus_three_retries() {
    let server = spawn_mock(5, |request| {
        let path = request.split_whitespace().nth(1).unwrap();
        match path {
            "/gopro/webcam/status" => ok_json("{\"error\":0,\"status\":0}"),
            "/gopro/webcam/start?res=12&fov=4&protocol=RTSP" => {
                json_response(500, "Internal Server Error", "{\"error\":4}")
            }
            _ => json_response(404, "Not Found", "{\"error\":1}"),
        }
    });

    let err = client(&server)
        .start_webcam(WebcamRes::P1080, WebcamFov::Linear, StreamProtocol::Rtsp)
        .expect_err("persistent error=4 must fail");
    assert!(err.is_err_cannot_capture());

    let lines = request_lines(&server.finish());
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with("GET /gopro/webcam/start?"))
            .count(),
        4
    );
}

#[test]
fn camera_state_parses_whitespace_json_and_telemetry_statuses() {
    let body = "{\n  \"status\": {\n    \"70\": 91,\n    \"6\": 0,\n    \"8\": 1,\n    \"10\": 0,\n    \"115\": 1,\n    \"116\": 0\n  },\n  \"settings\": {\n    \"134\": 2,\n    \"135\": 1\n  }\n}\n";
    let server = spawn_mock(1, move |_| json_response(200, "OK", body));

    let state = client(&server).camera_state().unwrap();
    assert_eq!(state.battery_percent(), Some(91));
    assert!(!state.overheating());
    assert!(state.system_busy());
    assert!(!state.encoding());
    assert!(state.usb_power_connected());
    assert!(!state.usb_controlled());
    assert_eq!(state.setting_value(134), Some(2));
    assert_eq!(state.setting_value(135), Some(1));

    let telemetry = state.telemetry();
    assert_eq!(telemetry.battery_percent, Some(91));
    assert!(telemetry.usb_power_connected);
    assert!(telemetry.system_busy);
    assert!(!telemetry.overheating);
    server.finish();
}

#[test]
fn http_parser_handles_chunked_transfer_encoding() {
    let body = "{\n \"version\": \"webcam-test\", \"error\": 0\n}\n";
    let split = 7;
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
        split,
        &body[..split],
        body.len() - split,
        &body[split..]
    );
    let server = spawn_mock(1, move |_| response.clone());

    let version = client(&server).webcam_version().unwrap();
    assert_eq!(version["version"], "webcam-test");
    assert_eq!(version["error"], 0);
    server.finish();
}

#[test]
fn http_parser_handles_close_delimited_body() {
    let body = "{\"version\":\"close-delimited\",\"error\":0}";
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}"
    );
    let server = spawn_mock(1, move |_| response.clone());

    let version = client(&server).webcam_version().unwrap();
    assert_eq!(version["version"], "close-delimited");
    server.finish();
}

#[test]
fn control_and_setting_paths_are_exact() {
    let server = spawn_mock(8, |_| ok_json("{\"error\":0}"));
    let client = client(&server);

    client.disable_wired_usb().unwrap();
    client.keep_alive().unwrap();
    client.set_anti_flicker(AntiFlicker::Hz50).unwrap();
    client.set_hypersmooth(HyperSmooth::On).unwrap();
    client.stop_webcam().unwrap();
    client.exit_webcam().unwrap();
    client.preview_webcam().unwrap();
    client.sleep_camera().unwrap();

    assert_eq!(
        request_lines(&server.finish()),
        [
            "GET /gopro/camera/control/wired_usb?p=0 HTTP/1.1",
            "GET /gopro/camera/keep_alive HTTP/1.1",
            "GET /gopro/camera/setting?setting=134&option=3 HTTP/1.1",
            "GET /gopro/camera/setting?setting=135&option=1 HTTP/1.1",
            "GET /gopro/webcam/stop HTTP/1.1",
            "GET /gopro/webcam/exit HTTP/1.1",
            "GET /gopro/webcam/preview HTTP/1.1",
            "GET /gp/gpControl/command/system/sleep HTTP/1.1",
        ]
    );
}

fn hero13_unsupported_anti_flicker() -> String {
    json_response(
        500,
        "Internal Server Error",
        "{\"error\":4,\"option_id\":2,\"setting_id\":134,\"supported_options\":[{\"display_name\":\"NTSC\",\"id\":0},{\"display_name\":\"PAL\",\"id\":1}]}",
    )
}

#[test]
fn hero13_anti_flicker_error_four_falls_back_hz60_to_ntsc_and_hz50_to_pal() {
    let server = spawn_mock(4, |request| {
        let path = request.split_whitespace().nth(1).unwrap();
        match path {
            "/gopro/camera/setting?setting=134&option=2"
            | "/gopro/camera/setting?setting=134&option=3" => hero13_unsupported_anti_flicker(),
            "/gopro/camera/setting?setting=134&option=0"
            | "/gopro/camera/setting?setting=134&option=1" => ok_json("{\"error\":0}"),
            _ => json_response(404, "Not Found", "{\"error\":1}"),
        }
    });

    let client = client(&server);
    client.set_anti_flicker(AntiFlicker::Hz60).unwrap();
    client.set_anti_flicker(AntiFlicker::Hz50).unwrap();

    assert_eq!(
        request_lines(&server.finish()),
        [
            "GET /gopro/camera/setting?setting=134&option=2 HTTP/1.1",
            "GET /gopro/camera/setting?setting=134&option=0 HTTP/1.1",
            "GET /gopro/camera/setting?setting=134&option=3 HTTP/1.1",
            "GET /gopro/camera/setting?setting=134&option=1 HTTP/1.1",
        ]
    );
}

#[test]
fn anti_flicker_non_cannot_capture_error_is_not_retried() {
    let server = spawn_mock(1, |_| {
        json_response(500, "Internal Server Error", "{\"error\":2}")
    });

    let err = client(&server)
        .set_anti_flicker(AntiFlicker::Hz60)
        .expect_err("non-4 setting errors must propagate");
    match err {
        Error::CameraCommand { error, .. } => assert_eq!(error, 2),
        other => panic!("expected CameraCommand, got {other:?}"),
    }

    assert_eq!(
        request_lines(&server.finish()),
        ["GET /gopro/camera/setting?setting=134&option=2 HTTP/1.1"]
    );
}
