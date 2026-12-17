use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use frameline_frame::AccessUnit;

use crate::error::Error;
use crate::rtp::RtpH264Depacketizer;
use crate::sps::SpsInfo;

/// RTSP/TCP interleaved client (RFC 2326 + RTP/AVP/TCP).
///
/// `connect` dials TCP port 554 with the socket bound to the host's local IPv4
/// address. [`RtspTcpClient::start`] sends DESCRIBE, SETUP for the video track
/// only (`Transport: RTP/AVP/TCP;unicast;interleaved=0-1`), then PLAY.
/// Channel 0 RTP is fed to [`RtpH264Depacketizer`]. [`RtspTcpClient::teardown`]
/// sends TEARDOWN.
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_RESPONSE_BYTES: usize = 1_048_576;

pub struct RtspTcpClient {
    stream: TcpStream,
    read_timeout: Mutex<Option<Duration>>,
    url: String,
    cseq: u32,
    buf: Vec<u8>,
    control_url: Option<String>,
    session: Option<String>,
    playing: bool,
    depacketizer: RtpH264Depacketizer,
}

struct RtspResponse {
    body: String,
    content_base: Option<String>,
    session: Option<String>,
}

impl RtspTcpClient {
    /// Connect to `camera_ip:554`, binding the local socket to `local_ip`.
    pub fn connect(camera_ip: Ipv4Addr, local_ip: Ipv4Addr) -> Result<Self, Error> {
        Self::connect_with_timeout(camera_ip, local_ip, DEFAULT_CONNECT_TIMEOUT)
    }

    /// Connect to `camera_ip:554` with a bounded TCP connect timeout.
    pub fn connect_with_timeout(
        camera_ip: Ipv4Addr,
        local_ip: Ipv4Addr,
        timeout: Duration,
    ) -> Result<Self, Error> {
        Self::connect_at_timeout(
            SocketAddr::V4(SocketAddrV4::new(camera_ip, 554)),
            local_ip,
            "/live",
            timeout,
        )
    }

    /// Connect to `remote` (any port) bound to `local_ip`. `path` is the RTSP path.
    pub fn connect_at(remote: SocketAddr, local_ip: Ipv4Addr, path: &str) -> Result<Self, Error> {
        Self::connect_at_timeout(remote, local_ip, path, DEFAULT_CONNECT_TIMEOUT)
    }

    /// Connect to `remote` with a bounded TCP connect timeout.
    pub fn connect_at_timeout(
        remote: SocketAddr,
        local_ip: Ipv4Addr,
        path: &str,
        timeout: Duration,
    ) -> Result<Self, Error> {
        let stream = connect_bound_v4(remote, local_ip, timeout)?;
        stream.set_nodelay(true)?;
        let path = if path.starts_with('/') {
            path.to_string()
        } else {
            format!("/{path}")
        };
        let url = match remote {
            SocketAddr::V4(addr) => format!("rtsp://{}:{}{path}", addr.ip(), addr.port()),
            SocketAddr::V6(addr) => format!("rtsp://[{}]:{}{path}", addr.ip(), addr.port()),
        };
        Ok(Self {
            stream,
            read_timeout: Mutex::new(None),
            url,
            cseq: 1,
            buf: Vec::new(),
            control_url: None,
            session: None,
            playing: false,
            depacketizer: RtpH264Depacketizer::new(),
        })
    }

    pub fn set_timeout(&self, timeout: Option<Duration>) -> Result<(), Error> {
        self.stream.set_read_timeout(timeout)?;
        self.stream.set_write_timeout(timeout)?;
        *self.read_timeout.lock().expect("read timeout mutex poisoned") = timeout;
        Ok(())
    }

