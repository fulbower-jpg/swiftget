#![allow(non_snake_case)]

use crate::browser_integration;
use crate::ui::win_util::{self, px, rgb, wide};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use swiftget::engine::{DownloadItem, DownloadManager, DownloadStatus, Fmt, MagnetLink};
use windows_sys::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, FrameRect, InvalidateRect,
    SetBkColor, SetTextColor, HBRUSH, HDC, HFONT, PAINTSTRUCT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    NMHDR, PBM_SETPOS, PBM_SETRANGE32, PROGRESS_CLASSW, TCM_GETCURSEL, TCM_INSERTITEMW,
    TCN_SELCHANGE, TCIF_TEXT, TCITEMW, WC_TABCONTROLW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows_sys::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetDlgCtrlID,
    GetMessageW, GetWindowLongPtrW, KillTimer, PostQuitMessage, RegisterClassW, SendMessageW,
    SetTimer, SetWindowLongPtrW, ShowWindow, SystemParametersInfoW, TranslateMessage, BM_GETCHECK,
    BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, ES_AUTOHSCROLL, ES_MULTILINE,
    ES_NUMBER, ES_READONLY, GWLP_USERDATA, IDCANCEL, IDOK, MSG, SPI_GETWORKAREA, SW_HIDE, SW_SHOW,
    WM_CLOSE, WM_COMMAND, WM_CTLCOLORSTATIC, WM_DROPFILES, WM_NCDESTROY, WM_NOTIFY, WM_PAINT,
    WM_TIMER, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_DLGMODALFRAME, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

const SS_LEFT: u32 = 0;

fn hinst() -> HINSTANCE {
    unsafe { GetModuleHandleW(std::ptr::null()) }
}

fn btn_checked(hwnd: HWND) -> bool {
    unsafe { SendMessageW(hwnd, BM_GETCHECK, 0, 0) == 1 }
}

fn set_checked(hwnd: HWND, v: bool) {
    unsafe { SendMessageW(hwnd, BM_SETCHECK, if v { 1 } else { 0 }, 0); }
}

fn create_ctrl(
    class: &str,
    text: &str,
    style: u32,
    ex_style: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    parent: HWND,
    id: isize,
    font: HFONT,
) -> HWND {
    let wc = wide(class);
    let wt = wide(text);
    unsafe {
        let hwnd = CreateWindowExW(
            ex_style,
            wc.as_ptr(),
            wt.as_ptr(),
            style,
            px(x),
            px(y),
            px(w),
            px(h),
            parent,
            id as _,
            hinst(),
            std::ptr::null(),
        );
        if !hwnd.is_null() && !font.is_null() {
            win_util::set_font(hwnd, font);
        }
        hwnd
    }
}

fn center_rect(owner: HWND, w: i32, h: i32) -> (i32, i32) {
    let pw = px(w);
    let ph = px(h);
    unsafe {
        let mut r: RECT = std::mem::zeroed();
        if !owner.is_null() && windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(owner) != 0 {
            windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(owner, &mut r);
            return (r.left + ((r.right - r.left) - pw) / 2, r.top + ((r.bottom - r.top) - ph) / 2);
        }
        let mut wa: RECT = std::mem::zeroed();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut wa as *mut _ as *mut _, 0);
        (wa.left + ((wa.right - wa.left) - pw) / 2, wa.top + ((wa.bottom - wa.top) - ph) / 2)
    }
}

fn run_modal(dlg: HWND, owner: HWND) {
    unsafe {
        let disable_owner = !owner.is_null() && windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(owner) != 0;
        if disable_owner {
            EnableWindow(owner, 0);
        }
        ShowWindow(dlg, SW_SHOW);
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            if windows_sys::Win32::UI::WindowsAndMessaging::IsDialogMessageW(dlg, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if disable_owner {
            EnableWindow(owner, 1);
            windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(owner);
        }
    }
}

// ============================================================================
// 1. Add URL / Magnet / Torrent Dialog
// ============================================================================

struct AddDlgData {
    txt_urls: HWND,
    txt_folder: HWND,
    font: HFONT,
    bg_brush: HBRUSH,
    accepted: bool,
    start_now: bool,
    urls: Vec<String>,
    folder: String,
}

const ID_ADD_BROWSE: isize = 1001;
const ID_ADD_TORRENT: isize = 1002;
const ID_ADD_START: isize = 1003;
const ID_ADD_LATER: isize = 1004;

pub fn show_add_dialog(
    owner: HWND,
    default_folder: &str,
    prefill: Option<&str>,
    topmost: bool,
) -> Option<(Vec<String>, String, bool)> {
    static REG: Once = Once::new();
    let cls_name = wide("SwiftGetAddDlg");
    REG.call_once(|| unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(add_dlg_proc),
            hInstance: hinst(),
            hCursor: windows_sys::Win32::UI::WindowsAndMessaging::LoadCursorW(std::ptr::null_mut(), 32512 as *const u16),
            hbrBackground: 16 as HBRUSH, // COLOR_BTNFACE + 1
            lpszClassName: cls_name.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);
    });

    let cw = 560;
    let ch = 250;
    let (x, y) = center_rect(owner, cw, ch);
    let mut ex = WS_EX_DLGMODALFRAME;
    if topmost {
        ex |= WS_EX_TOPMOST;
    }
    let title = wide("Enter new address, magnet link, or .torrent file");

    unsafe {
        let mut wr = RECT { left: 0, top: 0, right: px(cw), bottom: px(ch) };
        windows_sys::Win32::UI::WindowsAndMessaging::AdjustWindowRectEx(&mut wr, WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU, 0, ex);

        let hwnd = CreateWindowExW(
            ex,
            cls_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            x,
            y,
            wr.right - wr.left,
            wr.bottom - wr.top,
            owner,
            std::ptr::null_mut(),
            hinst(),
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return None;
        }
        DragAcceptFiles(hwnd, 1);

        let font = win_util::create_ui_font(false, 9);
        create_ctrl("STATIC", "Address, magnet link, or .torrent path (one per line):", WS_CHILD | WS_VISIBLE | SS_LEFT, 0, 14, 14, 530, 18, hwnd, 0, font);
        let txt_urls = create_ctrl(
            "EDIT",
            prefill.unwrap_or(""),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_BORDER | WS_VSCROLL | ES_MULTILINE as u32 | ES_AUTOHSCROLL as u32,
            0,
            14,
            36,
            530,
            90,
            hwnd,
            100,
            font,
        );
        create_ctrl("STATIC", "Save to:", WS_CHILD | WS_VISIBLE | SS_LEFT, 0, 14, 140, 200, 18, hwnd, 0, font);
        let txt_folder = create_ctrl(
            "EDIT",
            default_folder,
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_BORDER | ES_AUTOHSCROLL as u32,
            0,
            14,
            160,
            450,
            24,
            hwnd,
            101,
            font,
        );
        create_ctrl("BUTTON", "Browse...", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32, 0, 472, 159, 72, 26, hwnd, ID_ADD_BROWSE, font);
        create_ctrl("BUTTON", "Open .torrent...", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32, 0, 14, 206, 112, 28, hwnd, ID_ADD_TORRENT, font);
        create_ctrl("BUTTON", "Start Download", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON as u32, 0, 232, 206, 120, 28, hwnd, ID_ADD_START, font);
        create_ctrl("BUTTON", "Download Later", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32, 0, 358, 206, 108, 28, hwnd, ID_ADD_LATER, font);
        create_ctrl("BUTTON", "Cancel", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32, 0, 472, 206, 72, 28, hwnd, IDCANCEL as isize, font);

        let data = Box::new(AddDlgData {
            txt_urls,
            txt_folder,
            font,
            bg_brush: CreateSolidBrush(rgb(240, 240, 240)),
            accepted: false,
            start_now: true,
            urls: Vec::new(),
            folder: String::new(),
        });
        let ptr = Box::into_raw(data);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);

        SetFocus(txt_urls);
        let len = windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextLengthW(txt_urls);
        SendMessageW(txt_urls, 0x00B1 /* EM_SETSEL */, len as usize, len as isize);

        run_modal(hwnd, owner);

        let boxed = Box::from_raw(ptr);
        if boxed.accepted {
            Some((boxed.urls, boxed.folder, boxed.start_now))
        } else {
            None
        }
    }
}

