use crate::Shared;
use frameline_frame::{AccessUnit, MAX_ACCESS_UNIT_BYTES};
use frameline_ts::{RtspTcpClient, TsDemuxer};
use std::{
    collections::VecDeque,
    io::ErrorKind,
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    sync::{Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};

const CAPACITY: usize = 8;
const IO_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Default)]
pub struct Queue {
    units: Mutex<VecDeque<AccessUnit>>,
    ready: Condvar,
}

impl Queue {
    fn push(&self, au: AccessUnit) {
        let mut units = self.units.lock().unwrap();
        if au.is_idr && au.has_sps && au.has_pps && !corrupt(&au) {
            units.retain(|queued| queued.generation != au.generation);
        }
        if units.len() == CAPACITY {
            units.pop_front();
        }
        units.push_back(au);
        self.ready.notify_one();
    }

    pub fn pop(&self) -> Option<AccessUnit> {
        let units = self.units.lock().unwrap();
        let (mut units, _) = self
            .ready
            .wait_timeout_while(units, Duration::from_millis(20), |q| q.is_empty())
            .unwrap();
        units.pop_front()
    }
}

pub struct Session {
    pub generation: u64,
    pub camera: Ipv4Addr,
    pub host: Ipv4Addr,
    pub udp: Option<UdpSocket>,
}

#[derive(Default)]
pub struct SessionSlot {
    pending: Mutex<Option<Session>>,
    ready: Condvar,
}

impl SessionSlot {
    pub fn replace(&self, session: Session) {
        *self.pending.lock().unwrap() = Some(session);
        self.ready.notify_one();
    }

    fn take(&self, shared: &Shared) -> Option<Session> {
        self.ready
            .wait_while(self.pending.lock().unwrap(), |slot| {
                slot.is_none() && !shared.stopping()
            })
            .unwrap()
            .take()
    }

    pub fn close(&self) {
        // Lock after setting quit so the waiter cannot miss this notification.
        *self.pending.lock().unwrap() = None;
        self.ready.notify_one();
    }
}

impl Session {
    fn current(&self, shared: &Shared) -> bool {
        !shared.stopping() && shared.state().fsm.generation() == self.generation
    }

    fn retry_read(&self, shared: &Shared, kind: ErrorKind) -> bool {
        match kind {
            ErrorKind::Interrupted => thread::yield_now(),
            ErrorKind::WouldBlock | ErrorKind::TimedOut => {}
            _ => return false,
        }
        self.current(shared) && !shared.state().fsm.stalled(Instant::now())
    }

    fn rtsp(&self, shared: &Shared) -> Result<(), frameline_ts::Error> {
        self.rtsp_with(
            shared,
            || RtspTcpClient::connect_with_timeout(self.camera, self.host, IO_TIMEOUT),
            |client| {
                client.set_timeout(Some(IO_TIMEOUT))?;
                client.set_generation(self.generation);
                client.start()
            },
            |client| client.read_access_unit_deadline(Instant::now() + IO_TIMEOUT),
        )
    }

