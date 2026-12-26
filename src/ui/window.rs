// The main window: pairing first, then the bridge with its switches.
use super::controls::{self, Kind};
use super::map::{self, Scene};
use super::paint::{self, Font, Rect, px, text_width, theme};
use super::{MAIN, MAIN_CLASS, OWNER, REPORT, WM_FIREWALL, WM_SHOW_ME, Ui, add, alert, hwnd, item, module, report, set_text, text_of, tray, ui};
use crate::{startup, update};
use deskbridge_core::control::{Mode, Monitor, Side, View};
use deskbridge_core::diagnose::Fix;
use deskbridge_core::engine::{Phase, Snapshot};
use deskbridge_core::net;
use std::cell::{Cell, RefCell};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::atomic::Ordering::SeqCst;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, w};

// Control numbers. A test program finds the controls by these.
const STATUS: usize = 100;
const ABOUT_ME: usize = 101;
const HEAD_1: usize = 102;
const SHOW_CODE: usize = 103;
const CODE: usize = 104;
const CODE_HINT: usize = 105;
const HEAD_2: usize = 106;
const LIST: usize = 107;
const IP_HINT: usize = 108;
const IP: usize = 109;
const CODE_IN_HINT: usize = 110;
const CODE_IN: usize = 111;
const CONNECT: usize = 112;
const MESSAGE: usize = 113;
const FIX: usize = 114;
const FORGET: usize = 115;
// 117 to 120 are commands only: put the other computer left, right, above or below.
const LEFT: usize = 117;
const BELOW: usize = 120;
const DETAIL: usize = 121;
const LOCK: usize = 122;
const KEYS: usize = 123;
const MAP: usize = 126;
const CLIPBOARD: usize = 127;
const STARTUP: usize = 128;
const PAUSE: usize = 129;
const SEND: usize = 130;
const OPEN_FOLDER: usize = 131;
const SHORTCUTS: usize = 132;
const TRANSFER: usize = 133;
const HEAR: usize = 134;
const MIC: usize = 135;
const UPDATE: usize = 136;

const PAIRING: [usize; 11] = [HEAD_1, SHOW_CODE, CODE_HINT, HEAD_2, LIST, IP_HINT, IP, CODE_IN_HINT, CODE_IN, CONNECT, MESSAGE];
const PAIRED: [usize; 4] = [MAP, TRANSFER, SHORTCUTS, FORGET];
const SWITCHES: [usize; 7] = [CLIPBOARD, HEAR, MIC, LOCK, STARTUP, PAUSE, SEND];

const WIDTH: f32 = 460.0;
const PAIRING_HEIGHT: f32 = 556.0;
const HEIGHT: f32 = 628.0; // With all the switches.
const LIST_BOX: Rect = Rect { x: 28.0, y: 266.0, w: 404.0, h: 66.0 };
const IP_BOX: Rect = Rect { x: 232.0, y: 342.0, w: 200.0, h: 36.0 };
const CODE_BOX: Rect = Rect { x: 170.0, y: 388.0, w: 126.0, h: 36.0 };

#[derive(Clone, Copy, PartialEq)]
struct Screen {
    paired: bool,
    code: bool,
    keys: bool,
}

thread_local! {
    static SHOWN: Cell<Option<Screen>> = const { Cell::new(None) };
    static KEYS_OPEN: Cell<bool> = const { Cell::new(false) };
    static LIST_LINES: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
    static LIST_PLACES: RefCell<Vec<SocketAddrV4>> = const { RefCell::new(Vec::new()) };
    static LAST_FOCUS: Cell<isize> = const { Cell::new(0) };
}

// ---- Open and close ----

pub fn is_open() -> bool {
    !hwnd(&MAIN).is_invalid()
}

const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0 | WS_CLIPCHILDREN.0);

// The size of a whole window whose inside is w x h.
pub fn outer(w: f32, h: f32, style: WINDOW_STYLE) -> (i32, i32) {
    let mut r = RECT { left: 0, top: 0, right: px(w), bottom: px(h) };
    unsafe { let _ = AdjustWindowRectExForDpi(&mut r, style, false, WS_EX_CONTROLPARENT, (paint::scale() * 96.0) as u32); }
    (r.right - r.left, r.bottom - r.top)
}

fn height(paired: bool) -> f32 {
    if paired { HEIGHT } else { PAIRING_HEIGHT }
}

