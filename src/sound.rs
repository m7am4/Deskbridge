// Hear the other computer here, and lend it this microphone.
// Each direction has its own connection, so sound never holds up the mouse. Nothing is ever saved.
use crate::audio::{Devices, From, Next, RATE, To, short};
use crate::engine::{Courier, Engine, Phase};
use crate::secure::{Link, Receiver, Sender};
use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

// The first message on a sound connection. The clipboard and files use lower numbers.
pub const FIRST_SOUND_TYPE: u8 = 40;
const HEAR: u8 = 40; // "Send me everything you play."
const LEND: u8 = 41; // "Here comes my microphone."

const YES: u8 = 1; // Then the name of the spare microphone.
const NO: u8 = 2;
const PIECE: u8 = 3;
const QUIET: u8 = 4; // Nothing is playing, but the connection is alive.

const PAUSED: u8 = 1;
const NO_SPARE: u8 = 2;
const BROKEN: u8 = 3;

const RETRY: Duration = Duration::from_secs(2);
// How much sound waits before it is played (left and right together), to cover small hiccups of the Wi-Fi.
const COMFORT: usize = RATE * 2 * 50 / 1000;
const TOO_MUCH: usize = RATE * 2 * 250 / 1000;
const SLACK: f32 = (RATE * 2 * 15 / 1000) as f32;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Line {
    Hearing,
    Lending,
    Heard,
    Borrowing,
}

struct Live {
    line: Line,
    sender: Arc<Sender>,
    over: AtomicBool,
    loud: Mutex<Instant>, // When there was last more than silence.
}

impl Live {
    fn heard<'a>(&self, mut sound: impl Iterator<Item = &'a i16>) {
        if sound.any(|v| v.unsigned_abs() > 2) {
            *self.loud.lock().unwrap() = Instant::now();
        }
    }

    fn end(&self) {
        self.over.store(true, SeqCst);
        self.sender.close();
    }
}

#[derive(Default)]
struct Workers {
    hear: bool,
    lend: bool,
}

pub struct Sound {
    engine: Arc<Engine>,
    devices: Box<dyn Devices>,
    changed: Box<dyn Fn() + Send + Sync>,
    hear: AtomicBool,
    lend: AtomicBool,
    paused: AtomicBool,
    live: Mutex<Vec<Arc<Live>>>,
    // What the spare microphone on the other computer is called there.
    spare: Mutex<String>,
    problem: Mutex<Option<String>>,
    workers: Mutex<Workers>,
    bell: Condvar,
    // The speakers that were dealt with for the computer listening now, and whether we muted them.
    hush: Mutex<Option<(String, bool)>>,
}

impl Sound {
    pub fn start(engine: &Arc<Engine>, devices: Box<dyn Devices>, changed: impl Fn() + Send + Sync + 'static) -> Arc<Sound> {
        let sound = Arc::new(Sound {
            engine: engine.clone(),
            devices,
            changed: Box::new(changed),
            hear: AtomicBool::new(engine.settings().hear),
            // Never remembered: a microphone must not switch itself on when the computer starts.
            lend: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            live: Mutex::new(Vec::new()),
            spare: Mutex::new(String::new()),
            problem: Mutex::new(None),
            workers: Mutex::new(Workers::default()),
            bell: Condvar::new(),
            hush: Mutex::new(None),
        });
        // Left over from a crash or a power cut.
        if let Some(id) = engine.hushed() {
            sound.devices.mute(&id, false);
            engine.save_hushed(None);
        }
        engine.set_sound(sound.clone());
        sound.work(Line::Hearing);
        sound
    }

    // ---- What the window calls ----

    pub fn hearing(&self) -> bool {
        self.hear.load(SeqCst)
    }

    pub fn lending(&self) -> bool {
        self.lend.load(SeqCst)
    }

    pub fn set_hearing(self: &Arc<Self>, on: bool) {
        let mut settings = self.engine.settings();
        settings.hear = on;
        self.engine.save_settings(settings);
        self.switch(Line::Hearing, on);
    }

    pub fn set_lending(self: &Arc<Self>, on: bool) {
        self.switch(Line::Lending, on);
    }

    fn switch(self: &Arc<Self>, line: Line, on: bool) {
        self.wish(line).store(on, SeqCst);
        *self.problem.lock().unwrap() = None;
        if on {
            self.work(line);
        } else {
            self.end(|l| l == line);
        }
        (self.changed)();
    }

