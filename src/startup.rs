// "Start with Windows": one value in this user's own Run list. No administrator needed.
use std::sync::atomic::{AtomicU8, Ordering::SeqCst};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::*;
use windows::core::{HSTRING, PCWSTR, w};

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
// Task Manager keeps its own on/off mark here.
const APPROVED: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
const NAME: PCWSTR = w!("Deskbridge");

// 0 = the real registry. Test copies only remember it: 1 = off, 2 = on.
static PRETEND: AtomicU8 = AtomicU8::new(0);

pub fn only_pretend() {
    PRETEND.store(1, SeqCst);
}

fn quoted_exe() -> Option<String> {
    Some(format!("\"{}\"", std::env::current_exe().ok()?.to_str()?))
}

fn points_here(value: &str, exe: &str) -> bool {
    let (value, exe) = (value.trim().to_lowercase(), exe.to_lowercase());
    value.strip_prefix(&exe).is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
}

fn read(key: PCWSTR, kind: REG_ROUTINE_FLAGS) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; 4096];
    let mut size = buf.len() as u32;
    let code = unsafe { RegGetValueW(HKEY_CURRENT_USER, key, NAME, kind, None, Some(buf.as_mut_ptr().cast()), Some(&mut size)) };
    buf.truncate(size as usize);
    (code == ERROR_SUCCESS).then_some(buf)
}

pub fn enabled() -> bool {
    match PRETEND.load(SeqCst) {
        0 => {}
        n => return n == 2,
    }
    let Some(exe) = quoted_exe() else { return false };
    let Some(raw) = read(RUN, RRF_RT_REG_SZ) else { return false };
    let wide: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
    let turned_off = read(APPROVED, RRF_RT_REG_BINARY).is_some_and(|b| b.first().is_some_and(|n| n % 2 == 1));
    points_here(&String::from_utf16_lossy(&wide), &exe) && !turned_off
}

// After installing: an existing "Start with Windows" starts the installed copy from now on.
pub fn follow(exe: &std::path::Path) {
    if read(RUN, RRF_RT_REG_SZ).is_some() {
        let _ = write(&format!("\"{}\"", exe.display()));
    }
}

fn write(quoted: &str) -> Result<(), String> {
    let line = HSTRING::from(format!("{quoted} --tray"));
    let bytes = (line.len() as u32 + 1) * 2;
    done(unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, RUN, NAME, REG_SZ.0, Some(line.as_ptr().cast()), bytes) })
}

pub fn set(on: bool) -> Result<(), String> {
    if PRETEND.load(SeqCst) != 0 {
        PRETEND.store(1 + on as u8, SeqCst);
        return Ok(());
    }
    let gone = |key| match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key, NAME) } {
        ERROR_FILE_NOT_FOUND => Ok(()),
        code => done(code),
    };
    if !on {
        return gone(RUN);
    }
    let exe = quoted_exe().ok_or("Could not find the Deskbridge file.")?;
    write(&exe)?;
    gone(APPROVED)
}

fn done(code: WIN32_ERROR) -> Result<(), String> {
    if code == ERROR_SUCCESS { Ok(()) } else { Err(format!("Windows did not save this setting (error {}).", code.0)) }
}

#[cfg(test)]
mod tests {
    use super::points_here;

    #[test]
    fn only_this_exe_counts() {
        let exe = "\"C:\\Apps\\Deskbridge.exe\"";
        assert!(points_here("\"c:\\apps\\deskbridge.exe\" --tray", exe));
        assert!(points_here(exe, exe));
        assert!(!points_here("\"C:\\Old\\Deskbridge.exe\" --tray", exe));
        assert!(!points_here("", exe));
    }
}