// Follows the text size of that screen, but never makes the window taller than the screen.
fn scale_for(monitor: HMONITOR) -> (f32, RECT) {
    unsafe {
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let (mut dpi, mut same) = (96, 96);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut same);
        let dpi = super::test_choice("DESKBRIDGE_DPI").and_then(|d| d.parse().ok()).unwrap_or(dpi).clamp(72, 768);
        let room = (info.rcWork.bottom - info.rcWork.top) as f32 / (HEIGHT + 42.0);
        ((dpi as f32 / 96.0).min(room.max(0.6)), info.rcWork)
    }
}

pub fn open() {
    unsafe {
        let h = hwnd(&MAIN);
        if !h.is_invalid() {
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            // A question may be open on top of it.
            let _ = SetForegroundWindow(GetLastActivePopup(h));
            return;
        }
        let Some(ui) = ui() else { return };
        paint::start();
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        let (scale, work) = scale_for(MonitorFromPoint(at, MONITOR_DEFAULTTOPRIMARY));
        paint::make_fonts(scale);
        let (width, height) = outer(WIDTH, height(ui.engine.peer().is_some()), STYLE);
        let x = work.left + (work.right - work.left - width) / 2;
        let y = work.top + (work.bottom - work.top - height).max(0) / 2;
        let Ok(h) = CreateWindowExW(WS_EX_CONTROLPARENT, MAIN_CLASS, &HSTRING::from(ui.title.as_str()), STYLE,
            x, y, width, height, None, None, Some(module()), None) else { return paint::stop() };
        MAIN.store(h.0 as isize, SeqCst);
        refresh(h);
        if super::test_choice("DESKBRIDGE_THEME").is_some() {
            // For pictures: behind everything, without taking the keyboard.
            let _ = SetWindowPos(h, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        } else {
            let _ = ShowWindow(h, SW_SHOW);
            let _ = SetForegroundWindow(h);
        }
        if !ui.ready && (ui.installed || !ui.engine.firewall_asked()) {
            let _ = PostMessageW(Some(h), WM_FIREWALL, WPARAM(0), LPARAM(0));
        }
    }
}

fn ask_firewall(h: HWND, ui: &Ui) {
    ui.engine.set_firewall_asked();
    let yes = alert(Some(h),
        "Let your other computer reach Deskbridge?\n\nThis adds a Windows Firewall permission for Deskbridge only, on private networks only. The firewall stays on.\n\nWindows will ask you to confirm.",
        MB_YESNO | MB_ICONQUESTION);
    if yes == IDYES {
        report::repair(h, Fix::AllowFirewall);
    }
}

// ---- Building and placing controls ----

fn build(h: HWND) {
    controls::label(h, STATUS, Kind::Title, "");
    controls::label(h, DETAIL, Kind::Quiet, "");
    controls::label(h, HEAD_1, Kind::Heading, "Show a code here");
    controls::button(h, SHOW_CODE, Kind::Primary, "Show a code");
    controls::label(h, CODE, Kind::Code, "");
    controls::label(h, CODE_HINT, Kind::QuietMiddle, "");
    controls::label(h, HEAD_2, Kind::Heading, "Or type the code from the other computer");
    let edit = WS_TABSTOP.0 | ES_AUTOHSCROLL as u32;
    add(h, w!("LISTBOX"), "", LIST,
        WS_TABSTOP.0 | WS_VSCROLL.0 | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT | LBS_OWNERDRAWFIXED | LBS_HASSTRINGS) as u32);
    controls::label(h, IP_HINT, Kind::QuietMiddle, "Not in the list? Type its IP:");
    add(h, w!("EDIT"), "", IP, edit);
    controls::label(h, CODE_IN_HINT, Kind::QuietMiddle, "The 6-digit code:");
    add(h, w!("EDIT"), "", CODE_IN, edit);
    controls::button(h, CONNECT, Kind::Outline, "Connect");
    controls::label(h, MESSAGE, Kind::Body, "");
    map::add(h, MAP);
    controls::label(h, TRANSFER, Kind::Quiet, "");
    controls::button(h, CLIPBOARD, Kind::Switch, "Shared clipboard");
    controls::button(h, HEAR, Kind::Switch, "Hear the other computer here");
    controls::button(h, MIC, Kind::Switch, "Use this microphone there");
    controls::button(h, LOCK, Kind::Switch, "Keep mouse on one screen");
    controls::button(h, STARTUP, Kind::Switch, "Start with Windows");
    controls::label(h, KEYS, Kind::Keys,
        "Ctrl + left Alt + S\tSwitch computers\nCtrl + left Alt + L\tKeep mouse on one screen\nCtrl + left Alt + Esc\tEmergency: always gives control back");
    controls::button(h, PAUSE, Kind::Primary, "Pause");
    controls::button(h, SEND, Kind::Outline, "Send files...");
    controls::button(h, OPEN_FOLDER, Kind::Outline, "Open folder");
    controls::button(h, FIX, Kind::Link, "Fix connection");
    controls::button(h, UPDATE, Kind::Link, "Update");
    controls::button(h, SHORTCUTS, Kind::Link, "Shortcuts");
    controls::button(h, FORGET, Kind::Link, "Forget");
    controls::label(h, ABOUT_ME, Kind::QuietRight, "");
    unsafe {
        SendMessageW(item(h, IP), EM_LIMITTEXT, Some(WPARAM(21)), None);
        SendMessageW(item(h, CODE_IN), EM_LIMITTEXT, Some(WPARAM(9)), None);
        paint::dark_scrollbars(item(h, LIST));
        SendMessageW(h, WM_CHANGEUISTATE, Some(WPARAM(UIS_INITIALIZE as usize)), None);
        DragAcceptFiles(h, true);
    }
    for id in [STATUS, DETAIL, FIX, UPDATE, ABOUT_ME] {
        show(h, id, true);
    }
}