    pub fn local_addr(&self) -> Result<SocketAddr, Error> {
        Ok(self.stream.local_addr()?)
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn sps_info(&self) -> Option<&SpsInfo> {
        self.depacketizer.sps_info()
    }

    pub fn set_generation(&mut self, generation: u64) {
        self.depacketizer.set_generation(generation);
    }

    pub fn cached_sps(&self) -> Option<&[u8]> {
        self.depacketizer.cached_sps()
    }

    pub fn cached_pps(&self) -> Option<&[u8]> {
        self.depacketizer.cached_pps()
    }

    /// DESCRIBE, SETUP video track 0 only, then PLAY.
    pub fn start(&mut self) -> Result<(), Error> {
        self.describe()?;
        self.setup_track0()?;
        self.play()?;
        Ok(())
    }

    pub fn describe(&mut self) -> Result<(), Error> {
        let url = self.url.clone();
        let resp = self.request("DESCRIBE", &url, &[("Accept", "application/sdp")])?;
        let base = resp.content_base.unwrap_or_else(|| self.url.clone());
        let control = video_control(&resp.body)
            .ok_or_else(|| Error::Rtsp("SDP has no video a=control".into()))?;
        self.control_url = Some(join_control(&base, &control));
        Ok(())
    }

    pub fn setup_track0(&mut self) -> Result<(), Error> {
        let url = self
            .control_url
            .clone()
            .ok_or_else(|| Error::Rtsp("SETUP before DESCRIBE".into()))?;
        let resp = self.request(
            "SETUP",
            &url,
            &[("Transport", "RTP/AVP/TCP;unicast;interleaved=0-1")],
        )?;
        let session = resp
            .session
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::Rtsp("SETUP missing Session".into()))?;
        self.session = Some(session);
        Ok(())
    }

    pub fn play(&mut self) -> Result<(), Error> {
        let session = self
            .session
            .clone()
            .ok_or_else(|| Error::Rtsp("PLAY missing Session".into()))?;
        let url = self.url.clone();
        self.request(
            "PLAY",
            &url,
            &[("Session", session.as_str()), ("Range", "npt=0.000-")],
        )?;
        self.playing = true;
        Ok(())
    }

    pub fn teardown(&mut self) -> Result<(), Error> {
        let session = self
            .session
            .clone()
            .ok_or_else(|| Error::Rtsp("TEARDOWN missing Session".into()))?;
        let url = self.url.clone();
        self.request("TEARDOWN", &url, &[("Session", session.as_str())])?;
        self.playing = false;
        Ok(())
    }

    /// Read interleaved TCP until one channel-0 access unit is complete.
    ///
    /// A configured read timeout is an overall deadline for the assembled access
    /// unit, not merely a timeout for each individual socket read.
    pub fn read_access_unit(&mut self) -> Result<AccessUnit, Error> {
        let timeout = *self.read_timeout.lock().expect("read timeout mutex poisoned");
        let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
        self.read_access_unit_inner(deadline)
    }

    /// Read one channel-0 access unit, returning `TimedOut` once `deadline` passes.
    pub fn read_access_unit_deadline(&mut self, deadline: Instant) -> Result<AccessUnit, Error> {
        self.read_access_unit_inner(Some(deadline))
    }

