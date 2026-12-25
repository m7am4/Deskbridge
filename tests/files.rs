// What can go wrong with files between two computers. Two real engines on this PC with pretend clipboards.
use deskbridge_core::{clipboard::{Clipboard, Job}, engine::{Engine, Options}, share::{Copied, Share}, store::{Peer, Store}};
use std::{fs, net::*, path::PathBuf, sync::{Arc, mpsc}, time::{Duration, Instant}};
const L: Ipv4Addr = Ipv4Addr::LOCALHOST;
struct S { e: Arc<Engine>, s: Arc<Share>, j: mpsc::Receiver<Job>, d: PathBuf }
fn pair(name: &str) -> (S, S) {
    let base = std::env::temp_dir().join(format!("dkb-files-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let (da, db) = (base.join("a"), base.join("b"));
    let (mut a, mut b) = (Store::open(&da).unwrap(), Store::open(&db).unwrap());
    let free = || TcpListener::bind((L, 0)).unwrap().local_addr().unwrap().port();
    let (pa, pb) = (free(), free());
    let peer = |s: &Store, p| Some(Peer { key: s.keys.public, name: "o".into(), addr: Some(SocketAddrV4::new(L, p)) });
    (a.peer, b.peer) = (peer(&b, pb), peer(&a, pa));
    let go = |st: Store, p: u16, d: PathBuf| {
        let e = Engine::start(st, Options { bind: L, ports: vec![p], discovery: false, ..Options::default() }, true, || {});
        let (t, j) = mpsc::channel();
        let s = Share::start_with(&e, d.join("Received"), || {}, |_| Clipboard::pretend(t));
        S { e, s, j, d }
    };
    let (a, b) = (go(a, pa, da), go(b, pb, db));
    wait("link", 15, || a.e.snapshot().peer_can_share && b.e.snapshot().peer_can_share);
    std::thread::sleep(Duration::from_millis(2500)); // let double calls settle
    (a, b)
}
fn wait(w: &str, s: u64, f: impl Fn() -> bool) { let t = Instant::now(); while !f() { assert!(t.elapsed().as_secs() < s, "timeout {w}"); std::thread::sleep(Duration::from_millis(10)); } }
fn offer(a: &S, b: &S, p: Vec<PathBuf>) -> [u8; 8] {
    assert!(a.s.wants_copies()); a.s.copied(Copied::Files(p));
    match b.j.recv_timeout(Duration::from_secs(5)).unwrap() { Job::Files(i) => i, _ => panic!() }
}
fn read(b: &S, id: [u8; 8], i: u32, e: &deskbridge_core::files::Entry) -> Result<Vec<u8>, String> {
    let mut k = b.s.asker().map_err(|e| e.to_string())?; k.start_file(id, i, 0, e).unwrap();
    let mut v = vec![]; loop { match k.piece() { Ok(Some(p)) => v.extend(p), Ok(None) => { b.s.give_back(k); return Ok(v) } Err(e) => return Err(e.to_string()) } }
}
fn ls(d: &std::path::Path) -> Vec<String> { fs::read_dir(d).map(|r| r.map(|f| f.unwrap().file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default() }


fn received(s: &S) -> PathBuf { s.d.join("Received") }
fn end(s: S) { s.s.stop(); s.e.stop(); }

#[test]
fn a_new_copy_does_not_break_a_paste_that_is_still_running() {
    let (a, b) = pair("copy");
    let f = a.d.join("F");
    fs::create_dir_all(&f).unwrap();
    fs::write(f.join("1"), "one").unwrap();
    fs::write(f.join("2"), "two").unwrap();
    let id = offer(&a, &b, vec![f]);
    let list = b.s.asker().unwrap().list(id).unwrap();
    assert!(read(&b, id, 1, &list[1]).is_ok());
    assert!(a.s.wants_copies());
    a.s.copied(Copied::Text("unrelated".into()));
    assert!(read(&b, id, 2, &list[2]).is_ok());
    // Switching the clipboard off does withdraw it.
    a.s.set_enabled(false);
    assert!(read(&b, id, 2, &list[2]).is_err());
    end(a); end(b);
}

#[test]
fn a_changed_file_is_never_passed_off_as_the_old_one() {
    let (a, b) = pair("changed");
    let f = a.d.join("n.txt");
    fs::write(&f, "0123456789").unwrap();
    let id = offer(&a, &b, vec![f.clone()]);
    let old = b.s.asker().unwrap().list(id).unwrap();
    fs::write(&f, "0123456789 and a lot more").unwrap();
    assert!(read(&b, id, 0, &old[0]).is_err());
    let new = b.s.asker().unwrap().list(id).unwrap();
    assert_eq!(read(&b, id, 0, &new[0]).unwrap(), b"0123456789 and a lot more");
    end(a); end(b);
}

#[test]
fn same_names_and_many_sends_all_arrive_and_replace_nothing() {
    let (a, b) = pair("names");
    let f = a.d.join("v.bin");
    fs::write(&f, vec![1u8; 80_000_000]).unwrap();
    a.s.send_files(vec![f.clone()]);
    wait("start", 10, || !ls(&received(&b)).is_empty());
    fs::write(received(&b).join("v.bin"), "the user's own download").unwrap();
    a.s.send_files(vec![f]);
    for i in 0..12 {
        let p = a.d.join(format!("s{i}"));
        fs::write(&p, "x").unwrap();
        a.s.send_files(vec![p]);
    }
    wait("all", 25, || ls(&received(&b)).iter().filter(|n| !n.starts_with('.')).count() == 15);
    assert_eq!(fs::read(received(&b).join("v.bin")).unwrap(), b"the user's own download");
    for n in ["v (2).bin", "v (3).bin"] {
        assert_eq!(fs::metadata(received(&b).join(n)).unwrap().len(), 80_000_000);
    }
    end(a); end(b);
}

#[test]
fn a_long_pause_while_pasting_is_fine() {
    let (a, b) = pair("pause");
    let f = a.d.join("v.bin");
    fs::write(&f, vec![1u8; 50_000_000]).unwrap();
    let id = offer(&a, &b, vec![f]);
    let mut k = b.s.asker().unwrap();
    let list = k.list(id).unwrap();
    k.start_file(id, 0, 0, &list[0]).unwrap();
    let mut n = k.piece().unwrap().unwrap().len();
    std::thread::sleep(Duration::from_secs(8));
    while let Some(p) = k.piece().unwrap() { n += p.len(); }
    assert_eq!(n, 50_000_000);
    end(a); end(b);
}

#[test]
fn failures_leave_nothing_behind_and_say_so() {
    use std::os::windows::fs::OpenOptionsExt;
    let (a, b) = pair("fail");
    let f = a.d.join("Docs");
    fs::create_dir_all(&f).unwrap();
    for i in 1..=3 { fs::write(f.join(format!("{i}.txt")), "x").unwrap(); }
    let locked = fs::File::options().read(true).write(true).share_mode(0).open(f.join("2.txt")).unwrap();
    a.s.send_files(vec![f]);
    wait("told", 10, || a.s.status().is_some_and(|s| s.contains("not arrive")));
    assert!(ls(&received(&b)).is_empty(), "{:?}", ls(&received(&b)));
    drop(locked);
    a.s.send_files(vec!["Q:\\".into()]);
    assert!(a.s.status().unwrap().contains("whole drive"));

    // The receiving computer quits in the middle.
    let f = a.d.join("big.bin");
    fs::write(&f, vec![1u8; 900_000_000]).unwrap();
    a.s.send_files(vec![f]);
    wait("some", 20, || a.s.status().is_some_and(|s| s.contains('%')));
    let left = received(&b);
    end(b);
    assert!(ls(&left).is_empty(), "{:?}", ls(&left));
    wait("the sender is told", 10, || a.s.status().is_some_and(|s| !s.contains('%')));
    end(a);
    let _ = fs::remove_dir_all(left.parent().unwrap().parent().unwrap());
}