    // Pause ends all sound in both directions. The microphone stays off after it.
    pub fn set_paused(self: &Arc<Self>, on: bool) {
        self.paused.store(on, SeqCst);
        if on {
            self.lend.store(false, SeqCst);
            self.end(|_| true);
        }
        self.bell.notify_all();
        (self.changed)();
    }

    pub fn stop(&self) {
        self.paused.store(true, SeqCst);
        self.hear.store(false, SeqCst);
        self.lend.store(false, SeqCst);
        self.end(|_| true);
        self.settle();
        self.bell.notify_all();
    }

    // While the other computer plays our sound, our own speakers are muted, or everything would be heard twice.
    // Not when we play the sound of the other computer too: that would be muted as well.
    // Whoever turns the sound back on by hand keeps it on.
    fn settle(&self) {
        let mut hush = self.hush.lock().unwrap();
        let [hearing, _, heard, _] = self.flowing();
        let now = if heard && !hearing && !self.paused.load(SeqCst) { self.devices.speakers() } else { None };
        if hush.as_ref().map(|h| &h.0) == now.as_ref() {
            return;
        }
        if let Some((id, true)) = hush.take() {
            self.devices.mute(&id, false);
            self.engine.save_hushed(None);
        }
        if let Some(id) = now {
            // Written down first, so a crash right after muting is repaired too.
            let before = self.engine.hushed();
            self.engine.save_hushed(Some(id.clone()));
            let ours = self.devices.mute(&id, true);
            if !ours {
                self.engine.save_hushed(before);
            }
            *hush = Some((id, ours));
        }
    }

    // Whether sound is really flowing: heard here, lent from here, heard there, borrowed here.
    pub fn flowing(&self) -> [bool; 4] {
        let live = self.live.lock().unwrap();
        [Line::Hearing, Line::Lending, Line::Heard, Line::Borrowing].map(|line| live.iter().any(|l| l.line == line))
    }

    // One line for the window, at most about 60 letters with a long computer name. An open microphone always comes first.
    pub fn status(&self) -> Option<String> {
        let name = self.engine.peer()?.name;
        let [hearing, lending, heard, borrowing] = self.flowing();
        let silent = |line: Line| self.live.lock().unwrap().iter().any(|l| l.line == line && l.loud.lock().unwrap().elapsed() > Duration::from_secs(3));
        if lending {
            let mic = self.devices.look(true);
            if let Some(mic) = mic.filter(|m| m.muted) {
                return Some(format!("Mic is muted in Windows: {}.", short(&mic.name)));
            }
            if silent(Line::Lending) {
                return Some("Mic is live, but it only gives silence.".into());
            }
            return Some(format!("Mic is live. Choose {} there.", self.spare.lock().unwrap()));
        }
        if let Some(problem) = self.problem.lock().unwrap().clone() {
            return Some(problem);
        }
        let snap = self.engine.snapshot();
        if (self.hearing() || self.lending()) && matches!(snap.phase, Phase::Connected { .. }) && !snap.peer_can_sound {
            return Some(format!("Update Deskbridge on {name} to share sound."));
        }
        if hearing {
            let speakers = self.devices.look(false);
            if speakers.as_ref().is_some_and(|s| s.muted) {
                return Some("Sound is muted on this computer. Check it in Windows.".into());
            }
            if silent(Line::Hearing) {
                return Some(format!("Hearing {name}, but nothing is playing there."));
            }
            if let (Some(s), false, false) = (speakers, heard, borrowing) {
                return Some(format!("You hear {name} on {}.", short(&s.name)));
            }
        }
        match (borrowing, heard, hearing) {
            (true, ..) => Some(format!("{name}'s mic is live. Choose {}.", short(&self.devices.spare().unwrap_or_default()))),
            (_, true, true) => Some("Each computer plays the sound of the other.".into()),
            (_, true, _) if matches!(*self.hush.lock().unwrap(), Some((_, true))) => Some(format!("{name} plays this computer's sound. Muted here.")),
            (_, true, _) => Some(format!("{name} is playing this computer's sound.")),
            (.., true) => Some(format!("You hear {name} on this computer.")),
            _ => None,
        }
    }

    // ---- The side that asks ----

    fn wish(&self, line: Line) -> &AtomicBool {
        if line == Line::Lending { &self.lend } else { &self.hear }
    }

    fn wanted(&self, line: Line) -> bool {
        self.wish(line).load(SeqCst) && !self.paused.load(SeqCst)
    }

