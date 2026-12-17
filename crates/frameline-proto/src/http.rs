use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};
use std::os::fd::FromRawFd;
use std::time::{Duration, Instant};

use crate::error::{Error, Result};

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_CHUNKED_WIRE_BYTES: usize = MAX_BODY_BYTES + 64 * 1024 + 2;
const MAX_CHUNK_LINE_BYTES: usize = 1024;
const MAX_TRAILER_LINE_BYTES: usize = 8192;
const MAX_TRAILER_COUNT: usize = 64;

/// Minimal blocking HTTP/1.1 client for the camera's control plane.
///
/// Every connection is explicitly bound to `local_ip` before connecting. This is
/// required on multi-homed hosts because the correct GoPro USB subnet can use any
/// host DHCP address (commonly `.50` or `.53`) while the camera is always `.51`.
#[derive(Debug, Clone)]
pub struct BlockingHttpClient {
    camera_ip: Ipv4Addr,
    port: u16,
    local_ip: Ipv4Addr,
    connect_timeout: Duration,
    read_timeout: Duration,
    write_timeout: Duration,
}

impl BlockingHttpClient {
    pub fn new(camera_ip: Ipv4Addr, local_ip: Ipv4Addr) -> Self {
        Self {
            camera_ip,
            port: 8080,
            local_ip,
            // Cold HERO13 Black `/gopro/webcam/start` after `/exit` takes 3.1–4.2s
            // and was hitting SO_RCVTIMEO (EAGAIN) at the previous 3s read timeout.
            connect_timeout: Duration::from_secs(3),
            read_timeout: Duration::from_secs(8),
            write_timeout: Duration::from_secs(3),
        }
    }

    pub fn with_port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    pub fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    pub fn with_read_timeout(mut self, timeout: Duration) -> Self {
        self.read_timeout = timeout;
        self
    }

    pub fn with_write_timeout(mut self, timeout: Duration) -> Self {
        self.write_timeout = timeout;
        self
    }

    pub fn camera_addr(&self) -> SocketAddrV4 {
        SocketAddrV4::new(self.camera_ip, self.port)
    }

    pub fn local_ip(&self) -> Ipv4Addr {
        self.local_ip
    }

    /// Perform one HTTP GET and close the connection.
    ///
    /// `path` must already contain the exact, ordered query string used by Open GoPro.
    pub fn get(&self, path: &str) -> Result<HttpResponse> {
        if !path.starts_with('/') || path.contains(char::is_whitespace) {
            return Err(Error::InvalidInput(format!(
                "HTTP path must be an absolute path without whitespace: {path:?}"
            )));
        }

        let mut stream = connect_bound(
            SocketAddr::V4(self.camera_addr()),
            self.local_ip,
            self.connect_timeout,
            self.read_timeout,
            self.write_timeout,
        )?;

        let host = if self.port == 80 {
            self.camera_ip.to_string()
        } else {
            format!("{}:{}", self.camera_ip, self.port)
        };
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: frameline-proto/0.1\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes())?;
        read_response(&mut stream)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub reason: String,
    /// Lowercase header names in wire order.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        let wanted = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(key, _)| key == &wanted)
            .map(|(_, value)| value.as_str())
    }

    pub fn body_text(&self) -> std::result::Result<String, std::string::FromUtf8Error> {
        String::from_utf8(self.body.clone())
    }

    pub fn json(&self) -> std::result::Result<serde_json::Value, serde_json::Error> {
        serde_json::from_slice(&self.body)
    }
}

struct FdGuard(i32);

impl FdGuard {
    fn into_raw(self) -> i32 {
        let fd = self.0;
        std::mem::forget(self);
        fd
    }
}

impl Drop for FdGuard {
    fn drop(&mut self) {
        // SAFETY: The guard owns this descriptor exactly once.
        unsafe { libc::close(self.0) };
    }
}

fn sockaddr_in(ip: Ipv4Addr, port: u16) -> libc::sockaddr_in {
    libc::sockaddr_in {
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: port.to_be(),
        sin_addr: libc::in_addr {
            // Store the four octets in memory order, which is what sockaddr_in expects.
            s_addr: u32::from_ne_bytes(ip.octets()),
        },
        sin_zero: [0; 8],
    }
}

fn duration_timeval(timeout: Duration) -> libc::timeval {
    libc::timeval {
        tv_sec: timeout.as_secs() as libc::time_t,
        tv_usec: timeout.subsec_micros() as libc::suseconds_t,
    }
}

