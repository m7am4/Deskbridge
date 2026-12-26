// The app's face: a tray icon that is always there, and a window that exists only while it is open.
// A small hidden window owns the tray icon and listens for sleep, screen and colour changes.
use deskbridge_core::clipboard::Clipboard;
use deskbridge_core::engine::{Engine, Options};
use deskbridge_core::input::Input;
use deskbridge_core::audio::Windows;
use deskbridge_core::share::Share;
use deskbridge_core::sound::Sound;
use deskbridge_core::store::Store;
use deskbridge_core::{APP_NAME, net};
use crate::update::Answer;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, OnceLock};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
use windows::Win32::UI::Shell::{FOLDERID_Downloads, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

mod controls;
mod map;
mod paint;
mod report;
mod tray;
mod window;

const MAIN_CLASS: PCWSTR = w!("DeskbridgeMain");
const REPORT_CLASS: PCWSTR = w!("DeskbridgeReport");
const OWNER_CLASS: PCWSTR = w!("DeskbridgeTray");
const WM_REFRESH: u32 = WM_APP + 1;
const WM_REPORT: u32 = WM_APP + 2;
const WM_SHOW_ME: u32 = WM_APP + 3;
const WM_TRAY: u32 = WM_APP + 4;
const WM_FIREWALL: u32 = WM_APP + 5;
const WM_UPDATE: u32 = WM_APP + 6;
const RESUMED: usize = 0x12;
const TIMER_TIDY: usize = 1;
const TIMER_TRAY: usize = 2;

type WndProc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

struct Ui {
    engine: Arc<Engine>,
    input: Arc<Input>,
    share: Arc<Share>,
    sound: Arc<Sound>,
    title: String,
    test: bool,
    ready: bool,
    installed: bool, // Just now, in a new place.
}
static UI: OnceLock<Ui> = OnceLock::new();
static OWNER: AtomicIsize = AtomicIsize::new(0);
static MAIN: AtomicIsize = AtomicIsize::new(0);
static REPORT: AtomicIsize = AtomicIsize::new(0);
static WAITING: AtomicBool = AtomicBool::new(false);

fn ui() -> Option<&'static Ui> {
    UI.get()
}
fn hwnd(slot: &AtomicIsize) -> HWND {
    HWND(slot.load(SeqCst) as *mut _)
}
fn item(parent: HWND, id: usize) -> HWND {
    unsafe { GetDlgItem(Some(parent), id as i32).unwrap_or_default() }
}
fn text_of(h: HWND) -> String {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetWindowTextW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}
// Only touches the control when the text really changed, so nothing flickers.
fn set_text(h: HWND, text: &str) {
    if text_of(h) != text {
        unsafe {
            let _ = SetWindowTextW(h, &HSTRING::from(text));
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(h), None, false);
        }
    }
}
fn module() -> HINSTANCE {
    unsafe { GetModuleHandleW(None).unwrap_or_default().into() }
}
fn add(parent: HWND, class: PCWSTR, text: &str, id: usize, style: u32) -> HWND {
    unsafe {
        CreateWindowExW(WINDOW_EX_STYLE(0), class, &HSTRING::from(text), WS_CHILD | WINDOW_STYLE(style),
            0, 0, 0, 0, Some(parent), Some(HMENU(id as *mut _)), Some(module()), None).unwrap_or_default()
    }
}
fn alert(parent: Option<HWND>, text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    unsafe { MessageBoxW(parent, &HSTRING::from(text), &HSTRING::from(APP_NAME), style) }
}

// ---- What the Update button found, told to the window from another thread ----

pub fn busy_updating() {
    unsafe { let _ = PostMessageW(Some(hwnd(&OWNER)), WM_REFRESH, WPARAM(0), LPARAM(0)); }
}

static ANSWER: Mutex<Option<Answer>> = Mutex::new(None);

pub fn alert_later(answer: Answer) {
    *ANSWER.lock().unwrap() = Some(answer);
    unsafe { let _ = PostMessageW(Some(hwnd(&OWNER)), WM_UPDATE, WPARAM(0), LPARAM(0)); }
}

