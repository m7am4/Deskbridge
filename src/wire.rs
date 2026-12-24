// Splits the TCP stream into frames: 2 bytes of length, then the data.
use std::io::{self, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

pub fn write_frame(out: &mut impl Write, data: &[u8]) -> io::Result<()> {
    let len = u16::try_from(data.len()).map_err(|_| io::Error::from(ErrorKind::InvalidInput))?;
    let mut packet = Vec::with_capacity(data.len() + 2);
    packet.extend_from_slice(&len.to_be_bytes());
    packet.extend_from_slice(data);
    out.write_all(&packet)
}

#[derive(Default)]
pub struct FrameReader {
    buf: Vec<u8>,
}

impl FrameReader {
    // Returns None when the read timed out. A half-received frame is kept for the next call.
    pub fn poll(&mut self, input: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
        let mut chunk = [0u8; 2048];
        loop {
            if let Some(frame) = self.take() {
                return Ok(Some(frame));
            }
            match input.read(&mut chunk) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Ok(None),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }

    // One total deadline, so a slow sender cannot hold a connection open forever.
    pub fn read_before(&mut self, stream: &mut TcpStream, deadline: Instant) -> io::Result<Vec<u8>> {
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ErrorKind::TimedOut.into());
            }
            stream.set_read_timeout(Some(left.max(Duration::from_millis(1))))?;
            if let Some(frame) = self.poll(&mut Limited { stream, deadline })? {
                return Ok(frame);
            }
        }
    }

    fn take(&mut self) -> Option<Vec<u8>> {
        let len = u16::from_be_bytes([*self.buf.first()?, *self.buf.get(1)?]) as usize;
        if self.buf.len() < len + 2 {
            return None;
        }
        let frame = self.buf[2..len + 2].to_vec();
        self.buf.drain(..len + 2);
        Some(frame)
    }
}

struct Limited<'a> {
    stream: &'a mut TcpStream,
    deadline: Instant,
}

impl Read for Limited<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if Instant::now() >= self.deadline {
            return Err(ErrorKind::TimedOut.into());
        }
        self.stream.read(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Gives one byte at a time with a timeout in between, like a bad Wi-Fi link.
    struct Drip(Vec<u8>, bool);
    impl Read for Drip {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.1 = !self.1;
            if self.1 {
                return Err(ErrorKind::TimedOut.into());
            }
            if self.0.is_empty() {
                return Ok(0);
            }
            buf[0] = self.0.remove(0);
            Ok(1)
        }
    }

    #[test]
    fn frames_survive_timeouts_in_the_middle() {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, b"hello").unwrap();
        write_frame(&mut bytes, b"").unwrap();
        write_frame(&mut bytes, b"again").unwrap();
        let (mut drip, mut reader, mut got) = (Drip(bytes, false), FrameReader::default(), Vec::new());
        loop {
            match reader.poll(&mut drip) {
                Ok(Some(f)) => got.push(f),
                Ok(None) => {}
                Err(e) => {
                    assert_eq!(e.kind(), ErrorKind::UnexpectedEof);
                    break;
                }
            }
        }
        assert_eq!(got, vec![b"hello".to_vec(), vec![], b"again".to_vec()]);
    }

    #[test]
    fn oversized_frame_is_refused() {
        assert!(write_frame(&mut Vec::new(), &vec![0; 70_000]).is_err());
    }
}
