// Things that need the Windows "Do you want to allow this app" question.
use deskbridge_core::{firewall, net};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::core::{HSTRING, PCWSTR, w};

pub const FIREWALL: &str = "firewall";
pub const NO_FIREWALL: &str = "no-firewall";
pub const PRIVATE: &str = "private";

pub fn run(what: &str) -> i32 {
    let _com = net::Com::start();
    let result = match what {
        FIREWALL => firewall::allow_on_private(),
        NO_FIREWALL => firewall::remove_ours(true),
        PRIVATE => net::make_private(),
        _ => return 2,
    };
    if result.is_ok() { 0 } else { 1 }
}

// Starts this same program as administrator for one job and waits for it.
pub fn ask(what: &str) -> Result<(), &'static str> {
    let exe = std::env::current_exe().map_err(|_| "Could not find the Deskbridge file.")?;
    let (exe, args) = (HSTRING::from(exe.as_os_str()), HSTRING::from(format!("--admin {what}")));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info).map_err(|_| "Nothing was changed, because the administrator question was answered with No.")?;
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        if code == 0 { Ok(()) } else { Err("Windows refused the change. A work, school or security program may control this setting.") }
    }
}