fn update_answer() {
    refresh_all();
    let Some(answer) = ANSWER.lock().unwrap().take() else { return };
    let main = Some(hwnd(&MAIN)).filter(|h| !h.is_invalid());
    match answer {
        Answer::Say(text) => {
            alert(main, &text, MB_ICONINFORMATION | MB_SETFOREGROUND);
        }
        Answer::Offer(version, text) => {
            if alert(main, &text, MB_YESNO | MB_ICONQUESTION | MB_SETFOREGROUND) == IDYES {
                crate::update::download(version);
            }
        }
    }
}

// Only in test copies: a fixed look and size, so pictures can be made without changing Windows.
fn test_choice(name: &str) -> Option<String> {
    ui().filter(|u| u.test).and_then(|_| std::env::var(name).ok())
}

fn icon(id: usize, size: i32) -> HICON {
    unsafe {
        LoadImageW(Some(module()), PCWSTR(id as *const u16), IMAGE_ICON, size, size, LR_SHARED).map(|i| HICON(i.0)).unwrap_or_default()
    }
}

// ---- Start and end ----

pub fn show_running_copy() {
    unsafe {
        // The other copy may still be starting.
        for _ in 0..20 {
            // An older version has no tray window, so its main window is asked.
            for class in [OWNER_CLASS, MAIN_CLASS] {
                if let Ok(h) = FindWindowW(class, &HSTRING::from(APP_NAME)) {
                    let mut id = 0;
                    GetWindowThreadProcessId(h, Some(&mut id));
                    let _ = AllowSetForegroundWindow(id);
                    let _ = PostMessageW(Some(h), WM_SHOW_ME, WPARAM(0), LPARAM(0));
                    return;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
    }
}

fn downloads() -> PathBuf {
    unsafe {
        let Ok(path) = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None) else { return std::env::temp_dir() };
        let folder = PathBuf::from(String::from_utf16_lossy(path.as_wide()));
        CoTaskMemFree(Some(path.0 as *const _));
        folder
    }
}

fn firewall_ready() -> bool {
    let _com = net::Com::start();
    use deskbridge_core::firewall::{Verdict, read};
    read().is_ok_and(|f| f.on_private == Verdict::Allowed || !f.on)
}

pub fn run(dir: &Path, options: Options, test: bool, hidden: bool, installed: bool) {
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
    // Many changes in a row become one message.
    let changed = || {
        let h = hwnd(&OWNER);
        if !h.is_invalid() && !WAITING.swap(true, SeqCst) {
            unsafe {
                if PostMessageW(Some(h), WM_REFRESH, WPARAM(0), LPARAM(0)).is_err() {
                    WAITING.store(false, SeqCst);
                }
            }
        }
    };
    let folder = if test { dir.join("Received") } else { downloads() };
    let engine = Engine::start(store, options, ready, changed);
    let input = Input::start(&engine, changed);
    let share = if test {
        // Two test copies share one real clipboard and would pass it back and forth forever.
        Share::start_with(&engine, folder, changed, |_| Clipboard::pretend(std::sync::mpsc::channel().0))
    } else {
        Share::start(&engine, folder, changed)
    };
    let sound = Sound::start(&engine, Box::new(Windows { mute_speakers: test }), changed);
    let _ = UI.set(Ui { engine, input, share, sound, title: title.clone(), test, ready, installed });

    unsafe {
        let classes: [(PCWSTR, WndProc); 4] = [
            (OWNER_CLASS, owner_proc), (MAIN_CLASS, window::main_proc), (REPORT_CLASS, report::report_proc), (map::CLASS, map::map_proc),
        ];
        for (class, proc) in classes {
            RegisterClassExW(&WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(proc),
                hInstance: module(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hIcon: icon(1, GetSystemMetrics(SM_CXICON)),
                hIconSm: icon(1, GetSystemMetrics(SM_CXSMICON)),
                lpszClassName: class,
                ..Default::default()
            });
        }
        paint::read_theme(test_choice("DESKBRIDGE_THEME").as_deref());
        let Ok(owner) = CreateWindowExW(WS_EX_TOOLWINDOW, OWNER_CLASS, &HSTRING::from(title), WS_POPUP,
            0, 0, 0, 0, None, None, Some(module()), None) else { return end() };
        OWNER.store(owner.0 as isize, SeqCst);
        tray::update(owner);
        if hidden {
            SetTimer(Some(owner), TIMER_TIDY, 3000, None);
        } else {
            window::open();
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let used = [&REPORT, &MAIN].into_iter().map(hwnd).any(|h| !h.is_invalid() && IsDialogMessageW(h, &msg).as_bool());
            if !used {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
    end();
}

// Gives the mouse and keyboard back before anything else. Safe to call twice.
fn end() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if let Some(ui) = ui() {
        if !DONE.swap(true, SeqCst) {
            ui.input.stop();
            ui.sound.stop();
            ui.share.stop();
            ui.engine.stop();
        }
    }
}

fn quit() {
    unsafe { let _ = DestroyWindow(hwnd(&OWNER)); }
}

fn is_paused() -> bool {
    ui().is_some_and(|u| u.input.view().paused)
}

fn set_paused(on: bool) {
    if let Some(ui) = ui() {
        ui.input.set_paused(on);
        ui.share.set_paused(on);
        ui.sound.set_paused(on);
        refresh_all();
    }
}

fn refresh_all() {
    tray::update(hwnd(&OWNER));
    let main = hwnd(&MAIN);
    if !main.is_invalid() {
        window::refresh(main);
    }
}

// The window is gone now, so give its memory back to Windows a moment later.
fn tidy_soon() {
    unsafe { SetTimer(Some(hwnd(&OWNER)), TIMER_TIDY, 300, None); }
}

unsafe extern "system" fn owner_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    static TASKBAR: OnceLock<u32> = OnceLock::new();
    unsafe {
        match msg {
            WM_CREATE => {
                let _ = TASKBAR.set(RegisterWindowMessageW(w!("TaskbarCreated")));
            }
            WM_REFRESH => {
                WAITING.store(false, SeqCst);
                tray::files_arrived(h);
                refresh_all();
            }
            WM_SHOW_ME => window::open(),
            WM_UPDATE => update_answer(),
            WM_TRAY => tray::clicked(h, wp, lp),
            WM_TIMER if wp.0 == TIMER_TIDY => {
                let _ = KillTimer(Some(h), TIMER_TIDY);
                if hwnd(&MAIN).is_invalid() {
                    let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
                }
            }
            WM_TIMER => tray::update(h),
            WM_DISPLAYCHANGE => {
                if let Some(ui) = ui() {
                    ui.input.screens_changed();
                }
                tray::forget_look();
                refresh_all();
            }
            WM_POWERBROADCAST if wp.0 == RESUMED => {
                if let Some(ui) = ui() {
                    ui.engine.refresh();
                }
                return LRESULT(1);
            }
            WM_SETTINGCHANGE | WM_THEMECHANGED | WM_SYSCOLORCHANGE => {
                let old = paint::theme();
                paint::read_theme(test_choice("DESKBRIDGE_THEME").as_deref());
                if old != paint::theme() {
                    window::recolour();
                    report::recolour();
                }
            }
            // Windows is shutting down or signing out. The app may be stopped right after this.
            WM_ENDSESSION if wp.0 != 0 => end(),
            WM_DESTROY => {
                let main = hwnd(&MAIN);
                if !main.is_invalid() {
                    let _ = DestroyWindow(main);
                }
                tray::remove(h);
                OWNER.store(0, SeqCst);
                PostQuitMessage(0);
            }
            _ if TASKBAR.get() == Some(&msg) => {
                tray::lost();
                tray::update(h);
            }
            _ => return DefWindowProcW(h, msg, wp, lp),
        }
        LRESULT(0)
    }
}
