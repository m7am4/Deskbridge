// Shares the clipboard and files with the other computer.
// Copying only tells the other computer that something is there. It then fetches it over a separate connection.
use crate::clipboard::{Clipboard, Job};
use crate::engine::{Courier, Engine};
use crate::files::{self, Asker, Entry, OfferId, Shelf};
use crate::secure::Link;
use std::io;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

const TEXT: u8 = 64; // Short text travels right away.
const OFFER: u8 = 65;
const PROGRESS: u8 = 66;

const LONG_TEXT: u8 = 1;
const PICTURE: u8 = 2;
const FILES: u8 = 3;
const SENT_FILES: u8 = 4;

const SHORT: usize = 32 * 1024;
pub const MAX_TEXT: usize = 16 << 20;
pub const MAX_PICTURE: usize = 64 << 20;

const WORKING: u8 = 0;
const ARRIVED: u8 = 1;
const FAILED: u8 = 2;

pub enum Copied {
    Text(String),
    Picture(Vec<u8>), // PNG
    Files(Vec<PathBuf>),
}

enum Goods {
    Blob(Arc<Vec<u8>>),
    Files { roots: Vec<PathBuf>, list: Mutex<Option<Arc<Vec<(Entry, PathBuf)>>>> },
}

// An offer that was used this recently may still be in use, so it is kept.
const IN_USE: Duration = Duration::from_secs(900);

struct Offer {
    id: OfferId,
    name: String,
    goods: Goods,
    used: Mutex<Instant>,
    problem: OnceLock<String>,
}

impl Offer {
    fn new(name: String, goods: Goods) -> Arc<Offer> {
        Arc::new(Offer { id: new_id(), name, goods, used: Mutex::new(Instant::now()), problem: OnceLock::new() })
    }
}

fn shelve(shelf: &mut Vec<Arc<Offer>>, offer: Arc<Offer>, keep: usize) {
    while shelf.len() >= keep {
        let idle = shelf.iter().position(|o| o.used.lock().unwrap().elapsed() > IN_USE);
        match idle {
            Some(at) => drop(shelf.remove(at)),
            None if shelf.len() >= 200 => drop(shelf.remove(0)),
            None => break,
        }
    }
    shelf.push(offer);
}

struct Status {
    text: String,
    until: Option<Instant>,
}

pub struct Share {
    engine: Arc<Engine>,
    folder: PathBuf,
    changed: Box<dyn Fn() + Send + Sync>,
    clipboard: OnceLock<Clipboard>,
    me: OnceLock<Weak<Share>>,
    enabled: AtomicBool,
    paused: AtomicBool,
    // Goes up with every copy on either computer, so a slow old picture never replaces a newer copy.
    newest: AtomicU64,
    // The newest text or picture, and the last copied files: a paste of older files may still be running.
    copied: Mutex<Option<Arc<Offer>>>,
    copied_files: Mutex<Vec<Arc<Offer>>>,
    sent: Mutex<Vec<Arc<Offer>>>,
    spare: Mutex<Option<Asker>>,
    status: Mutex<Option<Status>>,
    arrived: AtomicBool,
    // Files that are being sent here, one after the other. The flag says that somebody is working on them.
    queue: Mutex<(VecDeque<(OfferId, String)>, bool)>,
    stopping: AtomicBool,
}

fn new_id() -> OfferId {
    let mut id = [0; 8];
    getrandom::fill(&mut id).expect("random numbers");
    id
}

fn describe(roots: &[PathBuf]) -> String {
    let first = roots.first().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if roots.len() == 1 { first } else { format!("{} items", roots.len()) }
}

impl Share {
    // folder: where files sent from the other computer's window arrive.
    pub fn start(engine: &Arc<Engine>, folder: PathBuf, changed: impl Fn() + Send + Sync + 'static) -> Arc<Share> {
        Share::start_with(engine, folder, changed, Clipboard::start)
    }