    fn read_access_unit_inner(&mut self, deadline: Option<Instant>) -> Result<AccessUnit, Error> {
        if !self.playing {
            return Err(Error::Rtsp("PLAY has not completed".into()));
        }
        loop {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err(timed_out("timed out waiting for a complete access unit"));
            }
            let (channel, packet) = self.read_interleaved(deadline)?;
            if channel != 0 {
                continue;
            }
            if let Some(au) = self.depacketizer.push(&packet)? {
                return Ok(au);
            }
        }
    }

    fn request(
        &mut self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<RtspResponse, Error> {
        let cseq = self.cseq;
        self.cseq = self.cseq.saturating_add(1);
        let mut msg = format!("{method} {url} RTSP/1.0\r\nCSeq: {cseq}\r\nUser-Agent: frameline\r\n");
        for (name, value) in headers {
            msg.push_str(name);
            msg.push_str(": ");
            msg.push_str(value);
            msg.push_str("\r\n");
        }
        msg.push_str("\r\n");
        self.stream.write_all(msg.as_bytes())?;
        let resp = self.read_response()?;
        Ok(resp)
    }

    fn read_response(&mut self) -> Result<RtspResponse, Error> {
        loop {
            // Active streaming delivers '$' RTP/RTCP frames on the same TCP
            // connection. Drop any that arrive ahead of the status line so
            // TEARDOWN (and any other request) is not parsed out of media.
            if self.buf.first() == Some(&b'$') {
                if self.take_interleaved()?.is_some() {
                    continue;
                }
                self.read_more()?;
                continue;
            }
            if self.buf.len() > MAX_RESPONSE_BYTES {
                return Err(Error::Rtsp("response too large".into()));
            }
            if let Some(header_at) = find_header_end(&self.buf) {
                let header_len = header_at + 4;
                let header_text = String::from_utf8_lossy(&self.buf[..header_len]).into_owned();
                let content_len = content_length(&header_text)?;
                let total = checked_response_len(header_len, content_len)?;
                if self.buf.len() >= total {
                    let body = self.buf[header_len..total].to_vec();
                    self.buf.drain(..total);
                    return parse_response(&header_text, body);
                }
            }
            self.read_more()?;
        }
    }

    fn read_interleaved(&mut self, deadline: Option<Instant>) -> Result<(u8, Vec<u8>), Error> {
        loop {
            if let Some(frame) = self.take_interleaved()? {
                return Ok(frame);
            }
            if self.buf.first().is_some_and(|byte| *byte != b'$') {
                return Err(Error::Rtsp("expected '$' interleaved frame".into()));
            }
            self.read_more_deadline(deadline)?;
        }
    }

    /// Remove one complete `$` | channel | length | data frame from `buf`.
    /// `Ok(None)` when the buffer does not start with a full frame yet.
    fn take_interleaved(&mut self) -> Result<Option<(u8, Vec<u8>)>, Error> {
        if self.buf.first() != Some(&b'$') {
            return Ok(None);
        }
        if self.buf.len() < 4 {
            return Ok(None);
        }
        let channel = self.buf[1];
        let len = usize::from(u16::from_be_bytes([self.buf[2], self.buf[3]]));
        let total = 4 + len;
        if self.buf.len() < total {
            return Ok(None);
        }
        let data = self.buf[4..total].to_vec();
        self.buf.drain(..total);
        Ok(Some((channel, data)))
    }

    fn read_more(&mut self) -> Result<(), Error> {
        self.read_more_deadline(None)
    }

    fn read_more_deadline(&mut self, deadline: Option<Instant>) -> Result<(), Error> {
        if let Some(deadline) = deadline {
            wait_readable(self.stream.as_raw_fd(), deadline)?;
        }
        let mut tmp = [0u8; 4096];
        let n = loop {
            match self.stream.read(&mut tmp) {
                Ok(n) => break n,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err.into()),
            }
        };
        if n == 0 {
            return Err(Error::Rtsp("connection closed".into()));
        }
        self.buf.extend_from_slice(&tmp[..n]);
        Ok(())
    }
}

