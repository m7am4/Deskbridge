// Connects the switching rules (control.rs) to the real Windows mouse and keyboard.
// Windows only lets us watch input while two computers are connected. Nothing typed is stored or logged.
use crate::control::{Desk, Hands, Mode, Monitor, Side, View};
use crate::engine::{Engine, Remote};
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, w};

const UPDATE: u32 = WM_APP + 1;
const QUIT: u32 = WM_APP + 2;
const COVER: i32 = 64;
const EMERGENCY: i32 = 1;
// Marks fake events made by the automatic test. A --test copy obeys only its own mark, never the real mouse.
const TEST_MARK: usize = 0x7E5700;

static INPUT: OnceLock<Arc<Input>> = OnceLock::new();
static LAST_EVENT: AtomicU32 = AtomicU32::new(0);
pub static TEST_COPY: AtomicU32 = AtomicU32::new(0);

// Work for this computer's mouse and keyboard. One thread does it in order: Windows shows every
// made-up event to our own hooks, so doing it while the rules are locked could freeze both.
enum Job {
    Mouse(MOUSEINPUT),
    MoveTo(i32, i32),
    Key { scan: u8, extended: bool, vk: u8, down: bool },
    Save(u32, Side),
    Retry,
    Finished(Sender<()>),
}

pub struct WinHands {
    jobs: Sender<Job>,
    engine: Weak<Engine>,
    thread: AtomicU32,
    at: Mutex<Option<(i32, i32)>>,
    changed: Box<dyn Fn() + Send + Sync>,
}

pub struct Input {
    desk: Desk<WinHands>,
}

impl Input {
    pub fn start(engine: &Arc<Engine>, changed: impl Fn() + Send + Sync + 'static) -> Arc<Input> {
        let (rev, side) = engine.layout();
        let (jobs, todo) = mpsc::channel();
        let saver = Arc::downgrade(engine);
        let _ = std::thread::Builder::new().name("act".into()).stack_size(256 * 1024).spawn(move || do_jobs(todo, saver));
        let hands = WinHands { jobs, engine: Arc::downgrade(engine), thread: AtomicU32::new(0), at: Mutex::new(None), changed: Box::new(changed) };
        let input = Arc::new(Input { desk: Desk::new(hands, rev, side) });
        let _ = INPUT.set(input.clone());
        let (ready, wait) = std::sync::mpsc::channel();
        let me = input.clone();
        let _ = std::thread::Builder::new().name("input".into()).spawn(move || me.watch(ready));
        let _ = wait.recv();
        let (me, line) = (input.clone(), engine.clone());
        let _ = std::thread::Builder::new().name("send".into()).stack_size(256 * 1024).spawn(move || me.desk.send_loop(|m| line.send(m)));
        engine.set_remote(input.clone());
        input
    }

    pub fn view(&self) -> View {
        self.desk.view()
    }
    pub fn set_side(&self, side: Side) {
        self.desk.set_side(side);
        (self.desk.hands.changed)();
    }
    pub fn set_paused(&self, on: bool) {
        self.desk.set_paused(on);
    }
    // The other computer's monitors, for the drawing of the desk. Empty until it has told us.
    pub fn peer_monitors(&self) -> Vec<Monitor> {
        self.desk.peer_monitors()
    }
    pub fn my_monitors(&self) -> Vec<Monitor> {
        monitors()
    }
    pub fn toggle_lock(&self) {
        self.desk.toggle_lock();
    }
    pub fn screens_changed(&self) {
        self.desk.screens_changed();
    }
    pub fn stop(&self) {
        self.desk.unlinked();
        // Let the last key releases go out before the app closes.
        let (done, wait) = mpsc::channel();
        self.desk.hands.job(Job::Finished(done));
        let _ = wait.recv_timeout(Duration::from_millis(500));
        self.desk.hands.post(QUIT);
    }

    fn jump(&self, from: (i32, i32), to: (i32, i32)) {
        self.desk.mouse_jumped(from, to);
        unsafe { let _ = SetCursorPos(to.0, to.1); }
    }