fn set_socket_timeouts(fd: i32, read_timeout: Duration, write_timeout: Duration) -> io::Result<()> {
    for (name, timeout) in [
        (libc::SO_RCVTIMEO, read_timeout),
        (libc::SO_SNDTIMEO, write_timeout),
    ] {
        if timeout.is_zero() {
            continue;
        }
        let tv = duration_timeval(timeout);
        // SAFETY: `tv` points to a valid timeval for the duration of the syscall.
        let rc = unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                name,
                (&tv as *const libc::timeval).cast(),
                std::mem::size_of::<libc::timeval>() as libc::socklen_t,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn poll_connect(fd: i32, timeout: Duration) -> io::Result<()> {
    let started = Instant::now();
    loop {
        let elapsed = started.elapsed();
        if elapsed >= timeout {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "timed out connecting to camera",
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
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if rc == 0 {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "timed out connecting to camera",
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
            return Err(io::Error::last_os_error());
        }
        if socket_error == 0 {
            return Ok(());
        }
        return Err(io::Error::from_raw_os_error(socket_error));
    }
}

fn connect_bound(
    remote: SocketAddr,
    local_ip: Ipv4Addr,
    connect_timeout: Duration,
    read_timeout: Duration,
    write_timeout: Duration,
) -> io::Result<TcpStream> {
    // SAFETY: Creates an owned nonblocking close-on-exec TCP socket.
    let fd = unsafe {
        libc::socket(
            libc::AF_INET,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let guard = FdGuard(fd);

    let local = sockaddr_in(local_ip, 0);
    // SAFETY: `local` is a valid IPv4 sockaddr for the duration of bind.
    let rc = unsafe {
        libc::bind(
            fd,
            (&local as *const libc::sockaddr_in).cast(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }

    let SocketAddr::V4(remote_v4) = remote else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "only IPv4 camera addresses are supported",
        ));
    };
    let remote_in = sockaddr_in(*remote_v4.ip(), remote_v4.port());
    // SAFETY: `remote_in` is a valid IPv4 sockaddr for the duration of connect.
    let rc = unsafe {
        libc::connect(
            fd,
            (&remote_in as *const libc::sockaddr_in).cast(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    if rc != 0 {
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EINPROGRESS) => poll_connect(fd, connect_timeout)?,
            _ => return Err(err),
        }
    }

    // SAFETY: Reading and then modifying this socket's valid file status flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Same as above; clears only O_NONBLOCK so the std stream is blocking.
    let rc = unsafe { libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }

    set_socket_timeouts(fd, read_timeout, write_timeout)?;
    let owned = guard.into_raw();
    // SAFETY: `owned` is a connected TCP socket descriptor whose ownership is
    // transferred exactly once to TcpStream.
    Ok(unsafe { TcpStream::from_raw_fd(owned) })
}

fn read_some(stream: &mut TcpStream, chunk: &mut [u8]) -> io::Result<usize> {
    loop {
        match stream.read(chunk) {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            result => return result,
        }
    }
}

fn fill_some(stream: &mut TcpStream, buf: &mut Vec<u8>, limit: usize) -> Result<()> {
    if buf.len() >= limit {
        return Err(Error::invalid_http("HTTP response exceeds size limit"));
    }
    let mut chunk = [0u8; 8192];
    let wanted = (limit - buf.len()).min(chunk.len());
    let n = read_some(stream, &mut chunk[..wanted])?;
    if n == 0 {
        return Err(Error::invalid_http("unexpected EOF while reading response"));
    }
    buf.extend_from_slice(&chunk[..n]);
    Ok(())
}

fn ensure_buffered(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
    len: usize,
    limit: usize,
) -> Result<()> {
    while buf.len() < len {
        fill_some(stream, buf, limit)?;
    }
    Ok(())
}

fn read_crlf_line(
    stream: &mut TcpStream,
    buffered: &mut Vec<u8>,
    max_line_bytes: usize,
    too_long: &'static str,
) -> Result<Vec<u8>> {
    loop {
        if let Some(pos) = buffered.windows(2).position(|w| w == b"\r\n") {
            if pos > max_line_bytes {
                return Err(Error::invalid_http(too_long));
            }
            let line: Vec<u8> = buffered.drain(..pos).collect();
            buffered.drain(..2);
            return Ok(line);
        }
        if buffered.len() > max_line_bytes + 1 {
            return Err(Error::invalid_http(too_long));
        }
        fill_some(stream, buffered, MAX_CHUNKED_WIRE_BYTES)?;
    }
}

fn add_chunked_wire(total_buffered: &mut usize, bytes: usize) -> Result<()> {
    *total_buffered = total_buffered
        .checked_add(bytes)
        .ok_or_else(|| Error::invalid_http("chunked response length overflow"))?;
    if *total_buffered > MAX_CHUNKED_WIRE_BYTES {
        return Err(Error::invalid_http("chunked response exceeds size limit"));
    }
    Ok(())
}

fn read_chunked_body(stream: &mut TcpStream, initial: Vec<u8>) -> Result<Vec<u8>> {
    let mut buffered = initial;
    let mut total_buffered = 0usize;
    let mut body = Vec::new();

    loop {
        let line = read_crlf_line(
            stream,
            &mut buffered,
            MAX_CHUNK_LINE_BYTES,
            "chunk-size line exceeds size limit",
        )?;
        add_chunked_wire(&mut total_buffered, line.len() + 2)?;
        let line_text = std::str::from_utf8(&line)
            .map_err(|_| Error::invalid_http("chunk size is not valid ASCII"))?;
        let size_text = line_text.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| Error::invalid_http(format!("invalid chunk size {size_text:?}")))?;
        let new_body_len = body
            .len()
            .checked_add(size)
            .ok_or_else(|| Error::invalid_http("chunked response body length overflow"))?;
        if size > MAX_BODY_BYTES || new_body_len > MAX_BODY_BYTES {
            return Err(Error::invalid_http("chunked response body exceeds size limit"));
        }

        if size == 0 {
            let mut trailer_count = 0usize;
            loop {
                let trailer = read_crlf_line(
                    stream,
                    &mut buffered,
                    MAX_TRAILER_LINE_BYTES,
                    "chunk trailer line exceeds size limit",
                )?;
                add_chunked_wire(&mut total_buffered, trailer.len() + 2)?;
                if trailer.is_empty() {
                    return Ok(body);
                }
                trailer_count += 1;
                if trailer_count > MAX_TRAILER_COUNT {
                    return Err(Error::invalid_http("chunk trailer count exceeds size limit"));
                }
            }
        }

        ensure_buffered(stream, &mut buffered, size + 2, MAX_BODY_BYTES + 2)?;
        add_chunked_wire(&mut total_buffered, size + 2)?;
        body.extend_from_slice(&buffered[..size]);
        if buffered.get(size) != Some(&b'\r') || buffered.get(size + 1) != Some(&b'\n') {
            return Err(Error::invalid_http("chunk data is not followed by CRLF"));
        }
        buffered.drain(..size + 2);
    }
}

fn read_response(stream: &mut TcpStream) -> Result<HttpResponse> {
    let mut wire = Vec::new();
    let header_end = loop {
        if let Some(pos) = wire.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if wire.len() > MAX_HEADER_BYTES {
            return Err(Error::invalid_http("HTTP headers exceed size limit"));
        }
        fill_some(stream, &mut wire, MAX_HEADER_BYTES + 8192)?;
    };

    let head_bytes: Vec<u8> = wire.drain(..header_end + 4).collect();
    let initial_body = wire;
    let head = String::from_utf8_lossy(&head_bytes);
    let mut lines = head.trim_end_matches("\r\n").split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| Error::invalid_http("missing HTTP status line"))?;
    let mut status_parts = status_line.splitn(3, ' ');
    let version = status_parts
        .next()
        .ok_or_else(|| Error::invalid_http("missing HTTP version"))?;
    if !version.starts_with("HTTP/") {
        return Err(Error::invalid_http(format!(
            "invalid HTTP version in status line {status_line:?}"
        )));
    }
    let status: u16 = status_parts
        .next()
        .ok_or_else(|| Error::invalid_http("missing HTTP status code"))?
        .parse()
        .map_err(|_| Error::invalid_http(format!("invalid HTTP status line {status_line:?}")))?;
    let reason = status_parts.next().unwrap_or_default().to_string();

    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| Error::invalid_http(format!("malformed HTTP header {line:?}")))?;
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
    }

    let header = |name: &str| {
        headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    };
    let is_chunked = header("transfer-encoding").is_some_and(|value| {
        value
            .split(',')
            .any(|coding| coding.trim().eq_ignore_ascii_case("chunked"))
    });
    let no_body = matches!(status, 100..=199 | 204 | 304);

    let body = if no_body {
        Vec::new()
    } else if is_chunked {
        read_chunked_body(stream, initial_body)?
    } else if let Some(value) = header("content-length") {
        let len: usize = value
            .parse()
            .map_err(|_| Error::invalid_http(format!("invalid Content-Length {value:?}")))?;
        if len > MAX_BODY_BYTES {
            return Err(Error::invalid_http("response body exceeds size limit"));
        }
        let mut buffered = initial_body;
        ensure_buffered(stream, &mut buffered, len, MAX_BODY_BYTES)?;
        buffered.truncate(len);
        buffered
    } else {
        // Without a length the response body is delimited by EOF. The request
        // explicitly uses `Connection: close`, so this is the normal simple case.
        let mut buffered = initial_body;
        loop {
            let mut chunk = [0u8; 8192];
            let n = read_some(stream, &mut chunk)?;
            if n == 0 {
                break;
            }
            if buffered.len() + n > MAX_BODY_BYTES {
                return Err(Error::invalid_http("response body exceeds size limit"));
            }
            buffered.extend_from_slice(&chunk[..n]);
        }
        buffered
    };

    Ok(HttpResponse {
        status,
        reason,
        headers,
        body,
    })
}


#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn ipv4_sockaddr_uses_wire_octet_order() {
        let addr = sockaddr_in(Ipv4Addr::new(172, 29, 151, 53), 8080);
        assert_eq!(addr.sin_addr.s_addr.to_ne_bytes(), [172, 29, 151, 53]);
        assert_eq!(addr.sin_port, 8080u16.to_be());
    }

    fn parse_wire_response(response: Vec<u8>) -> Result<HttpResponse> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.write_all(&response);
            let _ = stream.shutdown(std::net::Shutdown::Write);
        });
        let mut client = TcpStream::connect(addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let parsed = read_response(&mut client);
        drop(client);
        server.join().unwrap();
        parsed
    }

    fn chunked_response(body: &[u8]) -> Vec<u8> {
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n",
            body.len()
        )
        .into_bytes();
        response.extend_from_slice(body);
        response.extend_from_slice(b"\r\n0\r\n\r\n");
        response
    }

    fn expect_invalid_http(result: Result<HttpResponse>, needle: &str) {
        match result {
            Err(Error::InvalidHttpResponse(message)) => {
                assert!(message.contains(needle), "{message} must contain {needle}");
            }
            other => panic!("expected invalid HTTP error containing {needle}, got {other:?}"),
        }
    }

    #[test]
    fn chunked_maximum_body_allows_trailing_crlf() {
        let body = vec![0x61u8; MAX_BODY_BYTES];
        let parsed = parse_wire_response(chunked_response(&body)).unwrap();
        assert_eq!(parsed.body.len(), MAX_BODY_BYTES);
        assert!(parsed.body.iter().all(|byte| *byte == 0x61));
    }

    #[test]
    fn chunked_extensions_and_bounded_trailers_are_accepted() {
        let mut response = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\na\r\n2;extension=yes\r\nbc\r\n0\r\n".to_vec();
        for i in 0..MAX_TRAILER_COUNT {
            response.extend_from_slice(format!("X-Trailer-{i}: yes\r\n").as_bytes());
        }
        response.extend_from_slice(b"\r\n");
        let parsed = parse_wire_response(response).unwrap();
        assert_eq!(parsed.body, b"abc");
    }

    #[test]
    fn chunk_size_line_length_is_bounded() {
        let mut response = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
        response.extend(std::iter::repeat_n(b'1', MAX_CHUNK_LINE_BYTES + 1));
        response.extend_from_slice(b"\r\n0\r\n\r\n");
        expect_invalid_http(parse_wire_response(response), "chunk-size line");
    }

    #[test]
    fn trailer_line_length_is_bounded() {
        let mut response = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nX: ".to_vec();
        response.extend(std::iter::repeat_n(b'x', MAX_TRAILER_LINE_BYTES));
        response.extend_from_slice(b"\r\n\r\n");
        expect_invalid_http(parse_wire_response(response), "trailer line");
    }

    #[test]
    fn trailer_count_is_bounded() {
        let mut response = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n".to_vec();
        for i in 0..=MAX_TRAILER_COUNT {
            response.extend_from_slice(format!("X-Trailer-{i}: yes\r\n").as_bytes());
        }
        response.extend_from_slice(b"\r\n");
        expect_invalid_http(parse_wire_response(response), "trailer count");
    }

    #[test]
    fn chunked_body_decoded_size_is_still_bounded() {
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
            MAX_BODY_BYTES + 1
        )
        .into_bytes();
        response.extend_from_slice(b"0\r\n\r\n");
        expect_invalid_http(parse_wire_response(response), "body exceeds size limit");
    }
}
