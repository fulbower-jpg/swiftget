use crate::ipc;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use swiftget::engine::MagnetLink;

#[derive(Deserialize)]
struct HostReq {
    cmd: Option<String>,
    url: Option<String>,
    referer: Option<String>,
    cookie: Option<String>,
    #[serde(rename = "userAgent")]
    user_agent: Option<String>,
}

#[derive(Serialize)]
struct HostResp {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    running: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Serialize)]
struct PipeAddMsg<'a> {
    cmd: &'static str,
    url: &'a str,
    referer: &'a str,
    cookie: &'a str,
    #[serde(rename = "userAgent")]
    user_agent: &'a str,
}

pub fn is_host_launch(args: &[String]) -> bool {
    args.iter().any(|a| {
        a == "--native-host"
            || a.len() >= 19 && a[..19].eq_ignore_ascii_case("chrome-extension://")
    })
}

pub fn run() -> i32 {
    let mut stdin = std::io::stdin().lock();
    let mut stdout = std::io::stdout().lock();

    loop {
        let mut hdr = [0u8; 4];
        if stdin.read_exact(&mut hdr).is_err() {
            return 0;
        }
        let len = i32::from_le_bytes(hdr);
        if len <= 0 || len > 4 * 1024 * 1024 {
            return 1;
        }
        let mut body = vec![0u8; len as usize];
        if stdin.read_exact(&mut body).is_err() {
            return 0;
        }

        let req = serde_json::from_slice::<HostReq>(&body).ok();
        let resp = handle(req);
        let out = serde_json::to_vec(&resp).unwrap_or_else(|_| b"{\"ok\":false}".to_vec());
        if stdout.write_all(&(out.len() as i32).to_le_bytes()).is_err()
            || stdout.write_all(&out).is_err()
            || stdout.flush().is_err()
        {
            return 1;
        }
    }
}

fn handle(req: Option<HostReq>) -> HostResp {
    let req = match req {
        Some(r) => r,
        None => {
            return HostResp {
                ok: false,
                version: None,
                running: None,
                error: Some("Invalid JSON request.".into()),
            }
        }
    };
    let cmd = req.cmd.as_deref().unwrap_or("");
    match cmd {
        "ping" => HostResp {
            ok: true,
            version: Some("2.0"),
            running: Some(ipc::is_running()),
            error: None,
        },
        "show" => {
            if !ensure_running() {
                return err("Could not start SwiftGet.");
            }
            let sent = ipc::send("SHOW", 3000);
            HostResp {
                ok: sent,
                version: None,
                running: None,
                error: if sent { None } else { Some("SwiftGet did not answer.".into()) },
            }
        }
        "add" => {
            let url = req.url.as_deref().unwrap_or("").trim();
            let valid = MagnetLink::is_magnet(url)
                || url::Url::parse(url)
                    .map(|u| u.scheme() == "http" || u.scheme() == "https")
                    .unwrap_or(false);
            if !valid {
                return err("Not an http(s) or magnet link.");
            }
            if !ensure_running() {
                return err("Could not start SwiftGet.");
            }
            let msg = PipeAddMsg {
                cmd: "add",
                url,
                referer: req.referer.as_deref().unwrap_or(""),
                cookie: req.cookie.as_deref().unwrap_or(""),
                user_agent: req.user_agent.as_deref().unwrap_or(""),
            };
            let line = serde_json::to_string(&msg).unwrap_or_default();
            let sent = ipc::send(&line, 3000);
            HostResp {
                ok: sent,
                version: None,
                running: None,
                error: if sent { None } else { Some("SwiftGet did not answer.".into()) },
            }
        }
        _ => err("Unknown command."),
    }
}

fn err(msg: &str) -> HostResp {
    HostResp {
        ok: false,
        version: None,
        running: None,
        error: Some(msg.into()),
    }
}

fn ensure_running() -> bool {
    if ipc::is_running() {
        return true;
    }
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return false,
    };
    if std::process::Command::new(exe).arg("--tray").spawn().is_err() {
        return false;
    }
    for _ in 0..40 {
        std::thread::sleep(std::time::Duration::from_millis(250));
        if ipc::is_running() {
            return true;
        }
    }
    false
}