pub fn place(h: HWND, id: usize, font: Font, r: Rect) {
    let (c, r) = (item(h, id), r.pixels());
    unsafe {
        SendMessageW(c, WM_SETFONT, Some(WPARAM(paint::font(font).0 as usize)), Some(LPARAM(0)));
        let _ = MoveWindow(c, r.left, r.top, r.right - r.left, r.bottom - r.top, true);
        let _ = InvalidateRect(Some(c), None, true);
    }
}

fn arrange(h: HWND, s: Screen) {
    let put = |id, font, x, y, w, high| place(h, id, font, Rect::new(x, y, w, high));
    // A typing field sits inside its painted box.
    let inside = |id, b: Rect| place(h, id, Font::Field, Rect::new(b.x + 10.0, b.y + 8.0, b.w - 20.0, b.h - 14.0));
    if s.paired {
        put(MAP, Font::Body, 0.0, 0.0, map::WIDTH, map::HEIGHT);
        put(STATUS, Font::Title, 28.0, 232.0, 404.0, 36.0);
        put(DETAIL, Font::Small, 28.0, 270.0, 404.0, 20.0);
        put(TRANSFER, Font::Small, 28.0, 290.0, 404.0, 20.0);
        for (i, id) in [CLIPBOARD, HEAR, MIC, LOCK, STARTUP].into_iter().enumerate() {
            put(id, Font::Body, 20.0, 322.0 + 36.0 * i as f32, 420.0, 36.0);
        }
        put(KEYS, Font::Small, 28.0, 330.0, 404.0, 102.0);
        put(PAUSE, Font::Button, 24.0, 516.0, 116.0, 50.0);
        put(SEND, Font::Button, 142.0, 516.0, 132.0, 50.0);
        put(OPEN_FOLDER, Font::Button, 276.0, 516.0, 128.0, 50.0);
    } else {
        put(STATUS, Font::Title, 28.0, 18.0, 404.0, 36.0);
        put(DETAIL, Font::Small, 28.0, 56.0, 404.0, 40.0);
        put(HEAD_1, Font::Button, 28.0, 108.0, 404.0, 22.0);
        if s.code {
            put(CODE, Font::Code, 26.0, 132.0, 250.0, 56.0);
            put(SHOW_CODE, Font::Button, 312.0, 135.0, 124.0, 50.0);
            put(CODE_HINT, Font::Small, 28.0, 190.0, 404.0, 20.0);
        } else {
            put(SHOW_CODE, Font::Button, 24.0, 138.0, 148.0, 50.0);
            put(CODE_HINT, Font::Small, 190.0, 138.0, 242.0, 50.0);
        }
        put(HEAD_2, Font::Button, 28.0, 236.0, 404.0, 22.0);
        let b = LIST_BOX;
        put(LIST, Font::Body, b.x + 4.0, b.y + 4.0, b.w - 8.0, b.h - 8.0);
        unsafe { SendMessageW(item(h, LIST), LB_SETITEMHEIGHT, None, Some(LPARAM(px(29.0) as isize))); }
        put(IP_HINT, Font::Small, 28.0, IP_BOX.y, 200.0, IP_BOX.h);
        inside(IP, IP_BOX);
        put(CODE_IN_HINT, Font::Small, 28.0, CODE_BOX.y, 138.0, CODE_BOX.h);
        inside(CODE_IN, CODE_BOX);
        put(CONNECT, Font::Button, 308.0, 381.0, 128.0, 50.0);
        put(MESSAGE, Font::Small, 28.0, 440.0, 404.0, 56.0);
    }
    let (mut x, y) = (22.0, height(s.paired) - 49.0);
    let links: &[usize] = if s.paired { &[UPDATE, FIX, SHORTCUTS, FORGET] } else { &[UPDATE, FIX] };
    for &id in links {
        let w = text_width(Font::Link, &text_of(item(h, id))) + 12.0;
        put(id, Font::Link, x, y, w, 28.0);
        x += w + 8.0;
    }
    put(ABOUT_ME, Font::Small, x + 4.0, y, 432.0 - x - 4.0, 28.0);
}