    // While the mouse is away: make sure the keyboard can be seen, and keep the hidden mouse on its cover.
    unsafe fn keep_hold(&self, cover: HWND, keys_from: &mut Option<HWND>) {
        unsafe {
            if self.desk.view().mode != Mode::Away {
                return;
            }
            let front = GetForegroundWindow();
            // First the keyboard: until then Windows also refuses to move the mouse for us.
            if front != cover && hides_keys(front) {
                keys_from.get_or_insert(front);
                click_takes_keys(cover, true);
                // Windows ignores a plain request here, but a window that is restored does come to the front.
                let _ = ShowWindow(cover, SW_MINIMIZE);
                let _ = ShowWindow(cover, SW_RESTORE);
                let _ = SetForegroundWindow(cover);
            }
            let mut at = POINT::default();
            if GetCursorPos(&mut at).is_err() || WindowFromPoint(at) != cover {
                if let Some(to) = hide_mouse(cover) {
                    self.jump(self.desk.hands.cursor(), to);
                }
            }
        }
    }

    // The thread that owns the hooks. It does nothing at all until a computer is connected.
    fn watch(&self, ready: std::sync::mpsc::Sender<()>) {
        unsafe {
            let mut msg = MSG::default();
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE); // Creates the message queue.
            self.desk.hands.thread.store(GetCurrentThreadId(), SeqCst);
            let _ = ready.send(());
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
            let cover = make_cover();
            let mut hooks = Hooks::default();
            let (mut fast, mut slow) = (0usize, 0usize);
            let mut away = false;
            let mut before = (0, 0);
            let mut keys_from: Option<HWND> = None; // The window that had the keyboard before we took it.
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                match msg.message {
                    QUIT => break,
                    WM_HOTKEY => self.desk.emergency(),
                    UPDATE => {
                        let view = self.desk.view();
                        if view.linked && !view.paused {
                            hooks.on();
                        } else {
                            hooks.off();
                        }
                        set_timer(&mut slow, view.linked, 5000);
                        set_timer(&mut fast, view.mode != Mode::Here, 250);
                        let at = self.desk.hands.at.lock().unwrap().take();
                        if view.mode == Mode::Away && !away {
                            before = self.desk.hands.cursor();
                            // Windows can drop one of the two without a word, so start each visit with new ones.
                            hooks.off();
                            hooks.on();
                            if let Some(to) = hide_mouse(cover) {
                                self.jump(before, to);
                            }
                            self.keep_hold(cover, &mut keys_from);
                        } else if view.mode != Mode::Away && away {
                            if let Some(window) = keys_from.take().filter(|_| GetForegroundWindow() == cover) {
                                let _ = SetForegroundWindow(window);
                            }
                            let _ = ShowWindow(cover, SW_HIDE);
                            click_takes_keys(cover, false);
                            // When being controlled, the other computer already placed the mouse.
                            if view.mode == Mode::Here {
                                let to = at.unwrap_or(before);
                                self.jump(self.desk.hands.cursor(), to);
                            }
                        }
                        away = view.mode == Mode::Away;
                        (self.desk.hands.changed)();
                    }
                    WM_TIMER if msg.wParam.0 == fast => {
                        if let Some(engine) = self.desk.hands.engine.upgrade() {
                            self.desk.tick(engine.last_heard());
                        }
                        if away {
                            self.keep_hold(cover, &mut keys_from);
                        }
                    }
                    WM_TIMER => {
                        hooks.check();
                        self.desk.hands.job(Job::Retry);
                    }
                    _ => {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }
            hooks.off();
            let _ = DestroyWindow(cover);
        }
    }
}

impl Remote for Input {
    fn linked(&self, i_win_ties: bool) {
        self.desk.linked(i_win_ties);
    }
    fn unlinked(&self) {
        self.desk.unlinked();
        self.desk.hands.post(UPDATE);
    }
    fn receive(&self, data: &[u8]) {
        self.desk.receive(data);
    }
}

fn set_timer(id: &mut usize, on: bool, ms: u32) {
    unsafe {
        if on && *id == 0 {
            *id = SetTimer(None, 0, ms, None) as usize;
        } else if !on && *id != 0 {
            let _ = KillTimer(None, *id as _);
            *id = 0;
        }
    }
}

// ---- Hooks: Windows shows us each mouse and key event before anything else sees it ----

#[derive(Default)]
struct Hooks {
    mouse: Option<HHOOK>,
    keys: Option<HHOOK>,
    screen: Option<HWINEVENTHOOK>,
}

