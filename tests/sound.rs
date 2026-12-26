// Two computers sharing sound, with pretend speakers and microphones. The real devices are in tests/audio.rs.
use deskbridge_core::audio::{Devices, From, Give, Look, Next, RATE, Take, To};
use deskbridge_core::engine::{Engine, Options, Phase};
use deskbridge_core::sound::Sound;
use deskbridge_core::store::Store;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;
static COUNT: AtomicUsize = AtomicUsize::new(0);

#[derive(Default)]
struct Room {
    says: Mutex<Option<i16>>, // What every recording here contains. None = the device is broken.
    has_spare: AtomicBool,
    broken_player: AtomicBool,
    muted: AtomicBool,
    played: Mutex<Vec<(To, i16)>>, // Every piece that was more than silence.
    recording: AtomicUsize,
    playing: AtomicUsize,
}

struct Pretend(Arc<Room>);
impl Devices for Pretend {
    fn record(&self, from: From, give: Give) -> windows::core::Result<()> {
        self.0.recording.fetch_add(1, SeqCst);
        let result = loop {
            std::thread::sleep(Duration::from_millis(10));
            let Some(v) = *self.0.says.lock().unwrap() else { break Err(windows::core::Error::from_thread()) };
            let v = if from == From::Mic { v + 1 } else { v };
            if !give(&vec![v; RATE / 100 * 2]) {
                break Ok(());
            }
        };
        self.0.recording.fetch_sub(1, SeqCst);
        result
    }
    fn play(&self, to: To, take: Take) -> windows::core::Result<()> {
        if self.0.broken_player.load(SeqCst) {
            return Err(windows::core::Error::from_thread());
        }
        self.0.playing.fetch_add(1, SeqCst);
        let mut piece = vec![0; RATE / 100 * 2];
        loop {
            match take(&mut []) {
                Next::Stop => break,
                Next::Rest => continue,
                Next::Play => {}
            }
            let end = loop {
                let next = take(&mut piece);
                if let Some(v) = piece.iter().find(|v| **v != 0) {
                    self.0.played.lock().unwrap().push((to, *v));
                }
                if !matches!(next, Next::Play) {
                    break next;
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            if matches!(end, Next::Stop) {
                break;
            }
        }
        self.0.playing.fetch_sub(1, SeqCst);
        Ok(())
    }
    fn spare(&self) -> Option<String> {
        self.0.has_spare.load(SeqCst).then(|| "Microphone (Spare One)".into())
    }
    fn look(&self, mic: bool) -> Option<Look> {
        Some(Look { name: if mic { "Microphone (Desk)" } else { "Speakers (Desk)" }.into(), muted: self.0.muted.load(SeqCst) })
    }
}

struct Pc { dir: PathBuf, engine: Arc<Engine>, sound: Arc<Sound>, room: Arc<Room> }
impl Pc {
    fn new(name: &str) -> Pc {
        let dir = std::env::temp_dir().join(format!("deskbridge-sound-{}-{}", std::process::id(), COUNT.fetch_add(1, SeqCst)));
        let options = Options { name: name.into(), bind: LOCAL, ports: vec![0], discovery: false, ..Options::default() };
        let engine = Engine::start(Store::open(&dir).unwrap(), options, true, || {});
        let room = Arc::new(Room { says: Mutex::new(Some(0)), ..Default::default() });
        let sound = Sound::start(&engine, Box::new(Pretend(room.clone())), || {});
        Pc { dir, engine, sound, room }
    }
    fn say(&self, v: i16) { *self.room.says.lock().unwrap() = Some(v) }
    fn plays(&self, what: (To, i16)) -> bool { self.room.played.lock().unwrap().last() == Some(&what) }
    fn devices_in_use(&self) -> usize { self.room.recording.load(SeqCst) + self.room.playing.load(SeqCst) }
}
impl Drop for Pc {
    fn drop(&mut self) {
        self.sound.stop();
        self.engine.stop();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn until(what: &str, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < Duration::from_secs(12), "timed out: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn pair() -> (Pc, Pc) {
    let (a, b) = (Pc::new("A"), Pc::new("B"));
    a.engine.show_code();
    let code = a.engine.snapshot().code.unwrap().0;
    b.engine.pair(LOCAL, a.engine.snapshot().port, &code);
    let on = |p: &Pc| matches!(p.engine.snapshot().phase, Phase::Connected { .. });
    until("connected", || on(&a) && on(&b));
    (a, b)
}

// The reasons why somebody hears nothing although everything is connected.
#[test]
fn silence_and_mute_are_explained() {
    let (a, b) = pair();
    b.room.has_spare.store(true, SeqCst);
    a.sound.set_hearing(true);
    until("silent there", || a.sound.status().is_some_and(|s| s == "Hearing B, but nothing is playing there."));
    b.say(50);
    until("not silent", || a.sound.status().unwrap() == "You hear B on Desk.");
    a.room.muted.store(true, SeqCst);
    assert!(a.sound.status().unwrap().starts_with("Sound is muted on this computer"));
    a.sound.set_lending(true);
    until("lent", || a.sound.flowing()[1]);
    assert_eq!(a.sound.status().unwrap(), "Mic is muted in Windows: Desk.");
    a.room.muted.store(false, SeqCst);
    a.say(-1); // The pretend microphone adds one, so this is silence.
    until("silent microphone", || a.sound.status().unwrap().contains("only gives silence"));
}

// Both ways round, because only one of the two computers can call the other.
#[test]
fn each_computer_can_hear_the_other() {
    let (a, b) = pair();
    for (here, there) in [(&a, &b), (&b, &a)] {
        there.say(500);
        here.sound.set_hearing(true);
        until("sound", || here.plays((To::Speakers, 500)));
        assert_eq!(here.sound.status().unwrap(), format!("You hear {} on Desk.", here.engine.peer().unwrap().name));
        assert!(there.sound.status().unwrap().contains("is playing this computer's sound"));
        here.sound.set_hearing(false);
        until("devices closed", || here.devices_in_use() + there.devices_in_use() == 0);
        assert_eq!(here.sound.status(), None);
    }
}

#[test]
fn both_directions_work_together() {
    let (a, b) = pair();
    (a.say(300), b.say(600));
    a.sound.set_hearing(true);
    b.sound.set_hearing(true);
    until("both", || a.plays((To::Speakers, 600)) && b.plays((To::Speakers, 300)));
}

#[test]
fn the_microphone_goes_to_the_spare_one_there() {
    let (a, b) = pair();
    b.room.has_spare.store(true, SeqCst);
    a.say(40);
    a.sound.set_lending(true);
    until("voice", || b.plays((To::Spare, 41)));
    assert_eq!(a.sound.status().unwrap(), "Mic is live. Choose Spare One there.");
    assert_eq!(b.sound.status().unwrap(), "A's mic is live. Choose Spare One.");
    a.sound.set_lending(false);
    until("microphone closed", || a.devices_in_use() + b.devices_in_use() == 0);
}

#[test]
fn a_missing_spare_microphone_is_explained() {
    let (a, b) = pair();
    a.sound.set_lending(true);
    until("switched off again", || !a.sound.lending());
    assert!(a.sound.status().unwrap().contains("No spare microphone on B"));
    assert_eq!(a.devices_in_use() + b.devices_in_use(), 0);
}

#[test]
fn broken_devices_switch_it_off_and_say_so() {
    let (a, b) = pair();
    *b.room.says.lock().unwrap() = None;
    a.sound.set_hearing(true);
    until("hear is off", || !a.sound.hearing());
    assert!(a.sound.status().unwrap().contains("could not share its sound"));
    b.room.has_spare.store(true, SeqCst);
    b.room.broken_player.store(true, SeqCst);
    a.sound.set_lending(true);
    until("microphone is off", || !a.sound.lending());
    assert!(a.sound.status().unwrap().contains("spare microphone on B could not be opened"));
}

#[test]
fn pause_on_either_side_ends_all_sound() {
    let (a, b) = pair();
    b.room.has_spare.store(true, SeqCst);
    for paused in [&a, &b] {
        (a.say(20), b.say(70));
        a.sound.set_hearing(true);
        a.sound.set_lending(true);
        until("both", || a.plays((To::Speakers, 70)) && b.plays((To::Spare, 21)));
        paused.sound.set_paused(true);
        until("silence", || a.devices_in_use() + b.devices_in_use() == 0);
        std::thread::sleep(Duration::from_millis(2500));
        assert_eq!(a.devices_in_use() + b.devices_in_use(), 0, "it came back during the pause");
        b.room.played.lock().unwrap().clear();
        a.room.played.lock().unwrap().clear();
        paused.sound.set_paused(false);
        until("hearing again", || a.plays((To::Speakers, 70)));
        // The microphone of the computer that was paused needs a new press.
        assert_eq!(a.sound.lending(), !std::ptr::eq(paused, &a));
        a.sound.set_lending(false);
    }
}

#[test]
fn sound_ends_with_the_connection_and_comes_back() {
    let (a, b) = pair();
    b.say(90);
    a.sound.set_hearing(true);
    until("sound", || a.plays((To::Speakers, 90)));
    a.engine.refresh();
    until("ended", || a.devices_in_use() == 0);
    a.room.played.lock().unwrap().clear();
    until("back", || a.plays((To::Speakers, 90)));
    b.engine.forget();
    until("ended for good", || a.devices_in_use() + b.devices_in_use() == 0);
}

#[test]
fn hearing_is_remembered_but_an_open_microphone_never_is() {
    let (a, _b) = pair();
    a.sound.set_hearing(true);
    a.sound.set_lending(true);
    let text = std::fs::read_to_string(a.dir.join("settings.txt")).unwrap();
    assert!(text.contains("hear=1") && !text.contains("lend"));
}

#[test]
fn silence_sends_nothing_and_lets_the_speakers_rest() {
    let (a, b) = pair();
    a.sound.set_hearing(true);
    until("connected", || a.sound.flowing()[0]);
    std::thread::sleep(Duration::from_millis(6500)); // Longer than a dead connection is allowed to be.
    assert!(a.sound.flowing()[0]);
    assert!(a.room.played.lock().unwrap().is_empty());
    b.say(33);
    until("wakes up", || a.plays((To::Speakers, 33)));
}