unsafe extern "system" fn add_dlg_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AddDlgData;
    match msg {
        WM_CTLCOLORSTATIC => {
            if !ptr.is_null() {
                SetBkColor(wp as HDC, rgb(240, 240, 240));
                return (*ptr).bg_brush as LRESULT;
            }
        }
        WM_DROPFILES => {
            if !ptr.is_null() {
                let hdrop = wp as HDROP;
                let count = DragQueryFileW(hdrop, u32::MAX, std::ptr::null_mut(), 0);
                let mut cur = win_util::get_text((*ptr).txt_urls);
                for i in 0..count {
                    let len = DragQueryFileW(hdrop, i, std::ptr::null_mut(), 0);
                    let mut buf = vec![0u16; (len + 1) as usize];
                    DragQueryFileW(hdrop, i, buf.as_mut_ptr(), len + 1);
                    let path = String::from_utf16_lossy(&buf[..len as usize]);
                    if !cur.trim().is_empty() && !cur.ends_with('\n') {
                        cur.push_str("\r\n");
                    }
                    cur.push_str(&path);
                }
                DragFinish(hdrop);
                win_util::set_text((*ptr).txt_urls, &cur);
            }
            return 0;
        }
        WM_COMMAND => {
            if ptr.is_null() {
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            let id = (wp & 0xFFFF) as isize;
            if id == ID_ADD_BROWSE {
                let cur = win_util::get_text((*ptr).txt_folder);
                if let Some(dir) = rfd::FileDialog::new().set_directory(&cur).pick_folder() {
                    win_util::set_text((*ptr).txt_folder, &dir.to_string_lossy());
                }
                return 0;
            }
            if id == ID_ADD_TORRENT {
                if let Some(files) = rfd::FileDialog::new()
                    .add_filter("Torrent files", &["torrent"])
                    .pick_files()
                {
                    let mut cur = win_util::get_text((*ptr).txt_urls);
                    for f in files {
                        if !cur.trim().is_empty() && !cur.ends_with('\n') {
                            cur.push_str("\r\n");
                        }
                        cur.push_str(&f.to_string_lossy());
                    }
                    win_util::set_text((*ptr).txt_urls, &cur);
                }
                return 0;
            }
            if id == ID_ADD_START || id == ID_ADD_LATER || id == IDOK as isize {
                let raw = win_util::get_text((*ptr).txt_urls);
                match validate_add_lines(hwnd, &raw) {
                    Some(urls) => {
                        (*ptr).urls = urls;
                        (*ptr).folder = win_util::get_text((*ptr).txt_folder).trim().to_string();
                        (*ptr).start_now = id != ID_ADD_LATER;
                        (*ptr).accepted = true;
                        DestroyWindow(hwnd);
                    }
                    None => {}
                }
                return 0;
            }
            if id == IDCANCEL as isize {
                DestroyWindow(hwnd);
                return 0;
            }
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            return 0;
        }
        WM_NCDESTROY => {
            if !ptr.is_null() {
                DeleteObject((*ptr).font);
                DeleteObject((*ptr).bg_brush);
            }
            PostQuitMessage(0);
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

fn validate_add_lines(hwnd: HWND, raw: &str) -> Option<Vec<String>> {
    let mut urls = Vec::new();
    for line in raw.lines() {
        let s = line.trim().trim_matches('"');
        if s.is_empty() {
            continue;
        }
        if MagnetLink::is_magnet(s) {
            if let Err(e) = MagnetLink::parse(s) {
                win_util::msg_warn(hwnd, &format!("Invalid magnet link:\n\n{}", e), "Invalid address");
                return None;
            }
            urls.push(s.to_string());
            continue;
        }
        if s.to_ascii_lowercase().ends_with(".torrent") && Path::new(s).exists() {
            urls.push(s.to_string());
            continue;
        }
        let valid_http = url::Url::parse(s)
            .map(|u| u.scheme() == "http" || u.scheme() == "https")
            .unwrap_or(false);
        if !valid_http {
            win_util::msg_warn(
                hwnd,
                &format!("This is not a valid http(s):// link, magnet link, or .torrent file:\n\n{}", s),
                "Invalid address",
            );
            return None;
        }
        urls.push(s.to_string());
    }
    if urls.is_empty() {
        win_util::msg_info(hwnd, "Please enter at least one address.", "Nothing to download");
        return None;
    }
    Some(urls)
}

// ============================================================================
// 2. Progress Window + GDI SegmentMap
// ============================================================================

struct ProgressState {
    mgr: Arc<DownloadManager>,
    item: Arc<DownloadItem>,
    tracker_map: Arc<Mutex<HashMap<String, HWND>>>,
    font: HFONT,
    bg_brush: HBRUSH,
    vals: [HWND; 7],
    bar: HWND,
    seg_map: HWND,
    btn_toggle: HWND,
}

const ID_PROG_TOGGLE: isize = 2001;
const ID_PROG_OPEN: isize = 2002;
const ID_PROG_HIDE: isize = 2003;
const ID_PROG_CLOSE: isize = 2004;

pub fn open_progress_window(
    mgr: Arc<DownloadManager>,
    item: Arc<DownloadItem>,
    tracker_map: Arc<Mutex<HashMap<String, HWND>>>,
) {
    let id = item.id();
    {
        let map = tracker_map.lock().unwrap();
        if let Some(&existing) = map.get(&id) {
            unsafe {
                ShowWindow(existing, SW_SHOW);
                windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(existing);
            }
            return;
        }
    }

    static REG: Once = Once::new();
    let cls_win = wide("SwiftGetProgressWin");
    let cls_map = wide("SwiftGetSegMap");
    REG.call_once(|| unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(progress_proc),
            hInstance: hinst(),
            hIcon: win_util::create_app_hicon(),
            hCursor: windows_sys::Win32::UI::WindowsAndMessaging::LoadCursorW(std::ptr::null_mut(), 32512 as *const u16),
            hbrBackground: 16 as HBRUSH,
            lpszClassName: cls_win.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);

        let wc_map = WNDCLASSW {
            lpfnWndProc: Some(seg_map_proc),
            hInstance: hinst(),
            hbrBackground: std::ptr::null_mut(),
            lpszClassName: cls_map.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc_map);
    });

    let (x, y) = center_rect(std::ptr::null_mut(), 500, 330);
    let url = item.meta.lock().unwrap().url.clone();
    let file_name = item.meta.lock().unwrap().file_name.clone();
    let wtitle = wide(&file_name);

    unsafe {
        let mut wr = RECT { left: 0, top: 0, right: px(500), bottom: px(330) };
        windows_sys::Win32::UI::WindowsAndMessaging::AdjustWindowRectEx(&mut wr, WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU, 0, 0);

        let hwnd = CreateWindowExW(
            0,
            cls_win.as_ptr(),
            wtitle.as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            x,
            y,
            wr.right - wr.left,
            wr.bottom - wr.top,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst(),
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }

        let font = win_util::create_ui_font(false, 9);
        create_ctrl(
            "EDIT",
            &url,
            WS_CHILD | WS_VISIBLE | WS_BORDER | ES_READONLY as u32 | ES_AUTOHSCROLL as u32,
            0,
            14,
            14,
            472,
            24,
            hwnd,
            0,
            font,
        );

        let names = [
            "Status",
            "File size",
            "Downloaded",
            "Transfer rate",
            "Time left",
            "Resume capability",
            "Connections",
        ];
        let mut vals = [std::ptr::null_mut(); 7];
        for (i, label) in names.iter().enumerate() {
            let top = 50 + (i as i32) * 21;
            create_ctrl("STATIC", label, WS_CHILD | WS_VISIBLE | SS_LEFT, 0, 14, top, 130, 18, hwnd, 100 + i as isize, font);
            vals[i] = create_ctrl("STATIC", "", WS_CHILD | WS_VISIBLE | SS_LEFT, 0, 150, top, 336, 18, hwnd, 200 + i as isize, font);
        }

        let bar = create_ctrl(
            &String::from_utf16_lossy(std::slice::from_raw_parts(PROGRESS_CLASSW, wcslen(PROGRESS_CLASSW))),
            "",
            WS_CHILD | WS_VISIBLE,
            0,
            14,
            205,
            472,
            20,
            hwnd,
            0,
            font,
        );
        SendMessageW(bar, PBM_SETRANGE32, 0, 1000);

        create_ctrl(
            "STATIC",
            "Start positions and download progress by connections",
            WS_CHILD | WS_VISIBLE | SS_LEFT,
            0,
            14,
            232,
            380,
            18,
            hwnd,
            150,
            font,
        );

        let seg_map = create_ctrl("SwiftGetSegMap", "", WS_CHILD | WS_VISIBLE, 0, 14, 252, 472, 24, hwnd, 0, font);
        let item_ptr = Arc::into_raw(Arc::clone(&item));
        SetWindowLongPtrW(seg_map, GWLP_USERDATA, item_ptr as isize);

        create_ctrl("BUTTON", "Open folder", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32, 0, 14, 288, 100, 28, hwnd, ID_PROG_OPEN, font);
        let btn_toggle = create_ctrl("BUTTON", "Pause", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32, 0, 240, 288, 100, 28, hwnd, ID_PROG_TOGGLE, font);
        create_ctrl("BUTTON", "Hide", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32, 0, 346, 288, 70, 28, hwnd, ID_PROG_HIDE, font);
        create_ctrl("BUTTON", "Close", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32, 0, 422, 288, 64, 28, hwnd, ID_PROG_CLOSE, font);

        let st = Box::new(ProgressState {
            mgr,
            item: Arc::clone(&item),
            tracker_map: Arc::clone(&tracker_map),
            font,
            bg_brush: CreateSolidBrush(rgb(240, 240, 240)),
            vals,
            bar,
            seg_map,
            btn_toggle,
        });
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(st) as isize);
        tracker_map.lock().unwrap().insert(id, hwnd);

        update_progress_view(hwnd);
        SetTimer(hwnd, 1, 300, None);
        ShowWindow(hwnd, SW_SHOW);
    }
}

