// Two real engines talking over this PC's own loopback address.
use deskbridge_core::engine::{Engine, Options, Phase};
use deskbridge_core::secure;
use deskbridge_core::store::{Peer, Store};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;

fn folder(name: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!("deskbridge-test-{}-{}-{name}", std::process::id(), N.fetch_add(1, SeqCst)));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn start(dir: &PathBuf, name: &str, port: u16) -> Arc<Engine> {
    let options = Options {
        name: name.into(),
        bind: LOCAL,
        ports: vec![port],
        discovery: false,
        ..timing()
    };
    Engine::start(Store::open(dir).unwrap(), options, true, || {})
}

fn timing() -> Options {
    Options {
        ping_every: Duration::from_millis(200),
        dead_after: Duration::from_millis(900),
        ..Options::default()
    }
}

fn wait(what: &str, limit: u64, check: impl Fn() -> bool) {
    let start = Instant::now();
    while !check() {
        assert!(start.elapsed() < Duration::from_secs(limit), "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn connected(e: &Engine) -> bool {
    matches!(e.snapshot().phase, Phase::Connected { .. })
}
fn port(e: &Engine) -> u16 {
    e.snapshot().port.unwrap()
}
fn code(e: &Engine) -> String {
    e.show_code();
    e.snapshot().code.unwrap().0
}
fn wrong(code: &str) -> String {
    format!("{:06}", (code.parse::<u32>().unwrap() + 1) % 1_000_000)
}
fn try_pair(from: &Arc<Engine>, port: u16, code: &str) -> String {
    from.pair(LOCAL, Some(port), code);
    wait("pairing answer", 10, || !from.snapshot().busy);
    std::thread::sleep(Duration::from_millis(60));
    from.snapshot().message
}

#[test]
fn right_code_pairs_and_both_know_the_name() {
    let (a, b) = (start(&folder("a"), "PC", 0), start(&folder("b"), "Laptop", 0));
    let c = code(&a);
    try_pair(&b, port(&a), &format!("{} {}", &c[..3], &c[3..]));
    wait("both connected", 5, || connected(&a) && connected(&b));
    assert_eq!(a.peer().unwrap().name, "Laptop");
    assert_eq!(b.peer().unwrap().name, "PC");
    assert!(a.snapshot().code.is_none(), "a code works once");
    a.stop();
    b.stop();
}

#[test]
fn five_wrong_codes_cancel_the_code() {
    let (a, b) = (start(&folder("a"), "PC", 0), start(&folder("b"), "Laptop", 0));
    let c = code(&a);
    for left in (1..=4).rev() {
        assert!(try_pair(&b, port(&a), &wrong(&c)).contains(&format!("{left} tries left")));
    }
    assert!(try_pair(&b, port(&a), &wrong(&c)).contains("last try"));
    assert!(try_pair(&b, port(&a), &c).contains("not showing a code"), "even the right code must fail now");
    assert!(a.peer().is_none() && b.peer().is_none());
    a.stop();
    b.stop();
}

#[test]
fn hanging_up_early_still_uses_a_try() {
    let (a, b) = (start(&folder("a"), "PC", 0), start(&folder("b"), "Laptop", 0));
    let c = code(&a);
    for _ in 0..5 {
        let mut s = TcpStream::connect((LOCAL, port(&a))).unwrap();
        s.write_all(b"DKB1\x01\x00\x21").unwrap();
        s.write_all(&[0x41; 33]).unwrap();
        let _ = s.read(&mut [0u8; 64]);
    }
    assert!(try_pair(&b, port(&a), &c).contains("not showing a code"));
    a.stop();
    b.stop();
}

#[test]
fn no_code_on_screen_means_no_pairing() {
    let (a, b) = (start(&folder("a"), "PC", 0), start(&folder("b"), "Laptop", 0));
    assert!(try_pair(&b, port(&a), "123456").contains("not showing a code"));
    a.stop();
    b.stop();
}

#[test]
fn junk_and_strangers_do_not_break_anything() {
    let (a, b, stranger) = (start(&folder("a"), "PC", 0), start(&folder("b"), "Laptop", 0), start(&folder("c"), "Stranger", 0));
    let c = code(&a);
    try_pair(&b, port(&a), &c);
    wait("connected", 5, || connected(&a) && connected(&b));
    for junk in [&b"GET / HTTP/1.1\r\n\r\n"[..], b"DKB1\x02\xff\xff", b"DKB1\x02\x00\x04abcd", b"DKB1\x09", b""] {
        let mut s = TcpStream::connect((LOCAL, port(&a))).unwrap();
        s.write_all(junk).unwrap();
        let _ = s.shutdown(Shutdown::Write);
    }
    a.show_code();
    assert!(a.snapshot().code.is_none(), "a paired computer shows no code");
    assert!(try_pair(&stranger, port(&a), &c).contains("not showing a code"));
    std::thread::sleep(Duration::from_millis(1200));
    assert!(connected(&a) && connected(&b) && !connected(&stranger));
    a.stop();
    b.stop();
    stranger.stop();
}

#[test]
fn reconnects_after_a_restart_without_a_code() {
    let (da, db) = (folder("a"), folder("b"));
    let (a, b) = (start(&da, "PC", 0), start(&db, "Laptop", 0));
    let a_port = port(&a);
    let c = code(&a);
    try_pair(&b, a_port, &c);
    wait("connected", 5, || connected(&a) && connected(&b));
    a.stop();
    wait("drop noticed", 3, || !connected(&b));
    std::thread::sleep(Duration::from_millis(300));
    let a = start(&da, "PC", a_port);
    wait("reconnected", 12, || connected(&a) && connected(&b));
    a.stop();
    b.stop();
}

#[test]
fn forget_ends_the_pairing_on_both() {
    let (a, b) = (start(&folder("a"), "PC", 0), start(&folder("b"), "Laptop", 0));
    let c = code(&a);
    try_pair(&b, port(&a), &c);
    wait("connected", 5, || connected(&a) && connected(&b));
    a.forget();
    wait("both forgot", 3, || a.peer().is_none() && b.peer().is_none());
    a.stop();
    b.stop();
}

// A middle man that can freeze the line (Wi-Fi gone, no goodbye) and records what passes.
struct Proxy {
    port: u16,
    frozen: Arc<AtomicBool>,
    seen: Arc<Mutex<Vec<u8>>>,
}
fn proxy(to: u16) -> Proxy {
    let listener = TcpListener::bind((LOCAL, 0)).unwrap();
    let p = Proxy { port: listener.local_addr().unwrap().port(), frozen: Default::default(), seen: Default::default() };
    let (frozen, seen) = (p.frozen.clone(), p.seen.clone());
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let Ok(server) = TcpStream::connect(SocketAddr::from((LOCAL, to))) else { continue };
            for (mut from, mut into) in [(client.try_clone().unwrap(), server.try_clone().unwrap()), (server, client)] {
                let (frozen, seen) = (frozen.clone(), seen.clone());
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = from.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                        if frozen.load(SeqCst) {
                            continue;
                        }
                        seen.lock().unwrap().extend_from_slice(&buf[..n]);
                        if into.write_all(&buf[..n]).is_err() {
                            break;
                        }
                    }
                    let _ = into.shutdown(Shutdown::Both);
                });
            }
        }
    });
    p
}