/// Dial `remote` from a TCP socket bound to `local_ip` port 0.
fn connect_bound_v4(
    remote: SocketAddr,
    local_ip: Ipv4Addr,
    timeout: Duration,
) -> Result<TcpStream, Error> {
    let SocketAddr::V4(remote) = remote else {
        return Err(Error::Rtsp("RTSP client dials IPv4 only".into()));
    };
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if fd < 0 {
        return Err(Error::Io(std::io::Error::last_os_error()));
    }
    // SAFETY: `fd` is a newly created socket, and `TcpStream` closes it on drop.
    let stream = unsafe { TcpStream::from_raw_fd(fd) };
    let local = libc::sockaddr_in {
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: 0,
        sin_addr: libc::in_addr {
            s_addr: u32::from(local_ip).to_be(),
        },
        sin_zero: [0; 8],
    };
    let rc = unsafe {
        libc::bind(
            stream.as_raw_fd(),
            &local as *const libc::sockaddr_in as *const libc::sockaddr,
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    if rc != 0 {
        return Err(Error::Io(std::io::Error::last_os_error()));
    }
    let peer = libc::sockaddr_in {
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: remote.port().to_be(),
        sin_addr: libc::in_addr {
            s_addr: u32::from(*remote.ip()).to_be(),
        },
        sin_zero: [0; 8],
    };
    let rc = unsafe {
        libc::connect(
            stream.as_raw_fd(),
            &peer as *const libc::sockaddr_in as *const libc::sockaddr,
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EINPROGRESS) {
            return Err(Error::Io(err));
        }
        poll_connect(stream.as_raw_fd(), timeout)?;
    }

    // SAFETY: Reading and then modifying this socket's valid file status flags.
    let flags = unsafe { libc::fcntl(stream.as_raw_fd(), libc::F_GETFL) };
    if flags < 0 {
        return Err(Error::Io(std::io::Error::last_os_error()));
    }
    // SAFETY: Same as above; clears only O_NONBLOCK so the std stream is blocking.
    let rc = unsafe { libc::fcntl(stream.as_raw_fd(), libc::F_SETFL, flags & !libc::O_NONBLOCK) };
    if rc != 0 {
        return Err(Error::Io(std::io::Error::last_os_error()));
    }
    Ok(stream)
}

fn timed_out(message: &'static str) -> Error {
    Error::Io(std::io::Error::new(std::io::ErrorKind::TimedOut, message))
}

fn wait_readable(fd: i32, deadline: Instant) -> std::io::Result<()> {
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "timed out waiting for RTSP socket",
            ));
        }
        let remaining = deadline - now;
        let millis = remaining.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` is valid for one descriptor and poll does not retain it.
        let rc = unsafe { libc::poll(&mut pfd, 1, millis) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if rc == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "timed out waiting for RTSP socket",
            ));
        }
        if pfd.revents & libc::POLLNVAL != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid RTSP socket",
            ));
        }
        if pfd.revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP) != 0 {
            return Ok(());
        }
    }
}

fn poll_connect(fd: i32, timeout: Duration) -> std::io::Result<()> {
    let started = Instant::now();
    loop {
        let elapsed = started.elapsed();
        if elapsed >= timeout {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "timed out connecting to RTSP server",
            ));
        }
        let remaining = timeout - elapsed;
        let millis = remaining.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: `pfd` is valid for one descriptor and poll does not retain it.
        let rc = unsafe { libc::poll(&mut pfd, 1, millis) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if rc == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "timed out connecting to RTSP server",
            ));
        }

        let mut socket_error: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: `socket_error` is valid writable memory and `len` describes it.
        let rc = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                (&mut socket_error as *mut libc::c_int).cast(),
                &mut len,
            )
        };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        if socket_error == 0 {
            return Ok(());
        }
        return Err(std::io::Error::from_raw_os_error(socket_error));
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|window| window == b"\r\n\r\n")
}

fn content_length(header_text: &str) -> Result<usize, Error> {
    let mut content_len = None;
    for line in header_text.lines() {
        if let Some((name, value)) = line.split_once(':') {
            if !name.eq_ignore_ascii_case("Content-Length") {
                continue;
            }
            let digits = value.trim();
            if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(Error::Rtsp(format!("invalid Content-Length {digits:?}")));
            }
            let parsed = digits
                .parse::<usize>()
                .map_err(|_| Error::Rtsp(format!("invalid Content-Length {digits:?}")))?;
            if let Some(previous) = content_len {
                if previous != parsed {
                    return Err(Error::Rtsp("conflicting Content-Length headers".into()));
                }
            }
            content_len = Some(parsed);
        }
    }
    Ok(content_len.unwrap_or(0))
}

fn checked_response_len(header_len: usize, content_len: usize) -> Result<usize, Error> {
    let total = header_len
        .checked_add(content_len)
        .ok_or_else(|| Error::Rtsp("response length overflow".into()))?;
    if total > MAX_RESPONSE_BYTES {
        return Err(Error::Rtsp("response too large".into()));
    }
    Ok(total)
}

fn parse_response(header_text: &str, body: Vec<u8>) -> Result<RtspResponse, Error> {
    let mut lines = header_text.lines();
    let status_line = lines.next().unwrap_or("");
    let code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|token| token.parse::<u16>().ok())
        .ok_or_else(|| Error::Rtsp(format!("bad status line: {status_line}")))?;
    if code != 200 {
        return Err(Error::Rtsp(format!("status {code}")));
    }
    let mut content_base = None;
    let mut session = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("Content-Base") {
            content_base = Some(value.to_string());
        } else if name.eq_ignore_ascii_case("Session") {
            let id = value.split(';').next().unwrap_or(value).trim();
            session = Some(id.to_string());
        }
    }
    Ok(RtspResponse {
        body: String::from_utf8_lossy(&body).into_owned(),
        content_base,
        session,
    })
}

fn video_control(sdp: &str) -> Option<String> {
    let mut in_video = false;
    let mut control = None;
    for line in sdp.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("m=") {
            in_video = rest.starts_with("video");
        } else if in_video {
            if let Some(value) = line.strip_prefix("a=control:") {
                control = Some(value.trim().to_string());
            }
        }
    }
    control.filter(|value| !value.is_empty())
}

fn join_control(base: &str, control: &str) -> String {
    if control.starts_with("rtsp://") || control.starts_with("rtspu://") {
        return control.to_string();
    }
    if control == "*" {
        return base.trim().trim_end_matches('/').to_string();
    }
    let base_trimmed = base.trim().trim_end_matches('/');
    if let Some(rel) = control.strip_prefix('/') {
        if let Some(scheme) = base_trimmed.find("://") {
            let after = &base_trimmed[scheme + 3..];
            if let Some(slash) = after.find('/') {
                let origin = &base_trimmed[..scheme + 3 + slash];
                return format!("{origin}/{rel}");
            }
        }
        return format!("{base_trimmed}/{rel}");
    }
    format!("{base_trimmed}/{control}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sps::HERO13_SPS;
    use std::io::{Read, Write};
    use std::net::{IpAddr, TcpListener};
    use std::thread;
    use std::time::Duration;

    fn read_request(sock: &mut TcpStream) -> String {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 1024];
        loop {
            if let Some(pos) = find_header_end(&buf) {
                return String::from_utf8_lossy(&buf[..pos + 4]).into_owned();
            }
            let n = sock.read(&mut tmp).expect("server read");
            assert!(n > 0, "client closed");
            buf.extend_from_slice(&tmp[..n]);
        }
    }

    fn write_response(sock: &mut TcpStream, cseq: &str, extra: &str, body: &str) {
        let msg = format!(
            "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\n{extra}Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        sock.write_all(msg.as_bytes()).expect("server write");
    }

    fn cseq_of(request: &str) -> String {
        for line in request.lines() {
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("CSeq") {
                    return value.trim().to_string();
                }
            }
        }
        "1".to_string()
    }

    fn stap_rtp(sps: &[u8], pps: &[u8], idr: &[u8]) -> Vec<u8> {
        let mut payload = vec![0x78u8];
        for nal in [sps, pps, idr] {
            payload.extend_from_slice(&(nal.len() as u16).to_be_bytes());
            payload.extend_from_slice(nal);
        }
        let mut packet = Vec::new();
        packet.push(0x80);
        packet.push(0xE0);
        packet.extend_from_slice(&1u16.to_be_bytes());
        packet.extend_from_slice(&90_000u32.to_be_bytes());
        packet.extend_from_slice(&0x0102_0304u32.to_be_bytes());
        packet.extend(payload);
        packet
    }

    fn interleaved(channel: u8, payload: &[u8]) -> Vec<u8> {
        let mut frame = vec![
            b'$',
            channel,
            (payload.len() >> 8) as u8,
            payload.len() as u8,
        ];
        frame.extend_from_slice(payload);
        frame
    }

    #[test]
    fn loopback_describe_setup_play_teardown() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            sock.set_write_timeout(Some(Duration::from_secs(2))).unwrap();

            let describe = read_request(&mut sock);
            assert!(describe.starts_with("DESCRIBE "));
            assert!(describe.contains("application/sdp"));
            let sdp = format!(
                "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=frameline\r\nt=0 0\r\na=control:*\r\n\
                 m=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\na=control:track0\r\n\
                 m=audio 0 RTP/AVP 97\r\na=rtpmap:97 MPEG4-GENERIC/48000/2\r\na=control:track1\r\n"
            );
            let base = format!("Content-Base: rtsp://127.0.0.1:{}/live/\r\nContent-Type: application/sdp\r\n", addr.port());
            write_response(&mut sock, &cseq_of(&describe), &base, &sdp);

            let setup = read_request(&mut sock);
            assert!(setup.starts_with("SETUP "));
            assert!(setup.contains("track0"));
            assert!(!setup.contains("track1"));
            assert!(setup.contains("RTP/AVP/TCP;unicast;interleaved=0-1"));
            write_response(
                &mut sock,
                &cseq_of(&setup),
                "Session: DEADBEEF;timeout=60\r\n",
                "",
            );

            let play = read_request(&mut sock);
            assert!(play.starts_with("PLAY "), "{play}");
            assert!(play.contains("Session: DEADBEEF"));
            write_response(&mut sock, &cseq_of(&play), "Session: DEADBEEF\r\n", "");

            let rtcp = interleaved(1, &[0x80, 0xC8, 0x00, 0x06]);
            sock.write_all(&rtcp).unwrap();
            let rtp = stap_rtp(HERO13_SPS, &[0x68, 0xEE, 0x3C, 0x80], &[0x65, 0xB8, 0x00]);
            sock.write_all(&interleaved(0, &rtp)).unwrap();

            let teardown = read_request(&mut sock);
            assert!(teardown.starts_with("TEARDOWN "));
            assert!(teardown.contains("Session: DEADBEEF"));
            write_response(&mut sock, &cseq_of(&teardown), "Session: DEADBEEF\r\n", "");
        });

        let mut client = RtspTcpClient::connect_at(addr, Ipv4Addr::LOCALHOST, "/live").unwrap();
        client.set_timeout(Some(Duration::from_secs(2))).unwrap();
        let local = client.local_addr().unwrap();
        assert_eq!(local.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
        client.set_generation(9);
        client.start().unwrap();
        let au = client.read_access_unit().unwrap();
        assert_eq!(au.generation, 9);
        assert!(au.is_idr && au.has_sps && au.has_pps);
        assert!(!au.corrupt);
        assert_eq!(au.pts_90k, Some(90_000));
        assert!(au.vui.unwrap().video_full_range_flag);
        assert_eq!(au.vui.unwrap().colour_primaries, Some(1));
        let info = client.sps_info().unwrap();
        assert_eq!((info.width, info.height), (1920, 1080));
        assert_eq!(info.profile_level(), "High@L4.2");
        assert!(client.cached_sps().unwrap().starts_with(&[0x67]));
        assert_eq!(client.cached_pps().unwrap()[0] & 0x1F, 8);
        client.teardown().unwrap();
        server.join().expect("server thread");
    }

    #[test]
    fn teardown_skips_interleaved_frames() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            sock.set_write_timeout(Some(Duration::from_secs(2))).unwrap();

            let describe = read_request(&mut sock);
            let sdp = "v=0\r\nm=video 0 RTP/AVP 96\r\na=control:track0\r\n";
            write_response(
                &mut sock,
                &cseq_of(&describe),
                "Content-Type: application/sdp\r\n",
                sdp,
            );
            let setup = read_request(&mut sock);
            assert!(setup.contains("interleaved=0-1"));
            write_response(&mut sock, &cseq_of(&setup), "Session: DEADBEEF\r\n", "");
            let play = read_request(&mut sock);
            write_response(&mut sock, &cseq_of(&play), "Session: DEADBEEF\r\n", "");

            let teardown = read_request(&mut sock);
            assert!(teardown.starts_with("TEARDOWN "));
            // Binary frames that themselves contain a fake status line must be
            // consumed as interleaved data, not as the TEARDOWN response.
            let mut decoy = b"\r\n\r\nRTSP/1.0 500 NO\r\nCSeq: 0\r\n\r\n".to_vec();
            decoy.extend_from_slice(&[0x00, 0x01, 0x02, 0x03]);
            sock.write_all(&interleaved(1, &decoy)).unwrap();
            sock.write_all(&interleaved(0, &[0x80, 0x60, 0x00, 0x02])).unwrap();
            write_response(&mut sock, &cseq_of(&teardown), "Session: DEADBEEF\r\n", "");
        });

        let mut client = RtspTcpClient::connect_at(addr, Ipv4Addr::LOCALHOST, "/live").unwrap();
        client.set_timeout(Some(Duration::from_secs(2))).unwrap();
        client.start().unwrap();
        client.teardown().unwrap();
        server.join().expect("server thread");
    }

    fn raw_loopback_client() -> (RtspTcpClient, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = RtspTcpClient::connect_at_timeout(
            addr,
            Ipv4Addr::LOCALHOST,
            "/live",
            Duration::from_secs(1),
        )
        .unwrap();
        let (server, _) = listener.accept().unwrap();
        client.playing = true;
        (client, server)
    }

    fn is_timed_out(err: &Error) -> bool {
        matches!(err, Error::Io(io) if io.kind() == std::io::ErrorKind::TimedOut)
    }

    #[test]
    fn continuous_rtcp_cannot_starve_access_unit_deadline() {
        let (mut client, mut server) = raw_loopback_client();
        client
            .set_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let writer = thread::spawn(move || {
            let started = Instant::now();
            while started.elapsed() < Duration::from_millis(300) {
                let rtcp = interleaved(1, &[0x80, 0xC8, 0x00, 0x06, 0, 0, 0, 0]);
                if server.write_all(&rtcp).is_err() {
                    break;
                }
            }
        });

        let err = client.read_access_unit().expect_err("RTCP must not satisfy the AU read");
        assert!(is_timed_out(&err), "{err:?}");
        drop(client);
        writer.join().unwrap();
    }

    #[test]
    fn continuous_incomplete_channel_zero_cannot_starve_access_unit_deadline() {
        let (mut client, mut server) = raw_loopback_client();
        client
            .set_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let writer = thread::spawn(move || {
            let started = Instant::now();
            let mut seq = 1u16;
            while started.elapsed() < Duration::from_millis(300) {
                let mut rtp = vec![0x80, 0x60];
                rtp.extend_from_slice(&seq.to_be_bytes());
                rtp.extend_from_slice(&90_000u32.to_be_bytes());
                rtp.extend_from_slice(&0x0102_0304u32.to_be_bytes());
                rtp.extend_from_slice(&[0x41, 0xA0, 0x00]);
                if server.write_all(&interleaved(0, &rtp)).is_err() {
                    break;
                }
                seq = seq.wrapping_add(1);
            }
        });

        let err = client
            .read_access_unit()
            .expect_err("non-marker RTP must not satisfy the AU read");
        assert!(is_timed_out(&err), "{err:?}");
        drop(client);
        writer.join().unwrap();
    }

    #[test]
    fn explicit_access_unit_deadline_bounds_a_quiet_socket() {
        let (mut client, server) = raw_loopback_client();
        client
            .set_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let started = Instant::now();
        let err = client
            .read_access_unit_deadline(Instant::now() + Duration::from_millis(50))
            .expect_err("deadline must expire without media");
        assert!(is_timed_out(&err), "{err:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(server);
    }

    #[test]
    fn content_length_is_strict_and_conflicts_are_rejected() {
        let ok = "RTSP/1.0 200 OK\r\nContent-Length: 17\r\n\r\n";
        assert_eq!(content_length(ok).unwrap(), 17);
        let absent = "RTSP/1.0 200 OK\r\nCSeq: 1\r\n\r\n";
        assert_eq!(content_length(absent).unwrap(), 0);
        let duplicate_same = "RTSP/1.0 200 OK\r\nContent-Length: 3\r\ncontent-length: 3\r\n\r\n";
        assert_eq!(content_length(duplicate_same).unwrap(), 3);

        for bad in ["abc", "+12", "1, 1", "", "184467440737095516161"] {
            let header = format!("RTSP/1.0 200 OK\r\nContent-Length: {bad}\r\n\r\n");
            assert!(content_length(&header).is_err(), "{bad} must be rejected");
        }
        let conflict = "RTSP/1.0 200 OK\r\nContent-Length: 3\r\nContent-Length: 4\r\n\r\n";
        assert!(content_length(conflict).is_err());
    }

    #[test]
    fn response_length_is_checked_and_capped() {
        assert_eq!(checked_response_len(100, MAX_RESPONSE_BYTES - 100).unwrap(), MAX_RESPONSE_BYTES);
        assert!(checked_response_len(100, MAX_RESPONSE_BYTES - 99).is_err());
        assert!(checked_response_len(usize::MAX, 1).is_err());
    }

}