impl Hooks {
    fn on(&mut self) {
        if self.mouse.is_some() {
            return;
        }
        unsafe {
            let module: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
            LAST_EVENT.store(GetTickCount(), SeqCst);
            self.mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), Some(module), 0).ok();
            self.keys = SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), Some(module), 0).ok();
            if TEST_COPY.load(SeqCst) == 0 {
                // Reaches us even when an administrator window hides the keyboard from the hook.
                let _ = RegisterHotKey(None, EMERGENCY, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, VK_ESCAPE.0 as u32);
            }
            self.screen = Some(SetWinEventHook(EVENT_SYSTEM_DESKTOPSWITCH, EVENT_SYSTEM_DESKTOPSWITCH, None, Some(on_screen_switch), 0, 0, WINEVENT_OUTOFCONTEXT));
        }
    }

    fn off(&mut self) {
        unsafe {
            let _ = UnregisterHotKey(None, EMERGENCY);
            for hook in [self.mouse.take(), self.keys.take()].into_iter().flatten() {
                let _ = UnhookWindowsHookEx(hook);
            }
            if let Some(hook) = self.screen.take() {
                let _ = UnhookWinEvent(hook);
            }
        }
    }

    // Windows silently removes a hook that was once too slow. If input went past us, set them again.
    fn check(&mut self) {
        let mut info = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        let missed = unsafe { GetLastInputInfo(&mut info) }.as_bool()
            && (info.dwTime.wrapping_sub(LAST_EVENT.load(SeqCst)) as i32) > 2000;
        if missed {
            self.off();
            self.on();
        }
    }
}

fn ours(injected: bool, extra: usize) -> bool {
    match TEST_COPY.load(SeqCst) {
        0 => !injected,
        n => injected && extra == TEST_MARK + n as usize,
    }
}

unsafe extern "system" fn on_mouse(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        LAST_EVENT.store(GetTickCount(), SeqCst);
        if code == HC_ACTION as i32 {
            let e = &*(lp.0 as *const MSLLHOOKSTRUCT);
            if let Some(input) = INPUT.get().filter(|_| ours(e.flags & LLMHF_INJECTED != 0, e.dwExtraInfo)) {
                let desk = &input.desk;
                let high = (e.mouseData >> 16) as u16;
                let extra = if high == 2 { 4 } else { 3 };
                let take = match wp.0 as u32 {
                    WM_MOUSEMOVE => desk.own_move((e.pt.x, e.pt.y)),
                    WM_LBUTTONDOWN => desk.own_button(0, true),
                    WM_LBUTTONUP => desk.own_button(0, false),
                    WM_RBUTTONDOWN => desk.own_button(1, true),
                    WM_RBUTTONUP => desk.own_button(1, false),
                    WM_MBUTTONDOWN => desk.own_button(2, true),
                    WM_MBUTTONUP => desk.own_button(2, false),
                    WM_XBUTTONDOWN => desk.own_button(extra, true),
                    WM_XBUTTONUP => desk.own_button(extra, false),
                    WM_MOUSEWHEEL => desk.own_wheel(false, high as i16),
                    WM_MOUSEHWHEEL => desk.own_wheel(true, high as i16),
                    _ => false,
                };
                if take {
                    return LRESULT(1);
                }
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }
}

unsafe extern "system" fn on_key(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        LAST_EVENT.store(GetTickCount(), SeqCst);
        if code == HC_ACTION as i32 {
            let e = &*(lp.0 as *const KBDLLHOOKSTRUCT);
            if let Some(input) = INPUT.get().filter(|_| ours(e.flags.contains(LLKHF_INJECTED), e.dwExtraInfo)) {
                let down = matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
                if input.desk.own_key(e.vkCode as u8, e.scanCode, e.flags.contains(LLKHF_EXTENDED), down) {
                    return LRESULT(1);
                }
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }
}

unsafe extern "system" fn on_screen_switch(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    if let Some(input) = INPUT.get() {
        input.desk.interrupted();
        input.desk.hands.job(Job::Retry);
    }
}

// ---- Hiding the mouse while it is on the other computer ----

// A tiny, nearly invisible window under the parked mouse, whose mouse picture is "nothing".
// If the app ever closes, the window goes with it and the mouse is back.
unsafe fn make_cover() -> HWND {
    unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        unsafe {
            if msg == WM_SETCURSOR {
                SetCursor(None);
                return LRESULT(1);
            }
            DefWindowProcW(h, msg, wp, lp)
        }
    }
    unsafe {
        let module: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class = w!("DeskbridgeCover");
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(proc),
            hInstance: module,
            lpszClassName: class,
            ..Default::default()
        });
        let style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let h = CreateWindowExW(style, class, w!(""), WS_POPUP, 0, 0, COVER, COVER, None, None, Some(module), None).unwrap_or_default();
        let _ = SetLayeredWindowAttributes(h, COLORREF(0), 1, LWA_ALPHA);
        h
    }
}

