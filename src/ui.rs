// The window for stage 1. Plain on purpose: the real design comes in stage 4.
use crate::admin;
use deskbridge_core::control::{Mode, Side, View};
use deskbridge_core::diagnose::{self, Finding, Fix};
use deskbridge_core::engine::{Engine, Options, Phase, Snapshot};
use deskbridge_core::input::Input;
use deskbridge_core::store::Store;
use deskbridge_core::{APP_NAME, net};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, OnceLock};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::*;
use windows::Win32::UI::Controls::{BST_CHECKED, BST_UNCHECKED, CheckDlgButton, EM_LIMITTEXT, IsDlgButtonChecked};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

const CLASS: PCWSTR = w!("DeskbridgeMain");
const REPORT_CLASS: PCWSTR = w!("DeskbridgeReport");
const WM_REFRESH: u32 = WM_APP + 1;
const WM_REPORT: u32 = WM_APP + 2;
const WM_SHOW_ME: u32 = WM_APP + 3;
const RESUMED: usize = 0x12;

// Control numbers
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
const WHERE: usize = 116;
const LEFT: usize = 117;
const RIGHT: usize = 118;
const ABOVE: usize = 119;
const BELOW: usize = 120;
const SHARE_HINT: usize = 121;
const LOCK: usize = 122;
const KEYS: usize = 123;
const KEYS_DO: usize = 124;
const KEYS_NOTE: usize = 125;
const R_TEXT: usize = 200;
const R_FIREWALL: usize = 201;
const R_PRIVATE: usize = 202;
const R_AGAIN: usize = 203;
const R_COPY: usize = 204;

const PAIRING: [usize; 11] = [HEAD_1, SHOW_CODE, CODE, CODE_HINT, HEAD_2, LIST, IP_HINT, IP, CODE_IN_HINT, CODE_IN, CONNECT];
const SHARING: [usize; 10] = [WHERE, LEFT, RIGHT, ABOVE, BELOW, SHARE_HINT, LOCK, KEYS, KEYS_DO, KEYS_NOTE];
const SIDES: [(usize, Side); 4] = [(LEFT, Side::Left), (RIGHT, Side::Right), (ABOVE, Side::Above), (BELOW, Side::Below)];

struct Ui {
    engine: Arc<Engine>,
    input: Arc<Input>,
    list: Mutex<Vec<SocketAddrV4>>,
    test: bool,
}
static UI: OnceLock<Ui> = OnceLock::new();
static MAIN: AtomicIsize = AtomicIsize::new(0);
static REPORT: AtomicIsize = AtomicIsize::new(0);
static CHECKING: AtomicBool = AtomicBool::new(false);
static FONTS: Mutex<[isize; 4]> = Mutex::new([0; 4]);

fn hwnd(slot: &AtomicIsize) -> HWND {
    HWND(slot.load(SeqCst) as *mut _)
}
fn item(parent: HWND, id: usize) -> HWND {
    unsafe { GetDlgItem(Some(parent), id as i32).unwrap_or_default() }
}
fn text_of(h: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetWindowTextW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize]).trim().to_string()
}
// Setting the mark from here does not send a click back to the window.
fn set_mark(parent: HWND, id: usize, on: bool) {
    unsafe {
        if marked(parent, id) != on {
            let _ = CheckDlgButton(parent, id as i32, if on { BST_CHECKED } else { BST_UNCHECKED });
        }
    }
}
fn marked(parent: HWND, id: usize) -> bool {
    unsafe { IsDlgButtonChecked(parent, id as i32) == BST_CHECKED.0 }
}
// Only touches the control when the text really changed, so nothing flickers.
fn set_text(h: HWND, text: &str) {
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetWindowTextW(h, &mut buf) };
    if String::from_utf16_lossy(&buf[..n.max(0) as usize]) != text {
        unsafe { let _ = SetWindowTextW(h, &HSTRING::from(text)); }
    }
}

