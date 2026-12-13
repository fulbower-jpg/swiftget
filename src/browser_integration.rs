use std::path::{Path, PathBuf};

pub const HOST_NAME: &str = "com.swiftget.host";
pub const EXTENSION_ID: &str = "omhegfoodfdkjlejdkibljilhcnmdlgb";

const EMBEDDED_EXT: &[(&str, &[u8])] = &[
    ("manifest.json", include_bytes!("../extension/manifest.json")),
    ("common.js", include_bytes!("../extension/common.js")),
    ("background.js", include_bytes!("../extension/background.js")),
    ("popup.html", include_bytes!("../extension/popup.html")),
    ("popup.js", include_bytes!("../extension/popup.js")),
    ("options.html", include_bytes!("../extension/options.html")),
    ("options.js", include_bytes!("../extension/options.js")),
    ("icons/16.png", include_bytes!("../extension/icons/16.png")),
    ("icons/32.png", include_bytes!("../extension/icons/32.png")),
    ("icons/48.png", include_bytes!("../extension/icons/48.png")),
    ("icons/128.png", include_bytes!("../extension/icons/128.png")),
];

pub fn app_data_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("SwiftGet")
}

pub fn extension_folder() -> PathBuf {
    app_data_dir().join("extension")
}

pub fn register_native_host(exe_path: &Path) {
    let dir = app_data_dir().join("native");
    let _ = std::fs::create_dir_all(&dir);
    let manifest_path = dir.join(format!("{}.json", HOST_NAME));

    let manifest = serde_json::json!({
        "name": HOST_NAME,
        "description": "SwiftGet download manager",
        "path": exe_path.to_string_lossy(),
        "type": "stdio",
        "allowed_origins": [format!("chrome-extension://{}/", EXTENSION_ID)]
    });
    if let Ok(json) = serde_json::to_string_pretty(&manifest) {
        let _ = std::fs::write(&manifest_path, json);
    }

    #[cfg(windows)]
    {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let keys = [
            format!(r"Software\Google\Chrome\NativeMessagingHosts\{}", HOST_NAME),
            format!(r"Software\Microsoft\Edge\NativeMessagingHosts\{}", HOST_NAME),
            format!(r"Software\BraveSoftware\Brave-Browser\NativeMessagingHosts\{}", HOST_NAME),
        ];
        let val = manifest_path.to_string_lossy().to_string();
        for sub in &keys {
            if let Ok((k, _)) = hkcu.create_subkey(sub) {
                let _ = k.set_value("", &val);
            }
        }
    }
}

pub fn unpack_extension() -> std::io::Result<PathBuf> {
    let target = extension_folder();
    if target.exists() {
        let _ = std::fs::remove_dir_all(&target);
    }
    for (rel, bytes) in EMBEDDED_EXT {
        let dest = target.join(rel);
        if let Some(p) = dest.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::fs::write(dest, bytes)?;
    }
    Ok(target)
}

#[cfg(windows)]
pub fn is_startup_enabled() -> bool {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    if let Ok(k) = hkcu.open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run") {
        let val: Result<String, _> = k.get_value("SwiftGet");
        return val.is_ok();
    }
    false
}

#[cfg(not(windows))]
pub fn is_startup_enabled() -> bool {
    false
}

#[cfg(windows)]
pub fn set_startup(on: bool) {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_WRITE};
    use winreg::RegKey;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    if let Ok(k) = hkcu.open_subkey_with_flags(r"Software\Microsoft\Windows\CurrentVersion\Run", KEY_WRITE) {
        if on {
            if let Ok(exe) = std::env::current_exe() {
                let cmd = format!("\"{}\" --tray", exe.to_string_lossy());
                let _ = k.set_value("SwiftGet", &cmd);
            }
        } else {
            let _ = k.delete_value("SwiftGet");
        }
    }
}

#[cfg(not(windows))]
pub fn set_startup(_on: bool) {}
