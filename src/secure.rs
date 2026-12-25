// Pairing and encryption. Nothing here is home-made crypto:
//   SPAKE2 turns the 6-digit code into a strong key without revealing the code.
//   Noise (the design WireGuard builds on) encrypts everything afterwards.
use crate::wire::{FrameReader, write_frame};
use snow::{Builder, HandshakeState, StatelessTransportState};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use std::io::{self, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

const MAGIC: &[u8; 4] = b"DKB1";
const MODE_PAIR: u8 = 1;
const MODE_CONNECT: u8 = 2;
const PAIR_PATTERN: &str = "Noise_XXpsk0_25519_ChaChaPoly_BLAKE2s";
const CONNECT_PATTERN: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";
const HANDSHAKE_LIMIT: Duration = Duration::from_secs(8);
const MAX_PLAIN: usize = 65535 - 16;

const OK: u8 = 0;
const NO_CODE_SHOWN: u8 = 1;
const WRONG_CODE: u8 = 2;
const NOT_PAIRED: u8 = 3;
const FAILED: u8 = 4;

#[derive(Debug)]
pub enum LinkError {
    Io(io::Error),
    NoCodeShown,
    WrongCode { left: u8 },
    NotPaired,
    NotOurApp,
    Crypto,
}

impl From<io::Error> for LinkError {
    fn from(e: io::Error) -> Self {
        LinkError::Io(e)
    }
}
impl From<snow::Error> for LinkError {
    fn from(_: snow::Error) -> Self {
        LinkError::Crypto
    }
}

pub struct Keys {
    pub private: Zeroizing<Vec<u8>>,
    pub public: [u8; 32],
}

pub fn new_keys() -> Keys {
    let pair = Builder::new(CONNECT_PATTERN.parse().unwrap()).generate_keypair().expect("random numbers");
    Keys { private: Zeroizing::new(pair.private), public: pair.public.try_into().unwrap() }
}

// Every value is equally likely.
pub fn new_code() -> String {
    loop {
        let n = getrandom::u32().expect("random numbers");
        if n < 4_294_000_000 {
            return format!("{:06}", n % 1_000_000);
        }
    }
}

// ---- The encrypted link, once both sides are proven ----

pub struct Sender {
    noise: Arc<StatelessTransportState>,
    out: Mutex<(TcpStream, u64)>,
    closer: TcpStream,
}

impl Sender {
    pub fn send(&self, message: &[u8]) -> io::Result<()> {
        if message.len() > MAX_PLAIN {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut sealed = vec![0u8; message.len() + 16];
        let mut out = self.out.lock().unwrap();
        let n = self.noise.write_message(out.1, message, &mut sealed).map_err(io::Error::other)?;
        out.1 += 1;
        let result = write_frame(&mut out.0, &sealed[..n]);
        if result.is_err() {
            self.close();
        }
        result
    }

    // For file connections: the other side may stop reading for a while (a paused copy, a slow USB stick).
    pub fn allow_slow_reader(&self) {
        let _ = self.out.lock().unwrap().0.set_write_timeout(Some(Duration::from_secs(600)));
    }

    pub fn close(&self) {
        let _ = self.closer.shutdown(Shutdown::Both);
    }
}

pub struct Receiver {
    noise: Arc<StatelessTransportState>,
    stream: TcpStream,
    frames: FrameReader,
    count: u64,
}

impl Receiver {
    pub fn set_timeout(&self, t: Duration) -> io::Result<()> {
        self.stream.set_read_timeout(Some(t))
    }

    // None means nothing arrived within the timeout.
    pub fn poll(&mut self) -> io::Result<Option<Vec<u8>>> {
        let Some(sealed) = self.frames.poll(&mut self.stream)? else { return Ok(None) };
        self.open(sealed).map(Some)
    }

    // Like poll, but with one total deadline that a slow sender cannot stretch.
    pub fn read_before(&mut self, deadline: Instant) -> io::Result<Vec<u8>> {
        let sealed = self.frames.read_before(&mut self.stream, deadline)?;
        self.open(sealed)
    }

    fn open(&mut self, sealed: Vec<u8>) -> io::Result<Vec<u8>> {
        let mut plain = vec![0u8; sealed.len()];
        let n = self.noise.read_message(self.count, &sealed, &mut plain).map_err(io::Error::other)?;
        self.count += 1;
        plain.truncate(n);
        Ok(plain)
    }
}

pub struct Link {
    pub sender: Arc<Sender>,
    pub receiver: Receiver,
    pub peer_key: [u8; 32],
    pub peer_name: String,
}

fn finish(shake: HandshakeState, stream: TcpStream, frames: FrameReader, name: Vec<u8>) -> Result<Link, LinkError> {
    let peer_key = shake.get_remote_static().ok_or(LinkError::Crypto)?.try_into().map_err(|_| LinkError::Crypto)?;
    let noise = Arc::new(shake.into_stateless_transport_mode()?);
    let sender = Sender {
        noise: noise.clone(),
        out: Mutex::new((stream.try_clone()?, 0)),
        closer: stream.try_clone()?,
    };
    Ok(Link {
        sender: Arc::new(sender),
        receiver: Receiver { noise, stream, frames, count: 0 },
        peer_key,
        peer_name: crate::clean_name(&String::from_utf8_lossy(&name)),
    })
}

// ---- Handshake helpers ----

struct Wire {
    stream: TcpStream,
    frames: FrameReader,
    deadline: Instant,
}

impl Wire {
    fn new(stream: TcpStream) -> io::Result<Wire> {
        stream.set_nodelay(true)?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        Ok(Wire { stream, frames: FrameReader::default(), deadline: Instant::now() + HANDSHAKE_LIMIT })
    }
    fn put(&mut self, data: &[u8]) -> io::Result<()> {
        write_frame(&mut self.stream, data)
    }
    fn get(&mut self) -> io::Result<Vec<u8>> {
        self.frames.read_before(&mut self.stream, self.deadline)
    }
    fn put_ok(&mut self, data: &[u8]) -> io::Result<()> {
        self.put(&[&[OK], data].concat())
    }
    fn refuse(&mut self, reason: u8, detail: u8) {
        let _ = self.put(&[reason, detail]);
        let _ = self.stream.shutdown(Shutdown::Write);
    }
    // Answers from the listening side start with a status byte.
    fn get_ok(&mut self) -> Result<Vec<u8>, LinkError> {
        let mut answer = self.get()?;
        match answer.first() {
            Some(&OK) => Ok(answer.split_off(1)),
            Some(&NO_CODE_SHOWN) => Err(LinkError::NoCodeShown),
            Some(&WRONG_CODE) => Err(LinkError::WrongCode { left: answer.get(1).copied().unwrap_or(0) }),
            Some(&NOT_PAIRED) => Err(LinkError::NotPaired),
            Some(&FAILED) => Err(LinkError::Crypto),
            _ => Err(LinkError::NotOurApp),
        }
    }
}

fn step_out(shake: &mut HandshakeState, payload: &[u8]) -> Result<Vec<u8>, LinkError> {
    let mut buf = vec![0u8; payload.len() + 256];
    let n = shake.write_message(payload, &mut buf)?;
    buf.truncate(n);
    Ok(buf)
}

fn step_in(shake: &mut HandshakeState, message: &[u8]) -> Result<Vec<u8>, LinkError> {
    let mut buf = vec![0u8; message.len()];
    let n = shake.read_message(message, &mut buf)?;
    buf.truncate(n);
    Ok(buf)
}

fn ids() -> (Identity, Identity) {
    (Identity::new(b"Deskbridge code typed here"), Identity::new(b"Deskbridge code shown here"))
}

fn psk(raw: Vec<u8>) -> Result<Zeroizing<[u8; 32]>, LinkError> {
    let raw = Zeroizing::new(raw);
    Ok(Zeroizing::new(raw.as_slice().try_into().map_err(|_| LinkError::Crypto)?))
}

// ---- Calling side ----

// The code is typed on this computer. One call tests exactly one code.
pub fn pair_with_code(stream: TcpStream, code: &str, keys: &Keys, my_name: &str) -> Result<Link, LinkError> {
    let mut wire = Wire::new(stream)?;
    let (a, b) = ids();
    wire.stream.write_all(&[MAGIC.as_slice(), &[MODE_PAIR]].concat())?;
    let (spake, first) = Spake2::<Ed25519Group>::start_a(&Password::new(code), &a, &b);
    wire.put(&first)?;
    let answer = wire.get_ok()?;
    let key = psk(spake.finish(&answer).map_err(|_| LinkError::Crypto)?)?;

    let mut shake = Builder::new(PAIR_PATTERN.parse().unwrap())
        .prologue(MAGIC)?
        .local_private_key(&keys.private)?
        .psk(0, &key)?
        .build_initiator()?;
    let hello = step_out(&mut shake, &[])?;
    wire.put(&hello)?;
    let reply = wire.get_ok()?;
    let name = step_in(&mut shake, &reply)?;
    let last = step_out(&mut shake, my_name.as_bytes())?;
    wire.put(&last)?;
    finish(shake, wire.stream, wire.frames, name)
}

pub fn connect_to_peer(stream: TcpStream, keys: &Keys, peer_key: &[u8; 32], my_name: &str) -> Result<Link, LinkError> {
    let mut wire = Wire::new(stream)?;
    wire.stream.write_all(&[MAGIC.as_slice(), &[MODE_CONNECT]].concat())?;
    let mut shake = Builder::new(CONNECT_PATTERN.parse().unwrap())
        .prologue(MAGIC)?
        .local_private_key(&keys.private)?
        .remote_public_key(peer_key)?
        .build_initiator()?;
    let first = step_out(&mut shake, my_name.as_bytes())?;
    wire.put(&first)?;
    let reply = wire.get_ok()?;
    let name = step_in(&mut shake, &reply)?;
    finish(shake, wire.stream, wire.frames, name)
}

// ---- Listening side ----

pub trait Gate {
    // Uses up one try and returns the code with the tries left after it. None = no code on screen.
    fn take_try(&self) -> Option<(String, u8)>;
    // The code was right. Returns false if the code ran out or was used meanwhile.
    fn accept_new(&self, code: &str) -> bool;
    fn is_paired(&self, key: &[u8; 32]) -> bool;
}

pub struct Answered {
    pub link: Link,
    pub newly_paired: bool,
}

pub fn answer(stream: TcpStream, keys: &Keys, my_name: &str, gate: &dyn Gate) -> Result<Answered, LinkError> {
    let mut wire = Wire::new(stream)?;
    let mut start = [0u8; 5];
    wire.stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    io::Read::read_exact(&mut wire.stream, &mut start)?;
    if &start[..4] != MAGIC {
        return Err(LinkError::NotOurApp);
    }
    match start[4] {
        MODE_PAIR => answer_pair(wire, keys, my_name, gate),
        MODE_CONNECT => answer_connect(wire, keys, my_name, gate),
        _ => Err(LinkError::NotOurApp),
    }
}

fn answer_pair(mut wire: Wire, keys: &Keys, my_name: &str, gate: &dyn Gate) -> Result<Answered, LinkError> {
    let first = wire.get()?;
    // The try is spent before anything is sent back, so hanging up early does not give free guesses.
    let Some((code, left)) = gate.take_try() else {
        wire.refuse(NO_CODE_SHOWN, 0);
        return Err(LinkError::NoCodeShown);
    };
    let code = Zeroizing::new(code);
    let (a, b) = ids();
    let (spake, mine) = Spake2::<Ed25519Group>::start_b(&Password::new(code.as_bytes()), &a, &b);
    let Ok(raw) = spake.finish(&first) else {
        wire.refuse(FAILED, 0);
        return Err(LinkError::Crypto);
    };
    let key = psk(raw)?;
    wire.put_ok(&mine)?;

    let mut shake = Builder::new(PAIR_PATTERN.parse().unwrap())
        .prologue(MAGIC)?
        .local_private_key(&keys.private)?
        .psk(0, &key)?
        .build_responder()?;
    let hello = wire.get()?;
    if step_in(&mut shake, &hello).is_err() {
        wire.refuse(WRONG_CODE, left);
        return Err(LinkError::WrongCode { left });
    }
    let reply = step_out(&mut shake, my_name.as_bytes())?;
    wire.put_ok(&reply)?;
    let last = wire.get()?;
    let name = step_in(&mut shake, &last)?;
    if !gate.accept_new(&code) {
        return Err(LinkError::NoCodeShown);
    }
    Ok(Answered { link: finish(shake, wire.stream, wire.frames, name)?, newly_paired: true })
}

fn answer_connect(mut wire: Wire, keys: &Keys, my_name: &str, gate: &dyn Gate) -> Result<Answered, LinkError> {
    let mut shake = Builder::new(CONNECT_PATTERN.parse().unwrap())
        .prologue(MAGIC)?
        .local_private_key(&keys.private)?
        .build_responder()?;
    let first = wire.get()?;
    let Ok(name) = step_in(&mut shake, &first) else {
        wire.refuse(FAILED, 0);
        return Err(LinkError::Crypto);
    };
    let known = shake.get_remote_static().and_then(|k| k.try_into().ok()).is_some_and(|k: [u8; 32]| gate.is_paired(&k));
    if !known {
        wire.refuse(NOT_PAIRED, 0);
        return Err(LinkError::NotPaired);
    }
    let reply = step_out(&mut shake, my_name.as_bytes())?;
    wire.put_ok(&reply)?;
    Ok(Answered { link: finish(shake, wire.stream, wire.frames, name)?, newly_paired: false })
}