    // One thread for each switch, and only while that switch is on.
    fn work(self: &Arc<Self>, line: Line) {
        fn flag(w: &mut Workers, line: Line) -> &mut bool {
            if line == Line::Lending { &mut w.lend } else { &mut w.hear }
        }
        {
            let mut w = self.workers.lock().unwrap();
            self.bell.notify_all();
            if !self.wish(line).load(SeqCst) || std::mem::replace(flag(&mut w, line), true) {
                return;
            }
        }
        let me = self.clone();
        spawn(move || {
            loop {
                {
                    let mut w = me.workers.lock().unwrap();
                    if !me.wish(line).load(SeqCst) {
                        *flag(&mut w, line) = false;
                        return;
                    }
                }
                if me.wanted(line) && me.engine.snapshot().peer_can_sound {
                    let _ = me.ask(line);
                    (me.changed)();
                }
                let w = me.workers.lock().unwrap();
                if me.wish(line).load(SeqCst) {
                    drop(me.bell.wait_timeout(w, RETRY));
                }
            }
        });
    }

    fn ask(self: &Arc<Self>, line: Line) -> io::Result<()> {
        let mut link = self.engine.open_bulk()?;
        link.sender.send(&[if line == Line::Lending { LEND } else { HEAR }])?;
        let answer = link.receiver.read_before(Instant::now() + Duration::from_secs(5))?;
        match answer.as_slice() {
            [YES, name @ ..] => {
                let name = crate::clean_name(&String::from_utf8_lossy(name));
                *self.spare.lock().unwrap() = short(&name).to_string();
            }
            [NO, why, ..] => {
                self.refused(line, *why);
                link.sender.close();
                return Ok(());
            }
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
        let live = self.begin(line, &link);
        // The switch may have been turned off while the other computer was answering.
        if !self.wanted(line) {
            self.finish(&live);
            return Ok(());
        }
        if line == Line::Lending {
            let why = watch(link.receiver, &live);
            let done = send_sound(&*self.devices, From::Mic, &live, &|| {});
            self.finish(&live);
            match done {
                Err(_) => self.fail(line, "This microphone could not be opened. Is it off in Windows?".into()),
                Ok(()) => {
                    let why = *why.lock().unwrap();
                    if let Some(why) = why {
                        self.refused(line, why);
                    }
                }
            }
        } else {
            let end = play_sound(&*self.devices, To::Speakers, link.receiver, &live);
            self.finish(&live);
            match end {
                Err(_) => self.fail(line, "The speakers of this computer could not be opened.".into()),
                Ok(Some(why)) => self.refused(line, why),
                Ok(None) => {}
            }
        }
        Ok(())
    }

    fn refused(&self, line: Line, why: u8) {
        let name = self.engine.peer().map(|p| p.name).unwrap_or_default();
        match (why, line) {
            (NO_SPARE, _) => self.fail(line, format!("No spare microphone on {name}. See the GitHub page.")),
            (BROKEN, Line::Lending) => self.fail(line, format!("The spare microphone on {name} could not be opened.")),
            (BROKEN, _) => self.fail(line, format!("{name} could not share its sound.")),
            _ => {} // Paused there. It is asked again a little later.
        }
    }

    // A switch that cannot work goes back to off, and the window says why.
    fn fail(&self, line: Line, why: String) {
        self.wish(line).store(false, SeqCst);
        *self.problem.lock().unwrap() = Some(why);
        (self.changed)();
    }

    // ---- Connections in use ----

    fn begin(&self, line: Line, link: &Link) -> Arc<Live> {
        let new = Arc::new(Live { line, sender: link.sender.clone(), over: AtomicBool::new(false), loud: Mutex::new(Instant::now()) });
        let mut live = self.live.lock().unwrap();
        // Only one of each kind: a new one replaces the old one.
        live.retain(|l| {
            if l.line == line {
                l.end();
            }
            l.line != line
        });
        live.push(new.clone());
        drop(live);
        self.settle();
        (self.changed)();
        new
    }

    fn finish(&self, done: &Arc<Live>) {
        done.end();
        self.live.lock().unwrap().retain(|l| !Arc::ptr_eq(l, done));
        self.settle();
        (self.changed)();
    }

    fn end(&self, which: impl Fn(Line) -> bool) {
        self.live.lock().unwrap().retain(|l| {
            if which(l.line) {
                l.end();
            }
            !which(l.line)
        });
        self.settle();
    }
}

impl Courier for Sound {
    fn unlinked(&self) {
        self.end(|_| true);
        (self.changed)();
    }

    fn receive(&self, _: &[u8]) {}

    // ---- The side that answers ----

