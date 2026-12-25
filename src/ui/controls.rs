// Real Windows controls, painted by us. Keyboard, focus and screen readers keep working.
use super::paint::{Canvas, Font, Rect, buffered, control_brush, fill, mix, text, theme};
use super::{add as add_window, text_of};
use std::cell::Cell;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

// How a button or a text is painted. Kept in the control itself (GWLP_USERDATA).
#[derive(Clone, Copy, PartialEq)]
#[repr(isize)]
pub enum Kind {
    Primary = 1,
    Outline,
    Link,
    Switch,
    Title,
    Heading,
    Body,
    Quiet,
    QuietRight,
    QuietMiddle, // Beside a button: centred up and down
    Code,
    Keys, // Two columns, split by a tab
}

const KINDS: [Kind; 12] = [
    Kind::Primary, Kind::Outline, Kind::Link, Kind::Switch, Kind::Title, Kind::Heading, Kind::Body, Kind::Quiet,
    Kind::QuietRight, Kind::QuietMiddle, Kind::Code, Kind::Keys,
];

thread_local! {
    static HOT: Cell<isize> = const { Cell::new(0) };
}

fn kind_of(h: HWND) -> Kind {
    let n = unsafe { GetWindowLongPtrW(h, GWLP_USERDATA) };
    KINDS.get((n - 1) as usize).copied().unwrap_or(Kind::Body)
}

pub fn set_kind(h: HWND, kind: Kind) {
    unsafe {
        if SetWindowLongPtrW(h, GWLP_USERDATA, kind as isize) != kind as isize {
            let _ = InvalidateRect(Some(h), None, false);
        }
    }
}

// 0x8D = painted by us (SS_OWNERDRAW), and "&" is shown as it is (SS_NOPREFIX).
pub fn label(parent: HWND, id: usize, kind: Kind, words: &str) {
    let h = add_window(parent, w!("STATIC"), words, id, 0x8D);
    set_kind(h, kind);
}

pub fn button(parent: HWND, id: usize, kind: Kind, words: &str) {
    let h = add_window(parent, w!("BUTTON"), words, id, WS_TABSTOP.0 | BS_OWNERDRAW as u32);
    set_kind(h, kind);
    unsafe { let _ = SetWindowSubclass(h, Some(button_proc), 1, 0); }
}

// A switch says its state in its own text, for screen readers. On the screen only the part before ":" is shown.
pub fn set_switch(h: HWND, words: &str, on: bool) {
    super::set_text(h, &format!("{words}: {}", if on { "on" } else { "off" }));
}

unsafe extern "system" fn button_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_MOUSEMOVE if HOT.get() != h.0 as isize => {
                HOT.set(h.0 as isize);
                let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut t);
                let _ = InvalidateRect(Some(h), None, false);
            }
            WM_MOUSELEAVE => {
                HOT.set(0);
                let _ = InvalidateRect(Some(h), None, false);
            }
            WM_SETCURSOR => {
                SetCursor(LoadCursorW(None, IDC_HAND).ok());
                return LRESULT(1);
            }
            _ => {}
        }
        DefSubclassProc(h, msg, wp, lp)
    }
}

pub fn draw_item(lp: LPARAM) {
    let d = unsafe { &*(lp.0 as *const DRAWITEMSTRUCT) };
    match d.CtlType {
        ODT_BUTTON => buffered(d.hDC, d.rcItem, |dc, r| draw_button(d, dc, r)),
        ODT_STATIC => buffered(d.hDC, d.rcItem, |dc, r| draw_label(d.hwndItem, dc, r)),
        ODT_LISTBOX => draw_row(d),
        _ => {}
    }
}

fn draw_label(h: HWND, dc: HDC, r: RECT) {
    let t = theme();
    let words = text_of(h);
    let one = DT_SINGLELINE | DT_END_ELLIPSIS;
    match kind_of(h) {
        Kind::Title => text(dc, Font::Title, t.text, r, one | DT_VCENTER, &words),
        Kind::Heading => text(dc, Font::Button, t.text, r, one | DT_VCENTER, &words),
        Kind::Quiet => text(dc, Font::Small, t.quiet, r, DT_WORDBREAK | DT_END_ELLIPSIS, &words),
        Kind::QuietRight => text(dc, Font::Small, t.quiet, r, one | DT_VCENTER | DT_RIGHT, &words),
        Kind::QuietMiddle => {
            let mut size = RECT { left: 0, top: 0, right: r.right, bottom: 0 };
            text_height(dc, Font::Small, &mut size, &words);
            let top = ((r.bottom - size.bottom) / 2).max(0);
            text(dc, Font::Small, t.quiet, RECT { top, ..r }, DT_WORDBREAK, &words);
        }
        Kind::Code => text(dc, Font::Code, t.accent, r, one | DT_VCENTER, &words),
        Kind::Keys => {
            let rows = words.lines().count().max(1) as i32;
            for (i, row) in words.lines().enumerate() {
                let (keys, what) = row.split_once('\t').unwrap_or((row, ""));
                let high = r.bottom / rows;
                let line = RECT { top: high * i as i32, bottom: high * (i as i32 + 1), ..r };
                text(dc, Font::Strong, t.text, line, one | DT_VCENTER, keys);
                text(dc, Font::Small, t.quiet, RECT { left: super::paint::px(152.0), ..line }, one | DT_VCENTER, what);
            }
        }
        _ => text(dc, Font::Small, t.text, r, DT_WORDBREAK | DT_END_ELLIPSIS, &words),
    }
}