fn click_takes_keys(cover: HWND, on: bool) {
    unsafe {
        let style = GetWindowLongPtrW(cover, GWL_EXSTYLE);
        let no = WS_EX_NOACTIVATE.0 as isize;
        SetWindowLongPtrW(cover, GWL_EXSTYLE, if on { style & !no } else { style | no });
    }
}

fn is_admin(process: HANDLE) -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let (mut info, mut size) = (TOKEN_ELEVATION::default(), 0);
        let ok = GetTokenInformation(token, TokenElevation, Some((&raw mut info).cast()), size_of::<TOKEN_ELEVATION>() as u32, &mut size).is_ok();
        let _ = CloseHandle(token);
        ok && info.TokenIsElevated != 0
    }
}

// Windows shows a normal app no keys while an administrator window is in front.
fn hides_keys(window: HWND) -> bool {
    unsafe {
        let mut id = 0;
        if window.is_invalid() || GetWindowThreadProcessId(window, Some(&mut id)) == 0 || is_admin(GetCurrentProcess()) {
            return false;
        }
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id) else { return false };
        let admin = is_admin(process);
        let _ = CloseHandle(process);
        admin
    }
}

// Covers the middle of the screen and says where the mouse must be parked.
unsafe fn hide_mouse(cover: HWND) -> Option<(i32, i32)> {
    unsafe {
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        let at = (at.x, at.y);
        // The middle of the screen leaves room to measure movement in every direction.
        let list = monitors();
        let m = list.iter().find(|m| at.0 >= m.left && at.0 < m.right && at.1 >= m.top && at.1 < m.bottom).or(list.first());
        let m = m?;
        let (x, y) = ((m.left + m.right) / 2, (m.top + m.bottom) / 2);
        let _ = SetWindowPos(cover, Some(HWND_TOPMOST), x - COVER / 2, y - COVER / 2, COVER, COVER, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        Some((x, y))
    }
}

// ---- Doing things on this computer ----

fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn each(h: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        unsafe {
            let list = &mut *(out.0 as *mut Vec<Monitor>);
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if GetMonitorInfoW(h, &mut info).as_bool() {
                let (mut dpi, mut dpi_y) = (96, 96);
                let _ = GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
                let r = info.rcMonitor;
                list.push(Monitor { left: r.left, top: r.top, right: r.right, bottom: r.bottom, dpi });
            }
            true.into()
        }
    }
    let mut list: Vec<Monitor> = Vec::new();
    unsafe { let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut list as *mut _ as isize)); }
    list
}

fn mouse_job(dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) -> Job {
    let mi = MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, ..Default::default() };
    Job::Mouse(mi)
}

fn make(input: INPUT) -> bool {
    unsafe { SendInput(&[input], size_of::<INPUT>() as i32) == 1 }
}

fn make_mouse(mi: MOUSEINPUT) -> bool {
    make(INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi } })
}

fn do_jobs(todo: Receiver<Job>, engine: Weak<Engine>) {
    // Releases that Windows refused (lock screen, administrator question). Tried again later, so no key stays stuck.
    let mut owed: Vec<Job> = Vec::new();
    for job in todo {
        match job {
            Job::MoveTo(x, y) => {
                make_move(x, y);
            }
            Job::Mouse(mi) => {
                let up = [MOUSEEVENTF_LEFTUP, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_XUP].contains(&mi.dwFlags);
                if !make_mouse(mi) && up {
                    owed.push(job);
                }
            }
            Job::Key { scan, extended, vk, down } => {
                owed.retain(|o| !matches!(o, Job::Key { scan: s, extended: e, vk: v, .. } if (*s, *e, *v) == (scan, extended, vk)));
                if !make_key(scan, extended, vk, down) && !down {
                    owed.push(job);
                }
            }
            Job::Save(rev, side) => {
                if let Some(engine) = engine.upgrade() {
                    engine.save_layout(rev, side);
                }
            }
            Job::Retry => owed.retain(|o| match *o {
                Job::Key { scan, extended, vk, down } => !make_key(scan, extended, vk, down),
                Job::Mouse(mi) => !make_mouse(mi),
                _ => false,
            }),
            Job::Finished(done) => {
                let _ = done.send(());
            }
        }
    }
}

