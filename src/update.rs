// The Update button: fetches the newest Deskbridge.exe from its GitHub page. Only when the button is pressed.
use crate::install::{self, Version};
use crate::ui::{alert_later, busy_updating};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::{fs, io};
use windows::Win32::Networking::WinHttp::*;
use windows::core::{HSTRING, PCWSTR, w};

const SERVER: PCWSTR = w!("api.github.com");
const FILES: &str = "/repos/m7am4/Deskbridge/contents/";
const MAX_SIZE: usize = 30 << 20;

struct Handle(*mut c_void);
impl Handle {
    fn new(h: *mut c_void) -> io::Result<Handle> {
        if h.is_null() { Err(io::Error::last_os_error()) } else { Ok(Handle(h)) }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { let _ = WinHttpCloseHandle(self.0); }
    }
}

// Always encrypted, and Windows checks that it really is GitHub that answers. Nothing about this computer is sent.
fn fetch(file: &str) -> io::Result<Vec<u8>> {
    unsafe {
        let none = PCWSTR::null();
        let session = Handle::new(WinHttpOpen(w!("Deskbridge"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, none, none, 0))?;
        WinHttpSetTimeouts(session.0, 8000, 8000, 10000, 15000)?;
        let server = Handle::new(WinHttpConnect(session.0, SERVER, 443, 0))?;
        let path = HSTRING::from(format!("{FILES}{file}?ref=main"));
        let request = Handle::new(WinHttpOpenRequest(server.0, w!("GET"), &path, none, none, std::ptr::null(), WINHTTP_FLAG_SECURE))?;
        let ask: Vec<u16> = "Accept: application/vnd.github.raw+json\r\nCache-Control: no-cache".encode_utf16().collect();
        WinHttpSendRequest(request.0, Some(&ask), None, 0, 0, 0)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())?;
        let (mut code, mut size) = (0u32, 4u32);
        WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, none, Some((&raw mut code).cast()), &mut size, std::ptr::null_mut())?;
        if code != 200 {
            return Err(io::Error::other(format!("GitHub answered {code}")));
        }
        let mut all = Vec::new();
        let mut piece = vec![0u8; 64 * 1024];
        loop {
            let mut got = 0;
            WinHttpReadData(request.0, piece.as_mut_ptr().cast(), piece.len() as u32, &mut got)?;
            if got == 0 {
                return Ok(all);
            }
            all.extend_from_slice(&piece[..got as usize]);
            if all.len() > MAX_SIZE {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
    }
}

fn version_in(text: &str) -> Option<Version> {
    let line = text.lines().find_map(|l| l.trim().strip_prefix("version = \""))?;
    let mut n = line.split('"').next()?.split('.').map(|p| p.parse::<u16>().ok());
    Some((n.next()??, n.next()??, n.next()??))
}

fn folder() -> PathBuf {
    std::env::temp_dir().join("Deskbridge-update")
}

// The downloaded file has done its job once the installed one runs.
pub fn tidy() {
    let _ = fs::remove_file(folder().join("Deskbridge.exe"));
    let _ = fs::remove_dir(folder());
}

pub enum Found {
    Nothing,
    New(Version),
}

fn look() -> io::Result<Found> {
    let text = String::from_utf8(fetch("Cargo.toml")?).map_err(|_| io::ErrorKind::InvalidData)?;
    let newest = version_in(&text).ok_or(io::ErrorKind::InvalidData)?;
    Ok(if newest > install::my_version() { Found::New(newest) } else { Found::Nothing })
}

// Saves the new program and starts it. It closes this one, takes its place and opens again.
fn get(newest: Version) -> io::Result<()> {
    let data = fetch("App/Deskbridge.exe")?;
    if !data.starts_with(b"MZ") {
        return Err(io::ErrorKind::InvalidData.into());
    }
    fs::create_dir_all(folder())?;
    let file = folder().join("Deskbridge.exe");
    fs::write(&file, data)?;
    if install::version_of(&file) != Some(newest) {
        tidy();
        return Err(io::Error::other("the file is not complete"));
    }
    install::open(&file, Some("--update"))
}

static BUSY: AtomicBool = AtomicBool::new(false);

pub fn busy() -> bool {
    BUSY.load(SeqCst)
}

// Off the window's thread, because the internet may be slow. The answer is shown by the window.
fn work(job: impl FnOnce() -> Option<Answer> + Send + 'static) {
    if BUSY.swap(true, SeqCst) {
        return;
    }
    busy_updating();
    std::thread::spawn(move || {
        let answer = job();
        BUSY.store(false, SeqCst);
        match answer {
            Some(answer) => alert_later(answer),
            None => busy_updating(),
        }
    });
}

pub enum Answer {
    Say(String),
    Offer(Version, String),
}

fn failed(e: io::Error) -> Answer {
    Answer::Say(format!("Deskbridge could not reach its GitHub page. Nothing was changed.\n\nCheck the internet connection and try again.\n\n{e}"))
}

pub fn check() {
    work(|| {
        let mine = install::show(install::my_version());
        Some(match look() {
            Ok(Found::Nothing) => Answer::Say(format!("You have the newest version, {mine}.")),
            Ok(Found::New(v)) => Answer::Offer(v, format!(
                "Update Deskbridge from {mine} to {}?\n\nIt is downloaded from the Deskbridge page on GitHub. Deskbridge closes for a moment and opens again. Your pairing and settings are kept.",
                install::show(v)
            )),
            Err(e) => failed(e),
        })
    });
}

pub fn download(newest: Version) {
    work(move || get(newest).err().map(failed));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_is_read_from_the_project_file() {
        assert_eq!(version_in(include_str!("../Cargo.toml")), Some(install::my_version()));
        assert_eq!(version_in("version = \"1.2\""), None);
        assert_eq!(version_in("<html>"), None);
    }

    // Uses the internet. Run with: cargo test newest -- --ignored
    #[test]
    #[ignore]
    fn the_newest_version_can_be_fetched() {
        assert!(version_in(&String::from_utf8(fetch("Cargo.toml").unwrap()).unwrap()).is_some());
        let exe = fetch("App/Deskbridge.exe").unwrap();
        assert!(exe.starts_with(b"MZ") && exe.len() > 500_000);
        assert!(fetch("missing").unwrap_err().to_string().contains("404"));
    }
}
