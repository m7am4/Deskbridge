#![windows_subsystem = "windows"]
mod admin;
mod ui;

use deskbridge_core::{engine::Options, store};
use std::net::Ipv4Addr;
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::w;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).map(String::as_str);

    // The short-lived administrator helper. It takes no paths or names from outside.
    if arg(0) == Some("--admin") {
        std::process::exit(admin::run(arg(1).unwrap_or("")));
    }

    // Two copies on one PC, for testing only: Deskbridge.exe --test 1   and   --test 2
    if let (Some("--test"), Some(n)) = (arg(0), arg(1).and_then(|n| n.parse::<u16>().ok())) {
        deskbridge_core::input::TEST_COPY.store(n as u32, std::sync::atomic::Ordering::SeqCst);
        let options = Options {
            name: format!("Test computer {n}"),
            bind: Ipv4Addr::LOCALHOST,
            ports: vec![47820u16.saturating_add(n)],
            discovery: false,
            ..Options::default()
        };
        return ui::run(&std::env::temp_dir().join(format!("Deskbridge-test-{n}")), options, true);
    }

    let _one = unsafe { CreateMutexW(None, false, w!("Local\\Deskbridge-running")) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return ui::show_running_copy();
    }
    ui::run(&store::default_dir(), Options::default(), false);
}
