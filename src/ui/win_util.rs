#![allow(non_snake_case)]

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DeleteDC,
    DeleteObject, DrawTextW, FillRect, GetDC, GetDeviceCaps, ReleaseDC, SelectObject, SetBkMode,
    SetTextColor, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER, DT_SINGLELINE, DT_VCENTER,
    FF_DONTCARE, FW_BOLD, FW_NORMAL, HBITMAP, HDC, HFONT, LOGPIXELSY, OUT_DEFAULT_PRECIS,
    TRANSPARENT,
};
use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, GetWindowTextLengthW, GetWindowTextW, MessageBoxW, SendMessageW,
    SetWindowTextW, HICON, ICONINFO, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION,
    MB_ICONWARNING, MB_OK, MB_YESNO, MB_YESNOCANCEL, WM_SETFONT,
};

pub const GLYPH_ADD: &str = "\u{E710}";
pub const GLYPH_PLAY: &str = "\u{E768}";
pub const GLYPH_PAUSE: &str = "\u{E769}";
pub const GLYPH_STOP: &str = "\u{E71A}";
pub const GLYPH_DELETE: &str = "\u{E74D}";
pub const GLYPH_SETTINGS: &str = "\u{E713}";
pub const GLYPH_CLOCK: &str = "\u{E823}";
pub const GLYPH_FOLDER: &str = "\u{E8B7}";
pub const GLYPH_DOWNLOAD: &str = "\u{E896}";
pub const GLYPH_CHECK: &str = "\u{E73E}";
pub const GLYPH_PAGE: &str = "\u{E8A5}";

pub const SEGMENT_PALETTE: [u32; 8] = [
    rgb(0, 150, 70),
    rgb(30, 120, 215),
    rgb(230, 140, 20),
    rgb(150, 70, 190),
    rgb(210, 60, 60),
    rgb(0, 160, 170),
    rgb(120, 150, 20),
    rgb(200, 70, 140),
];

pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

pub fn category_rgb(cat: &str) -> (u8, u8, u8) {
    match cat {
        "Compressed" => (230, 140, 20),
        "Documents" => (40, 110, 200),
        "Music" => (150, 70, 190),
        "Programs" => (40, 160, 80),
        "Video" => (210, 60, 60),
        _ => (120, 120, 120),
    }
}

pub fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

pub fn dpi_scale() -> f32 {
    static SCALE: OnceLock<f32> = OnceLock::new();
    *SCALE.get_or_init(|| unsafe {
        let hdc = GetDC(std::ptr::null_mut());
        let dpi = if !hdc.is_null() {
            let d = GetDeviceCaps(hdc, LOGPIXELSY as i32);
            ReleaseDC(std::ptr::null_mut(), hdc);
            d
        } else {
            96
        };
        if dpi > 0 {
            dpi as f32 / 96.0
        } else {
            1.0
        }
    })
}

pub fn px(v: i32) -> i32 {
    ((v as f32) * dpi_scale()).round() as i32
}

pub fn create_ui_font(bold: bool, size_pt: i32) -> HFONT {
    let height = -((size_pt as f32 * 96.0 / 72.0) * dpi_scale()).round() as i32;
    let face = wide("Segoe UI");
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            if bold { FW_BOLD as i32 } else { FW_NORMAL as i32 },
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32,
            (DEFAULT_PITCH | FF_DONTCARE) as u32,
            face.as_ptr(),
        )
    }
}

pub fn set_font(hwnd: HWND, font: HFONT) {
    unsafe {
        SendMessageW(hwnd, WM_SETFONT, font as usize, 1);
    }
}

pub fn get_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let got = GetWindowTextW(hwnd, buf.as_mut_ptr(), len + 1);
        String::from_utf16_lossy(&buf[..got as usize])
    }
}

pub fn set_text(hwnd: HWND, s: &str) {
    let w = wide(s);
    unsafe {
        SetWindowTextW(hwnd, w.as_ptr());
    }
}

pub fn msg_box(owner: HWND, text: &str, title: &str, flags: u32) -> i32 {
    let wt = wide(text);
    let wc = wide(title);
    unsafe { MessageBoxW(owner, wt.as_ptr(), wc.as_ptr(), flags) }
}

pub fn msg_info(owner: HWND, text: &str, title: &str) {
    msg_box(owner, text, title, MB_OK | MB_ICONINFORMATION);
}

pub fn msg_warn(owner: HWND, text: &str, title: &str) {
    msg_box(owner, text, title, MB_OK | MB_ICONWARNING);
}

#[allow(dead_code)]
pub fn msg_err(owner: HWND, text: &str, title: &str) {
    msg_box(owner, text, title, MB_OK | MB_ICONERROR);
}

pub fn msg_yes_no(owner: HWND, text: &str, title: &str) -> bool {
    msg_box(owner, text, title, MB_YESNO | MB_ICONQUESTION) == 6 /* IDYES */
}

pub fn msg_yes_no_cancel(owner: HWND, text: &str, title: &str) -> i32 {
    msg_box(owner, text, title, MB_YESNOCANCEL | MB_ICONQUESTION)
}

pub fn play_asterisk() {
    unsafe {
        MessageBeep(MB_ICONINFORMATION);
    }
}

pub fn launch_path(owner: HWND, path: &str, select_in_explorer: bool) {
    if select_in_explorer {
        let verb = wide("open");
        let exe = wide("explorer.exe");
        let args = wide(&format!("/select,\"{}\"", path));
        unsafe {
            ShellExecuteW(owner, verb.as_ptr(), exe.as_ptr(), args.as_ptr(), std::ptr::null(), 1);
        }
    } else {
        let verb = wide("open");
        let file = wide(path);
        unsafe {
            ShellExecuteW(owner, verb.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), 1);
        }
    }
}

