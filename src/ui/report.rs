// The "Fix connection" window.
use super::controls::{self, Kind};
use super::paint::{self, Font, Rect, theme};
use super::window::{outer, place, typed_place};
use super::{MAIN, REPORT, REPORT_CLASS, WM_REPORT, add, alert, hwnd, item, module, set_text, ui};
use crate::admin;
use deskbridge_core::diagnose::{self, Finding, Fix};
use deskbridge_core::net;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, w};

const TEXT: usize = 200;
const FIREWALL: usize = 201;
const PRIVATE: usize = 202;
const AGAIN: usize = 203;
const COPY: usize = 204;

static CHECKING: AtomicBool = AtomicBool::new(false);
static WORDS: Mutex<String> = Mutex::new(String::new());

pub fn open() {
    unsafe {
        let mut h = hwnd(&REPORT);
        if h.is_invalid() {
            let main = hwnd(&MAIN);
            let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
            let (width, height) = outer(650.0, 480.0, style);
            let mut r = RECT::default();
            let _ = GetWindowRect(main, &mut r);
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(MonitorFromWindow(main, MONITOR_DEFAULTTONEAREST), &mut info);
            // Over the main window, but always whole on the screen
            let x = ((r.left + r.right - width) / 2).min(info.rcWork.right - width).max(info.rcWork.left);
            let y = (r.top + paint::px(40.0)).min(info.rcWork.bottom - height).max(info.rcWork.top);
            let Ok(new) = CreateWindowExW(WS_EX_CONTROLPARENT, REPORT_CLASS, w!("Fix connection"), style,
                x, y, width, height, Some(main), None, Some(module()), None) else { return };
            h = new;
            REPORT.store(h.0 as isize, SeqCst);
        }
        if super::test_choice("DESKBRIDGE_THEME").is_some() {
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        } else {
            let _ = ShowWindow(h, SW_SHOW);
            let _ = SetForegroundWindow(h);
        }
    }
    check();
}

fn check() {
    let (Some(ui), report) = (ui(), hwnd(&REPORT)) else { return };
    if report.is_invalid() {
        return;
    }
    set_text(item(report, TEXT), "Checking. This takes up to 10 seconds...");
    unsafe {
        for id in [FIREWALL, PRIVATE, AGAIN, COPY] {
            let _ = EnableWindow(item(report, id), false);
        }
    }
    if CHECKING.swap(true, SeqCst) {
        return;
    }
    let typed = typed_place(hwnd(&MAIN)).ok().flatten();
    std::thread::spawn(move || {
        let findings = diagnose::explain(&diagnose::gather(&ui.engine, typed));
        CHECKING.store(false, SeqCst);
        let to = hwnd(&REPORT);
        if to.is_invalid() {
            return;
        }
        let data = Box::into_raw(Box::new(findings));
        unsafe {
            if PostMessageW(Some(to), WM_REPORT, WPARAM(0), LPARAM(data as isize)).is_err() {
                drop(Box::from_raw(data));
            }
        }
    });
}

pub fn repair(parent: HWND, fix: Fix) {
    let Some(ui) = ui() else { return };
    let job = match fix {
        Fix::AllowFirewall => admin::FIREWALL,
        Fix::MakePrivate => {
            let ask = format!(
                "Make \"{}\" a private network?\n\nOnly do this for a network you trust, such as your home. Never do it for cafe, school or hotel Wi-Fi: other people there could then see this computer.",
                net_names().join("\", \"")
            );
            if alert(Some(parent), &ask, MB_YESNO | MB_ICONWARNING) != IDYES {
                return;
            }
            admin::PRIVATE
        }
    };
    match admin::ask(job) {
        Ok(()) if fix == Fix::AllowFirewall => ui.engine.listen(),
        Ok(()) => ui.engine.refresh(),
        Err(why) => {
            alert(Some(parent), why, MB_ICONINFORMATION);
        }
    }
    check();
}

fn net_names() -> Vec<String> {
    // Asked on its own thread, because the window's thread must not wait on COM setup.
    std::thread::spawn(|| {
        let _com = net::Com::start();
        net::networks().into_iter().filter(|n| n.1 == net::Category::Public).map(|n| n.0).collect()
    }).join().unwrap_or_default()
}

fn copy_text(owner: HWND, text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
    unsafe {
        if OpenClipboard(Some(owner)).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        if let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) {
            let to = GlobalLock(mem) as *mut u16;
            if !to.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), to, wide.len());
                let _ = GlobalUnlock(mem);
                let _ = SetClipboardData(13, Some(HANDLE(mem.0))); // 13 = Unicode text
            }
        }
        let _ = CloseClipboard();
    }
}

