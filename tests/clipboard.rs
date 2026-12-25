// The real Windows clipboard and Explorer's own paste. The program that uses them runs with a private clipboard
// (its own "window station"), so the clipboard of the person using this PC is not touched.
// The other computer is this test itself, with a pretend clipboard.
// Run with: cargo test --test clipboard -- --ignored
use deskbridge_core::engine::{Engine, Options};
use deskbridge_core::clipboard::{Clipboard, Job};
use deskbridge_core::share::{Copied, Share};
use deskbridge_core::store::{Peer, Store};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::sync::mpsc;
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::System::Threading::*;
use windows::core::{PCWSTR, PWSTR, w};

const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;

// One computer. Started by the test below, does nothing in a normal test run.
#[test]
fn one_side() {
    let Ok(role) = std::env::var("DESKBRIDGE_SIDE") else { return };
    let part: Vec<&str> = role.split('|').collect();
    let dir = PathBuf::from(part[0]);
    let options = Options { name: part[0].into(), bind: LOCAL, ports: vec![part[1].parse().unwrap()], discovery: false, ..Options::default() };
    let engine = Engine::start(Store::open(&dir).unwrap(), options, true, || {});
    let share = Share::start(&engine, dir.join("Received"), || {});
    let mut parent = TcpStream::connect((LOCAL, part[2].parse::<u16>().unwrap())).unwrap();
    for line in BufReader::new(parent.try_clone().unwrap()).lines() {
        let Ok(line) = line else { break };
        let (word, rest) = line.split_once(' ').unwrap_or((&line, ""));
        let answer = match word {
            "ps" => {
                let full = format!("Add-Type -AssemblyName System.Windows.Forms,System.Drawing; {rest}");
                let out = std::process::Command::new("powershell").args(["-NoProfile", "-STA", "-Command", &full]).output().unwrap();
                String::from_utf8_lossy(&out.stdout).trim().replace("\r\n", "/") + String::from_utf8_lossy(&out.stderr).lines().next().unwrap_or("")
            }
            "send" => { share.send_files(rest.split('|').map(PathBuf::from).collect()); String::new() }
            "status" => share.status().unwrap_or_default(),
            "ready" => engine.snapshot().peer_can_share.to_string(),
            "enable" => { share.set_enabled(rest == "1"); String::new() }
            _ => break,
        };
        writeln!(parent, "{answer}").unwrap();
    }
    share.stop();
    engine.stop();
    std::process::exit(0);
}

struct Side { dir: PathBuf, line: BufReader<TcpStream>, process: PROCESS_INFORMATION }
impl Side {
    fn ask(&mut self, what: &str) -> String {
        writeln!(self.line.get_mut(), "{what}").unwrap();
        let mut answer = String::new();
        self.line.read_line(&mut answer).unwrap();
        answer.trim().to_string()
    }
    fn wait(&mut self, what: &str, good: impl Fn(&str) -> bool) -> String {
        until(what, || Some(self.ask(what)).filter(|a| good(a)))
    }
    fn kill(&self) { unsafe { let _ = TerminateProcess(self.process.hProcess, 1); } }
}
impl Drop for Side {
    fn drop(&mut self) { self.kill() }
}

fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(x) = f() { return x; }
        assert!(start.elapsed() < Duration::from_secs(20), "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn start(dir: PathBuf, port: u16) -> Side {
    unsafe {
        let old = GetProcessWindowStation().unwrap();
        // Without a name Windows allows this for normal users.
        let station = CreateWindowStationW(PCWSTR::null(), 0, 0x37F, None).unwrap();
        let mut name = [0u16; 128];
        GetUserObjectInformationW(windows::Win32::Foundation::HANDLE(station.0), UOI_NAME, Some(name.as_mut_ptr() as *mut _), 256, None).unwrap();
        let name = String::from_utf16_lossy(&name).trim_end_matches('\0').to_string();
        assert!(!name.eq_ignore_ascii_case("WinSta0"), "that would be the clipboard in use");
        SetProcessWindowStation(station).unwrap();
        let made = CreateDesktopW(w!("d"), PCWSTR::null(), None, Default::default(), 0x1FF, None);
        SetProcessWindowStation(HWINSTA(old.0)).unwrap();
        made.unwrap();
        let door = TcpListener::bind((LOCAL, 0)).unwrap();
        std::env::set_var("DESKBRIDGE_SIDE", format!("{}|{port}|{}", dir.display(), door.local_addr().unwrap().port()));
        let mut desktop: Vec<u16> = format!("{name}\\d\0").encode_utf16().collect();
        let mut command: Vec<u16> = format!("\"{}\" one_side --exact --nocapture\0", std::env::current_exe().unwrap().display()).encode_utf16().collect();
        let info = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, lpDesktop: PWSTR(desktop.as_mut_ptr()), ..Default::default() };
        let mut process = PROCESS_INFORMATION::default();
        CreateProcessW(None, Some(PWSTR(command.as_mut_ptr())), None, None, false, CREATE_NO_WINDOW, None, None, &info, &mut process).unwrap();
        Side { dir, line: BufReader::new(door.accept().unwrap().0), process }
    }
}

