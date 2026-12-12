#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod browser_integration;
mod ipc;
mod native_host;
mod ui;

use std::path::Path;
use swiftget::engine::{DownloadManager, MagnetLink};

fn main() {
    let args: Vec<String> = std::env::args().collect();

    // Native messaging host launched by Chrome/Edge/Brave: headless stdin/stdout loop
    if native_host::is_host_launch(&args) {
        let code = native_host::run();
        std::process::exit(code);
    }

    // Single-instance check on Windows
    #[cfg(windows)]
    let _mutex_guard = {
        let (guard, already_running) = acquire_single_instance_mutex();
        if already_running {
            send_to_running_instance(&args);
            return;
        }
        Some(guard)
    };

    if let Ok(exe) = std::env::current_exe() {
        browser_integration::register_native_host(&exe);
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("Failed to create Tokio runtime");

    let mgr = {
        let _guard = rt.enter();
        DownloadManager::new(None)
    };

    ui::main_win::run(rt, mgr, args);
}

fn send_to_running_instance(args: &[String]) {
    let url = args.iter().skip(1).find(|a| {
        let low = a.to_ascii_lowercase();
        low.starts_with("http://")
            || low.starts_with("https://")
            || MagnetLink::is_magnet(a)
            || (low.ends_with(".torrent") && Path::new(a).exists())
    });
    match url {
        Some(u) => {
            ipc::send(&format!("ADD {}", u), 3000);
        }
        None => {
            ipc::send("SHOW", 3000);
        }
    }
}

#[cfg(windows)]
struct MutexGuard(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for MutexGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

#[cfg(windows)]
fn acquire_single_instance_mutex() -> (MutexGuard, bool) {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    let name: Vec<u16> = "SwiftGet.SingleInstance.Mutex\0".encode_utf16().collect();
    unsafe {
        let h = CreateMutexW(std::ptr::null(), 1, name.as_ptr());
        let exists = GetLastError() == ERROR_ALREADY_EXISTS;
        (MutexGuard(h), exists)
    }
}