    pub fn start_with(
        engine: &Arc<Engine>, folder: PathBuf, changed: impl Fn() + Send + Sync + 'static, clipboard: impl FnOnce(Weak<Share>) -> Clipboard,
    ) -> Arc<Share> {
        let share = Arc::new(Share {
            engine: engine.clone(),
            folder,
            changed: Box::new(changed),
            clipboard: OnceLock::new(),
            me: OnceLock::new(),
            enabled: AtomicBool::new(engine.settings().share_clipboard),
            paused: AtomicBool::new(false),
            newest: AtomicU64::new(0),
            copied: Mutex::new(None),
            copied_files: Mutex::new(Vec::new()),
            sent: Mutex::new(Vec::new()),
            spare: Mutex::new(None),
            status: Mutex::new(None),
            arrived: AtomicBool::new(false),
            queue: Mutex::new((VecDeque::new(), false)),
            stopping: AtomicBool::new(false),
        });
        files::sweep(&share.folder);
        let _ = share.me.set(Arc::downgrade(&share));
        let _ = share.clipboard.set(clipboard(Arc::downgrade(&share)));
        engine.set_courier(share.clone());
        share
    }

    // The clipboard switch, saved in the settings.
    pub fn enabled(&self) -> bool {
        self.enabled.load(SeqCst)
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, SeqCst);
        let mut settings = self.engine.settings();
        settings.share_clipboard = on;
        self.engine.save_settings(settings);
        self.withdraw();
        (self.changed)();
    }

    // Pause also stops the clipboard. Not saved.
    pub fn set_paused(&self, on: bool) {
        self.paused.store(on, SeqCst);
        self.withdraw();
    }

    fn withdraw(&self) {
        if !self.active() {
            *self.copied.lock().unwrap() = None;
            self.copied_files.lock().unwrap().clear();
            self.newest.fetch_add(1, SeqCst);
        }
    }

    fn active(&self) -> bool {
        self.enabled() && !self.paused.load(SeqCst)
    }

    // One short line about the current or last file transfer, or None.
    pub fn status(&self) -> Option<String> {
        let mut s = self.status.lock().unwrap();
        if s.as_ref().is_some_and(|s| s.until.is_some_and(|t| t <= Instant::now())) {
            *s = None;
        }
        s.as_ref().map(|s| s.text.clone())
    }

    fn say(&self, text: String, seconds: Option<u64>) {
        let until = seconds.map(|s| Instant::now() + Duration::from_secs(s));
        let mut s = self.status.lock().unwrap();
        let news = s.as_ref().is_none_or(|old| old.text != text);
        *s = Some(Status { text, until });
        drop(s);
        if news {
            (self.changed)();
        }
        if let (Some(seconds), Some(me)) = (seconds, self.me()) {
            // Look again when the line has gone out of date.
            spawn("status", move || {
                std::thread::sleep(Duration::from_millis(seconds * 1000 + 100));
                (me.changed)();
            });
        }
    }

    // The folder to open after files arrived here, until it was opened once.
    pub fn arrived(&self) -> Option<PathBuf> {
        self.arrived.load(SeqCst).then(|| self.folder.clone())
    }

    pub fn open_arrived(&self) {
        self.arrived.store(false, SeqCst);
        use windows::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
        use windows::core::{HSTRING, PCWSTR, w};
        unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(self.folder.as_path()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL); }
        (self.changed)();
    }

    pub fn send_files(&self, files: Vec<PathBuf>) {
        if files.is_empty() {
            return;
        }
        if self.paused.load(SeqCst) {
            return self.say("Press Resume first, then send the files.".into(), Some(8));
        }
        if !self.linked() {
            return self.say("Not connected, so nothing was sent.".into(), Some(8));
        }
        if files.iter().any(|f| f.file_name().is_none()) {
            return self.say("A whole drive cannot be sent. Pick folders or files on it.".into(), Some(10));
        }
        let name = describe(&files);
        let offer = Offer::new(name.clone(), Goods::Files { roots: files, list: Mutex::new(None) });
        shelve(&mut self.sent.lock().unwrap(), offer.clone(), 8);
        self.say(format!("Sending {name}..."), None);
        self.tell(SENT_FILES, &offer);
    }

    pub fn stop(&self) {
        self.stopping.store(true, SeqCst);
        // Give a running transfer a moment to clean up after itself.
        let start = Instant::now();
        while self.queue.lock().unwrap().1 && start.elapsed() < Duration::from_millis(1500) {
            std::thread::sleep(Duration::from_millis(10));
        }
        if let Some(c) = self.clipboard.get() {
            c.stop();
        }
        self.spare.lock().unwrap().take();
    }

    // ---- This computer copied something ----

    // Asked before anything is read, so an unused clipboard costs nothing.
    pub fn wants_copies(&self) -> bool {
        self.newest.fetch_add(1, SeqCst);
        *self.copied.lock().unwrap() = None;
        self.active() && self.linked()
    }

    pub fn copied(&self, what: Copied) {
        let (kind, name, goods) = match what {
            Copied::Text(t) if t.len() <= SHORT => {
                return self.engine.send(&[&[TEXT], t.as_bytes()].concat());
            }
            Copied::Text(t) => (LONG_TEXT, String::new(), Goods::Blob(Arc::new(t.into_bytes()))),
            Copied::Picture(p) => (PICTURE, String::new(), Goods::Blob(Arc::new(p))),
            Copied::Files(roots) => (FILES, describe(&roots), Goods::Files { roots, list: Mutex::new(None) }),
        };
        let offer = Offer::new(name, goods);
        if kind == FILES {
            shelve(&mut self.copied_files.lock().unwrap(), offer.clone(), 4);
        } else {
            *self.copied.lock().unwrap() = Some(offer.clone());
        }
        self.tell(kind, &offer);
    }

    fn tell(&self, kind: u8, offer: &Offer) {
        let name: String = offer.name.chars().take(200).collect();
        self.engine.send(&[&[OFFER, kind], offer.id.as_slice(), name.as_bytes()].concat());
    }

    fn linked(&self) -> bool {
        self.engine.snapshot().peer_can_share
    }

    fn me(&self) -> Option<Arc<Share>> {
        self.me.get()?.upgrade()
    }

    // ---- Fetching from the other computer ----

    pub fn asker(&self) -> io::Result<Asker> {
        // Reusing a connection makes a folder with many small files much faster.
        if let Some(a) = self.spare.lock().unwrap().take() {
            if a.used.elapsed() < Duration::from_secs(20) {
                return Ok(a);
            }
        }
        Ok(Asker::new(self.engine.open_bulk()?))
    }

    pub fn give_back(&self, asker: Asker) {
        *self.spare.lock().unwrap() = Some(asker);
    }

    fn put(&self, turn: u64, job: Job) {
        if self.newest.load(SeqCst) == turn && self.active() {
            if let Some(c) = self.clipboard.get() {
                c.job(job);
            }
        }
    }

    fn fetch(&self, turn: u64, kind: u8, id: OfferId) -> io::Result<()> {
        let mut asker = self.asker()?;
        let limit = if kind == PICTURE { MAX_PICTURE } else { MAX_TEXT };
        let data = asker.blob(id, limit)?;
        self.give_back(asker);
        self.put(turn, if kind == PICTURE { Job::Picture(data) } else { Job::Text(String::from_utf8_lossy(&data).into_owned()) });
        Ok(())
    }

    fn collect_later(&self, id: OfferId, name: String) {
        let mut q = self.queue.lock().unwrap();
        if q.0.len() >= 200 {
            drop(q);
            return self.engine.send(&[&[PROGRESS, FAILED, 0], id.as_slice()].concat());
        }
        q.0.push_back((id, name));
        if std::mem::replace(&mut q.1, true) {
            return;
        }
        drop(q);
        let Some(me) = self.me() else { return };
        spawn("receive", move || loop {
            let next = {
                let mut q = me.queue.lock().unwrap();
                let next = q.0.pop_front().filter(|_| !me.stopping.load(SeqCst));
                q.1 = next.is_some();
                next
            };
            let Some((id, name)) = next else { return };
            me.collect(id, &name);
        });
    }

    fn collect(&self, id: OfferId, name: &str) {
        self.say(format!("Receiving {name}..."), None);
        let tell = |state: u8, percent: u8| self.engine.send(&[&[PROGRESS, state, percent], id.as_slice()].concat());
        let result = (|| {
            let mut asker = self.asker()?;
            let list = asker.list(id)?;
            let total: u64 = list.iter().map(|e| e.size).fold(0, u64::saturating_add).max(1);
            let mut last = 0;
            let saved = files::save_all(&mut asker, id, &list, &self.folder, &mut |got| {
                let percent = (got as f64 * 100.0 / total as f64).min(100.0) as u8;
                if percent != last {
                    last = percent;
                    self.say(format!("Receiving {name}: {percent}%"), None);
                    tell(WORKING, percent);
                }
                if self.stopping.load(SeqCst) { Err(io::ErrorKind::Interrupted.into()) } else { Ok(()) }
            })?;
            self.give_back(asker);
            io::Result::Ok(saved)
        })();
        match result {
            Ok(saved) => {
                self.arrived.store(true, SeqCst);
                let what = if name.ends_with(" items") { name.to_string() } else { saved };
                self.say(format!("{what} arrived in {}.", self.folder.file_name().unwrap_or_default().to_string_lossy()), Some(30));
                tell(ARRIVED, 100);
            }
            Err(e) => {
                let why = if e.kind() == io::ErrorKind::StorageFull { "The disk is full." } else { "Try again." };
                self.say(format!("{name} did not arrive. {why}"), Some(20));
                tell(FAILED, 0);
            }
        }
    }
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name(name.into()).stack_size(256 * 1024).spawn(work);
}

