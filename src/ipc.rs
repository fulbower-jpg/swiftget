use std::io::Write;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, Instant};

pub const PIPE_PATH: &str = r"\\.\pipe\SwiftGet.Pipe";

pub fn send(line: &str, timeout_ms: u64) -> bool {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        match std::fs::OpenOptions::new().write(true).open(PIPE_PATH) {
            Ok(mut file) => {
                if file.write_all(line.as_bytes()).is_ok()
                    && file.write_all(b"\n").is_ok()
                    && file.flush().is_ok()
                {
                    return true;
                }
                return false;
            }
            Err(_) => {
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

pub fn is_running() -> bool {
    std::fs::OpenOptions::new().write(true).open(PIPE_PATH).is_ok()
}

#[cfg(windows)]
pub fn spawn_pipe_server(
    tx: std::sync::mpsc::Sender<String>,
    target_hwnd: std::sync::Arc<AtomicIsize>,
    wake_msg: u32,
) {
    std::thread::Builder::new()
        .name("SwiftGet pipe".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(r) => r,
                Err(_) => return,
            };
            rt.block_on(async move {
                use tokio::io::{AsyncBufReadExt, BufReader};
                use tokio::net::windows::named_pipe::ServerOptions;
                use windows_sys::Win32::Foundation::HWND;
                use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

                loop {
                    let server = match ServerOptions::new().create(PIPE_PATH) {
                        Ok(s) => s,
                        Err(_) => {
                            tokio::time::sleep(Duration::from_millis(300)).await;
                            continue;
                        }
                    };
                    if server.connect().await.is_err() {
                        continue;
                    }
                    let mut reader = BufReader::new(server);
                    let mut line = String::new();
                    loop {
                        line.clear();
                        match reader.read_line(&mut line).await {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                let trimmed = line.trim_end_matches(&['\r', '\n'][..]).to_string();
                                if !trimmed.is_empty() {
                                    let _ = tx.send(trimmed);
                                    let h = target_hwnd.load(Ordering::Relaxed);
                                    if h != 0 {
                                        unsafe {
                                            PostMessageW(h as HWND, wake_msg, 0, 0);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            });
        })
        .ok();
}

#[cfg(not(windows))]
pub fn spawn_pipe_server(
    _tx: std::sync::mpsc::Sender<String>,
    _target_hwnd: std::sync::Arc<AtomicIsize>,
    _wake_msg: u32,
) {
}