fn make_move(x: i32, y: i32) -> bool {
    let (left, top, w, h) = unsafe {
        (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN), GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN))
    };
    // Windows wants 0 to 65535 across all screens. Aim for the middle of the pixel.
    let part = |v: i32, size: i32| ((v as i64 * 65536 + 32768) / size.max(1) as i64) as i32;
    let job = mouse_job(part(x - left, w), part(y - top, h), 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK);
    matches!(job, Job::Mouse(mi) if make_mouse(mi))
}

fn make_key(scan: u8, extended: bool, vk: u8, down: bool) -> bool {
    // Keys go by their place on the keyboard, so this computer's own language is used.
    // A few keys share or lack a place number and must go by name: Pause, Num Lock, right Shift, media keys.
    let by_name = scan == 0 || matches!(vk, 0x13 | 0x90 | 0xA1 | 0x2C | 0xA6..=0xB7);
    let mut flags = if by_name { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_SCANCODE };
    if extended && !matches!(vk, 0x90 | 0xA1) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    let ki = KEYBDINPUT { wVk: VIRTUAL_KEY(if by_name { vk as u16 } else { 0 }), wScan: scan as u16, dwFlags: flags, ..Default::default() };
    make(INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } })
}

impl WinHands {
    fn job(&self, job: Job) {
        let _ = self.jobs.send(job);
    }
    fn post(&self, msg: u32) {
        unsafe { let _ = PostThreadMessageW(self.thread.load(SeqCst), msg, WPARAM(0), LPARAM(0)); }
    }
}

impl Hands for WinHands {
    fn monitors(&self) -> Vec<Monitor> {
        monitors()
    }

    fn cursor(&self) -> (i32, i32) {
        let mut p = POINT::default();
        unsafe { let _ = GetCursorPos(&mut p); }
        (p.x, p.y)
    }

    fn mouse_is_trapped(&self) -> bool {
        let mut r = RECT::default();
        unsafe {
            GetClipCursor(&mut r).is_ok()
                && (r.right - r.left < GetSystemMetrics(SM_CXVIRTUALSCREEN) || r.bottom - r.top < GetSystemMetrics(SM_CYVIRTUALSCREEN))
        }
    }

    fn is_down(&self, vk: u8) -> bool {
        unsafe { GetAsyncKeyState(vk as i32) < 0 }
    }

    fn move_to(&self, x: i32, y: i32) {
        self.job(Job::MoveTo(x, y));
    }

    fn button(&self, which: u8, down: bool) {
        let (flags, data) = match (which, down) {
            (0, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (0, false) => (MOUSEEVENTF_LEFTUP, 0),
            (1, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (1, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (2, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (2, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (n, true) => (MOUSEEVENTF_XDOWN, n as i32 - 2),
            (n, false) => (MOUSEEVENTF_XUP, n as i32 - 2),
        };
        self.job(mouse_job(0, 0, data, flags));
    }

    fn wheel(&self, sideways: bool, amount: i16) {
        self.job(mouse_job(0, 0, amount as i32, if sideways { MOUSEEVENTF_HWHEEL } else { MOUSEEVENTF_WHEEL }));
    }

    fn key(&self, scan: u8, extended: bool, vk: u8, down: bool) {
        self.job(Job::Key { scan, extended, vk, down });
    }

    fn show_mode(&self, _: Mode, at: Option<(i32, i32)>) {
        if at.is_some() {
            *self.at.lock().unwrap() = at;
        }
        self.post(UPDATE);
    }

    fn save_layout(&self, rev: u32, side: Side) {
        self.job(Job::Save(rev, side));
    }
}