unsafe fn wcslen(p: *const u16) -> usize {
    let mut len = 0;
    while *p.add(len) != 0 {
        len += 1;
    }
    len
}

unsafe fn update_progress_view(hwnd: HWND) {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ProgressState;
    if ptr.is_null() {
        return;
    }
    let st = &*ptr;
    let done = st.item.get_downloaded();
    let (file_name, total, probed, supports_range, is_torrent, status, error, detail, speed, conn_peers) = {
        let m = st.item.meta.lock().unwrap();
        (
            m.file_name.clone(),
            m.total_size,
            m.probed,
            m.supports_range,
            m.is_torrent,
            m.status,
            m.error.clone(),
            m.status_detail.clone(),
            m.speed,
            m.connected_peers,
        )
    };
    let pct = if total > 0 { ((done as f64) * 100.0 / (total as f64)).min(100.0) } else { 0.0 };

    let status_str = match status {
        DownloadStatus::Connecting => detail.clone().unwrap_or_else(|| "Connecting...".into()),
        DownloadStatus::Downloading => {
            if is_torrent { "Downloading torrent...".into() } else { "Receiving data...".into() }
        }
        DownloadStatus::Queued => "Waiting in queue".into(),
        DownloadStatus::Complete => "Complete".into(),
        DownloadStatus::Error => format!("Error: {}", error.as_deref().unwrap_or("")),
        DownloadStatus::Stopped => "Stopped".into(),
    };
    let size_str = if total > 0 {
        format!("{}  ({} bytes)", Fmt::size(total), total)
    } else if probed {
        "Unknown".into()
    } else {
        "...".into()
    };
    let done_str = if total > 0 {
        format!("{}  ({:.1}%)", Fmt::size(done as i64), pct)
    } else {
        Fmt::size(done as i64)
    };
    let rate_str = if status.is_active() { Fmt::speed(speed) } else { String::new() };
    let left_str = if status.is_active() && speed > 1.0 && total > 0 {
        Fmt::time(((total as u64).saturating_sub(done)) as f64 / speed)
    } else {
        String::new()
    };
    let resume_str = if !probed {
        "...".into()
    } else if is_torrent {
        "Yes (BitTorrent)".into()
    } else if supports_range {
        "Yes".into()
    } else {
        "No".into()
    };
    let segs = st.item.copy_segments();
    let conn_str = if is_torrent && status.is_active() {
        detail.unwrap_or_else(|| format!("{} peers", conn_peers))
    } else if supports_range && status.is_active() {
        let active_s = segs.iter().filter(|s| s.remaining() > 0).count();
        format!("{} active segments", active_s)
    } else {
        String::new()
    };

    let texts = [status_str, size_str, done_str, rate_str, left_str, resume_str, conn_str];
    for (i, t) in texts.iter().enumerate() {
        win_util::set_text(st.vals[i], t);
    }

    let bar_val = ((pct * 10.0) as isize).clamp(0, 1000);
    SendMessageW(st.bar, PBM_SETPOS, bar_val as usize, 0);
    InvalidateRect(st.seg_map, std::ptr::null(), 0);

    let title = if total > 0 {
        format!("{:.0}%  {}", pct, file_name)
    } else {
        file_name
    };
    win_util::set_text(hwnd, &title);

    let toggle_txt = if status == DownloadStatus::Stopped || status == DownloadStatus::Error {
        "Resume"
    } else {
        "Pause"
    };
    win_util::set_text(st.btn_toggle, toggle_txt);
    EnableWindow(st.btn_toggle, if status != DownloadStatus::Complete { 1 } else { 0 });

    if status == DownloadStatus::Complete {
        DestroyWindow(hwnd);
    }
}