impl Courier for Share {
    fn unlinked(&self) {
        self.spare.lock().unwrap().take();
        let busy = self.status.lock().unwrap().as_ref().is_some_and(|s| s.until.is_none());
        if busy {
            self.say("The connection broke during the transfer. Send it again.".into(), Some(20));
        }
    }

    fn receive(&self, data: &[u8]) {
        match data {
            [TEXT, text @ ..] if self.active() => {
                let turn = self.newest.fetch_add(1, SeqCst) + 1;
                self.put(turn, Job::Text(String::from_utf8_lossy(text).into_owned()));
            }
            [OFFER, kind, rest @ ..] if rest.len() >= 8 => {
                let id: OfferId = rest[..8].try_into().unwrap();
                let name = String::from_utf8_lossy(&rest[8..]).chars().filter(|c| !c.is_control()).take(80).collect::<String>();
                let Some(me) = self.me() else { return };
                match *kind {
                    SENT_FILES if !self.paused.load(SeqCst) => me.collect_later(id, name),
                    LONG_TEXT | PICTURE | FILES if self.active() => {
                        let turn = self.newest.fetch_add(1, SeqCst) + 1;
                        let kind = *kind;
                        if kind == FILES {
                            self.put(turn, Job::Files(id));
                        } else {
                            spawn("fetch", move || drop(me.fetch(turn, kind, id)));
                        }
                    }
                    SENT_FILES => self.engine.send(&[&[PROGRESS, FAILED, 0], id.as_slice()].concat()),
                    _ => {}
                }
            }
            [PROGRESS, state, percent, id @ ..] => {
                let mut sent = self.sent.lock().unwrap();
                let Some(at) = sent.iter().position(|o| o.id == *id) else { return };
                let (name, problem) = (sent[at].name.clone(), sent[at].problem.get().cloned());
                *sent[at].used.lock().unwrap() = Instant::now();
                if *state != WORKING {
                    sent.remove(at);
                }
                drop(sent);
                match *state {
                    WORKING => self.say(format!("Sending {name}: {}%", percent.min(&100)), None),
                    ARRIVED => self.say(format!("{name} arrived on the other computer."), Some(15)),
                    _ => {
                        let why = problem.map(|p| format!(": {p}")).unwrap_or_default();
                        self.say(format!("{name} did not arrive on the other computer{why}."), Some(20))
                    }
                }
            }
            _ => {}
        }
    }