fn text_height(dc: HDC, f: Font, r: &mut RECT, words: &str) {
    let mut wide: Vec<u16> = words.encode_utf16().collect();
    unsafe {
        let old = SelectObject(dc, super::paint::font(f).into());
        DrawTextW(dc, &mut wide, r, DT_WORDBREAK | DT_CALCRECT | DT_NOPREFIX);
        SelectObject(dc, old);
    }
}

fn draw_button(d: &DRAWITEMSTRUCT, dc: HDC, area: RECT) {
    let t = theme();
    let has = |s: ODS_FLAGS| d.itemState.0 & s.0 != 0;
    let off = has(ODS_DISABLED);
    let down = has(ODS_SELECTED);
    let hot = HOT.get() == d.hwndItem.0 as isize && !off;
    let ring = has(ODS_FOCUS) && !has(ODS_NOFOCUSRECT);
    let words = text_of(d.hwndItem);
    let r = Rect::from_pixels(area);
    // Faded colours for a button that cannot be pressed now
    let tint = |c: u32| if off { mix(c, t.back, 0.55) } else { c };
    let middle = DT_CENTER | DT_VCENTER | DT_SINGLELINE;
    match kind_of(d.hwndItem) {
        Kind::Switch => {
            let (name, state) = words.rsplit_once(": ").unwrap_or((&words, "off"));
            let on = state == "on";
            {
                let c = Canvas::new(dc);
                if hot || down {
                    c.fill_round(r.grow(-1.0), 7.0, if t.contrast { t.back } else { mix(t.back, t.panel, if down { 1.0 } else { 0.6 }) });
                }
                let (right, y) = (r.right() - 9.0, r.h / 2.0);
                let colour = tint(if on { t.accent } else { t.quiet });
                c.line((right - 37.0, y), (right - 1.0, y), colour, 2.5);
                let x = if on { right - 8.0 } else { right - 30.0 };
                let dot = Rect::new(x - 8.0, y - 8.0, 16.0, 16.0);
                c.fill_round(dot, 8.0, if on { colour } else { t.back });
                c.draw_round(dot, 8.0, colour, 2.5);
                if ring {
                    c.draw_round(r.grow(-1.5), 7.0, t.text, 2.0);
                }
            }
            let place = RECT { left: super::paint::px(8.0), ..area };
            text(dc, Font::Body, tint(t.text), place, DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS, name);
        }
        Kind::Link => {
            if ring {
                Canvas::new(dc).draw_round(r.grow(-1.5), 5.0, t.text, 2.0);
            }
            text(dc, Font::Link, tint(if hot || down { t.accent } else { t.text }), area, middle, &words);
        }
        kind => {
            let main = kind == Kind::Primary;
            let inner = r.grow(-4.0);
            {
                let c = Canvas::new(dc);
                let round = inner.h / 2.0;
                if main {
                    let press = if down { 0.28 } else if hot { 0.14 } else { 0.0 };
                    c.fill_round(inner, round, tint(mix(t.text, t.back, press)));
                } else {
                    if hot || down {
                        c.fill_round(inner, round, if down { mix(t.panel, t.quiet, 0.2) } else { t.panel });
                    }
                    c.draw_round(inner.grow(-0.75), round, tint(if hot { t.text } else { t.line }), 1.5);
                }
                if ring {
                    c.draw_round(r.grow(-1.0), r.h / 2.0, t.text, 2.0);
                }
            }
            let ink = match (main, off) {
                (true, _) => t.back,
                (false, true) => tint(t.quiet),
                (false, false) => t.text,
            };
            text(dc, Font::Button, ink, area, middle, &words);
        }
    }
}

fn draw_row(d: &DRAWITEMSTRUCT) {
    let t = theme();
    if d.itemID == u32::MAX {
        return;
    }
    let chosen = d.itemState.0 & ODS_SELECTED.0 != 0;
    let mut buf = vec![0u16; 256];
    let n = unsafe {
        let len = SendMessageW(d.hwndItem, LB_GETTEXTLEN, Some(WPARAM(d.itemID as usize)), None).0;
        if len < 0 || len as usize >= buf.len() {
            return;
        }
        SendMessageW(d.hwndItem, LB_GETTEXT, Some(WPARAM(d.itemID as usize)), Some(LPARAM(buf.as_mut_ptr() as isize))).0
    };
    let words = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
    // The first line can be a note instead of a computer.
    let note = words.ends_with("...");
    fill(d.hDC, &d.rcItem, if chosen && !note { t.accent } else { t.panel });
    let ink = if note { t.quiet } else if chosen { t.on_accent } else { t.text };
    let place = RECT { left: d.rcItem.left + super::paint::px(8.0), ..d.rcItem };
    text(d.hDC, Font::Body, ink, place, DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS, &words);
}

// The box round a typing field or the list. The field itself has no border.
pub fn draw_field(dc: HDC, place: Rect, focused: bool) {
    let t = theme();
    buffered(dc, place.pixels(), |mem, r| {
        let c = Canvas::new(mem);
        let r = Rect::from_pixels(r);
        c.fill_round(r.grow(-1.0), 6.0, t.panel);
        c.draw_round(r.grow(-1.0), 6.0, if focused { t.accent } else { t.line }, if focused { 2.0 } else { 1.2 });
    });
}

pub fn colour(msg: u32, wp: WPARAM) -> LRESULT {
    let t = theme();
    control_brush(HDC(wp.0 as *mut _), if msg == WM_CTLCOLORSTATIC { t.back } else { t.panel })
}