unsafe extern "system" fn progress_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ProgressState;
    match msg {
        WM_CTLCOLORSTATIC => {
            if !ptr.is_null() {
                let cid = GetDlgCtrlID(lp as HWND);
                if (100..200).contains(&cid) {
                    SetTextColor(wp as HDC, rgb(105, 105, 105));
                }
                SetBkColor(wp as HDC, rgb(240, 240, 240));
                return (*ptr).bg_brush as LRESULT;
            }
        }
        WM_TIMER => {
            update_progress_view(hwnd);
            return 0;
        }
        WM_COMMAND => {
            if !ptr.is_null() {
                let st = &*ptr;
                let id = (wp & 0xFFFF) as isize;
                if id == ID_PROG_TOGGLE {
                    let cur = st.item.status();
                    if cur == DownloadStatus::Stopped || cur == DownloadStatus::Error {
                        st.mgr.start(&st.item);
                    } else {
                        st.mgr.stop(&st.item);
                    }
                    update_progress_view(hwnd);
                } else if id == ID_PROG_OPEN {
                    let sp = st.item.meta.lock().unwrap().save_path.clone();
                    if let Some(p) = sp {
                        win_util::launch_path(hwnd, &p, true);
                    }
                } else if id == ID_PROG_HIDE || id == ID_PROG_CLOSE {
                    DestroyWindow(hwnd);
                }
            }
            return 0;
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            return 0;
        }
        WM_NCDESTROY => {
            if !ptr.is_null() {
                KillTimer(hwnd, 1);
                let st = Box::from_raw(ptr);
                let item_id = st.item.id();
                st.tracker_map.lock().unwrap().remove(&item_id);
                DeleteObject(st.font);
                DeleteObject(st.bg_brush);
            }
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

unsafe extern "system" fn seg_map_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut rc);

            let white = CreateSolidBrush(rgb(255, 255, 255));
            FillRect(hdc, &rc, white);
            DeleteObject(white);

            let item_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const DownloadItem;
            if !item_ptr.is_null() {
                let item = &*item_ptr;
                let (total, status) = {
                    let m = item.meta.lock().unwrap();
                    (m.total_size, m.status)
                };
                if total > 0 {
                    let w = (rc.right - rc.left - 2).max(1) as f64;
                    let total_f = total as f64;
                    if status == DownloadStatus::Complete {
                        let br = CreateSolidBrush(win_util::SEGMENT_PALETTE[0]);
                        let r = RECT { left: 1, top: 1, right: rc.right - 1, bottom: rc.bottom - 1 };
                        FillRect(hdc, &r, br);
                        DeleteObject(br);
                    } else {
                        let segs = item.copy_segments();
                        let div_br = CreateSolidBrush(rgb(220, 220, 220));
                        for (i, s) in segs.iter().enumerate() {
                            let x = 1 + ((s.start as f64 / total_f) * w) as i32;
                            let mut ww = ((s.downloaded as f64 / total_f) * w) as i32;
                            if s.downloaded > 0 && ww < 1 {
                                ww = 1;
                            }
                            if ww > 0 {
                                let br = CreateSolidBrush(win_util::SEGMENT_PALETTE[i % win_util::SEGMENT_PALETTE.len()]);
                                let r = RECT { left: x, top: 1, right: (x + ww).min(rc.right - 1), bottom: rc.bottom - 1 };
                                FillRect(hdc, &r, br);
                                DeleteObject(br);
                            }
                            let xe = 1 + (((s.end + 1) as f64 / total_f) * w) as i32;
                            let line_r = RECT { left: xe, top: 1, right: xe + 1, bottom: rc.bottom - 1 };
                            FillRect(hdc, &line_r, div_br);
                        }
                        DeleteObject(div_br);
                    }
                }
            }

            let border = CreateSolidBrush(rgb(130, 130, 130));
            FrameRect(hdc, &rc, border);
            DeleteObject(border);

            EndPaint(hwnd, &ps);
            return 0;
        }
        WM_NCDESTROY => {
            let item_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const DownloadItem;
            if !item_ptr.is_null() {
                drop(Arc::from_raw(item_ptr));
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

// ============================================================================
// 3. Completion Popup (Bottom-right always-on-top, auto-closes after 20s)
// ============================================================================

struct CompleteState {
    save_path: String,
    font_bold: HFONT,
    font_norm: HFONT,
    bg_brush: HBRUSH,
}

static COMPLETE_OPEN_COUNT: AtomicIsize = AtomicIsize::new(0);
const ID_COMP_OPEN: isize = 3001;
const ID_COMP_FOLDER: isize = 3002;
const ID_COMP_CLOSE: isize = 3003;

pub fn show_complete_popup(item: &Arc<DownloadItem>) {
    static REG: Once = Once::new();
    let cls = wide("SwiftGetCompleteWin");
    REG.call_once(|| unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(complete_proc),
            hInstance: hinst(),
            hCursor: windows_sys::Win32::UI::WindowsAndMessaging::LoadCursorW(std::ptr::null_mut(), 32512 as *const u16),
            hbrBackground: 16 as HBRUSH,
            lpszClassName: cls.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);
    });

    let (name, total, save_path) = {
        let m = item.meta.lock().unwrap();
        (m.file_name.clone(), m.total_size, m.save_path.clone().unwrap_or_default())
    };
    let parent = Path::new(&save_path)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();

    unsafe {
        let mut wr = RECT { left: 0, top: 0, right: px(380), bottom: px(112) };
        let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE;
        windows_sys::Win32::UI::WindowsAndMessaging::AdjustWindowRectEx(&mut wr, WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU, 0, ex);
        let ww = wr.right - wr.left;
        let wh = wr.bottom - wr.top;

        let mut wa: RECT = std::mem::zeroed();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut wa as *mut _ as *mut _, 0);
        let slot = COMPLETE_OPEN_COUNT.fetch_add(1, Ordering::Relaxed) % 4;
        let x = wa.right - ww - px(12);
        let y = wa.bottom - wh - px(12) - (slot as i32) * (wh + px(6));

        let title = wide("Download complete");
        let hwnd = CreateWindowExW(
            ex,
            cls.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            x,
            y,
            ww,
            wh,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst(),
            std::ptr::null(),
        );
        if hwnd.is_null() {
            COMPLETE_OPEN_COUNT.fetch_sub(1, Ordering::Relaxed);
            return;
        }

        let font_bold = win_util::create_ui_font(true, 10);
        let font_norm = win_util::create_ui_font(false, 9);
        create_ctrl("STATIC", &name, WS_CHILD | WS_VISIBLE | SS_LEFT, 0, 12, 12, 356, 20, hwnd, 10, font_bold);
        create_ctrl(
            "STATIC",
            &format!("{}  -  {}", Fmt::size(total), parent),
            WS_CHILD | WS_VISIBLE | SS_LEFT,
            0,
            12,
            34,
            356,
            20,
            hwnd,
            11,
            font_norm,
        );
        create_ctrl("BUTTON", "Open", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32, 0, 12, 68, 80, 28, hwnd, ID_COMP_OPEN, font_norm);
        create_ctrl("BUTTON", "Open folder", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32, 0, 98, 68, 96, 28, hwnd, ID_COMP_FOLDER, font_norm);
        create_ctrl("BUTTON", "Close", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32, 0, 288, 68, 80, 28, hwnd, ID_COMP_CLOSE, font_norm);

        let st = Box::new(CompleteState {
            save_path,
            font_bold,
            font_norm,
            bg_brush: CreateSolidBrush(rgb(240, 240, 240)),
        });
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(st) as isize);

        win_util::play_asterisk();
        SetTimer(hwnd, 1, 20_000, None);
        ShowWindow(hwnd, 4 /* SW_SHOWNOACTIVATE */);
    }
}

