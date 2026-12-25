// Decides which computer the mouse and keyboard belong to. No Windows calls here, so it can be tested.
// Nothing typed is ever stored: only which keys are held down right now, so they can be released.
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub const SILENCE_LIMIT: Duration = Duration::from_millis(1500);
const CENTRE: u16 = u16::MAX;
const CORNER: i32 = 20;

const VK_ESCAPE: u8 = 0x1B;
const VK_SWITCH: u8 = b'S';
const VK_LOCK: u8 = b'L';
const VK_LEFT_ALT: u8 = 0xA4;
const VK_CONTROLS: [u8; 2] = [0xA2, 0xA3];
// Both Alt keys and both Windows keys. Alt + Tab must end on the computer where it began.
const VK_FINISH_FIRST: [u8; 4] = [0xA4, 0xA5, 0x5B, 0x5C];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Side {
    Left,
    Right,
    Above,
    Below,
}

impl Side {
    pub fn opposite(self) -> Side {
        match self {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
            Side::Above => Side::Below,
            Side::Below => Side::Above,
        }
    }
    pub fn code(self) -> u8 {
        self as u8
    }
    pub fn from_code(n: u8) -> Option<Side> {
        [Side::Left, Side::Right, Side::Above, Side::Below].get(n as usize).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Monitor {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub dpi: u32,
}

impl Monitor {
    fn has(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }
}

// ---- Messages between the two computers ----

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Msg {
    Enter { turn: u32, along: u16, dpi: u16 },
    Move { dx: i16, dy: i16 },
    Button { which: u8, down: bool },
    Wheel { sideways: bool, amount: i16 },
    Key { scan: u8, extended: bool, vk: u8, down: bool },
    Leave,
    Exit { turn: u32, along: u16 },
    Layout { rev: u32, side: Side },
    Lock(bool),
    Paused(bool),
    // One of these for each monitor, so the other computer can draw this desk.
    Screen { index: u8, monitor: Monitor },
    Beat,
    BeatBack,
}

pub const FIRST_TYPE: u8 = 16;

impl Msg {
    pub fn encode(self) -> Vec<u8> {
        let two = |a: u16, b: u16| [a.to_be_bytes(), b.to_be_bytes()].concat();
        let (kind, body) = match self {
            Msg::Enter { turn, along, dpi } => (16, [turn.to_be_bytes().to_vec(), two(along, dpi)].concat()),
            Msg::Move { dx, dy } => (17, two(dx as u16, dy as u16)),
            Msg::Button { which, down } => (18, vec![which, down as u8]),
            Msg::Wheel { sideways, amount } => (19, [&[sideways as u8], amount.to_be_bytes().as_slice()].concat()),
            Msg::Key { scan, extended, vk, down } => (20, vec![scan, extended as u8, vk, down as u8]),
            Msg::Leave => (21, vec![]),
            Msg::Exit { turn, along } => (22, [turn.to_be_bytes().as_slice(), &along.to_be_bytes()].concat()),
            Msg::Layout { rev, side } => (23, [rev.to_be_bytes().as_slice(), &[side.code()]].concat()),
            Msg::Lock(on) => (24, vec![on as u8]),
            Msg::Beat => (25, vec![]),
            Msg::BeatBack => (26, vec![]),
            Msg::Paused(on) => (27, vec![on as u8]),
            Msg::Screen { index, monitor: m } => {
                let numbers = [m.left, m.top, m.right, m.bottom, m.dpi as i32];
                (28, std::iter::once(index).chain(numbers.into_iter().flat_map(i32::to_be_bytes)).collect())
            }
        };
        [vec![kind], body].concat()
    }

    pub fn decode(data: &[u8]) -> Option<Msg> {
        let u16_at = |a: u8, b: u8| u16::from_be_bytes([a, b]);
        Some(match *data {
            [16, a, b, c, d, e, f, g, h] => Msg::Enter { turn: u32::from_be_bytes([a, b, c, d]), along: u16_at(e, f), dpi: u16_at(g, h) },
            [17, a, b, c, d] => Msg::Move { dx: u16_at(a, b) as i16, dy: u16_at(c, d) as i16 },
            [18, which @ 0..=4, down] => Msg::Button { which, down: down != 0 },
            [19, s, a, b] => Msg::Wheel { sideways: s != 0, amount: u16_at(a, b) as i16 },
            [20, scan, e, vk, down] => Msg::Key { scan, extended: e != 0, vk, down: down != 0 },
            [21] => Msg::Leave,
            [22, a, b, c, d, e, f] => Msg::Exit { turn: u32::from_be_bytes([a, b, c, d]), along: u16_at(e, f) },
            [23, a, b, c, d, s] => Msg::Layout { rev: u32::from_be_bytes([a, b, c, d]), side: Side::from_code(s)? },
            [24, on] => Msg::Lock(on != 0),
            [25] => Msg::Beat,
            [26] => Msg::BeatBack,
            [27, on] => Msg::Paused(on != 0),
            [28, index, ref rest @ ..] if rest.len() == 20 => {
                let n = |i: usize| i32::from_be_bytes(rest[i * 4..i * 4 + 4].try_into().unwrap());
                let m = Monitor { left: n(0), top: n(1), right: n(2), bottom: n(3), dpi: n(4) as u32 };
                let sane = [m.left, m.top, m.right, m.bottom].iter().all(|v| v.abs() < 1_000_000) && m.right > m.left && m.bottom > m.top;
                sane.then_some(Msg::Screen { index, monitor: m })?
            }
            _ => return None,
        })
    }

    fn is_input(&self) -> bool {
        matches!(self, Msg::Move { .. } | Msg::Button { .. } | Msg::Wheel { .. } | Msg::Key { .. })
    }
}

// ---- What the rules need from Windows ----

pub trait Hands: Send + Sync {
    fn monitors(&self) -> Vec<Monitor>;
    fn cursor(&self) -> (i32, i32);
    // True when a program (usually a game) keeps the mouse inside its window.
    fn mouse_is_trapped(&self) -> bool;
    // Does Windows itself think this key is down?
    fn is_down(&self, vk: u8) -> bool;
    fn move_to(&self, x: i32, y: i32);
    fn button(&self, which: u8, down: bool);
    fn wheel(&self, sideways: bool, amount: i16);
    fn key(&self, scan: u8, extended: bool, vk: u8, down: bool);
    // away: hide the local mouse. Otherwise show it, at a point if given.
    fn show_mode(&self, mode: Mode, at: Option<(i32, i32)>);
    fn save_layout(&self, rev: u32, side: Side);
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Here,       // This computer's mouse works on this computer.
    Away,       // This computer's mouse and keyboard work on the other one.
    Controlled, // The other computer's mouse and keyboard work here.
}

struct State {
    mode: Mode,
    linked: bool,
    locked: bool,
    paused: bool,
    their_pause: bool,
    their_monitors: Vec<Monitor>,
    side: Side,
    rev: u32,
    i_win_ties: bool,
    turn: u32,
    their_turn: u32,
    since: Instant,
    monitors: Vec<Monitor>,
    // This computer's own keys and buttons
    // Keys are known by their place on the keyboard: Num Lock and Shift can change a key's name while it is held.
    held: HashMap<u16, u8>,
    held_here: HashSet<u16>,
    held_away: HashMap<u16, u8>,
    dead_until_up: HashSet<u16>,
    buttons_here: HashSet<u8>,
    buttons_away: HashSet<u8>,
    dead_buttons: HashSet<u8>,
    // The app itself just moved the mouse (from, to). Late events still speak of the old place.
    jumped: Option<((i32, i32), (i32, i32), Instant)>,
    // While controlled
    pos: (f64, f64),
    their_dpi: f64,
    pressed: Vec<(u8, bool, u8)>,
    pressed_buttons: HashSet<u8>,
}

#[derive(Clone, Copy, Debug)]
pub struct View {
    pub mode: Mode,
    pub linked: bool,
    pub locked: bool,
    pub side: Side,
    pub paused: bool,
    pub peer_paused: bool,
}

struct Outgoing {
    turn: u32,
    msg: Msg,
}

pub struct Desk<H: Hands> {
    pub hands: H,
    state: Mutex<State>,
    out: mpsc::Sender<Outgoing>,
    inbox: Mutex<Option<Receiver<Outgoing>>>,
}

impl<H: Hands> Desk<H> {
    pub fn new(hands: H, rev: u32, side: Side) -> Desk<H> {
        let (out, inbox) = mpsc::channel();
        Desk {
            hands,
            out,
            inbox: Mutex::new(Some(inbox)),
            state: Mutex::new(State {
                mode: Mode::Here,
                linked: false,
                locked: false,
                paused: false,
                their_pause: false,
                their_monitors: vec![],
                side,
                rev,
                i_win_ties: false,
                turn: 0,
                their_turn: 0,
                jumped: None,
                since: Instant::now(),
                monitors: vec![],
                held: HashMap::new(),
                held_here: HashSet::new(),
                held_away: HashMap::new(),
                dead_until_up: HashSet::new(),
                buttons_here: HashSet::new(),
                buttons_away: HashSet::new(),
                dead_buttons: HashSet::new(),
                pos: (0.0, 0.0),
                their_dpi: 96.0,
                pressed: vec![],
                pressed_buttons: HashSet::new(),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn send(&self, s: &State, msg: Msg) {
        let _ = self.out.send(Outgoing { turn: s.turn, msg });
    }

    pub fn view(&self) -> View {
        let s = self.lock();
        View { mode: s.mode, linked: s.linked, locked: s.locked, side: s.side, paused: s.paused, peer_paused: s.their_pause }
    }

    // Runs on its own thread, so a slow network never slows the mouse of this computer.
    pub fn send_loop(&self, deliver: impl Fn(&[u8])) {
        let Some(inbox) = self.inbox.lock().unwrap().take() else { return };
        const GAP: Duration = Duration::from_millis(3);
        let mut waiting: Option<Outgoing> = None;
        let mut last_move = Instant::now();
        loop {
            let Some(mut item) = waiting.take().or_else(|| inbox.recv().ok()) else { return };
            if let Msg::Move { dx, dy } = item.msg {
                std::thread::sleep(GAP.saturating_sub(last_move.elapsed()));
                last_move = Instant::now();
                // Join moves that piled up into one.
                let (mut dx, mut dy) = (dx as i32, dy as i32);
                for next in inbox.try_iter() {
                    match next.msg {
                        Msg::Move { dx: x, dy: y } if next.turn == item.turn => {
                            dx += x as i32;
                            dy += y as i32;
                        }
                        _ => {
                            waiting = Some(next);
                            break;
                        }
                    }
                }
                item.msg = Msg::Move { dx: small(dx), dy: small(dy) };
            }
            // After control came back, input still in the queue is out of date.
            if item.msg.is_input() {
                let s = self.lock();
                if s.mode != Mode::Away || s.turn != item.turn {
                    continue;
                }
            }
            deliver(&item.msg.encode());
        }
    }

    // ---- Connection ----

    pub fn linked(&self, i_win_ties: bool) {
        let mut s = self.lock();
        self.come_home(&mut s, None, false);
        self.let_go(&mut s);
        forget_keys(&mut s);
        s.linked = true;
        s.locked = false;
        s.i_win_ties = i_win_ties;
        s.monitors = self.hands.monitors();
        let hello = Msg::Layout { rev: s.rev, side: s.side };
        self.send(&s, hello);
        s.their_pause = false;
        s.their_monitors.clear();
        self.send(&s, Msg::Paused(s.paused));
        self.tell_screens(&s);
        self.hands.show_mode(s.mode, None);
    }

    fn tell_screens(&self, s: &State) {
        if s.linked {
            for (index, monitor) in s.monitors.iter().take(16).enumerate() {
                self.send(s, Msg::Screen { index: index as u8, monitor: *monitor });
            }
        }
    }

    pub fn peer_monitors(&self) -> Vec<Monitor> {
        self.lock().their_monitors.clone()
    }

    pub fn unlinked(&self) {
        let mut s = self.lock();
        s.linked = false;
        s.locked = false;
        self.come_home(&mut s, None, false);
        self.let_go(&mut s);
    }

    // Called a few times a second while one computer controls the other.
    pub fn tick(&self, heard: Instant) {
        let mut s = self.lock();
        if s.mode == Mode::Here {
            return;
        }
        if heard.max(s.since).elapsed() > SILENCE_LIMIT {
            self.come_home(&mut s, None, true);
            // Say so too: if only one direction stalled, the other computer must not stay "away".
            if s.mode == Mode::Controlled {
                self.hand_back(&mut s, CENTRE);
            }
        } else if s.mode == Mode::Away {
            self.send(&s, Msg::Beat);
        }
    }

    // The lock screen or an administrator question appeared: Windows hides key releases from us then.
    pub fn interrupted(&self) {
        let mut s = self.lock();
        self.come_home(&mut s, None, true);
        forget_keys(&mut s);
    }

    pub fn screens_changed(&self) {
        let mut s = self.lock();
        s.monitors = self.hands.monitors();
        s.pos = nearest(&s.monitors, s.pos);
        self.tell_screens(&s);
    }

    pub fn mouse_jumped(&self, from: (i32, i32), to: (i32, i32)) {
        self.lock().jumped = Some((from, to, Instant::now()));
    }

    // ---- Buttons in the window and hotkeys ----

    pub fn set_side(&self, side: Side) {
        let mut s = self.lock();
        if s.side == side {
            return;
        }
        self.come_home(&mut s, None, true);
        s.side = side;
        s.rev = s.rev.saturating_add(1);
        self.hands.save_layout(s.rev, side);
        let msg = Msg::Layout { rev: s.rev, side };
        self.send(&s, msg);
    }

    pub fn set_paused(&self, on: bool) {
        let mut s = self.lock();
        self.panic_home(&mut s);
        forget_keys(&mut s);
        s.paused = on;
        self.send(&s, Msg::Paused(on));
        self.hands.show_mode(s.mode, None);
    }

    pub fn toggle_lock(&self) {
        self.lock_mouse(&mut self.lock());
    }

    fn lock_mouse(&self, s: &mut State) {
        if s.linked {
            s.locked = !s.locked;
            self.send(s, Msg::Lock(s.locked));
            self.hands.show_mode(s.mode, None);
        }
    }

    fn switch(&self, s: &mut State) {
        match s.mode {
            Mode::Away => self.come_home(s, None, true),
            Mode::Controlled => self.hand_back(s, CENTRE),
            Mode::Here if s.linked && !s.paused && !s.their_pause && s.buttons_here.is_empty() => self.go_away(s, CENTRE),
            Mode::Here => {}
        }
    }

    pub fn emergency(&self) {
        self.panic_home(&mut self.lock());
    }

    fn panic_home(&self, s: &mut State) {
        if s.mode == Mode::Controlled {
            self.hand_back(s, CENTRE);
        }
        self.come_home(s, None, true);
        self.let_go(s);
    }

    // ---- Changing over ----

    fn go_away(&self, s: &mut State, along: u16) {
        s.monitors = self.hands.monitors();
        let (x, y) = self.hands.cursor();
        let dpi = monitor_at(&s.monitors, x, y).map_or(96, |m| m.dpi) as u16;
        s.turn = s.turn.wrapping_add(1);
        s.mode = Mode::Away;
        s.since = Instant::now();
        self.send(s, Msg::Enter { turn: s.turn, along, dpi });
        self.hands.show_mode(Mode::Away, None);
    }

    fn come_home(&self, s: &mut State, at: Option<(i32, i32)>, tell: bool) {
        if s.mode != Mode::Away {
            return;
        }
        s.mode = Mode::Here;
        // Windows here never saw these go down, so it must not see them come up either.
        let keys: Vec<u16> = s.held_away.drain().map(|(id, _)| id).collect();
        s.dead_until_up.extend(keys);
        let buttons: Vec<u8> = s.buttons_away.drain().collect();
        s.dead_buttons.extend(buttons);
        if tell {
            self.send(s, Msg::Leave);
        }
        self.hands.show_mode(Mode::Here, at);
    }

    // Releases everything the other computer was holding down here.
    fn let_go(&self, s: &mut State) {
        for (scan, extended, vk) in std::mem::take(&mut s.pressed) {
            self.hands.key(scan, extended, vk, false);
        }
        for b in std::mem::take(&mut s.pressed_buttons) {
            self.hands.button(b, false);
        }
        if s.mode == Mode::Controlled {
            s.mode = Mode::Here;
            self.hands.show_mode(Mode::Here, None);
        }
    }

    fn hand_back(&self, s: &mut State, along: u16) {
        self.let_go(s);
        self.send(s, Msg::Exit { turn: s.their_turn, along });
    }

    // ---- This computer's own mouse and keyboard. "true" = Windows must not use this event. ----

    pub fn own_move(&self, to: (i32, i32)) -> bool {
        let mut s = self.lock();
        if let Some((from, now, when)) = s.jumped {
            let far = |p: (i32, i32)| (p.0 - to.0).abs() + (p.1 - to.1).abs();
            let apart = (from.0 - now.0).abs() + (from.1 - now.1).abs();
            if apart > 200 && when.elapsed() < Duration::from_millis(100) && far(from) < far(now) {
                return true;
            }
            s.jumped = None;
        }
        if s.mode == Mode::Away {
            let at = self.hands.cursor();
            let (dx, dy) = (small(to.0 - at.0), small(to.1 - at.1));
            if (dx, dy) != (0, 0) {
                self.send(&s, Msg::Move { dx, dy });
            }
            return true;
        }
        if s.mode == Mode::Controlled {
            s.pos = nearest(&s.monitors, (to.0 as f64, to.1 as f64));
        }
        if !s.linked || s.locked || s.paused || s.their_pause || !s.buttons_here.is_empty() {
            return false;
        }
        let Some(along) = crossing(&s.monitors, s.side, self.hands.cursor(), to) else { return false };
        // Ask Windows too: a release that was hidden from us must not block the edge for ever.
        let busy = s.held_here.iter().filter_map(|id| s.held.get(id)).any(|vk| VK_FINISH_FIRST.contains(vk) && self.hands.is_down(*vk));
        if busy || self.hands.mouse_is_trapped() {
            return false;
        }
        if s.mode == Mode::Controlled {
            self.hand_back(&mut s, along);
            return false;
        }
        self.go_away(&mut s, along);
        true
    }

    pub fn own_button(&self, which: u8, down: bool) -> bool {
        let mut s = self.lock();
        if s.dead_buttons.contains(&which) {
            if !down {
                s.dead_buttons.remove(&which);
            }
            return true;
        }
        if s.mode == Mode::Away {
            if down {
                s.buttons_away.insert(which);
            } else if !s.buttons_away.remove(&which) {
                s.buttons_here.remove(&which);
                return false;
            }
            self.send(&s, Msg::Button { which, down });
            return true;
        }
        if down {
            s.buttons_here.insert(which);
        } else {
            s.buttons_here.remove(&which);
        }
        false
    }

    pub fn own_wheel(&self, sideways: bool, amount: i16) -> bool {
        let s = self.lock();
        if s.mode != Mode::Away {
            return false;
        }
        self.send(&s, Msg::Wheel { sideways, amount });
        true
    }

    pub fn own_key(&self, vk: u8, scan: u32, extended: bool, down: bool) -> bool {
        let mut s = self.lock();
        // AltGr makes a pretend Ctrl press. The other computer makes its own.
        if scan & 0x200 != 0 {
            return s.mode == Mode::Away;
        }
        let place = scan as u16 & 0xFF;
        let id = if place != 0 { place | (extended as u16) << 8 } else { 0x200 | vk as u16 };
        let repeat = if down { s.held.insert(id, vk).is_some() } else { s.held.remove(&id).is_none() };
        let hot = down && matches!(vk, VK_ESCAPE | VK_SWITCH | VK_LOCK) && s.linked && self.hotkey_held(&mut s);
        // The emergency key also works when an earlier release of it was missed.
        if hot && (!repeat || vk == VK_ESCAPE) {
            s.dead_until_up.insert(id);
            match vk {
                VK_ESCAPE => self.panic_home(&mut s),
                VK_SWITCH => self.switch(&mut s),
                _ => self.lock_mouse(&mut s),
            }
            return true;
        }
        if s.dead_until_up.contains(&id) {
            if !down {
                s.dead_until_up.remove(&id);
            }
            return true;
        }
        if s.mode == Mode::Away {
            // Pressed here before the switch: its release belongs here too.
            if s.held_here.contains(&id) {
                if !down {
                    s.held_here.remove(&id);
                }
                return down;
            }
            let vk = if down {
                *s.held_away.entry(id).or_insert(vk)
            } else if let Some(pressed_as) = s.held_away.remove(&id) {
                pressed_as
            } else {
                return false;
            };
            self.send(&s, Msg::Key { scan: scan as u8, extended, vk, down });
            return true;
        }
        if down {
            s.held_here.insert(id);
        } else {
            s.held_here.remove(&id);
        }
        false
    }

    // Ctrl and left Alt are held. Releases inside an administrator window are hidden from us, so ask Windows
    // about keys that were pressed here. Keys pressed while away never reached Windows, so trust our own list.
    fn hotkey_held(&self, s: &mut State) -> bool {
        let here = s.held_here.clone();
        s.held.retain(|id, vk| !here.contains(id) || !(*vk == VK_LEFT_ALT || VK_CONTROLS.contains(vk)) || self.hands.is_down(*vk));
        let has = |k: u8| s.held.values().any(|v| *v == k);
        has(VK_LEFT_ALT) && VK_CONTROLS.into_iter().any(has)
    }

    // ---- Messages from the other computer ----

    pub fn receive(&self, data: &[u8]) {
        let Some(msg) = Msg::decode(data) else { return };
        let mut s = self.lock();
        if !s.linked {
            return;
        }
        match msg {
            Msg::Enter { turn, .. } if s.paused => self.send(&s, Msg::Exit { turn, along: CENTRE }),
            Msg::Enter { turn, along, dpi } => {
                self.come_home(&mut s, None, true);
                self.let_go(&mut s);
                s.monitors = self.hands.monitors();
                s.mode = Mode::Controlled;
                s.their_turn = turn;
                s.since = Instant::now();
                s.their_dpi = dpi.clamp(48, 960) as f64;
                let at = entry(&s.monitors, s.side, along);
                s.pos = (at.0 as f64, at.1 as f64);
                self.hands.move_to(at.0, at.1);
                self.hands.show_mode(Mode::Controlled, None);
            }
            Msg::Exit { turn, along } => {
                if s.mode == Mode::Away && s.turn == turn {
                    let at = (along != CENTRE).then(|| entry(&s.monitors, s.side, along));
                    self.come_home(&mut s, at, false);
                }
            }
            Msg::Leave => {
                if s.mode == Mode::Controlled {
                    self.let_go(&mut s);
                }
            }
            Msg::Layout { rev, side } => {
                let mine = side.opposite();
                if rev > s.rev || (rev == s.rev && !s.i_win_ties) {
                    if (s.rev, s.side) != (rev, mine) {
                        (s.rev, s.side) = (rev, mine);
                        self.hands.save_layout(rev, mine);
                    }
                    self.hands.show_mode(s.mode, None);
                }
            }
            Msg::Lock(on) => {
                s.locked = on;
                self.hands.show_mode(s.mode, None);
            }
            Msg::Paused(on) => {
                s.their_pause = on;
                self.hands.show_mode(s.mode, None);
            }
            Msg::Screen { index, monitor } => {
                if index == 0 {
                    s.their_monitors.clear();
                }
                if s.their_monitors.len() < 16 {
                    s.their_monitors.push(monitor);
                }
                self.hands.show_mode(s.mode, None);
            }
            Msg::Beat if s.mode == Mode::Controlled => self.send(&s, Msg::BeatBack),
            // The other computer thinks it still controls this one. Send it home.
            Msg::Beat => self.send(&s, Msg::Exit { turn: s.their_turn, along: CENTRE }),
            Msg::BeatBack => {}
            input if s.mode == Mode::Controlled => self.act(&mut s, input),
            _ => {}
        }
    }

    fn act(&self, s: &mut State, msg: Msg) {
        match msg {
            Msg::Move { dx, dy } => {
                s.pos = nearest(&s.monitors, s.pos);
                let from = (s.pos.0.floor() as i32, s.pos.1.floor() as i32);
                let Some(m) = monitor_at(&s.monitors, from.0, from.1) else { return };
                // The same hand movement covers the same share of the screen at any display scaling.
                let scale = m.dpi as f64 / s.their_dpi;
                let to = (s.pos.0 + dx as f64 * scale, s.pos.1 + dy as f64 * scale);
                let to_px = (to.0.floor() as i32, to.1.floor() as i32);
                let busy = s.pressed.iter().any(|(_, _, vk)| VK_FINISH_FIRST.contains(vk));
                if !s.locked && !busy && s.pressed_buttons.is_empty() {
                    if let Some(along) = crossing(&s.monitors, s.side, from, to_px) {
                        return self.hand_back(s, along);
                    }
                }
                s.pos = if monitor_at(&s.monitors, to_px.0, to_px.1).is_some() {
                    to
                } else {
                    (to.0.clamp(m.left as f64, (m.right - 1) as f64), to.1.clamp(m.top as f64, (m.bottom - 1) as f64))
                };
                self.hands.move_to(s.pos.0.floor() as i32, s.pos.1.floor() as i32);
            }
            Msg::Button { which, down } => {
                let known = if down { s.pressed_buttons.insert(which) } else { s.pressed_buttons.remove(&which) };
                if known {
                    self.hands.button(which, down);
                }
            }
            Msg::Wheel { sideways, amount } => self.hands.wheel(sideways, amount),
            Msg::Key { scan, extended, vk, down } => {
                let key = (scan, extended, vk);
                if down {
                    if !s.pressed.contains(&key) {
                        s.pressed.push(key);
                    }
                } else {
                    s.pressed.retain(|k| *k != key);
                }
                self.hands.key(scan, extended, vk, down);
            }
            _ => {}
        }
    }
}

fn forget_keys(s: &mut State) {
    s.held.clear();
    s.held_away.clear();
    s.held_here.clear();
    s.dead_until_up.clear();
    s.buttons_here.clear();
    s.buttons_away.clear();
    s.dead_buttons.clear();
}

fn small(v: i32) -> i16 {
    v.clamp(-32000, 32000) as i16
}

// ---- Screen geometry ----

fn monitor_at(list: &[Monitor], x: i32, y: i32) -> Option<Monitor> {
    list.iter().find(|m| m.has(x, y)).copied()
}

// The closest real spot, for a point that may lie off every monitor.
fn nearest(list: &[Monitor], p: (f64, f64)) -> (f64, f64) {
    if monitor_at(list, p.0.floor() as i32, p.1.floor() as i32).is_some() {
        return p;
    }
    list.iter()
        .map(|m| (p.0.clamp(m.left as f64, (m.right - 1) as f64), p.1.clamp(m.top as f64, (m.bottom - 1) as f64)))
        .min_by_key(|q| ((q.0 - p.0).abs() + (q.1 - p.1).abs()) as i64)
        .unwrap_or(p)
}

fn whole(list: &[Monitor]) -> Option<Monitor> {
    list.iter().copied().reduce(|a, b| Monitor {
        left: a.left.min(b.left),
        top: a.top.min(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.max(b.bottom),
        dpi: a.dpi,
    })
}

// Is the mouse being pushed off the outer edge on that side? Returns how far along the edge (0 to 65534).
fn crossing(list: &[Monitor], side: Side, from: (i32, i32), to: (i32, i32)) -> Option<u16> {
    let m = monitor_at(list, from.0, from.1)?;
    let (out, beyond) = match side {
        Side::Left => (to.0 < m.left, (m.left - 1, from.1)),
        Side::Right => (to.0 >= m.right, (m.right, from.1)),
        Side::Above => (to.1 < m.top, (from.0, m.top - 1)),
        Side::Below => (to.1 >= m.bottom, (from.0, m.bottom)),
    };
    // Another monitor of this same computer is there: that is a normal move.
    if !out || monitor_at(list, beyond.0, beyond.1).is_some() {
        return None;
    }
    let all = whole(list)?;
    let sideways = matches!(side, Side::Left | Side::Right);
    let (at, near, far) = if sideways { (from.1, m.top, m.bottom) } else { (from.0, m.left, m.right) };
    // Corners hold the close button, Start and "show desktop", so they never switch.
    let corner = CORNER * m.dpi as i32 / 96;
    if at < near + corner || at >= far - corner {
        return None;
    }
    let (start, end) = if sideways { (all.top, all.bottom) } else { (all.left, all.right) };
    Some(((at - start) as i64 * 65534 / (end - start - 1).max(1) as i64) as u16)
}

// Where the mouse appears when it comes in from that side.
fn entry(list: &[Monitor], side: Side, along: u16) -> (i32, i32) {
    let Some(all) = whole(list) else { return (0, 0) };
    if along == CENTRE {
        let m = monitor_at(list, 0, 0).unwrap_or(list[0]);
        return ((m.left + m.right) / 2, (m.top + m.bottom) / 2);
    }
    let on = |a: i32, b: i32| a + (along as i64 * (b - a - 1) as i64 / 65534) as i32;
    let want = match side {
        Side::Left => (all.left, on(all.top, all.bottom)),
        Side::Right => (all.right - 1, on(all.top, all.bottom)),
        Side::Above => (on(all.left, all.right), all.top),
        Side::Below => (on(all.left, all.right), all.bottom - 1),
    };
    // Monitors of different sizes leave gaps, so use the nearest real spot, just inside the edge.
    list.iter()
        .map(|m| (want.0.clamp(m.left + 1, m.right - 2), want.1.clamp(m.top + 1, m.bottom - 2)))
        .min_by_key(|p| (p.0 - want.0).abs() as i64 + (p.1 - want.1).abs() as i64)
        .unwrap()
}