fn find_icon_font_name() -> &'static str {
    static FONT_NAME: OnceLock<&'static str> = OnceLock::new();
    *FONT_NAME.get_or_init(|| {
        // Windows 11 includes Segoe Fluent Icons; Windows 10 includes Segoe MDL2 Assets.
        // We check the font registry/files directly.
        if std::path::Path::new(r"C:\Windows\Fonts\SegoeIcons.ttf").exists() {
            "Segoe Fluent Icons"
        } else {
            "Segoe MDL2 Assets"
        }
    })
}

/// Renders a Windows icon-font glyph into a 32-bit premultiplied ARGB HBITMAP for ImageList_Add.
pub fn glyph_bitmap(glyph: &str, r: u8, g: u8, b: u8, size: i32) -> HBITMAP {
    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        let mem: HDC = CreateCompatibleDC(screen);

        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = size;
        bmi.bmiHeader.biHeight = -size; // top-down
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;

        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(screen, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        ReleaseDC(std::ptr::null_mut(), screen);
        if bmp.is_null() || bits.is_null() {
            DeleteDC(mem);
            return std::ptr::null_mut();
        }

        let old_bmp = SelectObject(mem, bmp);
        let black = CreateSolidBrush(0);
        let mut rc = RECT { left: 0, top: 0, right: size, bottom: size };
        FillRect(mem, &rc, black);
        DeleteObject(black);

        let face = wide(find_icon_font_name());
        let font_h = -((size as f32) * 0.72).round() as i32;
        let font = CreateFontW(
            font_h,
            0,
            0,
            0,
            FW_NORMAL as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32,
            (DEFAULT_PITCH | FF_DONTCARE) as u32,
            face.as_ptr(),
        );
        let old_font = SelectObject(mem, font);
        SetBkMode(mem, TRANSPARENT as i32);
        SetTextColor(mem, rgb(255, 255, 255));
        let mut w_glyph = wide(glyph);
        DrawTextW(mem, w_glyph.as_mut_ptr(), (w_glyph.len() - 1) as i32, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);

        SelectObject(mem, old_font);
        DeleteObject(font);
        SelectObject(mem, old_bmp);
        DeleteDC(mem);

        // Convert white-on-black GDI output into premultiplied ARGB with target color (r, g, b)
        let pixel_count = (size * size) as usize;
        let pixels = std::slice::from_raw_parts_mut(bits as *mut u8, pixel_count * 4);
        for chunk in pixels.chunks_exact_mut(4) {
            let lum = chunk[0].max(chunk[1]).max(chunk[2]);
            let a = lum as u16;
            chunk[0] = ((b as u16 * a) / 255) as u8;
            chunk[1] = ((g as u16 * a) / 255) as u8;
            chunk[2] = ((r as u16 * a) / 255) as u8;
            chunk[3] = lum;
        }
        bmp
    }
}

/// Generates the 32x32 SwiftGet HICON (blue disc + white download arrow).
pub fn create_app_hicon() -> HICON {
    let size = 32i32;
    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = size;
        bmi.bmiHeader.biHeight = -size;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;

        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let color_bmp = CreateDIBSection(screen, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        ReleaseDC(std::ptr::null_mut(), screen);
        if color_bmp.is_null() || bits.is_null() {
            return std::ptr::null_mut();
        }

        let pixels = std::slice::from_raw_parts_mut(bits as *mut u8, (size * size * 4) as usize);
        let s = size as f32;
        let cx = s * 0.5;
        let cy = s * 0.5;
        let radius = s * 0.46;

        for y in 0..size {
            for x in 0..size {
                let fx = x as f32 + 0.5;
                let fy = y as f32 + 0.5;
                let dx = fx - cx;
                let dy = fy - cy;
                let dist = (dx * dx + dy * dy).sqrt();
                let idx = ((y * size + x) * 4) as usize;
                if dist <= radius + 0.5 {
                    let edge_alpha = ((radius + 0.5 - dist).clamp(0.0, 1.0) * 255.0) as u8;
                    let t = (fy / s).clamp(0.0, 1.0);
                    let g = (150.0 * (1.0 - t) + 80.0 * t) as u8;
                    let b = (255.0 * (1.0 - t) + 200.0 * t) as u8;

                    let in_stem = (fx - cx).abs() <= s * 0.065 && fy >= s * 0.23 && fy <= s * 0.59;
                    let in_bar = (fx - cx).abs() <= s * 0.24 && (fy - s * 0.76).abs() <= s * 0.055;
                    let chev_y = fy - s * 0.45;
                    let in_chev = chev_y >= 0.0
                        && fy <= s * 0.65
                        && ((fx - cx).abs() - (s * 0.20 - chev_y)).abs() <= s * 0.065;

                    if in_stem || in_bar || in_chev {
                        pixels[idx] = edge_alpha;
                        pixels[idx + 1] = edge_alpha;
                        pixels[idx + 2] = edge_alpha;
                        pixels[idx + 3] = edge_alpha;
                    } else {
                        pixels[idx] = ((b as u16 * edge_alpha as u16) / 255) as u8;
                        pixels[idx + 1] = ((g as u16 * edge_alpha as u16) / 255) as u8;
                        pixels[idx + 2] = 0;
                        pixels[idx + 3] = edge_alpha;
                    }
                }
            }
        }

        let mask_bmp = CreateBitmap(size, size, 1, 1, std::ptr::null());
        let ii = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let icon = CreateIconIndirect(&ii);
        DeleteObject(color_bmp);
        DeleteObject(mask_bmp);
        icon
    }
}