unsafe extern "system" fn complete_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut CompleteState;
    match msg {
        WM_CTLCOLORSTATIC => {
            if !ptr.is_null() {
                if GetDlgCtrlID(lp as HWND) == 11 {
                    SetTextColor(wp as HDC, rgb(105, 105, 105));
                }
                SetBkColor(wp as HDC, rgb(240, 240, 240));
                return (*ptr).bg_brush as LRESULT;
            }
        }
        WM_TIMER => {
            DestroyWindow(hwnd);
            return 0;
        }
        WM_COMMAND => {
            if !ptr.is_null() {
                let id = (wp & 0xFFFF) as isize;
                if id == ID_COMP_OPEN {
                    win_util::launch_path(hwnd, &(*ptr).save_path, false);
                    DestroyWindow(hwnd);
                } else if id == ID_COMP_FOLDER {
                    win_util::launch_path(hwnd, &(*ptr).save_path, true);
                    DestroyWindow(hwnd);
                } else if id == ID_COMP_CLOSE {
                    DestroyWindow(hwnd);
                }
            }
            return 0;
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            return 0;
        }
        WM_NCDESTROY => {
            KillTimer(hwnd, 1);
            COMPLETE_OPEN_COUNT.fetch_sub(1, Ordering::Relaxed);
            if !ptr.is_null() {
                let st = Box::from_raw(ptr);
                DeleteObject(st.font_bold);
                DeleteObject(st.font_norm);
                DeleteObject(st.bg_brush);
            }
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

// ============================================================================
// 4. Options Dialog (3 tabs: General, Connection, Torrents)
// ============================================================================

struct OptionsState {
    mgr: Arc<DownloadManager>,
    font: HFONT,
    bg_brush: HBRUSH,
    tab: HWND,
    tab_pages: [Vec<HWND>; 3],
    txt_folder: HWND,
    chk_cat: HWND,
    chk_clip: HWND,
    chk_dialog: HWND,
    chk_tray: HWND,
    chk_startup: HWND,
    txt_conn: HWND,
    txt_conc: HWND,
    txt_limit: HWND,
    txt_peers: HWND,
    txt_port: HWND,
    chk_dht: HWND,
    saved: bool,
}

const ID_OPT_BROWSE: isize = 4001;

pub fn show_options_dialog(owner: HWND, mgr: Arc<DownloadManager>) -> bool {
    static REG: Once = Once::new();
    let cls = wide("SwiftGetOptionsDlg");
    REG.call_once(|| unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(options_proc),
            hInstance: hinst(),
            hCursor: windows_sys::Win32::UI::WindowsAndMessaging::LoadCursorW(std::ptr::null_mut(), 32512 as *const u16),
            hbrBackground: 16 as HBRUSH,
            lpszClassName: cls.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);
    });

    let cw = 480;
    let ch = 400;
    let (x, y) = center_rect(owner, cw, ch);
    let s = mgr.ctx.settings.lock().unwrap().clone();
    let startup_on = browser_integration::is_startup_enabled();

    unsafe {
        let mut wr = RECT { left: 0, top: 0, right: px(cw), bottom: px(ch) };
        windows_sys::Win32::UI::WindowsAndMessaging::AdjustWindowRectEx(&mut wr, WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU, 0, WS_EX_DLGMODALFRAME);
        let title = wide("SwiftGet Options");
        let hwnd = CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            cls.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            x,
            y,
            wr.right - wr.left,
            wr.bottom - wr.top,
            owner,
            std::ptr::null_mut(),
            hinst(),
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return false;
        }

        let font = win_util::create_ui_font(false, 9);
        let tab_cls = String::from_utf16_lossy(std::slice::from_raw_parts(WC_TABCONTROLW, wcslen(WC_TABCONTROLW)));
        let tab = create_ctrl(&tab_cls, "", WS_CHILD | WS_VISIBLE | WS_TABSTOP, 0, 10, 10, 460, 340, hwnd, 4000, font);
        for (idx, name) in ["General", "Connection", "Torrents"].iter().enumerate() {
            let mut w = wide(name);
            let mut item: TCITEMW = std::mem::zeroed();
            item.mask = TCIF_TEXT;
            item.pszText = w.as_mut_ptr();
            SendMessageW(tab, TCM_INSERTITEMW, idx, &item as *const _ as isize);
        }

        // Tab 0: General
        let mut p0 = Vec::new();
        p0.push(create_ctrl("STATIC", "Default download folder:", WS_CHILD | WS_VISIBLE | SS_LEFT, 0, 24, 48, 220, 18, hwnd, 0, font));
        let txt_folder = create_ctrl("EDIT", &s.default_folder, WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_BORDER | ES_AUTOHSCROLL as u32, 0, 24, 70, 340, 24, hwnd, 0, font);
        p0.push(txt_folder);
        p0.push(create_ctrl("BUTTON", "Browse...", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32, 0, 372, 69, 78, 26, hwnd, ID_OPT_BROWSE, font));
        let chk_cat = create_ctrl("BUTTON", "Sort files into category sub-folders (Compressed, Video, ...)", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_AUTOCHECKBOX as u32, 0, 24, 110, 425, 22, hwnd, 0, font);
        set_checked(chk_cat, s.use_category_folders);
        p0.push(chk_cat);
        let chk_clip = create_ctrl("BUTTON", "Watch the clipboard for download links", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_AUTOCHECKBOX as u32, 0, 24, 140, 425, 22, hwnd, 0, font);
        set_checked(chk_clip, s.monitor_clipboard);
        p0.push(chk_clip);
        let chk_dialog = create_ctrl("BUTTON", "Show the progress window when a download starts", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_AUTOCHECKBOX as u32, 0, 24, 170, 425, 22, hwnd, 0, font);
        set_checked(chk_dialog, s.show_progress_dialog);
        p0.push(chk_dialog);
        let chk_tray = create_ctrl("BUTTON", "Keep running in the system tray when the window is closed", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_AUTOCHECKBOX as u32, 0, 24, 200, 425, 22, hwnd, 0, font);
        set_checked(chk_tray, s.minimize_to_tray);
        p0.push(chk_tray);
        let chk_startup = create_ctrl("BUTTON", "Start SwiftGet when Windows starts", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_AUTOCHECKBOX as u32, 0, 24, 230, 425, 22, hwnd, 0, font);
        set_checked(chk_startup, startup_on);
        p0.push(chk_startup);

        // Tab 1: Connection
        let mut p1 = Vec::new();
        p1.push(create_ctrl("STATIC", "Connections per download (1-32):", WS_CHILD | SS_LEFT, 0, 24, 54, 290, 20, hwnd, 0, font));
        let txt_conn = create_ctrl("EDIT", &s.max_connections.to_string(), WS_CHILD | WS_TABSTOP | WS_BORDER | ES_NUMBER as u32, 0, 330, 51, 100, 24, hwnd, 0, font);
        p1.push(txt_conn);
        p1.push(create_ctrl("STATIC", "Downloads running at the same time (1-10):", WS_CHILD | SS_LEFT, 0, 24, 94, 290, 20, hwnd, 0, font));
        let txt_conc = create_ctrl("EDIT", &s.max_concurrent.to_string(), WS_CHILD | WS_TABSTOP | WS_BORDER | ES_NUMBER as u32, 0, 330, 91, 100, 24, hwnd, 0, font);
        p1.push(txt_conc);
        p1.push(create_ctrl("STATIC", "Speed limit in KB/s (0 = unlimited):", WS_CHILD | SS_LEFT, 0, 24, 134, 290, 20, hwnd, 0, font));
        let txt_limit = create_ctrl("EDIT", &s.speed_limit_kbps.to_string(), WS_CHILD | WS_TABSTOP | WS_BORDER | ES_NUMBER as u32, 0, 330, 131, 100, 24, hwnd, 0, font);
        p1.push(txt_limit);
        p1.push(create_ctrl(
            "STATIC",
            "More connections make most downloads faster, but some servers refuse more than 4-8 per file. The speed limit is shared by all downloads.",
            WS_CHILD | SS_LEFT,
            0,
            24,
            182,
            420,
            60,
            hwnd,
            100,
            font,
        ));

        // Tab 2: Torrents
        let mut p2 = Vec::new();
        p2.push(create_ctrl("STATIC", "Max peers per torrent (5-100):", WS_CHILD | SS_LEFT, 0, 24, 54, 290, 20, hwnd, 0, font));
        let txt_peers = create_ctrl("EDIT", &s.max_torrent_peers.to_string(), WS_CHILD | WS_TABSTOP | WS_BORDER | ES_NUMBER as u32, 0, 330, 51, 100, 24, hwnd, 0, font);
        p2.push(txt_peers);
        p2.push(create_ctrl("STATIC", "Incoming listening port (0 = outbound only):", WS_CHILD | SS_LEFT, 0, 24, 94, 290, 20, hwnd, 0, font));
        let txt_port = create_ctrl("EDIT", &s.torrent_port.to_string(), WS_CHILD | WS_TABSTOP | WS_BORDER | ES_NUMBER as u32, 0, 330, 91, 100, 24, hwnd, 0, font);
        p2.push(txt_port);
        let chk_dht = create_ctrl("BUTTON", "Enable Mainline DHT (required for trackerless magnet links)", WS_CHILD | WS_TABSTOP | BS_AUTOCHECKBOX as u32, 0, 24, 138, 425, 22, hwnd, 0, font);
        set_checked(chk_dht, s.enable_dht);
        p2.push(chk_dht);
        p2.push(create_ctrl(
            "STATIC",
            "Torrents and magnet links share the global speed limit. DHT lets SwiftGet find peers even when a magnet link has no working trackers.",
            WS_CHILD | SS_LEFT,
            0,
            24,
            182,
            420,
            60,
            hwnd,
            101,
            font,
        ));

        create_ctrl("BUTTON", "OK", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON as u32, 0, 308, 360, 76, 28, hwnd, IDOK as isize, font);
        create_ctrl("BUTTON", "Cancel", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32, 0, 392, 360, 76, 28, hwnd, IDCANCEL as isize, font);

        let st = Box::new(OptionsState {
            mgr,
            font,
            bg_brush: CreateSolidBrush(rgb(255, 255, 255)),
            tab,
            tab_pages: [p0, p1, p2],
            txt_folder,
            chk_cat,
            chk_clip,
            chk_dialog,
            chk_tray,
            chk_startup,
            txt_conn,
            txt_conc,
            txt_limit,
            txt_peers,
            txt_port,
            chk_dht,
            saved: false,
        });
        let ptr = Box::into_raw(st);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);

        run_modal(hwnd, owner);
        let boxed = Box::from_raw(ptr);
        boxed.saved
    }
}

