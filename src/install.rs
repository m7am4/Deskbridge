// The downloaded file is its own installer. Opened from anywhere, it puts itself in one fixed place,
// or replaces the older version there. Settings and pairing live elsewhere and are not touched.
use crate::{admin, startup};
use deskbridge_core::{APP_NAME, net, store};
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{fs, io};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, IPersistFile};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::{CreateMutexW, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{GUID, HSTRING, Interface, PCWSTR, w};

const LIST_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Deskbridge");
pub type Version = (u16, u16, u16);

#[derive(Debug, PartialEq)]
enum Plan {
    Install,
    Update,
    OpenInstalled,
}

fn plan(installed: Option<Version>, mine: Version) -> Plan {
    match installed {
        None => Plan::Install,
        Some(v) if v < mine => Plan::Update,
        Some(_) => Plan::OpenInstalled,
    }
}

pub fn my_version() -> Version {
    let mut n = env!("CARGO_PKG_VERSION").split('.').map(|p| p.parse().unwrap_or(0));
    (n.next().unwrap_or(0), n.next().unwrap_or(0), n.next().unwrap_or(0))
}

pub fn version_of(exe: &Path) -> Option<Version> {
    let path = HSTRING::from(exe.as_os_str());
    unsafe {
        let size = GetFileVersionInfoSizeW(&path, None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(&path, None, size, data.as_mut_ptr().cast()).ok()?;
        let (mut at, mut len) = (std::ptr::null_mut(), 0u32);
        if !VerQueryValueW(data.as_ptr().cast(), w!("\\"), &mut at, &mut len).as_bool() || (len as usize) < size_of::<VS_FIXEDFILEINFO>() {
            return None;
        }
        let v = at.cast::<VS_FIXEDFILEINFO>().read_unaligned();
        Some(((v.dwFileVersionMS >> 16) as u16, v.dwFileVersionMS as u16, (v.dwFileVersionLS >> 16) as u16))
    }
}

fn home() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Programs").join(APP_NAME))
}

fn same_file(a: &Path, b: &Path) -> bool {
    matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

fn ask(text: &str, style: MESSAGEBOX_STYLE) -> bool {
    unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(APP_NAME), style | MB_SETFOREGROUND) == IDYES }
}

pub fn show(v: Version) -> String {
    format!("{}.{}.{}", v.0, v.1, v.2)
}

pub fn open(exe: &Path, arg: Option<&str>) -> io::Result<()> {
    std::process::Command::new(exe).args(arg).current_dir(exe.parent().unwrap_or(exe)).spawn().map(|_| ())
}

// True when this process has nothing more to do.
// agreed: the Update button already asked.
pub fn at_start(agreed: bool) -> bool {
    let (Ok(me), Some(home)) = (std::env::current_exe(), home()) else { return false };
    let target = home.join("Deskbridge.exe");
    if same_file(&me, &target) {
        return false;
    }
    let _one = unsafe { CreateMutexW(None, false, w!("Local\\Deskbridge-installing")) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return true;
    }
    let installed = version_of(&target);
    let first = match plan(installed, my_version()) {
        Plan::OpenInstalled => return open(&target, None).is_ok(),
        Plan::Install => {
            if !ask("Install Deskbridge on this computer?\n\nYes: install it, with a shortcut on the desktop.\nNo: open it just this once.\n\nPairing and settings you already have are kept.", MB_YESNO | MB_ICONQUESTION) {
                return false;
            }
            true
        }
        Plan::Update => {
            let text = format!("Update Deskbridge from {} to {}?\n\nYour pairing and settings are kept.", show(installed.unwrap_or_default()), show(my_version()));
            if !agreed && !ask(&text, MB_YESNO | MB_ICONQUESTION) {
                return open(&target, None).is_ok();
            }
            false
        }
    };
    if !close_running() {
        ask("Deskbridge is still open and did not close.\n\nRight-click its icon next to the clock, choose Quit, then open this file again. Nothing was changed.", MB_ICONWARNING);
        return true;
    }
    if let Err(e) = put(&me, &target) {
        ask(&format!("Deskbridge could not be installed. Nothing was changed.\n\n{e}"), MB_ICONERROR);
        if !first {
            let _ = open(&target, None);
        }
        return !first;
    }
    let _com = net::Com::start();
    if first {
        shortcut(&FOLDERID_Desktop, &target);
    }
    shortcut(&FOLDERID_Programs, &target);
    startup::follow(&target);
    list_app(&target);
    // A new place needs its own firewall permission, so the app asks for it once more if it is missing.
    open(&target, Some("--installed")).is_ok()
}

// Asks a running copy to end the normal way: it gives the mouse back and finishes its files first.
fn close_running() -> bool {
    unsafe {
        for class in [w!("DeskbridgeTray"), w!("DeskbridgeMain")] {
            // A version before 0.5 has no tray window; its main window ends it.
            let Ok(h) = FindWindowW(class, &HSTRING::from(APP_NAME)) else { continue };
            let mut id = 0;
            GetWindowThreadProcessId(h, Some(&mut id));
            let Ok(process) = OpenProcess(PROCESS_SYNCHRONIZE, false, id) else { return false };
            let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            let ended = WaitForSingleObject(process, 8000) == WAIT_OBJECT_0;
            let _ = CloseHandle(process);
            return ended;
        }
    }
    true
}