#[test]
fn silent_wifi_loss_is_noticed_and_repaired_and_names_are_encrypted() {
    let (a, b) = (start(&folder("a"), "SECRETNAMEA", 0), start(&folder("b"), "SECRETNAMEB", 0));
    let line = proxy(port(&a));
    let c = code(&a);
    try_pair(&b, line.port, &c);
    wait("connected", 5, || connected(&a) && connected(&b));
    line.frozen.store(true, SeqCst);
    let cut = Instant::now();
    // The repair takes milliseconds, so look at the way it goes: B first reached A through the line that is now dead.
    let old_way = |e: &Engine| matches!(e.snapshot().phase, Phase::Connected { addr, .. } if addr.port() == line.port);
    wait("a new way, while the old one is still dead", 15, || connected(&a) && connected(&b) && !old_way(&b));
    println!("repaired after {:?}", cut.elapsed());
    // Longer than a dead connection can go unnoticed: the new one is really alive.
    std::thread::sleep(Duration::from_millis(1500));
    assert!(connected(&a) && connected(&b));
    let seen = line.seen.lock().unwrap().clone();
    for secret in ["SECRETNAME", c.as_str()] {
        assert!(!seen.windows(secret.len()).any(|w| w == secret.as_bytes()), "{secret} crossed the network unencrypted");
    }
    a.stop();
    b.stop();
}

#[test]
fn settings_file_hides_the_key_and_survives_damage() {
    let dir = folder("s");
    let first = Store::open(&dir).unwrap();
    let private: String = first.keys.private.iter().map(|b| format!("{b:02x}")).collect();
    let file = dir.join("settings.txt");
    assert!(!std::fs::read_to_string(&file).unwrap().contains(&private));
    assert_eq!(Store::open(&dir).unwrap().keys.public, first.keys.public);
    std::fs::write(&file, "private=zz").unwrap();
    assert_ne!(Store::open(&dir).unwrap().keys.public, first.keys.public);
}