    fn serve(&self, link: Link, first: Vec<u8>) {
        files::answer(link, first, self);
    }
}

impl Share {
    fn offer(&self, id: OfferId) -> Option<Arc<Offer>> {
        let copied = self.copied.lock().unwrap().clone().filter(|o| o.id == id);
        let find = |shelf: &Mutex<Vec<Arc<Offer>>>| shelf.lock().unwrap().iter().find(|o| o.id == id).cloned();
        let offer = copied.or_else(|| find(&self.copied_files)).or_else(|| find(&self.sent))?;
        *offer.used.lock().unwrap() = Instant::now();
        Some(offer)
    }
}

impl Shelf for Share {
    fn blob(&self, id: OfferId) -> Option<Arc<Vec<u8>>> {
        match &self.offer(id)?.goods {
            Goods::Blob(b) => Some(b.clone()),
            _ => None,
        }
    }

    fn files(&self, id: OfferId, look_again: bool) -> io::Result<Arc<Vec<(Entry, PathBuf)>>> {
        let offer = self.offer(id).ok_or(io::ErrorKind::NotFound)?;
        let Goods::Files { roots, list } = &offer.goods else { return Err(io::ErrorKind::NotFound.into()) };
        if let Some(list) = list.lock().unwrap().as_ref().filter(|_| !look_again) {
            return Ok(list.clone());
        }
        let found = Arc::new(files::walk(roots).inspect_err(|e| drop(offer.problem.set(e.to_string())))?);
        *list.lock().unwrap() = Some(found.clone());
        Ok(found)
    }
}