unsafe extern "system" fn options_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut OptionsState;
    match msg {
        WM_CTLCOLORSTATIC => {
            if !ptr.is_null() {
                if GetDlgCtrlID(lp as HWND) >= 100 {
                    SetTextColor(wp as HDC, rgb(105, 105, 105));
                }
                SetBkColor(wp as HDC, rgb(255, 255, 255));
                return (*ptr).bg_brush as LRESULT;
            }
        }
        WM_NOTIFY => {
            if !ptr.is_null() {
                let nm = &*(lp as *const NMHDR);
                if nm.hwndFrom == (*ptr).tab && nm.code == TCN_SELCHANGE {
                    let sel = SendMessageW((*ptr).tab, TCM_GETCURSEL, 0, 0) as usize;
                    for (idx, controls) in (*ptr).tab_pages.iter().enumerate() {
                        let cmd = if idx == sel { SW_SHOW } else { SW_HIDE };
                        for &c in controls {
                            ShowWindow(c, cmd);
                        }
                    }
                }
            }
            return 0;
        }
        WM_COMMAND => {
            if !ptr.is_null() {
                let st = &mut *ptr;
                let id = (wp & 0xFFFF) as isize;
                if id == ID_OPT_BROWSE {
                    let cur = win_util::get_text(st.txt_folder);
                    if let Some(dir) = rfd::FileDialog::new().set_directory(&cur).pick_folder() {
                        win_util::set_text(st.txt_folder, &dir.to_string_lossy());
                    }
                    return 0;
                }
                if id == IDOK as isize {
                    {
                        let mut s = st.mgr.ctx.settings.lock().unwrap();
                        s.default_folder = win_util::get_text(st.txt_folder).trim().to_string();
                        s.use_category_folders = btn_checked(st.chk_cat);
                        s.monitor_clipboard = btn_checked(st.chk_clip);
                        s.show_progress_dialog = btn_checked(st.chk_dialog);
                        s.minimize_to_tray = btn_checked(st.chk_tray);
                        if let Ok(v) = win_util::get_text(st.txt_conn).trim().parse::<usize>() {
                            s.max_connections = v;
                        }
                        if let Ok(v) = win_util::get_text(st.txt_conc).trim().parse::<usize>() {
                            s.max_concurrent = v;
                        }
                        if let Ok(v) = win_util::get_text(st.txt_limit).trim().parse::<u64>() {
                            s.speed_limit_kbps = v;
                        }
                        if let Ok(v) = win_util::get_text(st.txt_peers).trim().parse::<usize>() {
                            s.max_torrent_peers = v;
                        }
                        if let Ok(v) = win_util::get_text(st.txt_port).trim().parse::<u16>() {
                            s.torrent_port = v;
                        }
                        s.enable_dht = btn_checked(st.chk_dht);
                    }
                    st.mgr.save_settings();
                    browser_integration::set_startup(btn_checked(st.chk_startup));
                    st.saved = true;
                    DestroyWindow(hwnd);
                    return 0;
                }
                if id == IDCANCEL as isize {
                    DestroyWindow(hwnd);
                    return 0;
                }
            }
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            return 0;
        }
        WM_NCDESTROY => {
            if !ptr.is_null() {
                DeleteObject((*ptr).font);
                DeleteObject((*ptr).bg_brush);
            }
            PostQuitMessage(0);
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

// ============================================================================
// 5. Browser Extension Setup Dialog
// ============================================================================

struct SetupState {
    txt_folder: HWND,
    lbl_status: HWND,
    font: HFONT,
    bg_brush: HBRUSH,
}

const ID_SETUP_PREPARE: isize = 5001;
const ID_SETUP_OPEN: isize = 5002;

pub fn show_browser_setup_dialog(owner: HWND) {
    static REG: Once = Once::new();
    let cls = wide("SwiftGetSetupDlg");
    REG.call_once(|| unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(setup_proc),
            hInstance: hinst(),
            hCursor: windows_sys::Win32::UI::WindowsAndMessaging::LoadCursorW(std::ptr::null_mut(), 32512 as *const u16),
            hbrBackground: 16 as HBRUSH,
            lpszClassName: cls.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);
    });

    let cw = 500;
    let ch = 225;
    let (x, y) = center_rect(owner, cw, ch);
    unsafe {
        let mut wr = RECT { left: 0, top: 0, right: px(cw), bottom: px(ch) };
        windows_sys::Win32::UI::WindowsAndMessaging::AdjustWindowRectEx(&mut wr, WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU, 0, WS_EX_DLGMODALFRAME);
        let title = wide("Browser extension setup");
        let hwnd = CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            cls.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            x,
            y,
            wr.right - wr.left,
            wr.bottom - wr.top,
            owner,
            std::ptr::null_mut(),
            hinst(),
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return;
        }

        let font = win_util::create_ui_font(false, 9);
        create_ctrl(
            "STATIC",
            "1. Click \"Prepare extension\" below to unpack the extension files.\n2. Open chrome://extensions (or edge://extensions) in your browser.\n3. Turn ON \"Developer mode\".\n4. Click \"Load unpacked\" and select this folder:",
            WS_CHILD | WS_VISIBLE | SS_LEFT,
            0,
            14,
            14,
            472,
            72,
            hwnd,
            0,
            font,
        );
        let folder = browser_integration::extension_folder().to_string_lossy().to_string();
        let txt_folder = create_ctrl(
            "EDIT",
            &folder,
            WS_CHILD | WS_VISIBLE | WS_BORDER | ES_READONLY as u32 | ES_AUTOHSCROLL as u32,
            0,
            14,
            94,
            472,
            24,
            hwnd,
            0,
            font,
        );
        let lbl_status = create_ctrl("STATIC", "", WS_CHILD | WS_VISIBLE | SS_LEFT, 0, 14, 130, 472, 20, hwnd, 100, font);
        create_ctrl("BUTTON", "Prepare extension", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON as u32, 0, 14, 178, 130, 28, hwnd, ID_SETUP_PREPARE, font);
        create_ctrl("BUTTON", "Open folder", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32, 0, 152, 178, 100, 28, hwnd, ID_SETUP_OPEN, font);
        create_ctrl("BUTTON", "Close", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_PUSHBUTTON as u32, 0, 410, 178, 76, 28, hwnd, IDCANCEL as isize, font);

        let st = Box::new(SetupState {
            txt_folder,
            lbl_status,
            font,
            bg_brush: CreateSolidBrush(rgb(240, 240, 240)),
        });
        let ptr = Box::into_raw(st);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        run_modal(hwnd, owner);
        drop(Box::from_raw(ptr));
    }
}