// Also called when the main window moved to a screen with another size of text.
pub fn arrange(h: HWND) {
    if h.is_invalid() {
        return;
    }
    let put = |id, font, r: [f32; 4]| place(h, id, font, Rect::new(r[0], r[1], r[2], r[3]));
    put(TEXT, Font::Body, [24.0, 20.0, 612.0, 380.0]);
    put(FIREWALL, Font::Button, [18.0, 420.0, 160.0, 44.0]);
    put(PRIVATE, Font::Button, [178.0, 420.0, 202.0, 44.0]);
    put(AGAIN, Font::Button, [380.0, 420.0, 126.0, 44.0]);
    put(COPY, Font::Button, [506.0, 420.0, 126.0, 44.0]);
}

pub fn recolour() {
    let h = hwnd(&REPORT);
    if !h.is_invalid() {
        paint::paint_title_bar(h);
        paint::dark_scrollbars(item(h, TEXT));
        unsafe { let _ = RedrawWindow(Some(h), None, None, RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN); }
    }
}

pub unsafe extern "system" fn report_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_CREATE => {
                add(h, w!("EDIT"), "", TEXT, WS_VISIBLE.0 | WS_TABSTOP.0 | WS_VSCROLL.0 | (ES_MULTILINE | ES_READONLY) as u32);
                controls::button(h, FIREWALL, Kind::Outline, "Allow in firewall");
                controls::button(h, PRIVATE, Kind::Outline, "Make network private");
                controls::button(h, AGAIN, Kind::Outline, "Check again");
                controls::button(h, COPY, Kind::Outline, "Copy report");
                for id in [FIREWALL, PRIVATE, AGAIN, COPY] {
                    let _ = ShowWindow(item(h, id), SW_SHOWNA);
                }
                SendMessageW(h, WM_CHANGEUISTATE, Some(WPARAM(UIS_INITIALIZE as usize)), None);
                paint::paint_title_bar(h);
                paint::dark_scrollbars(item(h, TEXT));
                arrange(h);
            }
            WM_REPORT => {
                let findings = *Box::from_raw(lp.0 as *mut Vec<Finding>);
                let name = ui().map(|u| u.engine.options.name.clone()).unwrap_or_default();
                let text = diagnose::report(&name, &findings);
                let _ = SetWindowTextW(item(h, TEXT), &HSTRING::from(text.as_str()));
                *WORDS.lock().unwrap() = text;
                let offers = |fix| findings.iter().any(|f| f.fix == Some(fix));
                for (id, on) in [(FIREWALL, offers(Fix::AllowFirewall)), (PRIVATE, offers(Fix::MakePrivate)), (AGAIN, true), (COPY, true)] {
                    let _ = EnableWindow(item(h, id), on);
                    // The button that would help stands out.
                    controls::set_kind(item(h, id), if on && id <= PRIVATE { Kind::Primary } else { Kind::Outline });
                }
            }
            WM_ERASEBKGND => {
                let mut r = RECT::default();
                let _ = GetClientRect(h, &mut r);
                paint::fill(HDC(wp.0 as *mut _), &r, theme().back);
                return LRESULT(1);
            }
            WM_DRAWITEM => {
                controls::draw_item(lp);
                return LRESULT(1);
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => return controls::colour(WM_CTLCOLORSTATIC, wp),
            WM_SETFOCUS => {
                let _ = SetFocus(GetNextDlgTabItem(h, None, false).ok());
            }
            WM_COMMAND if matches!((wp.0 >> 16) as u32, BN_CLICKED | BN_DOUBLECLICKED) => {
                let id = if wp.0 & 0xffff == 1 { GetDlgCtrlID(GetFocus()) as usize } else { wp.0 & 0xffff };
                match id {
                    FIREWALL => repair(h, Fix::AllowFirewall),
                    PRIVATE => repair(h, Fix::MakePrivate),
                    AGAIN => check(),
                    COPY => copy_text(h, &WORDS.lock().unwrap()),
                    2 => { let _ = DestroyWindow(h); } // Esc key
                    _ => {}
                }
            }
            WM_DESTROY => {
                REPORT.store(0, SeqCst);
                *WORDS.lock().unwrap() = String::new();
            }
            _ => return DefWindowProcW(h, msg, wp, lp),
        }
        LRESULT(0)
    }
}
