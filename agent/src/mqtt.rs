//! Minimal blocking MQTT 3.1.1 client: CONNECT (with LWT and auth), QoS 0
//! PUBLISH/SUBSCRIBE, keepalive. Just enough for this agent, no async runtime.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

pub struct Will {
    pub topic: String,
    pub payload: Vec<u8>,
    pub retain: bool,
}

pub struct Options {
    pub host: String,
    pub port: u16,
    pub client_id: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub keepalive: u16,
    pub will: Option<Will>,
}

pub struct Publish {
    pub topic: String,
    pub payload: Vec<u8>,
}

pub struct Client {
    stream: TcpStream,
    buf: Vec<u8>,
    keepalive: Duration,
    last_tx: Instant,
    last_rx: Instant,
    next_pid: u16,
}

fn enc_len(mut n: usize, out: &mut Vec<u8>) {
    loop {
        let mut b = (n % 128) as u8;
        n /= 128;
        if n > 0 {
            b |= 0x80;
        }
        out.push(b);
        if n == 0 {
            break;
        }
    }
}

fn enc_bytes(s: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(&(s.len() as u16).to_be_bytes());
    out.extend_from_slice(s);
}

fn packet(header: u8, body: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(body.len() + 5);
    p.push(header);
    enc_len(body.len(), &mut p);
    p.extend_from_slice(body);
    p
}

/// Tries to split one complete packet off the front of `buf`.
/// Returns (first header byte, body) when a full packet is available.
fn take_packet(buf: &mut Vec<u8>) -> io::Result<Option<(u8, Vec<u8>)>> {
    if buf.len() < 2 {
        return Ok(None);
    }
    let mut len = 0usize;
    let mut mult = 1usize;
    let mut i = 1;
    loop {
        if i >= buf.len() {
            return Ok(None);
        }
        if i > 4 {
            return Err(io::Error::new(ErrorKind::InvalidData, "bad remaining length"));
        }
        let b = buf[i];
        len += (b & 0x7f) as usize * mult;
        mult *= 128;
        i += 1;
        if b & 0x80 == 0 {
            break;
        }
    }
    if buf.len() < i + len {
        return Ok(None);
    }
    let header = buf[0];
    let body = buf[i..i + len].to_vec();
    buf.drain(..i + len);
    Ok(Some((header, body)))
}

