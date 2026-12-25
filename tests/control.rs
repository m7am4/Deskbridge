// The switching rules, with a pretend mouse and keyboard.
use deskbridge_core::control::*;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Fake {
    monitors: Vec<Monitor>,
    cursor: Mutex<(i32, i32)>,
    down: Mutex<HashSet<(char, u8)>>,
    trapped: Mutex<bool>,
    missed: Mutex<Vec<u8>>,
}
impl Hands for Fake {
    fn monitors(&self) -> Vec<Monitor> { self.monitors.clone() }
    fn cursor(&self) -> (i32, i32) { *self.cursor.lock().unwrap() }
    fn is_down(&self, vk: u8) -> bool { !self.missed.lock().unwrap().contains(&vk) }
    fn mouse_is_trapped(&self) -> bool { *self.trapped.lock().unwrap() }
    fn move_to(&self, x: i32, y: i32) { *self.cursor.lock().unwrap() = (x, y); }
    fn button(&self, w: u8, d: bool) { self.set('b', w, d) }
    fn wheel(&self, _: bool, _: i16) {}
    fn key(&self, _: u8, _: bool, vk: u8, d: bool) { self.set('k', vk, d) }
    fn show_mode(&self, _: Mode, at: Option<(i32, i32)>) {
        if let Some(p) = at { *self.cursor.lock().unwrap() = p; }
    }
    fn save_layout(&self, _: u32, _: Side) {}
}
impl Fake {
    fn set(&self, kind: char, n: u8, down: bool) {
        let mut d = self.down.lock().unwrap();
        if down { d.insert((kind, n)); } else { d.remove(&(kind, n)); }
    }
}

fn screen(left: i32, top: i32, w: i32, h: i32, dpi: u32) -> Monitor {
    Monitor { left, top, right: left + w, bottom: top + h, dpi }
}

struct Pair { a: Arc<Desk<Fake>>, b: Arc<Desk<Fake>>, cut: Arc<Mutex<bool>> }

// Two computers joined by threads instead of a network. B is on the right of A.
fn pair(a: Vec<Monitor>, b: Vec<Monitor>) -> Pair {
    let make = |m, side| Arc::new(Desk::new(Fake { monitors: m, cursor: Mutex::new((500, 500)), ..Default::default() }, 1, side));
    let p = Pair { a: make(a, Side::Right), b: make(b, Side::Left), cut: Default::default() };
    for (from, to) in [(p.a.clone(), p.b.clone()), (p.b.clone(), p.a.clone())] {
        let cut = p.cut.clone();
        std::thread::spawn(move || from.send_loop(|m| if !*cut.lock().unwrap() { to.receive(m) }));
    }
    p.a.linked(true);
    p.b.linked(false);
    p
}
fn normal() -> Pair { pair(vec![screen(0, 0, 1920, 1080, 96)], vec![screen(0, 0, 1920, 1080, 96)]) }

