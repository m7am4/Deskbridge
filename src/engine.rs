// Keeps the connection alive. Both computers listen AND call, so one open direction is enough.
use crate::discovery::{self, Hello};
use crate::control::{self, Side};
use crate::sound;
use crate::secure::{self, Gate, Link, LinkError, Sender};
use crate::store::{self, Peer, Settings, Store};
use crate::{DISCOVERY_PORT, DeviceId, TCP_PORTS, clean_name, net};
use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, mpsc};
use std::time::{Duration, Instant};

const CODE_LIFETIME: Duration = Duration::from_secs(180);
const CODE_TRIES: u8 = 5;
// Windows needs about 2 seconds to report "nothing is open there", so wait longer than that.
pub const CALL_LIMIT: Duration = Duration::from_millis(3500);
const MAX_STRANGERS: usize = 8;

const MSG_HELLO: u8 = 1;
const MSG_PING: u8 = 2;
const MSG_PONG: u8 = 3;
const MSG_FORGET: u8 = 4;
const MSG_DIAL: u8 = 5;
const MSG_BULK: u8 = 6;
// 1 = connects only, 2 = also mouse and keyboard, 3 = also clipboard and files, 4 = also sound.
const LEVEL: u8 = 4;
pub const FIRST_COURIER_TYPE: u8 = 64;
const MAX_SERVING: usize = 16;

// One of the few places for callers that have not proven who they are.
struct Slot(Arc<Engine>);
impl Drop for Slot {
    fn drop(&mut self) {
        self.0.strangers.fetch_sub(1, SeqCst);
    }
}

// The mouse and keyboard part, told about every connection.
pub trait Remote: Send + Sync {
    fn linked(&self, i_win_ties: bool);
    fn unlinked(&self);
    fn receive(&self, data: &[u8]);
}

// The clipboard and files part. Big things travel over their own connection, so the mouse never waits for them.
pub trait Courier: Send + Sync {
    fn unlinked(&self);
    fn receive(&self, data: &[u8]);
    // Answers what the other computer asks for on this connection, until it hangs up. The first question was read already.
    fn serve(&self, link: Link, first: Vec<u8>);
}