// The new file is written completely before it takes the old one's place, so a failure leaves the old one working.
fn put(from: &Path, target: &Path) -> io::Result<()> {
    let folder = target.parent().ok_or(io::ErrorKind::NotFound)?;
    fs::create_dir_all(folder)?;
    let new = folder.join("Deskbridge.new");
    let mut result = fs::read(from).and_then(|data| fs::write(&new, data));
    if result.is_ok() {
        // A virus scanner may hold the old file for a moment.
        for _ in 0..20 {
            result = fs::rename(&new, target);
            if result.is_ok() {
                return result;
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    }
    let _ = fs::remove_file(&new);
    result
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let folder = PathBuf::from(String::from_utf16_lossy(path.as_wide()));
        CoTaskMemFree(Some(path.0 as *const _));
        Some(folder)
    }
}

fn shortcut(place: &GUID, exe: &Path) {
    let Some(file) = known_folder(place).map(|f| f.join("Deskbridge.lnk")) else { return };
    let make = || -> windows::core::Result<()> {
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_ALL)?;
            link.SetPath(&HSTRING::from(exe.as_os_str()))?;
            if let Some(folder) = exe.parent() {
                link.SetWorkingDirectory(&HSTRING::from(folder.as_os_str()))?;
            }
            link.SetDescription(w!("Share one mouse and keyboard"))?;
            link.cast::<IPersistFile>()?.Save(&HSTRING::from(file.as_os_str()), true)
        }
    };
    let _ = make();
}

// The entry in Windows Settings > Apps, for this user only.
fn list_app(exe: &Path) {
    let exe = exe.display().to_string();
    let kb = fs::metadata(&exe).map(|m| m.len() / 1024).unwrap_or(0) as u32;
    let texts = [
        (w!("DisplayName"), APP_NAME.to_string()),
        (w!("DisplayVersion"), show(my_version())),
        (w!("DisplayIcon"), exe.clone()),
        (w!("Publisher"), APP_NAME.to_string()),
        (w!("UninstallString"), format!("\"{exe}\" --uninstall")),
    ];
    unsafe {
        for (name, text) in texts {
            let text = HSTRING::from(text);
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, LIST_KEY, name, REG_SZ.0, Some(text.as_ptr().cast()), (text.len() as u32 + 1) * 2);
        }
        for (name, n) in [(w!("NoModify"), 1u32), (w!("NoRepair"), 1), (w!("EstimatedSize"), kb)] {
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, LIST_KEY, name, REG_DWORD.0, Some((&raw const n).cast()), 4);
        }
    }
}

pub fn uninstall() {
    if !ask("Remove Deskbridge from this computer?\n\nThe pairing is forgotten too. Files you received stay.\n\nWindows may ask you to confirm removing the firewall permission.", MB_YESNO | MB_ICONQUESTION) {
        return;
    }
    if !close_running() {
        ask("Deskbridge is still open. Right-click its icon next to the clock, choose Quit, then try again.", MB_ICONWARNING);
        return;
    }
    let _ = admin::ask(admin::NO_FIREWALL);
    let _ = startup::set(false);
    for place in [&FOLDERID_Desktop, &FOLDERID_Programs] {
        if let Some(folder) = known_folder(place) {
            let _ = fs::remove_file(folder.join("Deskbridge.lnk"));
        }
    }
    let _ = fs::remove_dir_all(store::default_dir());
    unsafe { let _ = RegDeleteTreeW(HKEY_CURRENT_USER, LIST_KEY); }
    if let Some(home) = home() {
        // A running program cannot delete its own file, but it can move it to the folder Windows cleans up.
        let _ = fs::rename(home.join("Deskbridge.exe"), std::env::temp_dir().join(format!("Deskbridge-removed-{}.exe", std::process::id())));
        let _ = fs::remove_dir(&home);
    }
    ask("Deskbridge is removed.", MB_ICONINFORMATION);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_newer_version_replaces() {
        assert_eq!(plan(None, (0, 6, 0)), Plan::Install);
        assert_eq!(plan(Some((0, 5, 9)), (0, 6, 0)), Plan::Update);
        assert_eq!(plan(Some((0, 6, 0)), (0, 6, 0)), Plan::OpenInstalled);
        assert_eq!(plan(Some((0, 10, 0)), (0, 9, 5)), Plan::OpenInstalled);
    }

    #[test]
    fn a_failed_copy_keeps_the_old_file() {
        let folder = std::env::temp_dir().join(format!("dkb-put-{}", std::process::id()));
        let target = folder.join("in").join("Deskbridge.exe");
        let new = folder.join("download.exe");
        fs::create_dir_all(&folder).unwrap();
        fs::write(&new, "one").unwrap();
        put(&new, &target).unwrap();
        fs::write(&new, "two").unwrap();
        put(&new, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"two");
        assert!(put(&folder.join("missing.exe"), &target).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"two");
        assert_eq!(fs::read_dir(target.parent().unwrap()).unwrap().count(), 1);
        fs::remove_dir_all(&folder).unwrap();
    }

    // The number in the file and the number in the code must be the same, or updates would loop or be skipped.
    #[test]
    fn the_resource_file_has_the_same_version() {
        let rc = include_str!("../res/app.rc");
        let (a, b, c) = my_version();
        assert!(rc.contains(&format!("FILEVERSION {a},{b},{c},0")) && rc.contains(&format!("\"FileVersion\", \"{a}.{b}.{c}\"")));
    }
}