pub fn show_running_copy() {
    unsafe {
        if let Ok(h) = FindWindowW(CLASS, PCWSTR::null()) {
            let _ = SetForegroundWindow(h);
            let _ = PostMessageW(Some(h), WM_SHOW_ME, WPARAM(0), LPARAM(0));
        }
    }
}

fn alert(parent: Option<HWND>, text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    unsafe { MessageBoxW(parent, &HSTRING::from(text), &HSTRING::from(APP_NAME), style) }
}

pub fn run(dir: &Path, options: Options, test: bool) {
    let store = match Store::open(dir) {
        Ok(s) => s,
        Err(e) => {
            alert(None, &format!("Deskbridge could not open its settings folder:\n{}\n\n{e}", dir.display()), MB_ICONERROR);
            return;
        }
    };
    let title = if test { format!("{APP_NAME} - {}", options.name) } else { APP_NAME.to_string() };
    // Listening before the firewall is settled makes Windows pop up its own confusing question.
    let ready = test || firewall_ready();
    let changed = || unsafe {
        let h = hwnd(&MAIN);
        if !h.is_invalid() {
            let _ = PostMessageW(Some(h), WM_REFRESH, WPARAM(0), LPARAM(0));
        }
    };
    let engine = Engine::start(store, options, ready, changed);
    let input = Input::start(&engine, changed);
    let _ = UI.set(Ui { engine: engine.clone(), input: input.clone(), list: Mutex::default(), test });

    unsafe {
        let module: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        for (class, proc) in [(CLASS, main_proc as WndProc), (REPORT_CLASS, report_proc as WndProc)] {
            RegisterClassExW(&WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(proc),
                hInstance: module,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hIcon: LoadIconW(None, IDI_APPLICATION).unwrap_or_default(),
                hbrBackground: HBRUSH(GetStockObject(WHITE_BRUSH).0),
                lpszClassName: class,
                ..Default::default()
            });
        }
        let scale = GetDpiForSystem();
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let (width, height) = outer(460, 590, style, scale);
        let Ok(h) = CreateWindowExW(WS_EX_CONTROLPARENT, CLASS, &HSTRING::from(title), style,
            CW_USEDEFAULT, CW_USEDEFAULT, width, height, None, None, Some(module), None) else { return };
        MAIN.store(h.0 as isize, SeqCst);
        refresh(h);
        let _ = ShowWindow(h, SW_SHOW);
        if !ready && !engine.firewall_asked() {
            engine.set_firewall_asked();
            let yes = alert(Some(h),
                "Let your other computer reach Deskbridge?\n\nThis adds a Windows Firewall permission for Deskbridge only, on private networks only. The firewall stays on.\n\nWindows will ask you to confirm.",
                MB_YESNO | MB_ICONQUESTION);
            if yes == IDYES {
                repair(h, Fix::AllowFirewall);
            }
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let report = hwnd(&REPORT);
            if (!report.is_invalid() && IsDialogMessageW(report, &msg).as_bool()) || IsDialogMessageW(h, &msg).as_bool() {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    input.stop();
    engine.stop();
}

type WndProc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

fn firewall_ready() -> bool {
    let _com = net::Com::start();
    use deskbridge_core::firewall::{Verdict, read};
    read().is_ok_and(|f| f.on_private == Verdict::Allowed || !f.on)
}

fn outer(w: i32, h: i32, style: WINDOW_STYLE, dpi: u32) -> (i32, i32) {
    let px = |v: i32| v * dpi as i32 / 96;
    let mut r = RECT { left: 0, top: 0, right: px(w), bottom: px(h) };
    unsafe { let _ = AdjustWindowRectExForDpi(&mut r, style, false, WS_EX_CONTROLPARENT, dpi); }
    (r.right - r.left, r.bottom - r.top)
}

// ---- Building and placing controls ----

fn add(parent: HWND, class: PCWSTR, text: &str, id: usize, style: u32) {
    unsafe {
        let module: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let _ = CreateWindowExW(WINDOW_EX_STYLE(0), class, &HSTRING::from(text), WS_CHILD | WINDOW_STYLE(style),
            0, 0, 0, 0, Some(parent), Some(HMENU(id as *mut _)), Some(module), None);
    }
}

fn build_main(h: HWND) {
    let show = WS_VISIBLE.0;
    let tab = show | WS_TABSTOP.0;
    let boxed = tab | WS_BORDER.0;
    let label = |text: &str, id| add(h, w!("STATIC"), text, id, show | 0x80); // 0x80: show "&" as it is
    label("", STATUS);
    label("", ABOUT_ME);
    label("1.  On one computer", HEAD_1);
    add(h, w!("BUTTON"), "Show a code", SHOW_CODE, tab);
    label("", CODE);
    label("", CODE_HINT);
    label("2.  On the other computer", HEAD_2);
    add(h, w!("LISTBOX"), "", LIST, boxed | WS_VSCROLL.0 | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32);
    label("Not in the list? Type its IP address here:", IP_HINT);
    add(h, w!("EDIT"), "", IP, boxed | ES_AUTOHSCROLL as u32);
    label("The 6-digit code:", CODE_IN_HINT);
    add(h, w!("EDIT"), "", CODE_IN, boxed | ES_AUTOHSCROLL as u32);
    add(h, w!("BUTTON"), "Connect", CONNECT, tab | BS_DEFPUSHBUTTON as u32);
    label("", MESSAGE);
    label("", WHERE);
    // WS_GROUP on the first button and on the text after the last one: the arrow keys stay between them.
    let choice = show | (BS_AUTORADIOBUTTON | BS_PUSHLIKE) as u32;
    add(h, w!("BUTTON"), "Left", LEFT, choice | WS_GROUP.0);
    add(h, w!("BUTTON"), "Right", RIGHT, choice);
    add(h, w!("BUTTON"), "Above", ABOVE, choice);
    add(h, w!("BUTTON"), "Below", BELOW, choice);
    add(h, w!("STATIC"), "", SHARE_HINT, show | WS_GROUP.0 | 0x80);
    add(h, w!("BUTTON"), "Keep the mouse on one screen", LOCK, tab | BS_CHECKBOX as u32);
    label("Ctrl + Alt + S\nCtrl + Alt + L\nCtrl + Alt + Esc", KEYS);
    label("switch computers\nkeep the mouse on one screen\nemergency: always gives control back", KEYS_DO);
    label("Use the left Alt key. The right one does not work for this.", KEYS_NOTE);
    add(h, w!("BUTTON"), "Fix connection", FIX, tab);
    add(h, w!("BUTTON"), "Forget this pairing", FORGET, tab);
    unsafe {
        SendMessageW(item(h, IP), EM_LIMITTEXT, Some(WPARAM(21)), None);
        SendMessageW(item(h, CODE_IN), EM_LIMITTEXT, Some(WPARAM(9)), None);
    }
    place_main(h);
}

fn fonts(dpi: u32) -> [isize; 4] {
    let make = |size: i32, weight: i32| unsafe {
        CreateFontW(-(size * dpi as i32 / 96), 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI")).0 as isize
    };
    let new = [make(15, 400), make(24, 600), make(15, 600), make(30, 600)];
    let old = std::mem::replace(&mut *FONTS.lock().unwrap(), new);
    for f in old.into_iter().filter(|f| *f != 0) {
        unsafe { let _ = DeleteObject(HGDIOBJ(f as *mut _)); }
    }
    new
}

fn place(h: HWND, dpi: u32, font: isize, id: usize, r: [i32; 4]) {
    let px = |v: i32| v * dpi as i32 / 96;
    let c = item(h, id);
    unsafe {
        SendMessageW(c, WM_SETFONT, Some(WPARAM(font as usize)), Some(LPARAM(1)));
        let _ = MoveWindow(c, px(r[0]), px(r[1]), px(r[2]), px(r[3]), true);
    }
}

fn place_main(h: HWND) {
    let dpi = unsafe { GetDpiForWindow(h) };
    let [body, title, bold, big] = fonts(dpi);
    let put = |id, font, r| place(h, dpi, font, id, r);
    put(STATUS, title, [24, 18, 412, 34]);
    put(ABOUT_ME, body, [24, 54, 412, 22]);
    put(HEAD_1, bold, [24, 92, 412, 22]);
    put(SHOW_CODE, body, [24, 120, 130, 34]);
    put(CODE, big, [176, 116, 260, 42]);
    put(CODE_HINT, body, [24, 162, 412, 22]);
    put(HEAD_2, bold, [24, 200, 412, 22]);
    put(LIST, body, [24, 228, 412, 78]);
    put(IP_HINT, body, [24, 318, 280, 22]);
    put(IP, body, [304, 315, 132, 26]);
    put(CODE_IN_HINT, body, [24, 358, 120, 22]);
    put(CODE_IN, body, [150, 355, 110, 26]);
    put(CONNECT, body, [304, 351, 132, 34]);
    put(WHERE, bold, [24, 204, 412, 22]);
    for (i, (id, _)) in SIDES.into_iter().enumerate() {
        put(id, body, [24 + 105 * i as i32, 232, 97, 34]);
    }
    put(SHARE_HINT, body, [24, 276, 412, 44]);
    put(LOCK, body, [24, 326, 412, 26]);
    put(KEYS, body, [24, 368, 126, 66]);
    put(KEYS_DO, body, [150, 368, 286, 66]);
    put(KEYS_NOTE, body, [24, 442, 412, 44]);
    put(FIX, body, [24, 532, 150, 36]);
    put(FORGET, body, [276, 532, 160, 36]);
    place_message(h, dpi, body);
}

// With the pairing part hidden, the message moves up under the title.
fn place_message(h: HWND, dpi: u32, font: isize) {
    let paired = UI.get().is_some_and(|ui| ui.engine.peer().is_some());
    let r = if paired { [24, 96, 412, 100] } else { [24, 402, 412, 110] };
    place(h, dpi, font, MESSAGE, r);
}

// ---- Showing the current state ----

fn refresh(h: HWND) {
    let Some(ui) = UI.get() else { return };
    let snap = ui.engine.snapshot();
    let ips: Vec<String> = net::real_adapters().iter().map(|a| a.ip.to_string()).collect();
    let my_ip = if ui.test {
        format!("127.0.0.1:{}", snap.port.unwrap_or(0))
    } else if ips.is_empty() {
        "not on a network".into()
    } else {
        ips.join(", ")
    };
    set_text(item(h, ABOUT_ME), &format!("This computer: {}     IP address: {my_ip}", snap.my_name));

    let unpaired = snap.phase == Phase::NotPaired;
    static WAS_UNPAIRED: AtomicBool = AtomicBool::new(true);
    if WAS_UNPAIRED.swap(unpaired, SeqCst) != unpaired {
        place_message(h, unsafe { GetDpiForWindow(h) }, FONTS.lock().unwrap()[0]);
    }
    unsafe {
        for id in PAIRING {
            let _ = ShowWindow(item(h, id), if unpaired { SW_SHOWNA } else { SW_HIDE });
        }
        for id in SHARING {
            let _ = ShowWindow(item(h, id), if unpaired { SW_HIDE } else { SW_SHOWNA });
        }
        let _ = ShowWindow(item(h, FORGET), if unpaired { SW_HIDE } else { SW_SHOWNA });
        let _ = EnableWindow(item(h, CONNECT), !snap.busy);
    }
    let (status, mut message) = match &snap.phase {
        Phase::NotPaired => ("Not paired yet".to_string(), String::new()),
        Phase::Searching { name } => (format!("Looking for {name}..."), format!(
            "It connects by itself as soon as {name} is on, on the same network, with Deskbridge open.\n\nTaking longer than a minute? Press Fix connection."
        )),
        Phase::Connected { name, addr, delay_ms } => (format!("Connected to {name}"), format!(
            "Encrypted connection to {}{}.\n\nIt reconnects by itself after sleep, a restart or a Wi-Fi drop. No new code is needed.",
            addr.ip(),
            match delay_ms { Some(0) => ", delay under 1 ms".into(), Some(ms) => format!(", delay {ms} ms"), None => String::new() }
        )),
    };
    if !snap.message.is_empty() {
        message = snap.message.clone();
    } else if unpaired && !snap.listening {
        message = "Other computers cannot reach this one yet. Press Fix connection, then Allow in firewall.".into();
    }
    set_text(item(h, STATUS), &status);
    set_text(item(h, MESSAGE), &message);
    match &snap.code {
        Some((digits, left)) => {
            set_text(item(h, CODE), &format!("{} {}", &digits[..3], &digits[3..]));
            set_text(item(h, CODE_HINT), &format!("Type this on the other computer. Time left: {}:{:02}", left / 60, left % 60));
        }
        None => {
            set_text(item(h, CODE), "");
            set_text(item(h, CODE_HINT), "Press the button, then type the code on the other computer.");
        }
    }
    fill_list(h, ui, &snap);
    show_sharing(h, &snap, ui.input.view());
}

fn show_sharing(h: HWND, snap: &Snapshot, view: View) {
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
    let hint = match view.mode {
        _ if !connected => String::new(),
        _ if !snap.peer_can_control => format!("Update Deskbridge on {name} to share the mouse."),
        Mode::Away => format!("Your mouse and keyboard are on {name} now."),
        Mode::Controlled => format!("{name} is controlling this computer."),
        Mode::Here if view.locked => "The mouse stays on this computer. Ctrl + Alt + S still switches.".into(),
        Mode::Here => format!("Push the mouse past the {edge} edge to use {name}."),
    };
    set_text(item(h, WHERE), &format!("Where is {name}?"));
    set_text(item(h, SHARE_HINT), &hint);
    for (id, side) in SIDES {
        set_mark(h, id, side == view.side);
    }
    set_mark(h, LOCK, view.locked);
    for id in [LEFT, RIGHT, ABOVE, BELOW, LOCK] {
        unsafe { let _ = EnableWindow(item(h, id), connected && snap.peer_can_control); }
    }
}

fn fill_list(h: HWND, ui: &Ui, snap: &Snapshot) {
    let list = item(h, LIST);
    let new: Vec<SocketAddrV4> = snap.nearby.iter().map(|n| n.addr).collect();
    let lines: Vec<String> = snap.nearby.iter().map(|n| {
        format!("{}   ({}){}", n.name, n.addr.ip(), if n.showing_code { "   showing a code" } else { "" })
    }).collect();
    static LAST: Mutex<Option<Vec<String>>> = Mutex::new(None);
    if LAST.lock().unwrap().as_ref() == Some(&lines) {
        return;
    }
    unsafe {
        let chosen = SendMessageW(list, LB_GETCURSEL, None, None).0;
        let chosen = usize::try_from(chosen).ok().and_then(|i| ui.list.lock().unwrap().get(i).copied());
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
    *ui.list.lock().unwrap() = new;
    *LAST.lock().unwrap() = Some(lines);
}

fn typed_place(h: HWND) -> Result<Option<(Ipv4Addr, Option<u16>)>, ()> {
    let text = text_of(item(h, IP));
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
            alert(Some(h), "That is not an IP address. It looks like 192.168.1.20 and is shown at the top of Deskbridge on the other computer.", MB_ICONINFORMATION);
            return;
        }
        Ok(Some(p)) => Some(p),
        Ok(None) => {
            let i = unsafe { SendMessageW(item(h, LIST), LB_GETCURSEL, None, None).0 };
            usize::try_from(i).ok().and_then(|i| ui.list.lock().unwrap().get(i).map(|a| (*a.ip(), Some(a.port()))))
        }
    };
    match place {
        Some((ip, port)) => ui.engine.pair(ip, port, &text_of(item(h, CODE_IN))),
        None => {
            alert(Some(h), "Choose the other computer in the list first, or type its IP address.", MB_ICONINFORMATION);
        }
    }
}

unsafe extern "system" fn main_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_CREATE => {
                build_main(h);
                SetTimer(Some(h), 1, 1000, None);
            }
            WM_REFRESH => refresh(h),
            WM_TIMER => {
                if IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() {
                    refresh(h);
                }
            }
            WM_SHOW_ME => {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            WM_CTLCOLORSTATIC => {
                let dc = HDC(wp.0 as *mut _);
                SetBkMode(dc, TRANSPARENT);
                return LRESULT(GetStockObject(WHITE_BRUSH).0 as isize);
            }
            WM_DPICHANGED => {
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                place_main(h);
            }
            WM_DISPLAYCHANGE => {
                if let Some(ui) = UI.get() {
                    ui.input.screens_changed();
                }
            }
            WM_POWERBROADCAST if wp.0 == RESUMED => {
                if let Some(ui) = UI.get() {
                    ui.engine.refresh();
                }
            }
            WM_COMMAND if (wp.0 >> 16) as u32 == BN_CLICKED => {
                let Some(ui) = UI.get() else { return LRESULT(0) };
                match wp.0 & 0xffff {
                    SHOW_CODE => ui.engine.show_code(),
                    CONNECT => connect(h, ui),
                    1 if IsWindowVisible(item(h, CONNECT)).as_bool() => connect(h, ui), // Enter key
                    FIX => open_report(),
                    LOCK => {
                        ui.input.toggle_lock();
                        refresh(h);
                    }
                    id @ LEFT..=BELOW => {
                        // Windows also reports a click when a button only gets the focus, so check the mark.
                        let side = SIDES[id - LEFT].1;
                        if marked(h, id) && ui.input.view().side != side {
                            ui.input.set_side(side);
                            refresh(h);
                        }
                    }
                    FORGET => {
                        if alert(Some(h), "Forget the other computer? You will need a new code to connect again.", MB_YESNO | MB_ICONQUESTION) == IDYES {
                            ui.engine.forget();
                        }
                    }
                    _ => {}
                }
            }
            WM_DESTROY => {
                MAIN.store(0, SeqCst);
                PostQuitMessage(0);
            }
            _ => return DefWindowProcW(h, msg, wp, lp),
        }
        LRESULT(0)
    }
}