pub struct Options {
    pub name: String,
    pub bind: Ipv4Addr,
    pub ports: Vec<u16>,
    pub discovery: bool,
    pub discovery_port: u16,
    pub shout_to: Option<SocketAddrV4>, // For tests: instead of the whole network.
    pub ping_every: Duration,
    pub dead_after: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            name: net::computer_name(),
            bind: Ipv4Addr::UNSPECIFIED,
            ports: TCP_PORTS.to_vec(),
            discovery: true,
            discovery_port: DISCOVERY_PORT,
            shout_to: None,
            ping_every: Duration::from_secs(2),
            dead_after: Duration::from_secs(7),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Nearby {
    pub id: DeviceId,
    pub name: String,
    pub addr: SocketAddrV4,
    pub showing_code: bool,
    seen: Instant,
}

struct Code {
    digits: String,
    until: Instant,
    left: u8,
}

struct Session {
    serial: u64,
    sender: Arc<Sender>,
    addr: SocketAddrV4,
    i_called: bool,
    since: Instant,
    delay_ms: Option<u32>,
    level: u8,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    NotPaired,
    Searching { name: String },
    Connected { name: String, addr: SocketAddrV4, delay_ms: Option<u32> },
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub my_name: String,
    pub phase: Phase,
    pub code: Option<(String, u64)>,
    pub nearby: Vec<Nearby>,
    pub message: String,
    pub busy: bool,
    pub port: Option<u16>,
    pub listening: bool,
    pub peer_can_control: bool,
    pub peer_can_share: bool,
    pub peer_can_sound: bool,
}

struct State {
    store: Store,
    nearby: HashMap<DeviceId, Nearby>,
    code: Option<Code>,
    session: Option<Session>,
    message: String,
    busy: bool,
    port: Option<u16>,
    serial: u64,
    udp: Option<Arc<UdpSocket>>,
    udp_generation: u64,
    wake: bool,
}

pub struct Engine {
    pub options: Options,
    my_id: DeviceId,
    keys: secure::Keys,
    state: Mutex<State>,
    bell: Condvar,
    stopping: AtomicBool,
    strangers: AtomicUsize,
    changed: Box<dyn Fn() + Send + Sync>,
    remote: OnceLock<Arc<dyn Remote>>,
    remote_serial: Mutex<u64>,
    heard: Mutex<Instant>,
    courier: OnceLock<Arc<dyn Courier>>,
    sound: OnceLock<Arc<dyn Courier>>,
    awaited: Mutex<HashMap<[u8; 8], mpsc::Sender<Link>>>,
    serving: AtomicUsize,
}

impl Engine {
    pub fn start(store: Store, options: Options, listen: bool, changed: impl Fn() + Send + Sync + 'static) -> Arc<Engine> {
        let keys = secure::Keys { private: store.keys.private.clone(), public: store.keys.public };
        let engine = Arc::new(Engine {
            my_id: store::device_id(&keys.public),
            keys,
            options,
            state: Mutex::new(State {
                store,
                nearby: HashMap::new(),
                code: None,
                session: None,
                message: String::new(),
                busy: false,
                port: None,
                serial: 0,
                udp: None,
                udp_generation: 0,
                wake: false,
            }),
            bell: Condvar::new(),
            stopping: AtomicBool::new(false),
            strangers: AtomicUsize::new(0),
            changed: Box::new(changed),
            remote: OnceLock::new(),
            remote_serial: Mutex::new(0),
            heard: Mutex::new(Instant::now()),
            courier: OnceLock::new(),
            sound: OnceLock::new(),
            awaited: Mutex::new(HashMap::new()),
            serving: AtomicUsize::new(0),
        });
        if listen {
            engine.listen();
        } else {
            engine.open_udp(0);
        }
        engine.thread("caller", |e| e.call_loop());
        engine
    }