    fn rtsp_with<C>(
        &self,
        shared: &Shared,
        mut connect: impl FnMut() -> Result<C, frameline_ts::Error>,
        mut start: impl FnMut(&mut C) -> Result<(), frameline_ts::Error>,
        mut read: impl FnMut(&mut C) -> Result<AccessUnit, frameline_ts::Error>,
    ) -> Result<(), frameline_ts::Error> {
        let deadline = Instant::now() + Duration::from_secs(4);
        while self.current(shared) {
            let result = connect();
            if !self.current(shared) {
                break;
            }
            match result {
                Ok(mut client) => match start(&mut client) {
                    // Cancellation is the only normal read-loop exit. Drop the
                    // socket: TEARDOWN could stop a newer generation on the camera.
                    Ok(()) => return self.read_rtsp(shared, || read(&mut client)),
                    // A request may already be on the wire. Restart the handshake
                    // on a fresh connection rather than replaying it on this one.
                    Err(frameline_ts::Error::Io(e))
                        if e.kind() == ErrorKind::Interrupted && Instant::now() < deadline => {}
                    Err(err) => return Err(err),
                },
                Err(err) if Instant::now() >= deadline => return Err(err),
                Err(_) => {}
            }
            thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }

    fn read_rtsp(
        &self,
        shared: &Shared,
        mut read: impl FnMut() -> Result<AccessUnit, frameline_ts::Error>,
    ) -> Result<(), frameline_ts::Error> {
        while self.current(shared) {
            let au = match read() {
                Ok(au) => au,
                Err(frameline_ts::Error::Io(e)) if self.retry_read(shared, e.kind()) => continue,
                Err(_) if !self.current(shared) => break,
                Err(err) => return Err(err),
            };
            if !self.current(shared) {
                break;
            }
            // The RTSP API exposes assembled units, not individual RTP fragments.
            self.received(shared, au.data.len());
            shared.queue.push(au);
        }
        Ok(())
    }

    fn received(&self, shared: &Shared, bytes: usize) {
        let mut state = shared.state();
        state.stats.packets_rx += 1;
        state.stats.bytes_rx += bytes as u64;
    }

    fn ts(&self, shared: &Shared, socket: &UdpSocket) -> Result<(), frameline_ts::Error> {
        socket.set_read_timeout(Some(Duration::from_millis(150)))?;
        self.read_ts(shared, |buf| socket.recv_from(buf))
    }

    fn read_ts(
        &self,
        shared: &Shared,
        mut recv_from: impl FnMut(&mut [u8]) -> std::io::Result<(usize, SocketAddr)>,
    ) -> Result<(), frameline_ts::Error> {
        let mut demux = TsDemuxer::new();
        demux.set_generation(self.generation);
        let mut buf = [0; 65536];
        while self.current(shared) {
            let result = recv_from(&mut buf);
            if !self.current(shared) {
                break;
            }
            let (n, peer) = match result {
                Ok(packet) => packet,
                Err(e) if self.retry_read(shared, e.kind()) => continue,
                Err(e) => return Err(e.into()),
            };
            if peer.ip() != self.camera || n == 0 || n % 188 != 0 {
                continue;
            }
            self.received(shared, n);
            for packet in buf[..n].as_chunks::<188>().0 {
                match demux.push(packet) {
                    Ok(units) => {
                        for au in units {
                            shared.queue.push(au);
                        }
                    }
                    Err(_) => shared.state().stats.corrupt_aus += 1,
                }
            }
        }
        Ok(())
    }
}

pub fn run(shared: &Shared) {
    while let Some(session) = shared.sessions.take(shared) {
        if !session.current(shared) {
            continue;
        }
        let result = match &session.udp {
            Some(socket) => session.ts(shared, socket),
            None => session.rtsp(shared),
        };
        if let Err(err) = result {
            let failed = shared.transition(|state| {
                if state.fsm.generation() != session.generation || shared.stopping() {
                    return false;
                }
                state.fsm.failed(Instant::now());
                true
            });
            if failed {
                eprintln!("stream failed: {err}");
            }
        }
    }
}

pub fn corrupt(au: &AccessUnit) -> bool {
    au.corrupt || au.has_b_slice || au.data.is_empty() || au.data.len() > MAX_ACCESS_UNIT_BYTES
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(generation: u64) -> Session {
        Session {
            generation,
            camera: Ipv4Addr::LOCALHOST,
            host: Ipv4Addr::LOCALHOST,
            udp: None,
        }
    }

    #[test]
    fn rapid_restarts_supersede_pending_sessions_and_quit_wakes_ingest() {
        let shared = Shared::new(&Default::default());
        for _ in 0..10 {
            let generation = shared.state().fsm.frames.advance_generation();
            shared.sessions.replace(session(generation));
        }
        let latest = shared.sessions.take(&shared).unwrap();
        assert!(latest.current(&shared));
        assert_eq!(latest.generation, 11);
        thread::scope(|scope| {
            let waiter = scope.spawn(|| shared.sessions.take(&shared));
            shared.stop();
            assert!(waiter.join().unwrap().is_none());
        });
    }

    fn read_error(kind: ErrorKind) -> frameline_ts::Error {
        std::io::Error::from(kind).into()
    }

    fn started_session(shared: &Shared, now: Instant) -> Session {
        let mut state = shared.state();
        let fsm = &mut state.fsm;
        fsm.always_on = true;
        fsm.connected();
        fsm.temperature(false);
        fsm.tick(0, now);
        assert!(fsm.started(fsm.generation(), now));
        session(fsm.generation())
    }

    #[test]
    fn superseded_during_connect_skips_handshake() {
        let shared = Shared::new(&Default::default());
        let stream = started_session(&shared, Instant::now());
        stream
            .rtsp_with(
                &shared,
                || {
                    shared.transition(|state| state.fsm.privacy(true));
                    Ok(())
                },
                |_| panic!("obsolete handshake"),
                |_| panic!("obsolete read"),
            )
            .unwrap();
    }

    #[test]
    fn superseded_rtsp_drops_socket_without_teardown() {
        use std::{
            fs::File,
            io::{Read, Write},
            os::{fd::OwnedFd, unix::net::UnixStream},
        };

        let shared = Shared::new(&Default::default());
        let stream = started_session(&shared, Instant::now());
        let (client, peer) = UnixStream::pair().unwrap();
        let mut client = Some(File::from(OwnedFd::from(client)));
        peer.set_nonblocking(true).unwrap();
        let mut peer = File::from(OwnedFd::from(peer));
        stream
            .rtsp_with(
                &shared,
                || Ok(client.take().unwrap()),
                |socket| Ok(socket.write_all(b"PLAY\r\n")?),
                |_| {
                    // The replacement has already reached WaitIdr by the time
                    // the old socket returns from its last blocking read.
                    started_session(&shared, Instant::now());
                    Err(read_error(ErrorKind::TimedOut))
                },
            )
            .unwrap();
        assert!(!stream.current(&shared));
        let mut requests = String::new();
        peer.read_to_string(&mut requests).unwrap();
        assert_eq!(requests, "PLAY\r\n");
    }

    #[test]
    fn interrupted_connect_and_start_retry_on_fresh_sockets() {
        let shared = Shared::new(&Default::default());
        let stream = started_session(&shared, Instant::now());
        let mut attempts = 0;
        stream
            .rtsp_with(
                &shared,
                || {
                    attempts += 1;
                    match attempts {
                        1 => Err(read_error(ErrorKind::Interrupted)),
                        2 | 3 => Ok(attempts),
                        _ => panic!("unexpected reconnect"),
                    }
                },
                |attempt| match *attempt {
                    2 => Err(read_error(ErrorKind::Interrupted)),
                    3 => Ok(()),
                    _ => panic!("reused interrupted connection"),
                },
                |attempt| {
                    assert_eq!(*attempt, 3);
                    shared.stop();
                    Err(read_error(ErrorKind::Interrupted))
                },
            )
            .unwrap();
        assert_eq!(attempts, 3);
        assert!(shared.stopping());
    }

    #[test]
    fn ts_rechecks_generation_after_receive() {
        let shared = Shared::new(&Default::default());
        let stream = started_session(&shared, Instant::now());
        let mut reads = 0;
        stream
            .read_ts(&shared, |_| {
                reads += 1;
                let peer = (stream.camera, 8554).into();
                match reads {
                    1 => Err(ErrorKind::Interrupted.into()),
                    2 => Err(ErrorKind::WouldBlock.into()),
                    3 => Ok((0, peer)),
                    4 => Ok((187, peer)),
                    5 => {
                        shared.state().fsm.reconfigure();
                        Ok((188, peer))
                    }
                    _ => panic!("continued receiving after reconfiguration"),
                }
            })
            .unwrap();
        assert_eq!(reads, 5);
        let state = shared.state();
        assert_eq!(state.stats.packets_rx, 0);
        assert_eq!(state.stats.corrupt_aus, 0);
    }

    #[test]
    fn mock_rtsp_delayed_idr_survives_500ms_read_timeout() {
        let shared = Shared::new(&Default::default());
        let stream = started_session(&shared, Instant::now());
        let mut reads = 0;
        stream
            .read_rtsp(&shared, || {
                reads += 1;
                match reads {
                    1 => {
                        thread::sleep(IO_TIMEOUT);
                        Err(read_error(ErrorKind::WouldBlock))
                    }
                    2 => {
                        thread::sleep(Duration::from_millis(100));
                        let mut rtp = frameline_ts::RtpH264Depacketizer::new();
                        rtp.set_generation(stream.generation);
                        // Marker-bit STAP-A containing SPS, PPS and IDR.
                        let packet = [
                            0x80, 0xe0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0x78, 0, 3, 0x67, 0x64, 0x1f,
                            0, 4, 0x68, 0xee, 0x3c, 0x80, 0, 3, 0x65, 0xb8, 0,
                        ];
                        Ok(rtp.push(&packet)?.unwrap())
                    }
                    3 => Err(read_error(ErrorKind::Interrupted)),
                    4 => Err(read_error(ErrorKind::TimedOut)),
                    5 => {
                        shared.state().fsm.privacy(true);
                        Err(read_error(ErrorKind::TimedOut))
                    }
                    _ => panic!("continued reading an invalid generation"),
                }
            })
            .unwrap();
        let idr = shared.queue.pop().unwrap();
        assert_eq!(idr.generation, stream.generation);
        assert!(idr.is_idr && idr.has_sps && idr.has_pps && !corrupt(&idr));
        assert_eq!(shared.state().stats.packets_rx, 1);
        assert_eq!(reads, 5);
    }

    #[test]
    fn rtsp_and_ts_retries_expire_at_startup_and_live_deadlines() {
        for (live, seconds) in [(false, 7), (true, 3)] {
            let shared = Shared::new(&Default::default());
            let start = Instant::now() - Duration::from_secs(seconds);
            let stream = started_session(&shared, start);
            if live {
                assert!(shared.state().fsm.decoded(stream.generation, true, start));
            }
            for kind in [
                ErrorKind::TimedOut,
                ErrorKind::WouldBlock,
                ErrorKind::Interrupted,
            ] {
                let mut reads = 0;
                let result = stream.read_rtsp(&shared, || {
                    reads += 1;
                    assert_eq!(reads, 1);
                    Err(read_error(kind))
                });
                assert!(matches!(result, Err(frameline_ts::Error::Io(_))));
                let result = stream.read_ts(&shared, |_| {
                    reads += 1;
                    assert_eq!(reads, 2);
                    Err(kind.into())
                });
                assert!(matches!(result, Err(frameline_ts::Error::Io(_))));
            }
        }
    }

    #[test]
    fn clean_idr_only_supersedes_its_own_backlog() {
        let queue = Queue::default();
        let mut au = crate::media::black_idr();
        queue.push(au.clone());
        au.generation += 1;
        queue.push(au.clone());
        au.corrupt = true;
        queue.push(au.clone());
        au.corrupt = false;
        au.has_pps = false;
        queue.push(au.clone());
        assert_eq!(queue.units.lock().unwrap().len(), 4);
        au.has_pps = true;
        au.seq = 9;
        queue.push(au);
        assert_eq!(queue.pop().unwrap().generation, 1);
        assert_eq!(queue.pop().unwrap().seq, 9);
        assert!(queue.units.lock().unwrap().is_empty());
    }

    #[test]
    fn overload_retains_latest_eight_in_order() {
        let queue = Queue::default();
        for seq in 0..12 {
            queue.push(AccessUnit {
                seq,
                generation: 1,
                pts_90k: None,
                rx_ns: 0,
                is_idr: false,
                has_sps: false,
                has_pps: false,
                has_b_slice: false,
                corrupt: false,
                vui: None,
                data: vec![1],
            });
        }
        for seq in 4..12 {
            assert_eq!(queue.pop().unwrap().seq, seq);
        }
    }
}