unsafe extern "system" fn setup_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SetupState;
    match msg {
        WM_CTLCOLORSTATIC => {
            if !ptr.is_null() {
                if GetDlgCtrlID(lp as HWND) == 100 {
                    SetTextColor(wp as HDC, rgb(25, 130, 50) as COLORREF);
                }
                SetBkColor(wp as HDC, rgb(240, 240, 240));
                return (*ptr).bg_brush as LRESULT;
            }
        }
        WM_COMMAND => {
            if !ptr.is_null() {
                let id = (wp & 0xFFFF) as isize;
                if id == ID_SETUP_PREPARE {
                    match browser_integration::unpack_extension() {
                        Ok(p) => {
                            let ps = p.to_string_lossy().to_string();
                            win_util::set_text((*ptr).txt_folder, &ps);
                            win_util::set_text((*ptr).lbl_status, "Extension unpacked and ready!");
                            win_util::launch_path(hwnd, &ps, false);
                        }
                        Err(e) => {
                            win_util::set_text((*ptr).lbl_status, &format!("Error: {}", e));
                        }
                    }
                    return 0;
                }
                if id == ID_SETUP_OPEN {
                    let f = win_util::get_text((*ptr).txt_folder);
                    win_util::launch_path(hwnd, &f, false);
                    return 0;
                }
                if id == IDCANCEL as isize {
                    DestroyWindow(hwnd);
                    return 0;
                }
            }
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            return 0;
        }
        WM_NCDESTROY => {
            if !ptr.is_null() {
                DeleteObject((*ptr).font);
                DeleteObject((*ptr).bg_brush);
            }
            PostQuitMessage(0);
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}