fn wait(what: &str, f: impl Fn() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(3), "timed out: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}
fn cursor(d: &Desk<Fake>) -> (i32, i32) { d.hands.cursor() }
fn mode(d: &Desk<Fake>) -> Mode { d.view().mode }
fn down(d: &Desk<Fake>) -> usize { d.hands.down.lock().unwrap().len() }
fn nudge(d: &Desk<Fake>, dx: i32, dy: i32) -> bool {
    let c = cursor(d);
    d.own_move((c.0 + dx, c.1 + dy))
}
fn cross(p: &Pair) {
    p.a.hands.move_to(1919, 540);
    assert!(nudge(&p.a, 5, 0), "the event that crosses is not used here");
    wait("controlled", || mode(&p.b) == Mode::Controlled);
}
fn key(d: &Desk<Fake>, vk: u8, is_down: bool) -> bool { d.own_key(vk, vk as u32, false, is_down) }
fn hotkey(d: &Desk<Fake>, vk: u8) {
    key(d, 0xA2, true);
    key(d, 0xA4, true);
    assert!(key(d, vk, true));
    assert!(key(d, vk, false));
    key(d, 0xA4, false);
    key(d, 0xA2, false);
}

#[test]
fn over_the_edge_and_back() {
    let p = normal();
    p.a.hands.move_to(1900, 540);
    assert!(!nudge(&p.a, 10, 0), "not at the edge yet");
    cross(&p);
    let c = cursor(&p.b);
    assert!(c.0 <= 2 && (c.1 - 540).abs() <= 1, "arrives at the left edge at the same height: {c:?}");
    assert!(nudge(&p.a, 300, 40));
    wait("moved", || cursor(&p.b).0 >= 300);
    assert!(nudge(&p.a, -400, 0));
    wait("back home", || mode(&p.a) == Mode::Here && mode(&p.b) == Mode::Here);
    let c = cursor(&p.a);
    assert!(c.0 >= 1916 && (c.1 - 580).abs() <= 2, "{c:?}");
    assert!(!nudge(&p.a, -50, 0), "the mouse works here again");
}

#[test]
fn no_switch_while_dragging_locked_in_a_game_or_in_a_corner() {
    let p = normal();
    p.a.hands.move_to(1919, 540);
    p.a.own_button(0, true);
    assert!(!nudge(&p.a, 9, 0));
    p.a.own_button(0, false);
    *p.a.hands.trapped.lock().unwrap() = true;
    assert!(!nudge(&p.a, 9, 0));
    *p.a.hands.trapped.lock().unwrap() = false;
    p.a.hands.move_to(1919, 3);
    assert!(!nudge(&p.a, 9, 0));
    p.a.hands.move_to(1919, 540);
    hotkey(&p.a, b'L');
    assert!(!nudge(&p.a, 9, 0));
    wait("lock shared", || p.b.view().locked);
    hotkey(&p.a, b'L');
    assert!(nudge(&p.a, 9, 0));
}

#[test]
fn keys_and_clicks_follow_and_are_released_on_the_way_back() {
    let p = normal();
    cross(&p);
    assert!(key(&p.a, b'W', true) && p.a.own_button(0, true));
    wait("held there", || down(&p.b) == 2);
    assert_eq!(down(&p.a), 0);
    // Dragging there must not fall off the screen.
    nudge(&p.a, -900, 0);
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(mode(&p.b), Mode::Controlled);
    p.a.own_button(0, false);
    wait("button up", || down(&p.b) == 1);
    nudge(&p.a, -900, 0);
    wait("home", || mode(&p.a) == Mode::Here);
    assert_eq!(down(&p.b), 0, "W was released there");
    assert!(key(&p.a, b'W', true), "still held: ignored until let go");
    assert!(key(&p.a, b'W', false));
    assert!(!key(&p.a, b'W', true), "a new press works here");
}

#[test]
fn a_key_held_before_switching_is_released_where_it_was_pressed() {
    let p = normal();
    assert!(!key(&p.a, 0xA0, true));
    cross(&p);
    assert!(!key(&p.a, 0xA0, false), "the release must reach this computer");
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(down(&p.b), 0);
}

#[test]
fn emergency_key_works_from_both_keyboards() {
    for from_controller in [true, false] {
        let p = normal();
        cross(&p);
        key(&p.a, b'W', true);
        wait("held there", || down(&p.b) == 1);
        hotkey(if from_controller { &p.a } else { &p.b }, 0x1B);
        wait("all back", || mode(&p.a) == Mode::Here && mode(&p.b) == Mode::Here && down(&p.b) == 0);
    }
}

#[test]
fn switch_hotkey_goes_there_and_back() {
    let p = normal();
    hotkey(&p.a, b'S');
    wait("there", || mode(&p.b) == Mode::Controlled);
    assert_eq!(cursor(&p.b), (960, 540));
    hotkey(&p.a, b'S');
    wait("back", || mode(&p.a) == Mode::Here && mode(&p.b) == Mode::Here);
    assert_eq!(down(&p.b), 0, "Ctrl and Alt are not left pressed");
}

#[test]
fn silence_gives_control_back_and_releases_keys() {
    let p = normal();
    cross(&p);
    key(&p.a, b'W', true);
    wait("held there", || down(&p.b) == 1);
    *p.cut.lock().unwrap() = true;
    let heard = Instant::now();
    p.a.tick(heard);
    assert_eq!(mode(&p.a), Mode::Away, "a short hiccup changes nothing");
    std::thread::sleep(SILENCE_LIMIT + Duration::from_millis(50));
    p.a.tick(heard);
    p.b.tick(heard);
    assert_eq!((mode(&p.a), mode(&p.b), down(&p.b)), (Mode::Here, Mode::Here, 0));
    // Late input from before the drop must do nothing.
    p.b.receive(&Msg::Key { scan: 1, extended: false, vk: 65, down: true }.encode());
    assert_eq!(down(&p.b), 0);
}

#[test]
fn a_lost_connection_or_lock_screen_gives_control_back_at_once() {
    let p = normal();
    cross(&p);
    key(&p.a, b'W', true);
    wait("held there", || down(&p.b) == 1);
    p.a.unlinked();
    p.b.unlinked();
    assert_eq!((mode(&p.a), mode(&p.b), down(&p.b)), (Mode::Here, Mode::Here, 0));
    let p = normal();
    cross(&p);
    p.a.interrupted();
    wait("other side free", || mode(&p.a) == Mode::Here && mode(&p.b) == Mode::Here);
}

#[test]
fn several_monitors_and_scaling() {
    // A: two monitors side by side, the right one lower. B: a 200% laptop screen.
    let p = pair(vec![screen(0, 0, 1920, 1080, 96), screen(1920, 200, 1280, 1024, 96)], vec![screen(0, 0, 2880, 1800, 192)]);
    p.a.hands.move_to(1919, 540);
    assert!(!nudge(&p.a, 5, 0), "that is just the second monitor");
    p.a.hands.move_to(3199, 700);
    assert!(nudge(&p.a, 5, 0));
    wait("controlled", || mode(&p.b) == Mode::Controlled);
    let x = cursor(&p.b).0;
    nudge(&p.a, 100, 0);
    wait("twice as many pixels at 200%", || cursor(&p.b).0 == x + 200);
}

#[test]
fn both_computers_agree_on_the_layout() {
    let p = normal();
    p.b.set_side(Side::Above);
    wait("A follows", || p.a.view().side == Side::Below);
    p.a.set_side(Side::Left);
    wait("B follows", || p.b.view().side == Side::Right);
    // A disagreement at the start is settled the same way on both.
    let make = || Desk::new(Fake { monitors: vec![screen(0, 0, 800, 600, 96)], ..Default::default() }, 0, Side::Right);
    let (a, b) = (make(), make());
    a.linked(true);
    b.linked(false);
    a.receive(&Msg::Layout { rev: 0, side: Side::Right }.encode());
    b.receive(&Msg::Layout { rev: 0, side: Side::Right }.encode());
    assert_eq!((a.view().side, b.view().side), (Side::Right, Side::Left));
}

#[test]
fn messages_survive_the_trip_and_junk_is_refused() {
    for m in [
        Msg::Enter { turn: 9, along: 65535, dpi: 144 }, Msg::Move { dx: -5, dy: 32000 }, Msg::Button { which: 4, down: true },
        Msg::Wheel { sideways: true, amount: -120 }, Msg::Key { scan: 0x1C, extended: true, vk: 13, down: false }, Msg::Leave,
        Msg::Exit { turn: 1, along: 3 }, Msg::Layout { rev: 7, side: Side::Below }, Msg::Lock(true), Msg::Paused(true), Msg::Screen { index: 1, monitor: screen(-1920, 0, 1920, 1080, 144) }, Msg::Beat, Msg::BeatBack,
    ] {
        assert_eq!(Msg::decode(&m.encode()), Some(m));
    }
    for junk in [&[][..], &[16], &[17, 1], &[18, 9, 1], &[23, 0, 0, 0, 0, 9], &[99]] {
        assert_eq!(Msg::decode(junk), None);
    }
}

#[test]
fn a_one_sided_stall_never_leaves_the_mouse_trapped() {
    let p = normal();
    cross(&p);
    std::thread::sleep(SILENCE_LIMIT + Duration::from_millis(50));
    p.b.tick(Instant::now() - SILENCE_LIMIT * 2);
    wait("both free", || mode(&p.a) == Mode::Here && mode(&p.b) == Mode::Here);
    // Even if that message is lost, the next heartbeat sorts it out.
    let p = normal();
    cross(&p);
    *p.cut.lock().unwrap() = true;
    p.b.emergency();
    std::thread::sleep(Duration::from_millis(30));
    *p.cut.lock().unwrap() = false;
    assert_eq!(mode(&p.a), Mode::Away);
    p.a.tick(Instant::now());
    wait("sent home", || mode(&p.a) == Mode::Here);
}

#[test]
fn the_other_computers_own_mouse_cannot_freeze_the_pointer() {
    let p = normal();
    cross(&p);
    p.b.own_move((1923, 500));
    nudge(&p.a, -100, 0);
    wait("still moves", || (1815..1825).contains(&cursor(&p.b).0));
}

#[test]
fn late_events_after_parking_do_not_make_the_mouse_leap() {
    let p = normal();
    cross(&p);
    let x = cursor(&p.b).0;
    p.a.mouse_jumped((1919, 540), (960, 540));
    p.a.hands.move_to(960, 540);
    assert!(p.a.own_move((1919, 541)));
    assert!(p.a.own_move((965, 540)));
    wait("only the real step counts", || cursor(&p.b).0 == x + 5);
}

#[test]
fn a_key_that_changes_its_name_is_still_released() {
    let p = normal();
    cross(&p);
    p.a.own_key(0x61, 0x4F, false, true);
    wait("held", || down(&p.b) == 1);
    assert!(p.a.own_key(0x23, 0x4F, false, false));
    wait("released", || down(&p.b) == 0);
}

#[test]
fn missed_releases_do_not_fake_or_block_a_hotkey() {
    let p = normal();
    key(&p.a, 0xA2, true);
    key(&p.a, 0xA4, true);
    *p.a.hands.missed.lock().unwrap() = vec![0xA2, 0xA4];
    assert!(!key(&p.a, b'S', true), "a plain S is just an S");
    p.a.hands.missed.lock().unwrap().clear();
    let p = normal();
    key(&p.a, 0x1B, true);
    cross(&p);
    hotkey(&p.a, 0x1B);
    wait("emergency still works", || mode(&p.a) == Mode::Here);
}

#[test]
fn pause_gives_control_back_and_stops_switching_on_both() {
    let p = normal();
    cross(&p);
    p.b.set_paused(true);
    wait("home", || mode(&p.a) == Mode::Here && mode(&p.b) == Mode::Here && p.a.view().peer_paused);
    p.a.hands.move_to(1919, 540);
    assert!(!nudge(&p.a, 5, 0));
    p.b.set_paused(false);
    wait("resumed", || !p.a.view().peer_paused);
    cross(&p);
    assert_eq!(p.b.peer_monitors(), p.a.hands.monitors);
}

#[test]
fn alt_tab_ends_on_the_computer_where_it_began() {
    let p = normal();
    p.a.hands.move_to(1919, 540);
    // Alt held here: pushing at the edge must not split Alt and Tab over two computers.
    assert!(!key(&p.a, 0xA4, true));
    assert!(!nudge(&p.a, 9, 0));
    assert!(!key(&p.a, 0x09, true));
    key(&p.a, 0x09, false);
    key(&p.a, 0xA4, false);
    cross(&p);
    // Held there: pushing back must not either.
    assert!(key(&p.a, 0xA4, true));
    wait("alt there", || down(&p.b) == 1);
    nudge(&p.a, -400, 0);
    assert!(key(&p.a, 0x09, true));
    wait("both there", || down(&p.b) == 2);
    assert_eq!(mode(&p.b), Mode::Controlled);
    key(&p.a, 0x09, false);
    key(&p.a, 0xA4, false);
    wait("released", || down(&p.b) == 0);
    nudge(&p.a, -400, 0);
    wait("home", || mode(&p.a) == Mode::Here);
    // A release that Windows hid from us does not block the edge for ever.
    key(&p.a, 0xA4, true);
    p.a.hands.missed.lock().unwrap().push(0xA4);
    cross(&p);
}