fn show(h: HWND, id: usize, on: bool) {
    let c = item(h, id);
    unsafe {
        if (GetWindowLongPtrW(c, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0) != on {
            let _ = ShowWindow(c, if on { SW_SHOWNA } else { SW_HIDE });
        }
    }
}
fn enable(h: HWND, id: usize, on: bool) {
    let c = item(h, id);
    unsafe {
        if IsWindowEnabled(c).as_bool() != on {
            let _ = EnableWindow(c, on);
        }
    }
}

// Whether Windows wants focus rings hidden, because only the mouse was used so far.
pub fn cues_hidden(h: HWND) -> bool {
    unsafe { SendMessageW(h, WM_QUERYUISTATE, None, None).0 as u32 & UISF_HIDEFOCUS != 0 }
}

pub fn recolour() {
    let h = hwnd(&MAIN);
    if !h.is_invalid() {
        paint::paint_title_bar(h);
        paint::dark_scrollbars(item(h, LIST));
        unsafe { let _ = RedrawWindow(Some(h), None, None, RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN); }
    }
}

// ---- Showing the current state ----

pub fn refresh(h: HWND) {
    let Some(ui) = ui() else { return };
    let snap = ui.engine.snapshot();
    let paired = snap.phase != Phase::NotPaired;
    if !paired {
        KEYS_OPEN.set(false);
    }
    let now = Screen { paired, code: snap.code.is_some(), keys: KEYS_OPEN.get() };
    let new_screen = SHOWN.replace(Some(now)) != Some(now);

    let ips: Vec<String> = net::real_adapters().iter().map(|a| a.ip.to_string()).collect();
    let about = match (ui.test, ips.first()) {
        (true, _) if paired => "IP 127.0.0.1".into(),
        (true, _) => format!("IP 127.0.0.1:{} ({})", snap.port.unwrap_or(0), snap.my_name),
        (_, None) => "Not on a network".into(),
        (_, Some(first)) if paired => format!("IP {first}"),
        _ => format!("IP {} ({})", ips.join(" or "), snap.my_name),
    };
    set_text(item(h, ABOUT_ME), &about);
    set_text(item(h, SHORTCUTS), if now.keys { "Close shortcuts" } else { "Shortcuts" });
    if paired {
        show_paired(h, ui, &snap, ui.input.view());
    } else {
        show_pairing(h, &snap);
    }
    if new_screen {
        for id in PAIRING {
            show(h, id, !paired);
        }
        show(h, CODE, !paired && now.code);
        for id in PAIRED {
            show(h, id, paired);
        }
        for id in SWITCHES {
            show(h, id, paired && !now.keys);
        }
        show(h, KEYS, now.keys);
        fit(h, paired);
        arrange(h, now);
        unsafe { let _ = InvalidateRect(Some(h), None, true); }
    }
    show(h, OPEN_FOLDER, paired && !now.keys && ui.share.arrived().is_some());
    enable(h, UPDATE, !update::busy());
    keep_focus(h);
}

// The switches need more room than pairing does. The window grows in place, but stays on the screen.
fn fit(h: HWND, paired: bool) {
    unsafe {
        let (width, height) = outer(WIDTH, height(paired), STYLE);
        let mut r = RECT::default();
        let _ = GetWindowRect(h, &mut r);
        if r.bottom - r.top != height {
            let (_, work) = scale_for(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST));
            let y = r.top.min(work.bottom - height).max(work.top);
            let _ = SetWindowPos(h, None, r.left, y, width, height, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

// If the focused control was just hidden or switched off, move on to the next one.
fn keep_focus(h: HWND) {
    unsafe {
        let f = GetFocus();
        if !f.is_invalid() && f != h && IsChild(h, f).as_bool() && !(IsWindowVisible(f).as_bool() && IsWindowEnabled(f).as_bool()) {
            let _ = SetFocus(GetNextDlgTabItem(h, None, false).ok());
        }
    }
}

fn show_pairing(h: HWND, snap: &Snapshot) {
    set_text(item(h, STATUS), "Not paired yet");
    set_text(item(h, DETAIL), "Open Deskbridge on both computers. Show a code on one of them and type it on the other.");
    let message = if snap.message.is_empty() && !snap.listening {
        "Other computers cannot reach this one yet. Press Fix connection, then Allow in firewall."
    } else {
        &snap.message
    };
    set_text(item(h, MESSAGE), message);
    let button = item(h, SHOW_CODE);
    match &snap.code {
        Some((digits, left)) => {
            set_text(item(h, CODE), &format!("{} {}", &digits[..3], &digits[3..]));
            set_text(item(h, CODE_HINT), &format!("Type this on the other computer. Time left: {}:{:02}", left / 60, left % 60));
            set_text(button, "New code");
            controls::set_kind(button, Kind::Outline);
        }
        None => {
            set_text(item(h, CODE), "");
            set_text(item(h, CODE_HINT), "You get 6 digits to type on the other computer.");
            set_text(button, "Show a code");
            controls::set_kind(button, Kind::Primary);
        }
    }
    enable(h, CONNECT, !snap.busy);
    fill_list(h, snap);
}

fn show_paired(h: HWND, ui: &Ui, snap: &Snapshot, view: View) {
    let (name, connected) = match &snap.phase {
        Phase::NotPaired => return,
        Phase::Searching { name } => (name, false),
        Phase::Connected { name, .. } => (name, true),
    };
    let edge = match view.side {
        Side::Left => "left",
        Side::Right => "right",
        Side::Above => "top",
        Side::Below => "bottom",
    };
    let status = match (view.paused, connected) {
        (true, _) => "Paused".to_string(),
        (_, true) => format!("Connected to {name}"),
        _ => format!("Looking for {name}..."),
    };
    let detail = match view.mode {
        _ if view.paused => "Nothing is shared until you press Resume.".to_string(),
        _ if !connected => "It connects by itself when Deskbridge is open there.".into(),
        _ if !snap.peer_can_control => format!("Update Deskbridge on {name} to share the mouse."),
        _ if view.peer_paused => format!("{name} is paused. Press Resume there."),
        Mode::Away => format!("Your mouse and keyboard are on {name} now."),
        Mode::Controlled => format!("{name} is controlling this computer."),
        _ if !snap.peer_can_share => format!("Update Deskbridge on {name} to share the clipboard."),
        Mode::Here if view.locked => "The mouse stays on this PC. Ctrl + left Alt + S still switches.".into(),
        Mode::Here => format!("Push the mouse past the {edge} edge to use {name}."),
    };
    // An open microphone is always shown. Then a file transfer, a message, other sound, and a small hint.
    let sound = ui.sound.status();
    let live = sound.clone().filter(|_| ui.sound.flowing()[1]);
    let second = live.or_else(|| ui.share.status()).or((!snap.message.is_empty()).then(|| snap.message.clone())).or(sound).unwrap_or_else(|| {
        if connected { "Drag the screens to match your desk." } else { "Taking long? Press Fix connection." }.into()
    });
    set_text(item(h, STATUS), &status);
    set_text(item(h, DETAIL), &detail);
    set_text(item(h, TRANSFER), &second);
    set_text(item(h, MESSAGE), &snap.message);
    controls::set_switch(item(h, CLIPBOARD), "Shared clipboard", ui.share.enabled());
    controls::set_switch(item(h, HEAR), &format!("Hear {name} on this computer"), ui.sound.hearing());
    controls::set_switch(item(h, MIC), &format!("Use this microphone on {name}"), ui.sound.lending());
    controls::set_switch(item(h, LOCK), "Keep mouse on one screen", view.locked);
    controls::set_switch(item(h, STARTUP), "Start with Windows", startup::enabled());
    set_text(item(h, PAUSE), if view.paused { "Resume" } else { "Pause" });
    enable(h, LOCK, connected && snap.peer_can_control);
    enable(h, MIC, ui.sound.lending() || connected && snap.peer_can_sound && !view.paused);
    enable(h, SEND, can_send(snap, view));

    let mut mine = ui.input.my_monitors();
    if super::test_choice("DESKBRIDGE_SCREENS").is_some() && !mine.is_empty() {
        let m = mine[0];
        mine.insert(0, Monitor { left: m.left - 1366, right: m.left, top: m.bottom - 900, bottom: m.bottom - 132, dpi: m.dpi });
    }
    let mut at = POINT::default();
    unsafe { let _ = GetCursorPos(&mut at); }
    let mouse_on = mine.iter().position(|m| at.x >= m.left && at.x < m.right && at.y >= m.top && at.y < m.bottom).unwrap_or(0);
    map::update(item(h, MAP), Scene {
        mouse_on,
        mine,
        theirs: ui.input.peer_monitors(),
        name: name.clone(),
        side: Some(view.side),
        mouse_there: view.mode == Mode::Away,
        connected,
        paused: view.paused || view.peer_paused,
    });
}

fn can_send(snap: &Snapshot, view: View) -> bool {
    matches!(snap.phase, Phase::Connected { .. }) && snap.peer_can_share && !view.paused
}

fn fill_list(h: HWND, snap: &Snapshot) {
    let list = item(h, LIST);
    let new: Vec<SocketAddrV4> = snap.nearby.iter().map(|n| n.addr).collect();
    let lines: Vec<String> = snap.nearby.iter().map(|n| {
        format!("{}   ({}){}", n.name, n.addr.ip(), if n.showing_code { "   showing a code" } else { "" })
    }).collect();
    if LIST_LINES.with_borrow(|old| old.as_ref() == Some(&lines)) {
        return;
    }
    unsafe {
        let chosen = SendMessageW(list, LB_GETCURSEL, None, None).0;
        let chosen = usize::try_from(chosen).ok().and_then(|i| LIST_PLACES.with_borrow(|p| p.get(i).copied()));
        SendMessageW(list, LB_RESETCONTENT, None, None);
        let shown = if lines.is_empty() { vec!["Looking for computers with Deskbridge open...".to_string()] } else { lines.clone() };
        for line in &shown {
            let text = HSTRING::from(line.as_str());
            SendMessageW(list, LB_ADDSTRING, None, Some(LPARAM(text.as_ptr() as isize)));
        }
        let pick = chosen.and_then(|c| new.iter().position(|a| *a == c)).or((new.len() == 1).then_some(0));
        if let Some(i) = pick {
            SendMessageW(list, LB_SETCURSEL, Some(WPARAM(i)), None);
        }
    }
    LIST_PLACES.set(new);
    LIST_LINES.set(Some(lines));
}

// ---- Pairing ----

pub fn typed_place(h: HWND) -> Result<Option<(Ipv4Addr, Option<u16>)>, ()> {
    let text = text_of(item(h, IP));
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    if let Ok(ip) = text.parse() {
        return Ok(Some((ip, None)));
    }
    text.parse::<SocketAddrV4>().map(|a| Some((*a.ip(), Some(a.port())))).map_err(|_| ())
}

fn connect(h: HWND, ui: &Ui) {
    let place = match typed_place(h) {
        Err(()) => {
            alert(Some(h), "That is not an IP address. It looks like 192.168.1.20 and is shown at the bottom of Deskbridge on the other computer.", MB_ICONINFORMATION);
            return;
        }
        Ok(Some(p)) => Some(p),
        Ok(None) => {
            let i = unsafe { SendMessageW(item(h, LIST), LB_GETCURSEL, None, None).0 };
            usize::try_from(i).ok().and_then(|i| LIST_PLACES.with_borrow(|l| l.get(i).map(|a| (*a.ip(), Some(a.port())))))
        }
    };
    match place {
        Some((ip, port)) => ui.engine.pair(ip, port, text_of(item(h, CODE_IN)).trim()),
        None => {
            alert(Some(h), "Choose the other computer in the list first, or type its IP address.", MB_ICONINFORMATION);
        }
    }
}

// ---- Files ----

fn send(h: HWND, ui: &Ui, files: Vec<PathBuf>) {
    if files.is_empty() {
        return;
    }
    if !can_send(&ui.engine.snapshot(), ui.input.view()) {
        alert(Some(h), "Files can be sent when the two computers are connected and not paused.", MB_ICONINFORMATION);
        return;
    }
    ui.share.send_files(files);
    refresh(h);
}

fn pick_files(h: HWND) -> windows::core::Result<Vec<PathBuf>> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let result = (|| {
            let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetOptions(dialog.GetOptions()? | FOS_ALLOWMULTISELECT | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST)?;
            dialog.SetTitle(w!("Send files"))?;
            dialog.SetOkButtonLabel(w!("Send"))?;
            dialog.Show(Some(h))?;
            let chosen = dialog.GetResults()?;
            let mut files = Vec::new();
            for i in 0..chosen.GetCount()? {
                let name = chosen.GetItemAt(i)?.GetDisplayName(SIGDN_FILESYSPATH)?;
                files.push(PathBuf::from(std::ffi::OsString::from_wide(name.as_wide())));
                CoTaskMemFree(Some(name.0 as *const _));
            }
            Ok(files)
        })();
        CoUninitialize();
        result
    }
}

fn dropped(drop: HDROP) -> Vec<PathBuf> {
    unsafe {
        let count = DragQueryFileW(drop, u32::MAX, None);
        let files = (0..count).map(|i| {
            let mut name = vec![0u16; DragQueryFileW(drop, i, None) as usize + 1];
            let n = DragQueryFileW(drop, i, Some(&mut name)) as usize;
            PathBuf::from(std::ffi::OsString::from_wide(&name[..n]))
        }).collect();
        DragFinish(drop);
        files
    }
}

// ---- Messages ----

fn pressed(h: HWND, ui: &Ui, id: usize) {
    match id {
        SHOW_CODE => ui.engine.show_code(),
        CONNECT => connect(h, ui),
        FIX => report::open(),
        CLIPBOARD => ui.share.set_enabled(!ui.share.enabled()),
        HEAR => ui.sound.set_hearing(!ui.sound.hearing()),
        MIC => ui.sound.set_lending(!ui.sound.lending()),
        UPDATE => update::check(),
        LOCK => ui.input.toggle_lock(),
        STARTUP => {
            if let Err(why) = startup::set(!startup::enabled()) {
                alert(Some(h), &why, MB_ICONINFORMATION);
            }
        }
        PAUSE => super::set_paused(!ui.input.view().paused),
        SEND => {
            let files = pick_files(h).unwrap_or_default();
            send(h, ui, files);
        }
        OPEN_FOLDER => ui.share.open_arrived(),
        SHORTCUTS => KEYS_OPEN.set(!KEYS_OPEN.get()),
        LEFT..=BELOW => {
            if let Some(side) = Side::from_code((id - LEFT) as u8) {
                ui.input.set_side(side);
            }
        }
        FORGET => {
            if alert(Some(h), "Forget the other computer? You will need a new code to connect again.", MB_YESNO | MB_ICONQUESTION) == IDYES {
                ui.engine.forget();
            }
        }
        _ => return,
    }
    // Quit from the tray may have closed the window while a question was open.
    if hwnd(&MAIN) == h {
        refresh(h);
    }
}

fn command(h: HWND, ui: &Ui, wp: WPARAM) {
    let (id, what) = (wp.0 & 0xffff, (wp.0 >> 16) as u32);
    unsafe {
        match (id, what) {
            (IP | CODE_IN | LIST, _) => {
                let focus = if id == LIST { matches!(what, LBN_SETFOCUS | LBN_KILLFOCUS) } else { matches!(what, EN_SETFOCUS | EN_KILLFOCUS) };
                if focus {
                    let _ = InvalidateRect(Some(h), None, false);
                }
                if id == CODE_IN && what == EN_CHANGE {
                    let full = text_of(item(h, CODE_IN)).chars().filter(char::is_ascii_digit).count() == 6;
                    controls::set_kind(item(h, CONNECT), if full { Kind::Primary } else { Kind::Outline });
                }
            }
            // Enter: presses the focused button, or connects from a typing field.
            (1, BN_CLICKED) => {
                let id = GetDlgCtrlID(GetFocus()) as usize;
                if matches!(id, IP | CODE_IN | LIST) {
                    if IsWindowEnabled(item(h, CONNECT)).as_bool() {
                        pressed(h, ui, CONNECT);
                    }
                } else if id > 2 {
                    pressed(h, ui, id);
                }
            }
            // Esc
            (2, BN_CLICKED) => {
                if map::dragging() {
                    map::cancel_drag(item(h, MAP));
                } else if KEYS_OPEN.replace(false) {
                    refresh(h);
                }
            }
            // A fast second press on a painted button comes as a double click.
            (_, BN_CLICKED | BN_DOUBLECLICKED) => pressed(h, ui, id),
            _ => {}
        }
    }
}

pub unsafe extern "system" fn main_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_CREATE => {
                build(h);
                paint::paint_title_bar(h);
                SetTimer(Some(h), 1, 1000, None);
            }
            WM_TIMER => {
                if IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() {
                    refresh(h);
                }
            }
            WM_SHOW_ME => open(),
            WM_FIREWALL => {
                if let Some(ui) = ui() {
                    ask_firewall(h, ui);
                }
            }
            WM_ERASEBKGND => {
                let mut r = RECT::default();
                let _ = GetClientRect(h, &mut r);
                paint::fill(HDC(wp.0 as *mut _), &r, theme().back);
                return LRESULT(1);
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(h, &mut ps);
                if SHOWN.get().is_some_and(|s| !s.paired) {
                    let focus = GetFocus();
                    for (id, place) in [(LIST, LIST_BOX), (IP, IP_BOX), (CODE_IN, CODE_BOX)] {
                        controls::draw_field(dc, place, focus == item(h, id));
                    }
                }
                let _ = EndPaint(h, &ps);
            }
            WM_DRAWITEM => {
                controls::draw_item(lp);
                return LRESULT(1);
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => return controls::colour(msg, wp),
            WM_CTLCOLORBTN => return controls::colour(WM_CTLCOLORSTATIC, wp),
            WM_DPICHANGED => {
                let r = &*(lp.0 as *const RECT);
                let (scale, _) = scale_for(MonitorFromRect(r, MONITOR_DEFAULTTONEAREST));
                paint::make_fonts(scale);
                let (width, height) = outer(WIDTH, height(SHOWN.get().is_some_and(|s| s.paired)), STYLE);
                let _ = SetWindowPos(h, None, r.left, r.top, width, height, SWP_NOZORDER | SWP_NOACTIVATE);
                if let Some(s) = SHOWN.get() {
                    arrange(h, s);
                }
                report::arrange(hwnd(&REPORT));
                let _ = RedrawWindow(Some(h), None, None, RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN);
            }
            // Keep the focused control when the window is left and opened again.
            WM_ACTIVATE => {
                if wp.0 & 0xffff == WA_INACTIVE as usize {
                    let f = GetFocus();
                    if IsChild(h, f).as_bool() {
                        LAST_FOCUS.set(f.0 as isize);
                    }
                }
                return DefWindowProcW(h, msg, wp, lp);
            }
            WM_SETFOCUS => {
                let last = HWND(LAST_FOCUS.get() as *mut _);
                let good = IsChild(h, last).as_bool() && IsWindowVisible(last).as_bool() && IsWindowEnabled(last).as_bool();
                let _ = SetFocus(if good { Some(last) } else { GetNextDlgTabItem(h, None, false).ok() });
            }
            WM_DROPFILES => {
                let files = dropped(HDROP(wp.0 as *mut _));
                if let Some(ui) = ui() {
                    let _ = SetForegroundWindow(h);
                    send(h, ui, files);
                }
            }
            WM_COMMAND => {
                if let Some(ui) = ui() {
                    command(h, ui, wp);
                }
            }
            WM_CLOSE => {
                let _ = DestroyWindow(h);
                tray::first_close(hwnd(&OWNER));
                super::tidy_soon();
            }
            WM_DESTROY => {
                MAIN.store(0, SeqCst);
                SHOWN.set(None);
                KEYS_OPEN.set(false);
                LIST_LINES.set(None);
                LIST_PLACES.set(Vec::new());
                LAST_FOCUS.set(0);
            }
            // The last message: the controls are gone, so their fonts can go too.
            WM_NCDESTROY => {
                paint::stop();
                return DefWindowProcW(h, msg, wp, lp);
            }
            _ => return DefWindowProcW(h, msg, wp, lp),
        }
        LRESULT(0)
    }
}