    fn serve(&self, link: Link, first: Vec<u8>) {
        let no = |why: u8| {
            let _ = link.sender.send(&[NO, why]);
        };
        let line = if first == [HEAR] { Line::Heard } else if first == [LEND] { Line::Borrowing } else { return link.sender.close() };
        let spare = if line == Line::Borrowing { self.devices.spare() } else { Some(String::new()) };
        if self.paused.load(SeqCst) {
            no(PAUSED);
        } else if let Some(spare) = spare {
            if link.sender.send(&[&[YES], spare.as_bytes()].concat()).is_ok() {
                let live = self.begin(line, &link);
                if !self.paused.load(SeqCst) {
                    let broken = if line == Line::Heard {
                        watch(link.receiver, &live);
                        send_sound(&*self.devices, From::Everything, &live, &|| self.settle()).is_err()
                    } else {
                        play_sound(&*self.devices, To::Spare, link.receiver, &live).is_err()
                    };
                    if broken {
                        no(BROKEN);
                        std::thread::sleep(Duration::from_millis(300)); // So the reason arrives before the end does.
                    }
                }
                self.finish(&live);
            }
        } else {
            no(NO_SPARE);
        }
        link.sender.close();
    }
}

fn spawn(work: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name("sound".into()).stack_size(256 * 1024).spawn(work);
}

// ---- Sound going out ----

// The other side only speaks up to say why it stops. This also notices at once when it hangs up.
fn watch(mut receiver: Receiver, live: &Arc<Live>) -> Arc<Mutex<Option<u8>>> {
    let why = Arc::new(Mutex::new(None));
    let _ = receiver.set_timeout(Duration::from_secs(5));
    let (live, told) = (live.clone(), why.clone());
    spawn(move || {
        while !live.over.load(SeqCst) {
            match receiver.poll() {
                Ok(None) => {}
                Ok(Some(m)) => {
                    if let [NO, reason, ..] = m[..] {
                        *told.lock().unwrap() = Some(reason);
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        live.end();
    });
    why
}

// every_second: headphones may be plugged in meanwhile, and they are other speakers.
fn send_sound(devices: &dyn Devices, from: From, live: &Live, every_second: &dyn Fn()) -> windows::core::Result<()> {
    let mut quiet = 0usize; // How long there has been nothing but silence.
    let mut told = Instant::now();
    let mut packet = Vec::new();
    let mut looked = Instant::now();
    devices.record(from, &mut |piece| {
        if live.over.load(SeqCst) {
            return false;
        }
        if looked.elapsed() > Duration::from_secs(1) {
            looked = Instant::now();
            every_second();
        }
        live.heard(piece.iter());
        quiet = if piece.iter().all(|v| *v == 0) { quiet + piece.len() } else { 0 };
        // Silence is not sent, so a computer that plays nothing costs nothing.
        if piece.is_empty() || quiet > RATE * 2 / 5 {
            if told.elapsed() < Duration::from_secs(1) {
                return true;
            }
            told = Instant::now();
            return live.sender.send(&[QUIET]).is_ok();
        }
        told = Instant::now();
        piece.chunks(RATE / 5).all(|part| {
            packet.clear();
            packet.push(PIECE);
            packet.extend(part.iter().flat_map(|v| v.to_le_bytes()));
            live.sender.send(&packet).is_ok()
        })
    })
}

// ---- Sound coming in ----

#[derive(Default)]
struct Waiting {
    sound: VecDeque<i16>,
    level: f32,
    playing: bool,
    silent: usize,
    closed: bool,
}

impl Waiting {
    fn put(&mut self, piece: impl Iterator<Item = i16>) {
        self.sound.extend(piece);
        // After a hiccup everything comes at once. Skip ahead instead of staying late forever.
        if self.sound.len() > TOO_MUCH {
            let extra = (self.sound.len() - COMFORT) & !1;
            self.sound.drain(..extra);
            self.level = COMFORT as f32;
        }
    }

    // False when nothing has come for a while.
    fn fill(&mut self, out: &mut [i16]) -> bool {
        if !self.playing && self.sound.len() >= COMFORT {
            (self.playing, self.level) = (true, self.sound.len() as f32);
        }
        if !self.playing || self.sound.len() < out.len() + 2 {
            // The rest is played too, so the end of a sound is not lost.
            let rest = if self.playing { self.sound.len() & !1 } else { 0 };
            for (to, v) in out.iter_mut().zip(self.sound.drain(..rest).chain(std::iter::repeat(0))) {
                *to = v;
            }
            self.playing = false;
            self.silent += out.len();
            return self.silent < RATE * 2;
        }
        self.silent = 0;
        // Two sound cards never run equally fast. One step more or less now and then keeps them together.
        self.level += (self.sound.len() as f32 - self.level) * 0.02;
        if self.level > COMFORT as f32 + SLACK {
            self.sound.drain(..2);
        } else if self.level < COMFORT as f32 - SLACK {
            let (left, right) = (self.sound[0], self.sound[1]);
            self.sound.push_front(right);
            self.sound.push_front(left);
        }
        let all = out.len();
        for (to, v) in out.iter_mut().zip(self.sound.drain(..all)) {
            *to = v;
        }
        true
    }
}

// Ends when the connection ends. Some = the other computer said why.
fn play_sound(devices: &dyn Devices, to: To, mut receiver: Receiver, live: &Arc<Live>) -> windows::core::Result<Option<u8>> {
    let shared = Arc::new((Mutex::new(Waiting::default()), Condvar::new()));
    let why = Arc::new(Mutex::new(None));
    let _ = receiver.set_timeout(Duration::from_secs(5));
    {
        let (shared, why, live) = (shared.clone(), why.clone(), live.clone());
        spawn(move || {
            loop {
                match receiver.poll().ok().flatten().as_deref() {
                    Some([PIECE, data @ ..]) if data.len() % 4 == 0 => {
                        shared.0.lock().unwrap().put(data.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
                        shared.1.notify_all();
                    }
                    Some([QUIET]) => {}
                    Some([NO, reason, ..]) => {
                        *why.lock().unwrap() = Some(*reason);
                        break;
                    }
                    _ => break, // Closed, broken, or silent for longer than a living computer ever is.
                }
            }
            live.end();
            shared.0.lock().unwrap().closed = true;
            shared.1.notify_all();
        });
    }
    let result = devices.play(to, &mut |out| {
        let mut w = shared.0.lock().unwrap();
        if out.is_empty() && !w.closed && w.sound.len() < COMFORT {
            w = shared.1.wait_timeout_while(w, Duration::from_millis(500), |w| !w.closed && w.sound.len() < COMFORT).unwrap().0;
        }
        if w.closed || live.over.load(SeqCst) {
            out.fill(0);
            return Next::Stop;
        }
        if out.is_empty() {
            // A very short sound never reaches the comfortable amount. It is not worth waking the sound card for.
            if w.sound.len() < COMFORT {
                w.sound.clear();
                return Next::Rest;
            }
            w.silent = 0;
            return Next::Play;
        }
        let go_on = w.fill(out);
        live.heard(out.iter());
        if go_on { Next::Play } else { Next::Rest }
    });
    let why = *why.lock().unwrap();
    result.map(|_| why)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Both computers count to a different "second". The waiting sound must stay near the comfortable amount.
    #[test]
    fn two_sound_cards_stay_together() {
        for speed in [990usize, 1000, 1010] {
            let (mut w, mut owed, mut gaps) = (Waiting::default(), 0, 0);
            for turn in 0..20_000 {
                owed += 480 * speed / 1000;
                w.put(vec![100i16; owed * 2].into_iter());
                owed = 0;
                let mut out = [0i16; 960];
                w.fill(&mut out);
                if turn > 100 && out.contains(&0) {
                    gaps += 1;
                }
            }
            if speed == 1000 {
                assert_eq!(gaps, 0);
            }
            assert!(w.sound.len() <= TOO_MUCH);
        }
        // A real difference: 2 steps in 48000.
        let (mut w, mut gaps) = (Waiting::default(), 0);
        for turn in 0..60_000 {
            let more = if turn % 50 == 0 { 481 } else { 480 };
            w.put(vec![100i16; more * 2].into_iter());
            let mut out = [0i16; 960];
            w.fill(&mut out);
            if turn > 100 && out.contains(&0) {
                gaps += 1;
            }
        }
        assert_eq!(gaps, 0);
        assert!(w.sound.len() < COMFORT * 2, "{}", w.sound.len());
    }

    #[test]
    fn a_burst_does_not_make_it_late() {
        let mut w = Waiting::default();
        w.put(vec![1i16; RATE * 2].into_iter());
        assert_eq!(w.sound.len(), COMFORT);
    }

    #[test]
    fn the_end_of_a_sound_is_played_and_then_it_rests() {
        let mut w = Waiting::default();
        w.put(vec![7i16; COMFORT + 100].into_iter());
        let (mut heard, mut turns) = (0, 0);
        loop {
            let mut out = [0i16; 960];
            let go_on = w.fill(&mut out);
            heard += out.iter().filter(|v| **v == 7).count();
            turns += 1;
            if !go_on {
                break;
            }
        }
        assert!(heard >= COMFORT + 90 && turns < 120, "{heard} {turns}");
    }
}