// ---- Fix connection ----

fn open_report() {
    unsafe {
        let mut h = hwnd(&REPORT);
        if h.is_invalid() {
            let module: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
            let main = hwnd(&MAIN);
            let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
            let (width, height) = outer(600, 480, style, GetDpiForWindow(main));
            let Ok(new) = CreateWindowExW(WS_EX_CONTROLPARENT, REPORT_CLASS, w!("Fix connection"), style,
                CW_USEDEFAULT, CW_USEDEFAULT, width, height, Some(main), None, Some(module), None) else { return };
            h = new;
            REPORT.store(h.0 as isize, SeqCst);
        }
        let _ = ShowWindow(h, SW_SHOW);
        let _ = SetForegroundWindow(h);
    }
    check();
}

fn check() {
    let (Some(ui), report) = (UI.get(), hwnd(&REPORT)) else { return };
    if report.is_invalid() || CHECKING.swap(true, SeqCst) {
        return;
    }
    set_text(item(report, R_TEXT), "Checking. This takes up to 10 seconds...");
    unsafe {
        for id in [R_FIREWALL, R_PRIVATE, R_AGAIN, R_COPY] {
            let _ = EnableWindow(item(report, id), false);
        }
    }
    let typed = typed_place(hwnd(&MAIN)).ok().flatten();
    std::thread::spawn(move || {
        let findings = diagnose::explain(&diagnose::gather(&ui.engine, typed));
        CHECKING.store(false, SeqCst);
        let data = Box::into_raw(Box::new(findings));
        unsafe {
            if PostMessageW(Some(hwnd(&REPORT)), WM_REPORT, WPARAM(0), LPARAM(data as isize)).is_err() {
                drop(Box::from_raw(data));
            }
        }
    });
}