#[test]
fn both_restarting_together_settles_on_one_connection() {
    let (da, db) = (folder("a"), folder("b"));
    let (a, b) = (start(&da, "PC", 0), start(&db, "Laptop", 0));
    let (pa, pb) = (port(&a), port(&b));
    let c = code(&a);
    try_pair(&b, pa, &c);
    wait("connected", 5, || connected(&a) && connected(&b));
    for _ in 0..3 {
        a.stop();
        b.stop();
        std::thread::sleep(Duration::from_millis(300));
    }
    let (a, b) = (start(&da, "PC", pa), start(&db, "Laptop", pb));
    wait("connected again", 12, || connected(&a) && connected(&b));
    // It must stay up, not flap between the two calls.
    std::thread::sleep(Duration::from_millis(1500));
    for _ in 0..50 {
        assert!(connected(&a) && connected(&b));
        std::thread::sleep(Duration::from_millis(20));
    }
    a.stop();
    b.stop();
}

fn free_udp() -> u16 {
    UdpSocket::bind((LOCAL, 0)).unwrap().local_addr().unwrap().port()
}
fn start_finding(dir: &PathBuf, name: &str, mine: u16, other: u16) -> Arc<Engine> {
    let options = Options {
        name: name.into(),
        bind: LOCAL,
        ports: vec![0],
        discovery_port: mine,
        shout_to: Some(SocketAddrV4::new(LOCAL, other)),
        ..timing()
    };
    Engine::start(Store::open(dir).unwrap(), options, true, || {})
}

#[test]
fn computers_find_each_other_and_follow_a_changed_address() {
    let (da, db, ua, ub) = (folder("a"), folder("b"), free_udp(), free_udp());
    let (a, b) = (start_finding(&da, "PC", ua, ub), start_finding(&db, "Laptop", ub, ua));
    wait("found", 10, || a.snapshot().nearby.len() == 1 && b.snapshot().nearby.len() == 1);
    let found = b.snapshot().nearby[0].clone();
    assert_eq!((found.name.as_str(), found.addr.port()), ("PC", port(&a)));
    let c = code(&a);
    try_pair(&b, found.addr.port(), &c);
    wait("connected", 5, || connected(&a) && connected(&b));
    // Both come back on new ports, so the saved addresses are wrong and only finding can help.
    a.stop();
    b.stop();
    std::thread::sleep(Duration::from_millis(4500));
    let (a, b) = (start_finding(&da, "PC", ua, ub), start_finding(&db, "Laptop", ub, ua));
    wait("connected at the new address", 15, || connected(&a) && connected(&b));
    a.stop();
    b.stop();
}

#[test]
fn a_closed_app_is_not_mistaken_for_a_firewall() {
    use deskbridge_core::diagnose::{Door, gather};
    let b = start(&folder("b"), "Laptop", 0);
    let closed = TcpListener::bind((LOCAL, 0)).unwrap().local_addr().unwrap().port();
    assert_eq!(gather(&b, Some((LOCAL, Some(closed)))).target.unwrap().door, Door::Refused);
    assert!(try_pair(&b, closed, "123456").contains("not open there"));
    b.stop();
}

#[test]
fn a_recorded_call_played_back_many_times_cannot_pile_up() {
    let keys = secure::new_keys();
    let mut store = Store::open(&folder("replay")).unwrap();
    store.peer = Some(Peer { key: keys.public, name: "x".into(), addr: None });
    let server_key = store.keys.public;
    let e = Engine::start(store, Options { bind: LOCAL, ports: vec![0], discovery: false, ..timing() }, true, || {});
    // Record what a real caller says first.
    let fake = TcpListener::bind((LOCAL, 0)).unwrap();
    let at = fake.local_addr().unwrap();
    let caller = std::thread::spawn(move || drop(secure::connect_to_peer(TcpStream::connect(at).unwrap(), &keys, &server_key, "x")));
    let (mut c, _) = fake.accept().unwrap();
    let mut tape = vec![0; 7];
    c.read_exact(&mut tape).unwrap();
    let mut rest = vec![0; u16::from_be_bytes([tape[5], tape[6]]) as usize];
    c.read_exact(&mut rest).unwrap();
    tape.extend(rest);
    drop(c);
    caller.join().unwrap();

    let mut held = Vec::new();
    for _ in 0..30 {
        let mut t = TcpStream::connect((LOCAL, port(&e))).unwrap();
        t.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
        let _ = t.write_all(&tape);
        let mut answer = [0; 3];
        if t.read_exact(&mut answer).is_ok() && answer[2] == 0 {
            let _ = t.write_all(&[255, 255]); // Promise a huge message, then stay silent.
            held.push(t);
        }
    }
    assert!(!held.is_empty() && held.len() <= 8, "{} recordings were let in", held.len());
    std::thread::sleep(Duration::from_secs(6));
    for t in &mut held {
        assert!(t.read_to_end(&mut Vec::new()).is_ok_and(|_| true) || t.write_all(&[1]).is_err(), "still held open");
    }
    assert!(!connected(&e));
    e.stop();
}