fn same(a: &Path, b: &Path) -> bool {
    fs::read(a).ok().is_some_and(|x| fs::read(b).ok() == Some(x))
}

#[test]
#[ignore]
fn text_pictures_and_files_cross_over() {
    let base = std::env::temp_dir().join(format!("deskbridge-clip-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let (da, db) = (base.join("a"), base.join("b"));
    let (mut a, mut b) = (Store::open(&da).unwrap(), Store::open(&db).unwrap());
    let free = || TcpListener::bind((LOCAL, 0)).unwrap().local_addr().unwrap().port();
    let (pa, pb) = (free(), free());
    let peer = |s: &Store, port| Some(Peer { key: s.keys.public, name: "other".into(), addr: Some(SocketAddrV4::new(LOCAL, port)) });
    (a.peer, b.peer) = (peer(&b, pb), peer(&a, pa));
    b.save().unwrap();
    let mut b = start(db, pb);
    let options = Options { bind: LOCAL, ports: vec![pa], discovery: false, ..Options::default() };
    let engine = Engine::start(a, options, true, || {});
    let (jobs, arrives) = mpsc::channel();
    let a = Share::start_with(&engine, da.join("Received"), || {}, |_| Clipboard::pretend(jobs));
    let next = || arrives.recv_timeout(Duration::from_secs(10)).expect("nothing arrived");
    until("connected", || engine.snapshot().peer_can_share.then_some(()));
    b.wait("ready", |x| x == "true");
    let copy = |what: Copied| { assert!(a.wants_copies()); a.copied(what) };

    copy(Copied::Text("hello مü".into()));
    let got = b.wait("ps $t=[Windows.Forms.Clipboard]::GetText(); $t.Length; [int]$t[6]; [int]$t[7]", |x| x.starts_with('8'));
    assert_eq!(got, "8/1605/252");
    copy(Copied::Text("x".repeat(300_000)));
    b.wait("ps [Windows.Forms.Clipboard]::GetText().Length", |x| x == "300000");
    std::thread::sleep(Duration::from_millis(400));
    assert!(arrives.try_recv().is_err(), "what arrived must not be sent back");
    b.ask("ps [Windows.Forms.Clipboard]::SetText('back from B')");
    assert!(matches!(next(), Job::Text(t) if t == "back from B"));
    b.ask("ps [Windows.Forms.Clipboard]::SetText('y' * 300000)");
    assert!(matches!(next(), Job::Text(t) if t.len() == 300_000));
    println!("text ok");

    // What a password manager marks as private stays there.
    b.ask("ps $d=New-Object Windows.Forms.DataObject; $d.SetText('secret'); $d.SetData('ExcludeClipboardContentFromMonitorProcessing',[IO.MemoryStream]::new([byte[]](1,0,0,0))); [Windows.Forms.Clipboard]::SetDataObject($d,$true)");
    b.ask("enable 0");
    b.ask("ps [Windows.Forms.Clipboard]::SetText('switched off')");
    copy(Copied::Text("not wanted".into()));
    std::thread::sleep(Duration::from_millis(500));
    assert!(arrives.try_recv().is_err());
    assert_eq!(b.ask("ps [Windows.Forms.Clipboard]::GetText()"), "switched off");
    b.ask("enable 1");
    println!("private and switched off ok");

    b.ask("ps $b=New-Object Drawing.Bitmap 1920,1080; $g=[Drawing.Graphics]::FromImage($b); $g.Clear('Red'); $g.FillRectangle([Drawing.Brushes]::Lime,0,0,100,50); [Windows.Forms.Clipboard]::SetImage($b)");
    let Job::Picture(png) = next() else { panic!("not a picture") };
    println!("picture is {} bytes on the way", png.len());
    b.ask("ps [Windows.Forms.Clipboard]::SetText('something else')");
    next();
    copy(Copied::Picture(png));
    let got = b.wait("ps $i=[Windows.Forms.Clipboard]::GetImage(); if($i){ \"$($i.Width)x$($i.Height)\"; $i.GetPixel(10,10).Name; $i.GetPixel(500,900).Name }", |x| !x.is_empty());
    assert_eq!(got, "1920x1080/ff00ff00/ffff0000");

    // Files and folders, pasted by Explorer's own code.
    let from = da.join("Holiday");
    fs::create_dir_all(from.join("inner\\empty")).unwrap();
    let big: Vec<u8> = (0..30_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    fs::write(from.join("big.bin"), &big).unwrap();
    fs::write(from.join("inner\\nothing.txt"), b"").unwrap();
    for i in 0..60 {
        fs::write(from.join(format!("inner\\small {i}.txt")), format!("file {i}")).unwrap();
    }
    let to = b.dir.join("Pasted");
    fs::create_dir_all(&to).unwrap();
    copy(Copied::Files(vec![from.clone()]));
    b.wait("ps [Windows.Forms.Clipboard]::GetDataObject().GetFormats() -join ','", |x| x.contains("FileGroupDescriptorW"));
    let clock = Instant::now();
    let said = b.ask(&format!(
        "ps $d='{0}'; [void][Windows.Forms.Application]::OleRequired(); (New-Object -ComObject Shell.Application).NameSpace($d).Self.InvokeVerb('paste'); $t=Get-Date; do {{ [Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 50; $n=@(Get-ChildItem $d -Recurse -File).Count }} until (($n -ge 62 -and (Get-Item \"$d\\Holiday\\big.bin\" -EA 0).Length -eq 30000000) -or ((Get-Date)-$t).TotalSeconds -gt 25); Start-Sleep 1; $n",
        to.display()
    ));
    println!("pasted {said} files in {:.1} s (with 1 s of waiting)", clock.elapsed().as_secs_f32());
    assert_eq!(said, "62");
    assert!(same(&from.join("big.bin"), &to.join("Holiday\\big.bin")));
    assert!(same(&from.join("inner\\small 59.txt"), &to.join("Holiday\\inner\\small 59.txt")));
    assert!(to.join("Holiday\\inner\\empty").is_dir());

    // Copying real files there tells this side.
    b.ask(&format!("ps Set-Clipboard -Path '{}'", to.join("Holiday").display()));
    let Job::Files(id) = next() else { panic!("not files") };
    assert_eq!(a.asker().unwrap().list(id).unwrap().len(), 65);

    // Files sent through the window. Sent twice: nothing is replaced.
    fs::write(b.dir.join("note.txt"), b"one").unwrap();
    for _ in 0..2 {
        b.ask(&format!("send {}|{}", b.dir.join("note.txt").display(), to.join("Holiday").display()));
        b.wait("status", |x| x.contains("%") || x.contains("arrived"));
        b.wait("status", |x| x.contains("arrived on the other computer"));
        std::thread::sleep(Duration::from_millis(100));
    }
    let got = da.join("Received");
    assert!(same(&from.join("big.bin"), &got.join("Holiday\\big.bin")));
    until("second copy", || same(&from.join("big.bin"), &got.join("Holiday (2)\\big.bin")).then_some(()));
    assert!(got.join("note.txt").exists() && got.join("note (2).txt").exists());
    println!("send ok: {}", a.status().unwrap());

    // The other computer disappears in the middle: no half files stay behind.
    fs::write(b.dir.join("huge.bin"), vec![7u8; 900_000_000]).unwrap();
    b.ask(&format!("send {}", b.dir.join("huge.bin").display()));
    let clock = Instant::now();
    let percent = until("a third", || a.status()?.rsplit_once(": ")?.1.trim_end_matches('%').parse::<f32>().ok().filter(|p| *p >= 30.0));
    println!("speed: {:.0} MB/s (test build)", percent * 9.0 / clock.elapsed().as_secs_f32());
    b.kill();
    println!("cut off: {}", until("told", || a.status().filter(|x| !x.contains('%'))));
    std::thread::sleep(Duration::from_millis(500));
    let left: Vec<_> = fs::read_dir(&got).unwrap().map(|f| f.unwrap().file_name()).filter(|n| n.to_string_lossy().contains("huge")).collect();
    assert!(left.is_empty(), "{left:?}");
    a.stop();
    engine.stop();
    drop(b);
    std::thread::sleep(Duration::from_millis(200));
    let _ = fs::remove_dir_all(&base);
}