fn repair(parent: HWND, fix: Fix) {
    let Some(ui) = UI.get() else { return };
    let job = match fix {
        Fix::AllowFirewall => admin::FIREWALL,
        Fix::MakePrivate => {
            let names: Vec<String> = net_names();
            let ask = format!(
                "Make \"{}\" a private network?\n\nOnly do this for a network you trust, such as your home. Never do it for cafe, school or hotel Wi-Fi: other people there could then see this computer.",
                names.join("\", \"")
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

fn place_report(h: HWND) {
    let dpi = unsafe { GetDpiForWindow(h) };
    let font = FONTS.lock().unwrap()[0];
    let put = |id, r| place(h, dpi, font, id, r);
    put(R_TEXT, [20, 18, 560, 390]);
    put(R_FIREWALL, [20, 424, 140, 36]);
    put(R_PRIVATE, [170, 424, 170, 36]);
    put(R_AGAIN, [350, 424, 110, 36]);
    put(R_COPY, [470, 424, 110, 36]);
}

static REPORT_TEXT: Mutex<String> = Mutex::new(String::new());

unsafe extern "system" fn report_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_CREATE => {
                let tab = WS_VISIBLE.0 | WS_TABSTOP.0;
                add(h, w!("EDIT"), "", R_TEXT, WS_VISIBLE.0 | WS_VSCROLL.0 | (ES_MULTILINE | ES_READONLY) as u32);
                add(h, w!("BUTTON"), "Allow in firewall", R_FIREWALL, tab);
                add(h, w!("BUTTON"), "Make network private", R_PRIVATE, tab);
                add(h, w!("BUTTON"), "Check again", R_AGAIN, tab);
                add(h, w!("BUTTON"), "Copy report", R_COPY, tab);
                place_report(h);
            }
            WM_REPORT => {
                let findings = *Box::from_raw(lp.0 as *mut Vec<Finding>);
                let name = UI.get().map(|u| u.engine.options.name.clone()).unwrap_or_default();
                let text = diagnose::report(&name, &findings);
                let _ = SetWindowTextW(item(h, R_TEXT), &HSTRING::from(text.as_str()));
                *REPORT_TEXT.lock().unwrap() = text;
                let offers = |fix| findings.iter().any(|f| f.fix == Some(fix));
                let _ = EnableWindow(item(h, R_FIREWALL), offers(Fix::AllowFirewall));
                let _ = EnableWindow(item(h, R_PRIVATE), offers(Fix::MakePrivate));
                let _ = EnableWindow(item(h, R_AGAIN), true);
                let _ = EnableWindow(item(h, R_COPY), true);
            }
            WM_CTLCOLORSTATIC => return LRESULT(GetStockObject(WHITE_BRUSH).0 as isize),
            WM_DPICHANGED => {
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                place_report(h);
            }
            WM_COMMAND if (wp.0 >> 16) as u32 == BN_CLICKED => match wp.0 & 0xffff {
                R_FIREWALL => repair(h, Fix::AllowFirewall),
                R_PRIVATE => repair(h, Fix::MakePrivate),
                R_AGAIN => check(),
                R_COPY => copy_text(h, &REPORT_TEXT.lock().unwrap()),
                2 => { let _ = DestroyWindow(h); } // Esc key
                _ => {}
            },
            WM_DESTROY => REPORT.store(0, SeqCst),
            _ => return DefWindowProcW(h, msg, wp, lp),
        }
        LRESULT(0)
    }
}