impl Client {
    pub fn connect(o: &Options) -> io::Result<Client> {
        let addr = (o.host.as_str(), o.port)
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "broker host did not resolve"))?;
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3))?;
        stream.set_nodelay(true)?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;

        let mut flags = 0x02u8; // clean session
        let mut body = Vec::new();
        enc_bytes(b"MQTT", &mut body);
        body.push(4); // protocol level 3.1.1
        if let Some(w) = &o.will {
            flags |= 0x04;
            if w.retain {
                flags |= 0x20;
            }
        }
        if o.username.is_some() {
            flags |= 0x80;
            if o.password.is_some() {
                flags |= 0x40;
            }
        }
        body.push(flags);
        body.extend_from_slice(&o.keepalive.to_be_bytes());
        enc_bytes(o.client_id.as_bytes(), &mut body);
        if let Some(w) = &o.will {
            enc_bytes(w.topic.as_bytes(), &mut body);
            enc_bytes(&w.payload, &mut body);
        }
        if let Some(u) = &o.username {
            enc_bytes(u.as_bytes(), &mut body);
            if let Some(p) = &o.password {
                enc_bytes(p.as_bytes(), &mut body);
            }
        }

        let now = Instant::now();
        let mut c = Client {
            stream,
            buf: Vec::new(),
            keepalive: Duration::from_secs(o.keepalive.max(5) as u64),
            last_tx: now,
            last_rx: now,
            next_pid: 1,
        };
        c.send(&packet(0x10, &body))?;

        // Wait for CONNACK.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some((h, b)) = take_packet(&mut c.buf)? {
                if h >> 4 != 2 || b.len() < 2 {
                    return Err(io::Error::new(ErrorKind::InvalidData, "expected CONNACK"));
                }
                if b[1] != 0 {
                    let why = match b[1] {
                        1 => "unacceptable protocol version",
                        2 => "client id rejected",
                        3 => "server unavailable",
                        4 => "bad username or password",
                        5 => "not authorized",
                        _ => "unknown reason",
                    };
                    return Err(io::Error::new(
                        ErrorKind::PermissionDenied,
                        format!("broker refused connection: {why}"),
                    ));
                }
                break;
            }
            if Instant::now() > deadline {
                return Err(io::Error::new(ErrorKind::TimedOut, "no CONNACK"));
            }
            c.fill()?;
        }
        c.stream.set_read_timeout(Some(Duration::from_millis(250)))?;
        Ok(c)
    }

    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.stream.write_all(bytes)?;
        self.stream.flush()?;
        self.last_tx = Instant::now();
        Ok(())
    }

    /// Reads whatever is available into the buffer. Ok(false) on timeout.
    fn fill(&mut self) -> io::Result<bool> {
        let mut tmp = [0u8; 4096];
        match self.stream.read(&mut tmp) {
            Ok(0) => Err(io::Error::new(ErrorKind::ConnectionAborted, "broker closed connection")),
            Ok(n) => {
                self.buf.extend_from_slice(&tmp[..n]);
                self.last_rx = Instant::now();
                Ok(true)
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => Ok(false),
            Err(e) if e.kind() == ErrorKind::Interrupted => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub fn publish(&mut self, topic: &str, payload: &[u8], retain: bool) -> io::Result<()> {
        let mut body = Vec::with_capacity(topic.len() + payload.len() + 2);
        enc_bytes(topic.as_bytes(), &mut body);
        body.extend_from_slice(payload);
        self.send(&packet(0x30 | retain as u8, &body))
    }

    pub fn subscribe(&mut self, topics: &[&str]) -> io::Result<()> {
        let pid = self.next_pid;
        self.next_pid = self.next_pid.wrapping_add(1).max(1);
        let mut body = pid.to_be_bytes().to_vec();
        for t in topics {
            enc_bytes(t.as_bytes(), &mut body);
            body.push(0); // QoS 0
        }
        self.send(&packet(0x82, &body))
    }

    /// Waits up to the socket read timeout (250 ms) for one incoming PUBLISH.
    /// Also handles keepalive; returns an error when the connection is dead.
    pub fn poll(&mut self) -> io::Result<Option<Publish>> {
        loop {
            if let Some((h, b)) = take_packet(&mut self.buf)? {
                if h >> 4 == 3 {
                    let qos = (h >> 1) & 3;
                    if b.len() < 2 {
                        continue;
                    }
                    let tl = u16::from_be_bytes([b[0], b[1]]) as usize;
                    let mut off = 2 + tl;
                    if b.len() < off {
                        continue;
                    }
                    let topic = String::from_utf8_lossy(&b[2..off]).into_owned();
                    if qos > 0 {
                        if b.len() < off + 2 {
                            continue;
                        }
                        let pid = [b[off], b[off + 1]];
                        off += 2;
                        if qos == 1 {
                            self.send(&[0x40, 0x02, pid[0], pid[1]])?;
                        }
                    }
                    return Ok(Some(Publish { topic, payload: b[off..].to_vec() }));
                }
                continue; // SUBACK, PINGRESP, ...
            }
            self.keepalive_tick()?;
            if !self.fill()? {
                return Ok(None);
            }
        }
    }

    fn keepalive_tick(&mut self) -> io::Result<()> {
        if self.last_rx.elapsed() > self.keepalive * 3 / 2 {
            return Err(io::Error::new(ErrorKind::TimedOut, "keepalive timeout"));
        }
        if self.last_tx.elapsed() >= self.keepalive / 2 {
            self.send(&[0xC0, 0x00])?;
        }
        Ok(())
    }

    pub fn disconnect(mut self) {
        let _ = self.send(&[0xE0, 0x00]);
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remaining_length_roundtrip() {
        for n in [0usize, 1, 127, 128, 16383, 16384, 2_097_151] {
            let body = vec![7u8; n];
            let mut buf = packet(0x30, &body);
            let (h, b) = take_packet(&mut buf).unwrap().unwrap();
            assert_eq!(h, 0x30);
            assert_eq!(b.len(), n);
            assert!(buf.is_empty());
        }
    }

    #[test]
    fn partial_packet_waits() {
        let mut full = packet(0x30, &[1, 2, 3, 4]);
        let mut part: Vec<u8> = full.drain(..3).collect();
        assert!(take_packet(&mut part).unwrap().is_none());
        part.extend(full);
        assert!(take_packet(&mut part).unwrap().is_some());
    }
}