    fn thread(self: &Arc<Self>, name: &str, work: impl FnOnce(Arc<Engine>) + Send + 'static) {
        let engine = self.clone();
        let _ = std::thread::Builder::new().name(name.into()).stack_size(256 * 1024).spawn(move || work(engine));
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn say(&self, text: impl Into<String>) {
        self.lock().message = text.into();
        (self.changed)();
    }

    // ---- For the mouse and keyboard part ----

    pub fn set_remote(&self, remote: Arc<dyn Remote>) {
        let _ = self.remote.set(remote);
    }

    pub fn send(&self, data: &[u8]) {
        let sender = self.lock().session.as_ref().map(|x| x.sender.clone());
        if let Some(sender) = sender {
            let _ = sender.send(data);
        }
    }

    pub fn last_heard(&self) -> Instant {
        *self.heard.lock().unwrap()
    }

    pub fn layout(&self) -> (u32, Side) {
        let s = self.lock();
        (s.store.layout_rev, s.store.side)
    }

    pub fn save_layout(&self, rev: u32, side: Side) {
        let mut s = self.lock();
        (s.store.layout_rev, s.store.side) = (rev, side);
        let _ = s.store.save();
    }

    pub fn settings(&self) -> Settings {
        self.lock().store.settings
    }

    pub fn save_settings(&self, settings: Settings) {
        let mut s = self.lock();
        s.store.settings = settings;
        let _ = s.store.save();
    }

    pub fn hushed(&self) -> Option<String> {
        self.lock().store.hushed.clone()
    }

    pub fn save_hushed(&self, id: Option<String>) {
        let mut s = self.lock();
        s.store.hushed = id;
        let _ = s.store.save();
    }

    // ---- Extra connections for big things ----

    pub fn set_courier(&self, courier: Arc<dyn Courier>) {
        let _ = self.courier.set(courier);
    }

    pub fn set_sound(&self, sound: Arc<dyn Courier>) {
        let _ = self.sound.set(sound);
    }

    // Opens a connection on which the other computer answers our requests.
    pub fn open_bulk(self: &Arc<Self>) -> io::Result<Link> {
        let (i_called, sender) = {
            let s = self.lock();
            let x = s.session.as_ref().filter(|x| x.level >= 3).ok_or(io::ErrorKind::NotConnected)?;
            (x.i_called, x.sender.clone())
        };
        if i_called {
            return self.dial_bulk(0, [0; 8]);
        }
        // Only the other computer is known to get through (a firewall may block our calls), so ask it to call.
        let mut ticket = [0u8; 8];
        getrandom::fill(&mut ticket).map_err(|_| io::ErrorKind::Other)?;
        let (give, take) = mpsc::channel();
        self.awaited.lock().unwrap().insert(ticket, give);
        let sent = sender.send(&[&[MSG_DIAL], ticket.as_slice()].concat());
        let link = sent.and_then(|_| take.recv_timeout(Duration::from_secs(8)).map_err(|_| io::ErrorKind::TimedOut.into()));
        self.awaited.lock().unwrap().remove(&ticket);
        link
    }

    fn dial_bulk(&self, mode: u8, ticket: [u8; 8]) -> io::Result<Link> {
        let (addr, key) = {
            let s = self.lock();
            let addr = s.session.as_ref().ok_or(io::ErrorKind::NotConnected)?.addr;
            (addr, s.store.peer.as_ref().ok_or(io::ErrorKind::NotConnected)?.key)
        };
        let (stream, _) = self.call(*addr.ip(), Some(addr.port()))?;
        let mut link = secure::connect_to_peer(stream, &self.keys, &key, &self.options.name)
            .map_err(|_| io::Error::from(io::ErrorKind::PermissionDenied))?;
        link.sender.send(&[&[MSG_BULK, mode], ticket.as_slice()].concat())?;
        match link.receiver.read_before(Instant::now() + Duration::from_secs(5))?.first() {
            Some(&MSG_HELLO) => Ok(link),
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    }

    // Runs only while there is room, so the other computer cannot start endless work here.
    fn with_room(&self, work: impl FnOnce()) {
        if self.serving.fetch_add(1, SeqCst) < MAX_SERVING {
            work();
        }
        self.serving.fetch_sub(1, SeqCst);
    }

    fn serve_bulk(&self, mut link: Link) {
        let Ok(first) = link.receiver.read_before(Instant::now() + Duration::from_secs(30)) else { return link.sender.close() };
        let is_sound = first.first().is_some_and(|k| *k >= sound::FIRST_SOUND_TYPE);
        match if is_sound { self.sound.get() } else { self.courier.get() } {
            Some(courier) => courier.serve(link, first),
            None => link.sender.close(),
        }
    }

    // An old connection that ends late must not switch off the new one.
    fn link_up(&self, serial: u64, i_win_ties: bool) {
        let mut current = self.remote_serial.lock().unwrap();
        if let Some(remote) = self.remote.get().filter(|_| serial > *current) {
            *current = serial;
            remote.linked(i_win_ties);
        }
    }

    fn link_down(&self, serial: u64) {
        let current = self.remote_serial.lock().unwrap();
        if let Some(remote) = self.remote.get().filter(|_| serial == *current) {
            remote.unlinked();
        }
    }

    // ---- What the window calls ----

    pub fn snapshot(&self) -> Snapshot {
        let mut s = self.lock();
        if s.code.as_ref().is_some_and(|c| c.until <= Instant::now()) {
            s.code = None;
            s.message = "That code ran out of time. Show a new one.".into();
        }
        s.nearby.retain(|_, n| n.seen.elapsed() < Duration::from_secs(30));
        let phase = match (&s.store.peer, &s.session) {
            (None, _) => Phase::NotPaired,
            (Some(p), Some(x)) => Phase::Connected { name: p.name.clone(), addr: x.addr, delay_ms: x.delay_ms },
            (Some(p), None) => Phase::Searching { name: p.name.clone() },
        };
        let mut nearby: Vec<_> = s.nearby.values().cloned().collect();
        nearby.sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
        Snapshot {
            my_name: self.options.name.clone(),
            phase,
            code: s.code.as_ref().map(|c| (c.digits.clone(), c.until.saturating_duration_since(Instant::now()).as_secs())),
            nearby,
            message: s.message.clone(),
            busy: s.busy,
            port: s.port,
            listening: s.port.is_some(),
            peer_can_control: s.session.as_ref().is_some_and(|x| x.level >= 2),
            peer_can_share: s.session.as_ref().is_some_and(|x| x.level >= 3),
            peer_can_sound: s.session.as_ref().is_some_and(|x| x.level >= 4),
        }
    }

    pub fn peer(&self) -> Option<Peer> {
        self.lock().store.peer.clone()
    }

    pub fn show_code(&self) {
        {
            let mut s = self.lock();
            if s.store.peer.is_some() {
                return;
            }
            s.code = Some(Code { digits: secure::new_code(), until: Instant::now() + CODE_LIFETIME, left: CODE_TRIES });
            s.message.clear();
        }
        self.shout(false);
        (self.changed)();
    }

    pub fn hide_code(&self) {
        self.lock().code = None;
        (self.changed)();
    }

    pub fn pair(self: &Arc<Self>, ip: Ipv4Addr, port: Option<u16>, code: &str) {
        let code: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
        if code.len() != 6 {
            return self.say("The code has 6 digits. Check it and try again.");
        }
        {
            let mut s = self.lock();
            if s.busy || s.store.peer.is_some() {
                return;
            }
            s.busy = true;
            s.message = format!("Connecting to {ip}...");
        }
        (self.changed)();
        self.thread("pair", move |e| {
            let result = e.call(ip, port).map_err(LinkError::Io).and_then(|(stream, addr)| {
                secure::pair_with_code(stream, &code, &e.keys, &e.options.name).map(|link| (link, addr))
            });
            e.lock().busy = false;
            match result {
                Ok((link, addr)) => e.run_session(link, addr, true, true, None),
                Err(err) => e.say(explain(&err, ip)),
            }
        });
    }

    // Forgets the other computer here, and tells it to do the same if it is connected.
    pub fn forget(&self) {
        let sender = self.lock().session.as_ref().map(|x| x.sender.clone());
        if let Some(sender) = sender {
            let _ = sender.send(&[MSG_FORGET]);
        }
        self.drop_peer("Forgotten. You can pair again whenever you like.");
    }

    // Call after sleep or when the network changed: drops a dead link and looks again at once.
    pub fn refresh(&self) {
        let mut s = self.lock();
        if let Some(x) = &s.session {
            x.sender.close();
        }
        s.wake = true;
        self.bell.notify_all();
    }

    pub fn look_around(&self) {
        self.shout(true);
    }

    pub fn firewall_asked(&self) -> bool {
        self.lock().store.firewall_asked
    }

    pub fn set_firewall_asked(&self) {
        let mut s = self.lock();
        s.store.firewall_asked = true;
        let _ = s.store.save();
    }

    pub fn stop(&self) {
        self.stopping.store(true, SeqCst);
        let mut s = self.lock();
        if let Some(x) = &s.session {
            x.sender.close();
        }
        s.udp_generation += 1;
        s.udp = None;
        let port = s.port.take();
        self.bell.notify_all();
        drop(s);
        if let Some(port) = port {
            let ip = if self.options.bind.is_unspecified() { Ipv4Addr::LOCALHOST } else { self.options.bind };
            let _ = TcpStream::connect_timeout(&SocketAddr::from((ip, port)), Duration::from_millis(300));
        }
    }

    fn drop_peer(&self, why: &str) {
        {
            let mut s = self.lock();
            if let Some(x) = s.session.take() {
                x.sender.close();
            }
            s.store.peer = None;
            s.message = why.into();
            if s.store.save().is_err() {
                s.message = "Could not save the settings file. Is the disk full?".into();
            }
        }
        (self.changed)();
    }

    // ---- Answering calls ----

    pub fn listen(self: &Arc<Self>) {
        if self.lock().port.is_some() {
            return;
        }
        for &port in &self.options.ports {
            if let Ok(listener) = TcpListener::bind((self.options.bind, port)) {
                self.lock().port = listener.local_addr().ok().map(|a| a.port());
                self.thread("answer", move |e| e.answer_loop(listener));
                break;
            }
        }
        self.open_udp(self.options.discovery_port);
        (self.changed)();
    }

    fn answer_loop(self: Arc<Self>, listener: TcpListener) {
        loop {
            let call = listener.accept();
            if self.stopping.load(SeqCst) {
                return;
            }
            let Ok((stream, SocketAddr::V4(addr))) = call else {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            };
            if self.strangers.fetch_add(1, SeqCst) >= MAX_STRANGERS {
                self.strangers.fetch_sub(1, SeqCst);
                continue;
            }
            let slot = Slot(self.clone());
            self.thread("answered", move |e| {
                let result = secure::answer(stream, &e.keys, &e.options.name, &*e);
                match result {
                    Ok(done) => e.run_session(done.link, addr, false, done.newly_paired, Some(slot)),
                    Err(LinkError::WrongCode { left }) if left > 0 => {
                        e.say(format!("Someone typed a wrong code. {left} tries left."));
                    }
                    Err(LinkError::WrongCode { .. }) => e.say("Too many wrong codes, so this code was cancelled. Show a new one."),
                    Err(_) => {}
                }
            });
        }
    }

    // ---- Calling ----

    fn call(&self, ip: Ipv4Addr, port: Option<u16>) -> io::Result<(TcpStream, SocketAddrV4)> {
        let ports = port.map(|p| vec![p]).unwrap_or(TCP_PORTS.to_vec());
        let mut last = io::Error::from(io::ErrorKind::TimedOut);
        for p in ports {
            let addr = SocketAddrV4::new(ip, p);
            match TcpStream::connect_timeout(&addr.into(), CALL_LIMIT) {
                Ok(stream) => return Ok((stream, addr)),
                Err(e) => last = e,
            }
            // Only a clear "no" is worth trying the next port for.
            if last.kind() != io::ErrorKind::ConnectionRefused {
                break;
            }
        }
        Err(last)
    }

    fn call_loop(self: Arc<Self>) {
        let mut fails = 0u32;
        loop {
            {
                let mut s = self.lock();
                loop {
                    if self.stopping.load(SeqCst) {
                        return;
                    }
                    if s.store.peer.is_none() || s.session.is_some() {
                        fails = 0;
                        s.wake = false;
                        s = self.bell.wait(s).unwrap();
                        continue;
                    }
                    if std::mem::take(&mut s.wake) {
                        fails = 0;
                    }
                    break;
                }
            }
            let Some(peer) = self.peer() else { continue };
            // The two computers start slightly apart, so they rarely call at the same moment.
            if fails == 0 && self.my_id > peer.id() {
                self.pause(Duration::from_millis(700));
            }
            if self.lock().session.is_some() {
                continue;
            }
            self.shout(true);
            let mut places: Vec<SocketAddrV4> = Vec::new();
            {
                let s = self.lock();
                places.extend(s.nearby.get(&peer.id()).map(|n| n.addr));
                places.extend(peer.addr);
            }
            places.dedup();
            for addr in places {
                let Ok((stream, addr)) = self.call(*addr.ip(), Some(addr.port())) else { continue };
                match secure::connect_to_peer(stream, &self.keys, &peer.key, &self.options.name) {
                    Ok(link) => {
                        self.thread("session", move |e| e.run_session(link, addr, true, false, None));
                        self.pause(Duration::from_secs(1));
                        break;
                    }
                    Err(LinkError::NotPaired) => self.say(format!(
                        "{} no longer knows this computer. Press Forget on both computers, then pair again.", peer.name
                    )),
                    Err(_) => {}
                }
            }
            fails += 1;
            self.pause(Duration::from_secs([1, 2, 4, 5][fails.min(4) as usize - 1]));
        }
    }

    // Sleeps, but wakes up early when something changed.
    fn pause(&self, time: Duration) {
        let s = self.lock();
        if self.stopping.load(SeqCst) || s.wake {
            return;
        }
        let _ = self.bell.wait_timeout_while(s, time, |s| !s.wake && s.session.is_none() && !self.stopping.load(SeqCst));
    }

    // ---- Finding computers ----

    fn open_udp(self: &Arc<Self>, port: u16) {
        if !self.options.discovery {
            return;
        }
        let Ok(socket) = UdpSocket::bind((self.options.bind, port)).or_else(|_| UdpSocket::bind((self.options.bind, 0))) else { return };
        let _ = socket.set_broadcast(true);
        let _ = socket.set_read_timeout(Some(Duration::from_secs(4)));
        let socket = Arc::new(socket);
        let generation = {
            let mut s = self.lock();
            s.udp = Some(socket.clone());
            s.udp_generation += 1;
            s.udp_generation
        };
        self.thread("discovery", move |e| e.discovery_loop(socket, generation));
    }

    fn shout(&self, asking: bool) {
        let (socket, hello) = {
            let s = self.lock();
            (s.udp.clone(), self.hello(&s, asking))
        };
        if let Some(socket) = socket {
            match self.options.shout_to {
                Some(to) => drop(socket.send_to(&hello.encode(), to)),
                None => discovery::shout(&socket, &hello),
            }
        }
    }

    fn hello(&self, s: &State, asking: bool) -> Hello {
        Hello { id: self.my_id, port: s.port.unwrap_or(0), name: self.options.name.clone(), asking, showing_code: s.code.is_some() }
    }

    fn discovery_loop(self: Arc<Self>, socket: Arc<UdpSocket>, generation: u64) {
        let mut buf = [0u8; 512];
        let mut last_shout: Option<Instant> = None;
        loop {
            let quiet = {
                let s = self.lock();
                if s.udp_generation != generation {
                    return;
                }
                s.store.peer.is_some()
            };
            if !quiet && last_shout.is_none_or(|t| t.elapsed() >= Duration::from_secs(4)) {
                last_shout = Some(Instant::now());
                self.shout(true);
            }
            let (n, from) = match socket.recv_from(&mut buf) {
                Ok((n, SocketAddr::V4(from))) => (n, from),
                Ok(_) => continue,
                Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => continue,
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
            };
            let Some(hello) = Hello::decode(&buf[..n]) else { continue };
            if hello.id == self.my_id {
                continue;
            }
            if hello.asking {
                let answer = self.hello(&self.lock(), false);
                let _ = socket.send_to(&answer.encode(), from);
            }
            self.saw(hello, *from.ip());
        }
    }

    fn saw(&self, hello: Hello, ip: Ipv4Addr) {
        let port = if hello.port == 0 { TCP_PORTS[0] } else { hello.port };
        let addr = SocketAddrV4::new(ip, port);
        let mut s = self.lock();
        let known = s.nearby.get(&hello.id);
        if known.is_none() && s.nearby.len() >= 32 {
            return;
        }
        let news = known.is_none_or(|n| n.addr != addr || n.name != hello.name || n.showing_code != hello.showing_code);
        s.nearby.insert(hello.id, Nearby { id: hello.id, name: hello.name, addr, showing_code: hello.showing_code, seen: Instant::now() });
        if news && s.session.is_none() && s.store.peer.as_ref().is_some_and(|p| p.id() == hello.id) {
            s.wake = true;
            self.bell.notify_all();
        }
        drop(s);
        if news {
            (self.changed)();
        }
    }

    // ---- A live connection ----

    fn run_session(self: &Arc<Self>, mut link: Link, addr: SocketAddrV4, i_called: bool, new_pair: bool, slot: Option<Slot>) {
        let port = self.lock().port.unwrap_or(0);
        let sender = link.sender.clone();
        let first = [&[MSG_HELLO], port.to_be_bytes().as_slice(), &[LEVEL]].concat();
        // Their first message proves the other side is live and not a recording of an old call.
        let greeting = sender.send(&first).and_then(|_| link.receiver.read_before(Instant::now() + Duration::from_secs(5))).ok();
        if let Some([MSG_BULK, mode, ticket @ ..]) = greeting.as_deref() {
            drop(slot);
            if *mode == 0 {
                self.with_room(|| self.serve_bulk(link));
            } else if let Ok(ticket) = <[u8; 8]>::try_from(ticket) {
                if let Some(give) = self.awaited.lock().unwrap().remove(&ticket) {
                    let _ = give.send(link);
                }
            }
            return;
        }
        let level = greeting.as_ref().and_then(|g| g.get(3).copied()).unwrap_or(1);
        let serial = match greeting.as_deref() {
            Some([MSG_HELLO, hi, lo, ..]) => {
                // An incoming call comes from a random port, so remember the one that can be called back.
                let theirs = u16::from_be_bytes([*hi, *lo]);
                let port = if i_called { addr.port() } else if theirs != 0 { theirs } else { TCP_PORTS[0] };
                self.register(&link, SocketAddrV4::new(*addr.ip(), port), i_called, new_pair, level)
            }
            _ => None,
        };
        // Only now is the caller proven real, so only now does it stop counting as a stranger.
        drop(slot);
        let Some(serial) = serial else {
            sender.close();
            if new_pair {
                self.say("The connection broke while pairing. Show a new code and try again.");
            }
            return;
        };
        *self.heard.lock().unwrap() = Instant::now();
        if level >= 2 {
            self.link_up(serial, self.my_id < store::device_id(&link.peer_key));
        }
        (self.changed)();

        let ping_every = self.options.ping_every;
        let _ = link.receiver.set_timeout(ping_every / 2);
        let started = Instant::now();
        let (mut heard, mut pinged) = (Instant::now(), Instant::now() - ping_every);
        let mut forgotten = false;
        loop {
            if pinged.elapsed() >= ping_every {
                pinged = Instant::now();
                let stamp = (started.elapsed().as_micros() as u64).to_be_bytes();
                if sender.send(&[&[MSG_PING], stamp.as_slice()].concat()).is_err() {
                    break;
                }
            }
            match link.receiver.poll() {
                Ok(Some(m)) => {
                    heard = Instant::now();
                    *self.heard.lock().unwrap() = heard;
                    match m.split_first() {
                        Some((&kind, _)) if kind >= FIRST_COURIER_TYPE => {
                            if let Some(courier) = self.courier.get() {
                                courier.receive(&m);
                            }
                        }
                        Some((&MSG_DIAL, ticket)) if ticket.len() == 8 => {
                            let ticket: [u8; 8] = ticket.try_into().unwrap();
                            self.thread("bulk", move |e| {
                                e.with_room(|| {
                                    if let Ok(link) = e.dial_bulk(1, ticket) {
                                        e.serve_bulk(link);
                                    }
                                });
                            });
                        }
                        Some((&kind, _)) if kind >= control::FIRST_TYPE => {
                            if let Some(remote) = self.remote.get() {
                                remote.receive(&m);
                            }
                        }
                        Some((&MSG_PING, stamp)) if stamp.len() == 8 => {
                            if sender.send(&[&[MSG_PONG], stamp].concat()).is_err() {
                                break;
                            }
                        }
                        Some((&MSG_PONG, stamp)) => {
                            if let Ok(stamp) = stamp.try_into().map(u64::from_be_bytes) {
                                let ms = (started.elapsed().as_micros() as u64).saturating_sub(stamp) / 1000;
                                self.note_delay(serial, ms as u32);
                            }
                        }
                        Some((&MSG_FORGET, _)) => {
                            forgotten = true;
                            break;
                        }
                        _ => {} // From a newer version: ignore.
                    }
                }
                Ok(None) if heard.elapsed() < self.options.dead_after => {}
                _ => break,
            }
        }
        self.link_down(serial);
        sender.close();
        {
            let mut s = self.lock();
            if s.session.as_ref().is_some_and(|x| x.serial == serial) {
                s.session = None;
                s.wake = true;
            } else {
                forgotten = false;
            }
            self.bell.notify_all();
        }
        for courier in [&self.courier, &self.sound].into_iter().filter_map(OnceLock::get) {
            courier.unlinked();
        }
        if forgotten {
            self.drop_peer("The other computer pressed Forget, so the pairing ended.");
        }
        (self.changed)();
    }

    fn note_delay(&self, serial: u64, ms: u32) {
        let mut s = self.lock();
        if let Some(x) = s.session.as_mut().filter(|x| x.serial == serial) {
            let first = x.delay_ms.replace(ms).is_none();
            drop(s);
            if first {
                (self.changed)();
            }
        }
    }

    // Makes this link the one in use. Returns None if another link should be kept instead.
    fn register(&self, link: &Link, addr: SocketAddrV4, i_called: bool, new_pair: bool, level: u8) -> Option<u64> {
        let mut s = self.lock();
        let peer_id = store::device_id(&link.peer_key);
        if self.stopping.load(SeqCst) {
            return None;
        }
        match &s.store.peer {
            Some(p) if p.key != link.peer_key => return None,
            None if !new_pair => return None,
            _ => {}
        }
        // Both called at the same moment: both sides keep the call made by the lower id.
        if let Some(old) = &s.session {
            let right_way = old.i_called == (self.my_id < peer_id);
            if right_way && old.i_called != i_called && old.since.elapsed() < Duration::from_secs(3) {
                return None;
            }
            old.sender.close();
        }
        let peer = Peer { key: link.peer_key, name: clean_name(&link.peer_name), addr: Some(addr) };
        s.message.clear();
        if s.store.peer.as_ref() != Some(&peer) {
            s.store.peer = Some(peer);
            if s.store.save().is_err() {
                s.message = "Connected, but the settings file could not be saved. Is the disk full?".into();
            }
        }
        s.code = None;
        s.serial += 1;
        let serial = s.serial;
        s.session = Some(Session { serial, sender: link.sender.clone(), addr, i_called, since: Instant::now(), delay_ms: None, level });
        self.bell.notify_all();
        Some(serial)
    }
}

impl Gate for Engine {
    fn take_try(&self) -> Option<(String, u8)> {
        let mut s = self.lock();
        if s.store.peer.is_some() {
            return None;
        }
        let code = s.code.as_mut().filter(|c| c.until > Instant::now() && c.left > 0)?;
        code.left -= 1;
        let answer = (code.digits.clone(), code.left);
        if answer.1 == 0 {
            // Last try: keep it only long enough for this one attempt to finish.
            code.until = code.until.min(Instant::now() + Duration::from_secs(8));
        }
        Some(answer)
    }

    fn accept_new(&self, code: &str) -> bool {
        let mut s = self.lock();
        let good = s.code.as_ref().is_some_and(|c| c.digits == code && c.until > Instant::now());
        if good {
            s.code = None;
        }
        good
    }

    fn is_paired(&self, key: &[u8; 32]) -> bool {
        self.lock().store.peer.as_ref().is_some_and(|p| &p.key == key)
    }
}

fn explain(e: &LinkError, ip: Ipv4Addr) -> String {
    match e {
        LinkError::Io(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
            format!("{ip} is switched on, but Deskbridge is not open there. Open it, then try again.")
        }
        LinkError::Io(e) if e.kind() == io::ErrorKind::TimedOut => {
            format!("No answer from {ip}. Press Fix connection on both computers to find out why.")
        }
        LinkError::Io(e) => format!("The connection to {ip} broke ({e}). Press Fix connection to find out why."),
        LinkError::NoCodeShown => "The other computer is not showing a code. Press Show a code there first.".into(),
        LinkError::WrongCode { left: 0 } => "Wrong code, and that was the last try. Show a new code on the other computer.".into(),
        LinkError::WrongCode { left } => format!("Wrong code. {left} tries left."),
        LinkError::NotPaired => "The other computer does not know this one. Pair them with a code.".into(),
        LinkError::NotOurApp => format!("Something answered at {ip}, but it is not Deskbridge. Check the IP address."),
        LinkError::Crypto => "The secure check failed. Use the same Deskbridge version on both computers, then try again.".into(),
    }
}
