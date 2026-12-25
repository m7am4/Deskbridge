// The icon beside the clock: its picture, its menu and its few messages.
use super::{TIMER_TRAY, WM_TRAY, icon, is_paused, quit, set_paused, ui, window};
use deskbridge_core::APP_NAME;
use deskbridge_core::engine::Phase;
use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::*;
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, w};

const NIN_KEYSELECT: u32 = NIN_SELECT | 1;
const OPEN: usize = 1;
const PAUSE: usize = 2;
const QUIT: usize = 3;

thread_local! {
    static THERE: Cell<bool> = const { Cell::new(false) };
    static LOOK: RefCell<(usize, String)> = const { RefCell::new((0, String::new())) };
    static HAD_FILES: Cell<bool> = const { Cell::new(false) };
    static ABOUT_FILES: Cell<bool> = const { Cell::new(false) };
}

fn data(h: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: h, uID: 1, ..Default::default() }
}

fn copy(to: &mut [u16], text: &str) {
    let room = to.len() - 1;
    for (i, c) in text.encode_utf16().take(room).enumerate() {
        to[i] = c;
    }
}

fn look() -> (usize, String) {
    let Some(ui) = ui() else { return (3, APP_NAME.into()) };
    let (picture, state) = match ui.engine.snapshot().phase {
        Phase::NotPaired => (3, "not paired yet".to_string()),
        _ if is_paused() => (4, "paused".to_string()),
        Phase::Searching { name } => (3, format!("looking for {name}")),
        Phase::Connected { name, .. } if ui.sound.flowing()[1] => (2, format!("microphone is live on {name}")),
        Phase::Connected { name, .. } => (2, format!("connected to {name}")),
    };
    (picture, format!("{}: {state}", ui.title))
}

pub fn update(h: HWND) {
    let new = look();
    if h.is_invalid() || (THERE.get() && LOOK.with_borrow(|old| *old == new)) {
        return;
    }
    let mut d = data(h);
    d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    d.uCallbackMessage = WM_TRAY;
    copy(&mut d.szTip, &new.1);
    unsafe {
        d.hIcon = icon(new.0, GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()));
        if THERE.get() {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
        } else if Shell_NotifyIconW(NIM_ADD, &d).as_bool() {
            d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &d);
            THERE.set(true);
            let _ = KillTimer(Some(h), TIMER_TRAY);
        } else {
            // Right after signing in the taskbar may not be ready. Try again soon.
            SetTimer(Some(h), TIMER_TRAY, 4000, None);
            return;
        }
    }
    LOOK.set(new);
}

// Explorer restarted and lost the icon.
pub fn lost() {
    THERE.set(false);
}
pub fn forget_look() {
    LOOK.set((0, String::new()));
}
pub fn remove(h: HWND) {
    unsafe { let _ = Shell_NotifyIconW(NIM_DELETE, &data(h)); }
    THERE.set(false);
}

fn say(h: HWND, title: &str, text: &str) {
    let mut d = data(h);
    d.uFlags = NIF_INFO;
    d.dwInfoFlags = NIIF_NONE | NIIF_RESPECT_QUIET_TIME;
    copy(&mut d.szInfoTitle, title);
    copy(&mut d.szInfo, text);
    unsafe { let _ = Shell_NotifyIconW(NIM_MODIFY, &d); }
}

pub fn first_close(h: HWND) {
    let Some(ui) = ui() else { return };
    let mut s = ui.engine.settings();
    if !s.tray_tip_shown {
        s.tray_tip_shown = true;
        ui.engine.save_settings(s);
        ABOUT_FILES.set(false);
        say(h, "Deskbridge keeps running here", "Click the icon to open it. Right-click it to pause or quit.");
    }
}

// Files came while the window was closed.
pub fn files_arrived(h: HWND) {
    let Some(ui) = ui() else { return };
    let now = ui.share.arrived().is_some();
    if now && !HAD_FILES.get() && !window::is_open() {
        ABOUT_FILES.set(true);
        say(h, "Files arrived", "Click here to open the folder.");
    }
    HAD_FILES.set(now);
}

pub fn clicked(h: HWND, wp: WPARAM, lp: LPARAM) {
    match (lp.0 & 0xffff) as u32 {
        NIN_SELECT | NIN_KEYSELECT => window::open(),
        NIN_BALLOONUSERCLICK => match ui() {
            Some(ui) if ABOUT_FILES.get() => ui.share.open_arrived(),
            _ => window::open(),
        },
        WM_CONTEXTMENU => menu(h, (wp.0 & 0xffff) as i16 as i32, (wp.0 >> 16 & 0xffff) as i16 as i32),
        _ => {}
    }
}

fn menu(h: HWND, x: i32, y: i32) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, OPEN, w!("Open"));
        let _ = SetMenuDefaultItem(menu, OPEN as u32, 0);
        let _ = AppendMenuW(menu, MF_STRING, PAUSE, &HSTRING::from(if is_paused() { "Resume" } else { "Pause" }));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, QUIT, w!("Quit"));
        // Without this the menu would not close when clicking somewhere else.
        let _ = SetForegroundWindow(h);
        let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, x, y, None, h, None);
        let _ = DestroyMenu(menu);
        match chosen.0 as usize {
            OPEN => window::open(),
            PAUSE => set_paused(!is_paused()),
            QUIT => quit(),
            _ => {}
        }
    }
}
