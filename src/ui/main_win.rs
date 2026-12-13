#![allow(non_snake_case)]

use crate::ipc;
use crate::ui::dialogs;
use crate::ui::win_util::{self, px, wide};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use swiftget::engine::{
    util::format_dotnet_ticks, Categories, DownloadItem, DownloadManager, DownloadStatus, Fmt,
    MagnetLink,
};
use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{HBITMAP, HBRUSH, HFONT};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    ImageList_Add, ImageList_Create, ImageList_Destroy, InitCommonControlsEx,
    INITCOMMONCONTROLSEX, HIMAGELIST, ICC_BAR_CLASSES, ICC_LISTVIEW_CLASSES, ICC_PROGRESS_CLASS,
    ICC_TAB_CLASSES, ICC_TREEVIEW_CLASSES, ICC_WIN95_CLASSES, ILC_COLOR32, LVIF_IMAGE, LVIF_STATE,
    LVIF_TEXT, LVIS_SELECTED, LVSIL_SMALL, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT,
    LVS_EX_GRIDLINES, LVS_EX_INFOTIP, LVS_REPORT, LVS_SHOWSELALWAYS, LVCF_FMT, LVCF_TEXT,
    LVCF_WIDTH, LVCFMT_LEFT, LVCFMT_RIGHT, LVCOLUMNW, LVITEMW, LVM_DELETEALLITEMS,
    LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETIMAGELIST,
    LVM_SETITEMSTATE, LVM_SETITEMTEXTW, LVN_GETINFOTIPW, LVN_KEYDOWN, NMLVKEYDOWN, NMTREEVIEWW,
    NMHDR, NM_DBLCLK, NM_RCLICK, SBARS_SIZEGRIP, SB_SETPARTS, SB_SETTEXTW, STATUSCLASSNAMEW,
    TBBUTTON, TBSTATE_ENABLED, TBSTYLE_FLAT, TBSTYLE_TOOLTIPS, TB_ADDBUTTONSW, TB_ADDSTRINGW,
    TB_AUTOSIZE, TB_BUTTONSTRUCTSIZE, TB_ENABLEBUTTON, TB_SETBITMAPSIZE, TB_SETBUTTONSIZE,
    TB_SETIMAGELIST, TOOLBARCLASSNAMEW, TVGN_CARET, TVIF_IMAGE, TVIF_PARAM, TVIF_SELECTEDIMAGE,
    TVIF_TEXT, TVINSERTSTRUCTW, TVI_LAST, TVI_ROOT, TVM_EXPAND, TVM_INSERTITEMW, TVM_SELECTITEM,
    TVM_SETIMAGELIST, TVN_SELCHANGEDW, TVSIL_NORMAL, TVS_HASBUTTONS, TVS_HASLINES,
    TVS_LINESATROOT, TVS_SHOWSELALWAYS, TVE_EXPAND, WC_LISTVIEWW, WC_TREEVIEWW, BTNS_BUTTON,
    BTNS_SEP, BTNS_SHOWTEXT, CCS_NODIVIDER, CCS_TOP,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_DELETE, VK_F5, VK_RETURN,
};
use windows_sys::Win32::UI::Shell::{
    DragAcceptFiles, DragFinish, DragQueryFileW, Shell_NotifyIconW, HDROP, NIF_ICON, NIF_INFO,
    NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CheckMenuItem, CreateAcceleratorTableW, CreateMenu, CreatePopupMenu,
    CreateWindowExW, DefWindowProcW, DestroyAcceleratorTable, DestroyIcon, DestroyMenu,
    DestroyWindow, DispatchMessageW, EnableMenuItem, GetClientRect, GetCursorPos, GetMessageW,
    GetWindowLongPtrW, GetWindowRect, IsIconic, KillTimer, LoadCursorW, MoveWindow, PostMessageW,
    PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SendMessageW, SetCursor,
    SetForegroundWindow, SetMenu, SetTimer, SetWindowLongPtrW, ShowWindow, TrackPopupMenu,
    TranslateAcceleratorW, TranslateMessage, ACCEL, CS_DBLCLKS, CW_USEDEFAULT, FCONTROL, FVIRTKEY,
    GWLP_USERDATA, HICON, HMENU, HTCLIENT, IDC_ARROW, IDC_SIZEWE, IDNO, IDYES, MF_BYCOMMAND,
    MF_CHECKED, MF_DISABLED, MF_ENABLED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING,
    MF_UNCHECKED, MSG, SIZE_MINIMIZED, SW_HIDE, SW_RESTORE, SW_SHOW, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    TPM_RIGHTBUTTON, WM_APP, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_DROPFILES, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NOTIFY, WM_NULL, WM_RBUTTONUP, WM_SETCURSOR,
    WM_SETREDRAW, WM_SIZE, WM_TIMER, WNDCLASSW, WS_BORDER, WS_CHILD, WS_CLIPCHILDREN,
    WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

// Custom window messages
const WM_APP_PIPE: u32 = WM_APP + 1;
const WM_APP_COMPLETED: u32 = WM_APP + 2;
const WM_APP_REFRESH: u32 = WM_APP + 3;
const WM_APP_TRAY: u32 = WM_APP + 10;
const NIN_BALLOONUSERCLICK: u32 = 0x0405;

// Child control IDs
const IDC_TOOLBAR: isize = 1001;
const IDC_TREE: isize = 1002;
const IDC_LIST: isize = 1003;
const IDC_STATUS: isize = 1004;

// Menu / Toolbar / Accelerator command IDs
const IDM_ADD_URL: u16 = 2001;
const IDM_ADD_TORRENT: u16 = 2002;
const IDM_PAUSE_ALL: u16 = 2003;
const IDM_EXIT: u16 = 2004;

const IDM_RESUME: u16 = 2010;
const IDM_PAUSE: u16 = 2011;
const IDM_STOP: u16 = 2012;
const IDM_REMOVE: u16 = 2013;
const IDM_REMOVE_WITH_FILE: u16 = 2014;
const IDM_REMOVE_DONE: u16 = 2015;
const IDM_OPEN_FILE: u16 = 2016;
const IDM_OPEN_FOLDER: u16 = 2017;
const IDM_REDOWNLOAD: u16 = 2018;
const IDM_SHOW_PROGRESS: u16 = 2019;
const IDM_COPY_URL: u16 = 2020;
const IDM_SELECT_ALL: u16 = 2021;

const IDM_START_QUEUE: u16 = 2030;
const IDM_STOP_QUEUE: u16 = 2031;

const IDM_TOGGLE_TREE: u16 = 2040;
const IDM_REFRESH: u16 = 2041;

const IDM_OPTIONS: u16 = 2050;
const IDM_BROWSER_SETUP: u16 = 2051;
const IDM_ABOUT: u16 = 2052;

const IDM_TRAY_OPEN: u16 = 2060;

// Timer IDs
const IDT_TICK: usize = 1;

// Tree filter lParam tags
const FILTER_ALL: isize = 0;
const FILTER_CAT_BASE: isize = 10; // 10..15 for Categories::NAMES
const FILTER_TORRENTS: isize = 20;
const FILTER_UNFINISHED: isize = 21;
const FILTER_FINISHED: isize = 22;
const FILTER_QUEUE: isize = 23;

#[derive(Deserialize)]
struct PipeAddJson {
    cmd: Option<String>,
    url: Option<String>,
    referer: Option<String>,
    cookie: Option<String>,
    #[serde(rename = "userAgent")]
    user_agent: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
enum TreeFilter {
    All,
    Category(&'static str),
    Torrents,
    Unfinished,
    Finished,
    Queue,
}

impl TreeFilter {
    fn from_tag(tag: isize) -> Self {
        match tag {
            FILTER_TORRENTS => Self::Torrents,
            FILTER_UNFINISHED => Self::Unfinished,
            FILTER_FINISHED => Self::Finished,
            FILTER_QUEUE => Self::Queue,
            t if t >= FILTER_CAT_BASE
                && (t - FILTER_CAT_BASE) < Categories::NAMES.len() as isize =>
            {
                Self::Category(Categories::NAMES[(t - FILTER_CAT_BASE) as usize])
            }
            _ => Self::All,
        }
    }

    fn matches(&self, item: &Arc<DownloadItem>) -> bool {
        let m = item.meta.lock().unwrap();
        match self {
            Self::All => true,
            Self::Category(cat) => Categories::for_file(&m.file_name) == *cat,
            Self::Torrents => m.is_torrent || MagnetLink::is_magnet(&m.url),
            Self::Unfinished => m.status != DownloadStatus::Complete,
            Self::Finished => m.status == DownloadStatus::Complete,
            Self::Queue => m.in_queue,
        }
    }
}

struct MainWinState {
    rt: tokio::runtime::Runtime,
    mgr: Arc<DownloadManager>,
    hwnd: HWND,
    toolbar: HWND,
    tree: HWND,
    list: HWND,
    status: HWND,
    hmenu: HMENU,
    hmenu_view: HMENU,
    ui_font: HFONT,
    app_icon: HICON,
    tb_iml: HIMAGELIST,
    tree_iml: HIMAGELIST,
    list_iml: HIMAGELIST,

    show_tree: bool,
    splitter_x: i32,
    dragging_split: bool,
    tb_height: i32,
    sb_height: i32,

    filter: TreeFilter,
    row_ids: Vec<String>,
    row_cache: Vec<[String; 7]>,
    row_img_cache: Vec<i32>,
    selected_ids: HashSet<String>,

    trackers: Arc<Mutex<HashMap<String, HWND>>>,
    pipe_rx: std::sync::mpsc::Receiver<String>,
    completed_rx: tokio::sync::mpsc::UnboundedReceiver<Arc<DownloadItem>>,
    hwnd_atomic: Arc<AtomicIsize>,

    clipboard: Option<arboard::Clipboard>,
    last_clip: String,
    last_clip_check: Instant,
    pending_clip_url: Option<String>,

    taskbar_created_msg: u32,
    exiting: bool,
}

impl MainWinState {
    fn selected_items(&self) -> Vec<Arc<DownloadItem>> {
        let sel = get_listview_selected_indices(self.list);
        let all = self.mgr.get_items();
        let by_id: HashMap<String, Arc<DownloadItem>> =
            all.into_iter().map(|it| (it.id(), it)).collect();
        sel.into_iter()
            .filter_map(|idx| self.row_ids.get(idx))
            .filter_map(|id| by_id.get(id).cloned())
            .collect()
    }
}

fn hinst() -> HINSTANCE {
    unsafe { GetModuleHandleW(std::ptr::null()) }
}

fn category_icon_index(cat: &str) -> i32 {
    for (i, &c) in Categories::NAMES.iter().enumerate() {
        if c == cat {
            return i as i32;
        }
    }
    5
}

fn get_listview_selected_indices(lv: HWND) -> Vec<usize> {
    use windows_sys::Win32::UI::Controls::{LVNI_SELECTED, LVM_GETNEXTITEM};
    let mut out = Vec::new();
    let mut idx: isize = -1;
    unsafe {
        loop {
            idx = SendMessageW(lv, LVM_GETNEXTITEM, idx as usize, LVNI_SELECTED as isize);
            if idx < 0 {
                break;
            }
            out.push(idx as usize);
        }
    }
    out
}

fn select_all_listview(lv: HWND) {
    let mut lvi: LVITEMW = unsafe { std::mem::zeroed() };
    lvi.stateMask = LVIS_SELECTED;
    lvi.state = LVIS_SELECTED;
    unsafe {
        SendMessageW(
            lv,
            LVM_SETITEMSTATE,
            usize::MAX, // -1 applies to all items
            &lvi as *const _ as isize,
        );
    }
}

fn is_downloadable_clipboard_url(s: &str) -> bool {
    let t = s.trim();
    if t.len() > 2048 || t.contains('\n') || t.contains(' ') {
        return false;
    }
    if MagnetLink::is_magnet(t) {
        return true;
    }
    let low = t.to_ascii_lowercase();
    if !(low.starts_with("http://") || low.starts_with("https://")) {
        return false;
    }
    let path_part = low.split('?').next().unwrap_or(&low);
    const EXTS: &[&str] = &[
        ".zip", ".rar", ".7z", ".tar", ".gz", ".xz", ".bz2", ".iso", ".exe", ".msi", ".msix",
        ".mp4", ".mkv", ".avi", ".mov", ".webm", ".mp3", ".flac", ".wav", ".aac", ".pdf",
        ".docx", ".xlsx", ".pptx", ".apk", ".dmg", ".torrent",
    ];
    EXTS.iter().any(|ext| path_part.ends_with(ext))
}

fn format_item_cells(it: &Arc<DownloadItem>) -> ([String; 7], i32) {
    let downloaded = it.get_downloaded();
    let m = it.meta.lock().unwrap();
    let name = if m.file_name.trim().is_empty() {
        m.url.clone()
    } else {
        m.file_name.clone()
    };

    let size_str = if m.total_size > 0 {
        Fmt::size(m.total_size)
    } else if m.probed {
        "Unknown".into()
    } else {
        "-".into()
    };

    let status_str = match m.status {
        DownloadStatus::Complete => "Complete".into(),
        DownloadStatus::Downloading => {
            if m.total_size > 0 {
                let pct = ((downloaded as f64 / m.total_size as f64) * 100.0).min(100.0);
                format!("{:.1}%", pct)
            } else {
                format!("{} downloaded", Fmt::size(downloaded as i64))
            }
        }
        DownloadStatus::Connecting => {
            if let Some(ref det) = m.status_detail {
                if !det.is_empty() {
                    det.clone()
                } else {
                    "Connecting...".into()
                }
            } else {
                "Connecting...".into()
            }
        }
        DownloadStatus::Queued => "Queued".into(),
        DownloadStatus::Stopped => {
            if downloaded > 0 && m.total_size > 0 {
                let pct = ((downloaded as f64 / m.total_size as f64) * 100.0).min(100.0);
                format!("Paused ({:.1}%)", pct)
            } else {
                "Stopped".into()
            }
        }
        DownloadStatus::Error => {
            let err = m.error.as_deref().unwrap_or("Error");
            format!("Error: {}", err)
        }
    };

    let time_str = if m.status == DownloadStatus::Downloading && m.speed > 100.0 && m.total_size > 0
    {
        let rem = (m.total_size as u64).saturating_sub(downloaded);
        Fmt::time(rem as f64 / m.speed)
    } else {
        String::new()
    };

    let speed_str = if m.status.is_active() && m.speed > 0.0 {
        Fmt::speed(m.speed)
    } else {
        String::new()
    };

    let last_try = if m.last_try_ticks > 0 {
        format_dotnet_ticks(m.last_try_ticks)
    } else {
        String::new()
    };

    let desc = if m.is_torrent || MagnetLink::is_magnet(&m.url) {
        if m.connected_peers > 0 {
            format!("Torrent ({} peers) — {}", m.connected_peers, m.url)
        } else {
            format!("Torrent — {}", m.url)
        }
    } else {
        m.url.clone()
    };

    let img_idx = if m.is_torrent || MagnetLink::is_magnet(&m.url) {
        6 // torrent icon
    } else {
        category_icon_index(Categories::for_file(&m.file_name))
    };

    (
        [name, size_str, status_str, time_str, speed_str, last_try, desc],
        img_idx,
    )
}

fn add_iml_glyph(iml: HIMAGELIST, glyph: &str, (r, g, b): (u8, u8, u8), size: i32) {
    let bmp: HBITMAP = win_util::glyph_bitmap(glyph, r, g, b, size);
    if !bmp.is_null() {
        unsafe {
            ImageList_Add(iml, bmp, std::ptr::null_mut());
            windows_sys::Win32::Graphics::Gdi::DeleteObject(bmp);
        }
    }
}

fn build_menus() -> (HMENU, HMENU) {
    unsafe {
        let bar = CreateMenu();

        let tasks = CreatePopupMenu();
        AppendMenuW(tasks, MF_STRING, IDM_ADD_URL as usize, wide("Add new download...\tCtrl+N").as_ptr());
        AppendMenuW(tasks, MF_STRING, IDM_ADD_TORRENT as usize, wide("Open torrent file...").as_ptr());
        AppendMenuW(tasks, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(tasks, MF_STRING, IDM_START_QUEUE as usize, wide("Start main queue").as_ptr());
        AppendMenuW(tasks, MF_STRING, IDM_STOP_QUEUE as usize, wide("Stop main queue").as_ptr());
        AppendMenuW(tasks, MF_STRING, IDM_PAUSE_ALL as usize, wide("Pause all downloads").as_ptr());
        AppendMenuW(tasks, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(tasks, MF_STRING, IDM_EXIT as usize, wide("Exit").as_ptr());

        let downloads = CreatePopupMenu();
        AppendMenuW(downloads, MF_STRING, IDM_RESUME as usize, wide("Resume\tEnter").as_ptr());
        AppendMenuW(downloads, MF_STRING, IDM_PAUSE as usize, wide("Pause").as_ptr());
        AppendMenuW(downloads, MF_STRING, IDM_STOP as usize, wide("Stop").as_ptr());
        AppendMenuW(downloads, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(downloads, MF_STRING, IDM_OPEN_FILE as usize, wide("Open file").as_ptr());
        AppendMenuW(downloads, MF_STRING, IDM_OPEN_FOLDER as usize, wide("Open folder").as_ptr());
        AppendMenuW(downloads, MF_STRING, IDM_SHOW_PROGRESS as usize, wide("Show download progress").as_ptr());
        AppendMenuW(downloads, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(downloads, MF_STRING, IDM_REDOWNLOAD as usize, wide("Redownload").as_ptr());
        AppendMenuW(downloads, MF_STRING, IDM_REMOVE as usize, wide("Remove\tDel").as_ptr());
        AppendMenuW(downloads, MF_STRING, IDM_REMOVE_WITH_FILE as usize, wide("Remove with file").as_ptr());
        AppendMenuW(downloads, MF_STRING, IDM_REMOVE_DONE as usize, wide("Remove all completed").as_ptr());

        let view = CreatePopupMenu();
        AppendMenuW(view, MF_STRING | MF_CHECKED, IDM_TOGGLE_TREE as usize, wide("Categories pane").as_ptr());
        AppendMenuW(view, MF_STRING, IDM_REFRESH as usize, wide("Refresh\tF5").as_ptr());

        let options = CreatePopupMenu();
        AppendMenuW(options, MF_STRING, IDM_OPTIONS as usize, wide("Settings...").as_ptr());
        AppendMenuW(options, MF_STRING, IDM_BROWSER_SETUP as usize, wide("Browser integration...").as_ptr());

        let help = CreatePopupMenu();
        AppendMenuW(help, MF_STRING, IDM_ABOUT as usize, wide("About SwiftGet...").as_ptr());

        AppendMenuW(bar, MF_POPUP, tasks as usize, wide("&Tasks").as_ptr());
        AppendMenuW(bar, MF_POPUP, downloads as usize, wide("&Downloads").as_ptr());
        AppendMenuW(bar, MF_POPUP, view as usize, wide("&View").as_ptr());
        AppendMenuW(bar, MF_POPUP, options as usize, wide("&Options").as_ptr());
        AppendMenuW(bar, MF_POPUP, help as usize, wide("&Help").as_ptr());

        (bar, view)
    }
}

fn create_toolbar(parent: HWND) -> (HWND, HIMAGELIST, i32) {
    unsafe {
        let tb = CreateWindowExW(
            0,
            TOOLBARCLASSNAMEW,
            std::ptr::null(),
            WS_CHILD
                | WS_VISIBLE
                | TBSTYLE_FLAT
                | TBSTYLE_TOOLTIPS
                | (CCS_TOP as u32)
                | (CCS_NODIVIDER as u32),
            0,
            0,
            0,
            0,
            parent,
            IDC_TOOLBAR as _,
            hinst(),
            std::ptr::null(),
        );
        SendMessageW(
            tb,
            TB_BUTTONSTRUCTSIZE,
            std::mem::size_of::<TBBUTTON>(),
            0,
        );

        let icon_sz = px(24);
        let iml = ImageList_Create(icon_sz, icon_sz, ILC_COLOR32, 12, 2);
        add_iml_glyph(iml, win_util::GLYPH_ADD, (0, 120, 215), icon_sz); // 0: Add URL
        add_iml_glyph(iml, win_util::GLYPH_DOWNLOAD, (120, 70, 190), icon_sz); // 1: Torrent
        add_iml_glyph(iml, win_util::GLYPH_PLAY, (30, 150, 60), icon_sz); // 2: Resume
        add_iml_glyph(iml, win_util::GLYPH_PAUSE, (220, 140, 20), icon_sz); // 3: Pause
        add_iml_glyph(iml, win_util::GLYPH_STOP, (200, 60, 60), icon_sz); // 4: Stop
        add_iml_glyph(iml, win_util::GLYPH_DELETE, (170, 50, 50), icon_sz); // 5: Remove
        add_iml_glyph(iml, win_util::GLYPH_CHECK, (40, 140, 90), icon_sz); // 6: Clear Done
        add_iml_glyph(iml, win_util::GLYPH_CLOCK, (0, 120, 215), icon_sz); // 7: Start Q
        add_iml_glyph(iml, win_util::GLYPH_STOP, (110, 110, 110), icon_sz); // 8: Stop Q
        add_iml_glyph(iml, win_util::GLYPH_SETTINGS, (70, 80, 95), icon_sz); // 9: Options
        add_iml_glyph(iml, win_util::GLYPH_PAGE, (0, 120, 215), icon_sz); // 10: Browser

        SendMessageW(tb, TB_SETBITMAPSIZE, 0, ((icon_sz as isize) << 16) | (icon_sz as isize));
        SendMessageW(tb, TB_SETIMAGELIST, 0, iml as isize);

        let mut strings: Vec<u16> = Vec::new();
        for lbl in [
            "Add URL",
            "Torrent",
            "Resume",
            "Pause",
            "Stop",
            "Remove",
            "Clear Done",
            "Start Queue",
            "Stop Queue",
            "Options",
            "Browser",
        ] {
            strings.extend(lbl.encode_utf16());
            strings.push(0);
        }
        strings.push(0);
        let base_str = SendMessageW(tb, TB_ADDSTRINGW, 0, strings.as_ptr() as isize);

        let btn = |bmp: i32, cmd: u16, str_off: isize| -> TBBUTTON {
            TBBUTTON {
                iBitmap: bmp,
                idCommand: cmd as i32,
                fsState: TBSTATE_ENABLED as u8,
                fsStyle: (BTNS_BUTTON | BTNS_SHOWTEXT) as u8,
                #[cfg(target_arch = "x86_64")]
                bReserved: [0; 6],
                #[cfg(target_arch = "x86")]
                bReserved: [0; 2],
                dwData: 0,
                iString: base_str + str_off,
            }
        };
        let sep = || -> TBBUTTON {
            TBBUTTON {
                iBitmap: px(8),
                idCommand: 0,
                fsState: 0,
                fsStyle: BTNS_SEP as u8,
                #[cfg(target_arch = "x86_64")]
                bReserved: [0; 6],
                #[cfg(target_arch = "x86")]
                bReserved: [0; 2],
                dwData: 0,
                iString: 0,
            }
        };

        let buttons = [
            btn(0, IDM_ADD_URL, 0),
            btn(1, IDM_ADD_TORRENT, 1),
            sep(),
            btn(2, IDM_RESUME, 2),
            btn(3, IDM_PAUSE, 3),
            btn(4, IDM_STOP, 4),
            btn(5, IDM_REMOVE, 5),
            btn(6, IDM_REMOVE_DONE, 6),
            sep(),
            btn(7, IDM_START_QUEUE, 7),
            btn(8, IDM_STOP_QUEUE, 8),
            sep(),
            btn(9, IDM_OPTIONS, 9),
            btn(10, IDM_BROWSER_SETUP, 10),
        ];

        SendMessageW(
            tb,
            TB_SETBUTTONSIZE,
            0,
            ((px(52) as isize) << 16) | (px(66) as isize),
        );
        SendMessageW(
            tb,
            TB_ADDBUTTONSW,
            buttons.len(),
            buttons.as_ptr() as isize,
        );
        SendMessageW(tb, TB_AUTOSIZE, 0, 0);

        let mut r: RECT = std::mem::zeroed();
        GetWindowRect(tb, &mut r);
        let h = (r.bottom - r.top).max(px(54));
        (tb, iml, h)
    }
}

fn create_tree(parent: HWND, font: HFONT) -> (HWND, HIMAGELIST) {
    unsafe {
        let tree = CreateWindowExW(
            0,
            WC_TREEVIEWW,
            std::ptr::null(),
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | TVS_HASBUTTONS
                | TVS_HASLINES
                | TVS_LINESATROOT
                | TVS_SHOWSELALWAYS,
            0,
            0,
            100,
            100,
            parent,
            IDC_TREE as _,
            hinst(),
            std::ptr::null(),
        );
        win_util::set_font(tree, font);

        let sz = px(16);
        let iml = ImageList_Create(sz, sz, ILC_COLOR32, 12, 2);
        // 0..5 categories, 6 torrent, 7 all downloads, 8 unfinished, 9 finished, 10 queue
        for &cat in Categories::NAMES.iter() {
            add_iml_glyph(iml, win_util::GLYPH_PAGE, win_util::category_rgb(cat), sz);
        }
        add_iml_glyph(iml, win_util::GLYPH_DOWNLOAD, (120, 70, 190), sz); // 6
        add_iml_glyph(iml, win_util::GLYPH_FOLDER, (215, 160, 40), sz); // 7
        add_iml_glyph(iml, win_util::GLYPH_PAUSE, (200, 120, 20), sz); // 8
        add_iml_glyph(iml, win_util::GLYPH_CHECK, (40, 150, 70), sz); // 9
        add_iml_glyph(iml, win_util::GLYPH_CLOCK, (0, 120, 215), sz); // 10

        SendMessageW(tree, TVM_SETIMAGELIST, TVSIL_NORMAL as usize, iml as isize);

        let insert = |parent_item: isize, text: &str, icon: i32, tag: isize| -> isize {
            let mut wt = wide(text);
            let mut tvis: TVINSERTSTRUCTW = std::mem::zeroed();
            tvis.hParent = parent_item as _;
            tvis.hInsertAfter = TVI_LAST;
            tvis.Anonymous.item.mask = TVIF_TEXT | TVIF_IMAGE | TVIF_SELECTEDIMAGE | TVIF_PARAM;
            tvis.Anonymous.item.pszText = wt.as_mut_ptr();
            tvis.Anonymous.item.iImage = icon;
            tvis.Anonymous.item.iSelectedImage = icon;
            tvis.Anonymous.item.lParam = tag;
            SendMessageW(tree, TVM_INSERTITEMW, 0, &tvis as *const _ as isize)
        };

        let all_node = insert(TVI_ROOT as isize, "All Downloads", 7, FILTER_ALL);
        for (i, &cat) in Categories::NAMES.iter().enumerate() {
            insert(all_node, cat, i as i32, FILTER_CAT_BASE + i as isize);
        }
        insert(TVI_ROOT as isize, "Torrents", 6, FILTER_TORRENTS);
        insert(TVI_ROOT as isize, "Unfinished", 8, FILTER_UNFINISHED);
        insert(TVI_ROOT as isize, "Finished", 9, FILTER_FINISHED);
        let q_node = insert(TVI_ROOT as isize, "Queues", 10, FILTER_QUEUE);
        insert(q_node, "Main download queue", 10, FILTER_QUEUE);

        SendMessageW(tree, TVM_EXPAND, TVE_EXPAND as usize, all_node);
        SendMessageW(tree, TVM_EXPAND, TVE_EXPAND as usize, q_node);
        SendMessageW(tree, TVM_SELECTITEM, TVGN_CARET as usize, all_node);

        (tree, iml)
    }
}

fn create_listview(parent: HWND, font: HFONT) -> (HWND, HIMAGELIST) {
    unsafe {
        let lv = CreateWindowExW(
            0,
            WC_LISTVIEWW,
            std::ptr::null(),
            WS_CHILD | WS_VISIBLE | WS_BORDER | LVS_REPORT | LVS_SHOWSELALWAYS,
            0,
            0,
            100,
            100,
            parent,
            IDC_LIST as _,
            hinst(),
            std::ptr::null(),
        );
        win_util::set_font(lv, font);

        let ex = LVS_EX_FULLROWSELECT | LVS_EX_GRIDLINES | LVS_EX_DOUBLEBUFFER | LVS_EX_INFOTIP;
        SendMessageW(lv, LVM_SETEXTENDEDLISTVIEWSTYLE, ex as usize, ex as isize);

        let sz = px(16);
        let iml = ImageList_Create(sz, sz, ILC_COLOR32, 8, 2);
        for &cat in Categories::NAMES.iter() {
            add_iml_glyph(iml, win_util::GLYPH_PAGE, win_util::category_rgb(cat), sz);
        }
        add_iml_glyph(iml, win_util::GLYPH_DOWNLOAD, (120, 70, 190), sz); // 6: torrent
        SendMessageW(lv, LVM_SETIMAGELIST, LVSIL_SMALL as usize, iml as isize);

        let cols = [
            ("File Name", 240, LVCFMT_LEFT),
            ("Size", 85, LVCFMT_RIGHT),
            ("Status", 125, LVCFMT_LEFT),
            ("Time Left", 85, LVCFMT_RIGHT),
            ("Transfer Rate", 105, LVCFMT_RIGHT),
            ("Last Try", 135, LVCFMT_LEFT),
            ("Description", 250, LVCFMT_LEFT),
        ];

        for (i, (title, w, fmt)) in cols.iter().enumerate() {
            let mut wt = wide(title);
            let mut col: LVCOLUMNW = std::mem::zeroed();
            col.mask = LVCF_TEXT | LVCF_WIDTH | LVCF_FMT;
            col.fmt = *fmt;
            col.cx = px(*w);
            col.pszText = wt.as_mut_ptr();
            SendMessageW(lv, LVM_INSERTCOLUMNW, i, &col as *const _ as isize);
        }

        (lv, iml)
    }
}

fn create_statusbar(parent: HWND, font: HFONT) -> (HWND, i32) {
    unsafe {
        let sb = CreateWindowExW(
            0,
            STATUSCLASSNAMEW,
            std::ptr::null(),
            WS_CHILD | WS_VISIBLE | SBARS_SIZEGRIP,
            0,
            0,
            0,
            0,
            parent,
            IDC_STATUS as _,
            hinst(),
            std::ptr::null(),
        );
        win_util::set_font(sb, font);
        let mut r: RECT = std::mem::zeroed();
        GetWindowRect(sb, &mut r);
        let h = (r.bottom - r.top).max(px(22));
        (sb, h)
    }
}

fn layout_children(state: &mut MainWinState) {
    unsafe {
        let mut cr: RECT = std::mem::zeroed();
        GetClientRect(state.hwnd, &mut cr);
        let w = (cr.right - cr.left).max(1);
        let h = (cr.bottom - cr.top).max(1);

        SendMessageW(state.toolbar, TB_AUTOSIZE, 0, 0);
        let mut tr: RECT = std::mem::zeroed();
        GetWindowRect(state.toolbar, &mut tr);
        state.tb_height = (tr.bottom - tr.top).max(px(54));

        SendMessageW(state.status, WM_SIZE, 0, 0);
        let mut sr: RECT = std::mem::zeroed();
        GetWindowRect(state.status, &mut sr);
        state.sb_height = (sr.bottom - sr.top).max(px(22));

        let parts = [w - px(290), w - px(140), -1];
        SendMessageW(
            state.status,
            SB_SETPARTS,
            parts.len(),
            parts.as_ptr() as isize,
        );

        let body_y = state.tb_height;
        let body_h = (h - state.tb_height - state.sb_height).max(0);

        if state.show_tree {
            let max_split = (w - px(220)).max(px(120));
            state.splitter_x = state.splitter_x.clamp(px(120), max_split);
            let split_gap = px(5);
            ShowWindow(state.tree, SW_SHOW);
            MoveWindow(state.tree, 0, body_y, state.splitter_x, body_h, 1);
            MoveWindow(
                state.list,
                state.splitter_x + split_gap,
                body_y,
                (w - state.splitter_x - split_gap).max(0),
                body_h,
                1,
            );
        } else {
            ShowWindow(state.tree, SW_HIDE);
            MoveWindow(state.list, 0, body_y, w, body_h, 1);
        }
    }
}

fn tray_add(hwnd: HWND, icon: HICON) {
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_APP_TRAY;
        nid.hIcon = icon;
        let tip = "SwiftGet";
        for (i, u) in tip.encode_utf16().enumerate().take(nid.szTip.len() - 1) {
            nid.szTip[i] = u;
        }
        Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn tray_delete(hwnd: HWND) {
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn tray_balloon(hwnd: HWND, title: &str, body: &str) {
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_INFO;
        nid.dwInfoFlags = NIIF_INFO;
        for (i, u) in title.encode_utf16().enumerate().take(nid.szInfoTitle.len() - 1) {
            nid.szInfoTitle[i] = u;
        }
        for (i, u) in body.encode_utf16().enumerate().take(nid.szInfo.len() - 1) {
            nid.szInfo[i] = u;
        }
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn tray_tip_update(hwnd: HWND, tip: &str) {
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_TIP;
        for (i, u) in tip.encode_utf16().enumerate().take(nid.szTip.len() - 1) {
            nid.szTip[i] = u;
        }
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn restore_main_window(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        } else {
            ShowWindow(hwnd, SW_SHOW);
        }
        SetForegroundWindow(hwnd);
    }
}

fn refresh_ui(state: &mut MainWinState) {
    let all_items = state.mgr.get_items();
    let visible: Vec<Arc<DownloadItem>> = all_items
        .iter()
        .filter(|it| state.filter.matches(it))
        .cloned()
        .collect();

    let new_ids: Vec<String> = visible.iter().map(|it| it.id()).collect();
    let mut formatted: Vec<([String; 7], i32)> = visible.iter().map(format_item_cells).collect();

    // Keep track of currently selected IDs before modifying listview
    let cur_sel = get_listview_selected_indices(state.list);
    if !cur_sel.is_empty() && !state.row_ids.is_empty() {
        state.selected_ids = cur_sel
            .into_iter()
            .filter_map(|i| state.row_ids.get(i).cloned())
            .collect();
    }

    unsafe {
        if new_ids != state.row_ids {
            SendMessageW(state.list, WM_SETREDRAW, 0, 0);
            SendMessageW(state.list, LVM_DELETEALLITEMS, 0, 0);

            for (row_idx, (cells, img)) in formatted.iter().enumerate() {
                let mut w_col0 = wide(&cells[0]);
                let mut lvi: LVITEMW = std::mem::zeroed();
                lvi.mask = LVIF_TEXT | LVIF_IMAGE | LVIF_STATE;
                lvi.iItem = row_idx as i32;
                lvi.iSubItem = 0;
                lvi.iImage = *img;
                lvi.pszText = w_col0.as_mut_ptr();
                if let Some(id) = new_ids.get(row_idx) {
                    if state.selected_ids.contains(id) {
                        lvi.stateMask = LVIS_SELECTED;
                        lvi.state = LVIS_SELECTED;
                    }
                }
                SendMessageW(state.list, LVM_INSERTITEMW, 0, &lvi as *const _ as isize);

                for col in 1..7 {
                    if !cells[col].is_empty() {
                        let mut wc = wide(&cells[col]);
                        let mut sub: LVITEMW = std::mem::zeroed();
                        sub.iSubItem = col as i32;
                        sub.pszText = wc.as_mut_ptr();
                        SendMessageW(
                            state.list,
                            LVM_SETITEMTEXTW,
                            row_idx,
                            &sub as *const _ as isize,
                        );
                    }
                }
            }

            SendMessageW(state.list, WM_SETREDRAW, 1, 0);
            state.row_ids = new_ids;
            state.row_cache = formatted.iter().map(|(c, _)| c.clone()).collect();
            state.row_img_cache = formatted.iter().map(|(_, i)| *i).collect();
        } else {
            for (row_idx, (cells, img)) in formatted.drain(..).enumerate() {
                if state.row_img_cache.get(row_idx) != Some(&img) {
                    let mut lvi: LVITEMW = std::mem::zeroed();
                    lvi.mask = LVIF_IMAGE;
                    lvi.iItem = row_idx as i32;
                    lvi.iImage = img;
                    SendMessageW(
                        state.list,
                        windows_sys::Win32::UI::Controls::LVM_SETITEMW,
                        0,
                        &lvi as *const _ as isize,
                    );
                    if let Some(slot) = state.row_img_cache.get_mut(row_idx) {
                        *slot = img;
                    }
                }

                for col in 0..7 {
                    let changed = state
                        .row_cache
                        .get(row_idx)
                        .map(|prev| prev[col] != cells[col])
                        .unwrap_or(true);
                    if changed {
                        let mut wc = wide(&cells[col]);
                        let mut sub: LVITEMW = std::mem::zeroed();
                        sub.iSubItem = col as i32;
                        sub.pszText = wc.as_mut_ptr();
                        SendMessageW(
                            state.list,
                            LVM_SETITEMTEXTW,
                            row_idx,
                            &sub as *const _ as isize,
                        );
                        if let Some(prev) = state.row_cache.get_mut(row_idx) {
                            prev[col] = cells[col].clone();
                        }
                    }
                }
            }
        }
    }

    // Update toolbar & menu enable state
    let sel_items = state.selected_items();
    let has_sel = !sel_items.is_empty();
    let can_resume = sel_items.iter().any(|it| {
        matches!(
            it.status(),
            DownloadStatus::Stopped | DownloadStatus::Error | DownloadStatus::Queued
        )
    });
    let can_pause = sel_items.iter().any(|it| it.status().is_active());
    let has_done = all_items
        .iter()
        .any(|it| it.status() == DownloadStatus::Complete);
    let any_active = all_items.iter().any(|it| it.status().is_active());
    let queue_running = all_items.iter().any(|it| {
        let m = it.meta.lock().unwrap();
        m.in_queue && (m.status == DownloadStatus::Queued || m.status.is_active())
    });

    unsafe {
        SendMessageW(state.toolbar, TB_ENABLEBUTTON, IDM_RESUME as usize, can_resume as isize);
        SendMessageW(state.toolbar, TB_ENABLEBUTTON, IDM_PAUSE as usize, can_pause as isize);
        SendMessageW(state.toolbar, TB_ENABLEBUTTON, IDM_STOP as usize, (can_pause || has_sel) as isize);
        SendMessageW(state.toolbar, TB_ENABLEBUTTON, IDM_REMOVE as usize, has_sel as isize);
        SendMessageW(state.toolbar, TB_ENABLEBUTTON, IDM_REMOVE_DONE as usize, has_done as isize);
        SendMessageW(state.toolbar, TB_ENABLEBUTTON, IDM_START_QUEUE as usize, (!queue_running) as isize);
        SendMessageW(state.toolbar, TB_ENABLEBUTTON, IDM_STOP_QUEUE as usize, queue_running as isize);

        let en = |cmd: u16, ok: bool| {
            EnableMenuItem(
                state.hmenu,
                cmd as u32,
                MF_BYCOMMAND | if ok { MF_ENABLED } else { MF_GRAYED | MF_DISABLED },
            );
        };
        en(IDM_RESUME, can_resume);
        en(IDM_PAUSE, can_pause);
        en(IDM_STOP, can_pause || has_sel);
        en(IDM_REMOVE, has_sel);
        en(IDM_REMOVE_WITH_FILE, has_sel);
        en(IDM_REMOVE_DONE, has_done);
        en(IDM_OPEN_FILE, has_sel);
        en(IDM_OPEN_FOLDER, has_sel);
        en(IDM_REDOWNLOAD, has_sel);
        en(IDM_SHOW_PROGRESS, has_sel);
        en(IDM_PAUSE_ALL, any_active);
        en(IDM_START_QUEUE, !queue_running);
        en(IDM_STOP_QUEUE, queue_running);
    }

    // Update status bar & tray tooltip
    let active = state.mgr.active_count();
    let speed = state.mgr.total_speed();
    let p0 = format!("{} downloads ({} active)", visible.len(), active);
    let p1 = if speed > 0.0 {
        format!("Speed: {}", Fmt::speed(speed))
    } else {
        "Speed: 0 B/s".into()
    };
    let p2 = if queue_running {
        "Queue: Running"
    } else {
        "Queue: Idle"
    };
    unsafe {
        SendMessageW(state.status, SB_SETTEXTW, 0, wide(&p0).as_ptr() as isize);
        SendMessageW(state.status, SB_SETTEXTW, 1, wide(&p1).as_ptr() as isize);
        SendMessageW(state.status, SB_SETTEXTW, 2, wide(p2).as_ptr() as isize);
    }

    let tip = if active > 0 {
        format!("SwiftGet — {} active ({})", active, Fmt::speed(speed))
    } else {
        "SwiftGet".into()
    };
    tray_tip_update(state.hwnd, &tip);
}

fn spawn_add_and_maybe_open(
    state: &mut MainWinState,
    urls: Vec<String>,
    folder: String,
    start_now: bool,
    referer: Option<String>,
    cookie: Option<String>,
    user_agent: Option<String>,
) {
    let show_prog = state.mgr.ctx.settings.lock().unwrap().show_progress_dialog;
    let mgr = state.mgr.clone();
    let trackers = state.trackers.clone();
    let hwnd_raw = state.hwnd as isize;
    let open_prog = start_now && show_prog && urls.len() == 1;

    let mut created_items = Vec::new();
    {
        let _guard = state.rt.enter();
        for u in urls {
            let it = mgr.add(
                &u,
                Some(&folder),
                !start_now,
                referer.as_deref(),
                cookie.as_deref(),
                user_agent.as_deref(),
            );
            if start_now {
                mgr.start(&it);
            }
            created_items.push(it);
        }
    }

    if open_prog {
        if let Some(it) = created_items.into_iter().next() {
            dialogs::open_progress_window(mgr, it, trackers);
        }
    }

    unsafe {
        PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
    }
}

fn prompt_add_url(state: &mut MainWinState, prefill: Option<&str>, topmost: bool) {
    let def_folder = state.mgr.ctx.settings.lock().unwrap().default_folder.clone();
    if let Some((urls, folder, start_now)) =
        dialogs::show_add_dialog(state.hwnd, &def_folder, prefill, topmost)
    {
        spawn_add_and_maybe_open(state, urls, folder, start_now, None, None, None);
    }
}

fn prompt_add_torrent(state: &mut MainWinState) {
    if let Some(path) = rfd::FileDialog::new()
        .set_title("Open Torrent File")
        .add_filter("Torrent files", &["torrent"])
        .pick_file()
    {
        let path_str = path.to_string_lossy().to_string();
        prompt_add_url(state, Some(&path_str), false);
    }
}

fn drain_pipe_messages(state: &mut MainWinState) {
    while let Ok(msg) = state.pipe_rx.try_recv() {
        let trimmed = msg.trim();
        if trimmed.eq_ignore_ascii_case("SHOW") {
            restore_main_window(state.hwnd);
        } else if let Some(rest) = trimmed.strip_prefix("ADD ") {
            let u = rest.trim();
            if !u.is_empty() {
                restore_main_window(state.hwnd);
                prompt_add_url(state, Some(u), true);
            }
        } else if trimmed.starts_with('{') {
            if let Ok(req) = serde_json::from_str::<PipeAddJson>(trimmed) {
                if req.cmd.as_deref() == Some("add") {
                    if let Some(u) = req.url {
                        let u = u.trim().to_string();
                        if !u.is_empty() {
                            let def_folder =
                                state.mgr.ctx.settings.lock().unwrap().default_folder.clone();
                            if let Some((urls, folder, start_now)) =
                                dialogs::show_add_dialog(state.hwnd, &def_folder, Some(&u), true)
                            {
                                spawn_add_and_maybe_open(
                                    state,
                                    urls,
                                    folder,
                                    start_now,
                                    req.referer,
                                    req.cookie,
                                    req.user_agent,
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

fn drain_completed(state: &mut MainWinState) {
    while let Ok(it) = state.completed_rx.try_recv() {
        let _guard = state.rt.enter();
        win_util::play_asterisk();
        let name = it.meta.lock().unwrap().file_name.clone();
        tray_balloon(state.hwnd, "Download complete", &name);
        dialogs::show_complete_popup(&it);
    }
}

fn check_clipboard(state: &mut MainWinState) {
    if state.last_clip_check.elapsed() < Duration::from_secs(1) {
        return;
    }
    state.last_clip_check = Instant::now();

    let enabled = state.mgr.ctx.settings.lock().unwrap().monitor_clipboard;
    if !enabled {
        return;
    }

    if state.clipboard.is_none() {
        state.clipboard = arboard::Clipboard::new().ok();
    }
    if let Some(cb) = state.clipboard.as_mut() {
        if let Ok(txt) = cb.get_text() {
            let trimmed = txt.trim().to_string();
            if !trimmed.is_empty() && trimmed != state.last_clip {
                state.last_clip = trimmed.clone();
                if is_downloadable_clipboard_url(&trimmed) {
                    state.pending_clip_url = Some(trimmed.clone());
                    tray_balloon(
                        state.hwnd,
                        "SwiftGet: Link detected in clipboard",
                        &format!("Click here to download:\n{}", trimmed),
                    );
                }
            }
        }
    }
}

fn handle_command(state: &mut MainWinState, cmd: u16) {
    match cmd {
        IDM_ADD_URL => prompt_add_url(state, None, false),
        IDM_ADD_TORRENT => prompt_add_torrent(state),
        IDM_PAUSE_ALL => {
            let _guard = state.rt.enter();
            state.mgr.stop_all();
            refresh_ui(state);
        }
        IDM_START_QUEUE => {
            let _guard = state.rt.enter();
            state.mgr.start_queue();
            refresh_ui(state);
        }
        IDM_STOP_QUEUE => {
            let _guard = state.rt.enter();
            state.mgr.stop_queue();
            refresh_ui(state);
        }
        IDM_EXIT => {
            state.exiting = true;
            unsafe {
                DestroyWindow(state.hwnd);
            }
        }
        IDM_TRAY_OPEN => restore_main_window(state.hwnd),
        IDM_RESUME => {
            let _guard = state.rt.enter();
            let sel = state.selected_items();
            for it in &sel {
                state.mgr.start(it);
            }
            if sel.len() == 1 && state.mgr.ctx.settings.lock().unwrap().show_progress_dialog {
                dialogs::open_progress_window(
                    state.mgr.clone(),
                    sel[0].clone(),
                    state.trackers.clone(),
                );
            }
            refresh_ui(state);
        }
        IDM_PAUSE | IDM_STOP => {
            let _guard = state.rt.enter();
            for it in state.selected_items() {
                state.mgr.stop(&it);
            }
            refresh_ui(state);
        }
        IDM_REMOVE | IDM_REMOVE_WITH_FILE => {
            let sel = state.selected_items();
            if sel.is_empty() {
                return;
            }
            let delete_file = if cmd == IDM_REMOVE_WITH_FILE {
                if !win_util::msg_yes_no(
                    state.hwnd,
                    &format!("Delete {} selected download(s) AND their files from disk?", sel.len()),
                    "Remove Downloads",
                ) {
                    return;
                }
                true
            } else {
                let r = win_util::msg_yes_no_cancel(
                    state.hwnd,
                    &format!("Remove {} selected download(s) from list?\n\nClick Yes to also delete downloaded files from disk, No to keep files.", sel.len()),
                    "Remove Downloads",
                );
                if r != IDYES && r != IDNO {
                    return;
                }
                r == IDYES
            };

            let mgr = state.mgr.clone();
            let hwnd_raw = state.hwnd as isize;
            state.rt.spawn(async move {
                for it in sel {
                    mgr.remove_async(&it, delete_file).await;
                }
                unsafe {
                    PostMessageW(hwnd_raw as HWND, WM_APP_REFRESH, 0, 0);
                }
            });
        }
        IDM_REMOVE_DONE => {
            let _guard = state.rt.enter();
            state.mgr.remove_completed();
            refresh_ui(state);
        }
        IDM_OPEN_FILE => {
            if let Some(it) = state.selected_items().into_iter().next() {
                let m = it.meta.lock().unwrap();
                if let Some(ref p) = m.save_path {
                    if Path::new(p).exists() {
                        win_util::launch_path(state.hwnd, p, false);
                    } else {
                        win_util::msg_warn(state.hwnd, "File does not exist on disk yet.", "SwiftGet");
                    }
                }
            }
        }
        IDM_OPEN_FOLDER => {
            if let Some(it) = state.selected_items().into_iter().next() {
                let m = it.meta.lock().unwrap();
                if let Some(ref p) = m.save_path {
                    if Path::new(p).exists() {
                        win_util::launch_path(state.hwnd, p, true);
                        return;
                    }
                }
                if !m.folder.is_empty() {
                    win_util::launch_path(state.hwnd, &m.folder, false);
                }
            }
        }
        IDM_SHOW_PROGRESS => {
            for it in state.selected_items() {
                dialogs::open_progress_window(
                    state.mgr.clone(),
                    it,
                    state.trackers.clone(),
                );
            }
        }
        IDM_REDOWNLOAD => {
            let _guard = state.rt.enter();
            for it in state.selected_items() {
                state.mgr.redownload(&it);
            }
            refresh_ui(state);
        }
        IDM_COPY_URL => {
            if let Some(it) = state.selected_items().into_iter().next() {
                let u = it.meta.lock().unwrap().url.clone();
                if state.clipboard.is_none() {
                    state.clipboard = arboard::Clipboard::new().ok();
                }
                if let Some(cb) = state.clipboard.as_mut() {
                    state.last_clip = u.clone();
                    let _ = cb.set_text(u);
                }
            }
        }
        IDM_SELECT_ALL => select_all_listview(state.list),
        IDM_TOGGLE_TREE => {
            state.show_tree = !state.show_tree;
            unsafe {
                CheckMenuItem(
                    state.hmenu_view,
                    IDM_TOGGLE_TREE as u32,
                    MF_BYCOMMAND | if state.show_tree { MF_CHECKED } else { MF_UNCHECKED },
                );
            }
            layout_children(state);
        }
        IDM_REFRESH => refresh_ui(state),
        IDM_OPTIONS => {
            let _guard = state.rt.enter();
            if dialogs::show_options_dialog(state.hwnd, state.mgr.clone()) {
                refresh_ui(state);
            }
        }
        IDM_BROWSER_SETUP => dialogs::show_browser_setup_dialog(state.hwnd),
        IDM_ABOUT => {
            win_util::msg_info(
                state.hwnd,
                "SwiftGet 2.0 (Native Win32 + Rust Engine)\n\nFree multi-connection download manager for Windows\nwith BitTorrent / magnet support and Chrome/Edge extension.\n\nMIT License",
                "About SwiftGet",
            );
        }
        _ => {}
    }
}

fn show_list_context_menu(state: &mut MainWinState) {
    let sel = state.selected_items();
    if sel.is_empty() {
        return;
    }
    let can_resume = sel.iter().any(|it| {
        matches!(
            it.status(),
            DownloadStatus::Stopped | DownloadStatus::Error | DownloadStatus::Queued
        )
    });
    let can_pause = sel.iter().any(|it| it.status().is_active());
    let is_complete = sel.iter().any(|it| it.status() == DownloadStatus::Complete);

    unsafe {
        let m = CreatePopupMenu();
        AppendMenuW(
            m,
            MF_STRING | if is_complete { MF_ENABLED } else { MF_GRAYED },
            IDM_OPEN_FILE as usize,
            wide("Open file").as_ptr(),
        );
        AppendMenuW(m, MF_STRING, IDM_OPEN_FOLDER as usize, wide("Open folder").as_ptr());
        AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(
            m,
            MF_STRING | if can_resume { MF_ENABLED } else { MF_GRAYED },
            IDM_RESUME as usize,
            wide("Resume").as_ptr(),
        );
        AppendMenuW(
            m,
            MF_STRING | if can_pause { MF_ENABLED } else { MF_GRAYED },
            IDM_PAUSE as usize,
            wide("Pause").as_ptr(),
        );
        AppendMenuW(m, MF_STRING, IDM_STOP as usize, wide("Stop").as_ptr());
        AppendMenuW(m, MF_STRING, IDM_SHOW_PROGRESS as usize, wide("Show download progress").as_ptr());
        AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(m, MF_STRING, IDM_REDOWNLOAD as usize, wide("Redownload").as_ptr());
        AppendMenuW(m, MF_STRING, IDM_REMOVE as usize, wide("Remove").as_ptr());
        AppendMenuW(m, MF_STRING, IDM_REMOVE_WITH_FILE as usize, wide("Remove with file").as_ptr());
        AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(m, MF_STRING, IDM_COPY_URL as usize, wide("Copy URL").as_ptr());

        let mut pt: POINT = std::mem::zeroed();
        GetCursorPos(&mut pt);
        SetForegroundWindow(state.hwnd);
        TrackPopupMenu(m, TPM_LEFTALIGN | TPM_RIGHTBUTTON, pt.x, pt.y, 0, state.hwnd, std::ptr::null());
        DestroyMenu(m);
    }
}

fn show_tray_menu(state: &mut MainWinState) {
    unsafe {
        let m = CreatePopupMenu();
        AppendMenuW(m, MF_STRING, IDM_TRAY_OPEN as usize, wide("Open SwiftGet").as_ptr());
        AppendMenuW(m, MF_STRING, IDM_ADD_URL as usize, wide("Add new download...").as_ptr());
        AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(m, MF_STRING, IDM_START_QUEUE as usize, wide("Start main queue").as_ptr());
        AppendMenuW(m, MF_STRING, IDM_PAUSE_ALL as usize, wide("Pause all downloads").as_ptr());
        AppendMenuW(m, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(m, MF_STRING, IDM_EXIT as usize, wide("Exit").as_ptr());

        let mut pt: POINT = std::mem::zeroed();
        GetCursorPos(&mut pt);
        SetForegroundWindow(state.hwnd);
        TrackPopupMenu(
            m,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            state.hwnd,
            std::ptr::null(),
        );
        PostMessageW(state.hwnd, WM_NULL, 0, 0);
        DestroyMenu(m);
    }
}

fn on_double_click(state: &mut MainWinState) {
    let sel = state.selected_items();
    if let Some(it) = sel.into_iter().next() {
        if it.status() == DownloadStatus::Complete {
            let p = it.meta.lock().unwrap().save_path.clone();
            if let Some(path) = p {
                if Path::new(&path).exists() {
                    win_util::launch_path(state.hwnd, &path, false);
                    return;
                }
            }
        }
        dialogs::open_progress_window(state.mgr.clone(), it, state.trackers.clone());
    }
}

fn on_drop_files(state: &mut MainWinState, hdrop: HDROP) {
    unsafe {
        let count = DragQueryFileW(hdrop, u32::MAX, std::ptr::null_mut(), 0);
        let mut torrents = Vec::new();
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, std::ptr::null_mut(), 0);
            if len > 0 {
                let mut buf = vec![0u16; (len + 1) as usize];
                DragQueryFileW(hdrop, i, buf.as_mut_ptr(), len + 1);
                let path = String::from_utf16_lossy(&buf[..len as usize]);
                if path.to_ascii_lowercase().ends_with(".torrent") {
                    torrents.push(path);
                }
            }
        }
        DragFinish(hdrop);

        if torrents.len() == 1 {
            prompt_add_url(state, Some(&torrents[0]), false);
        } else if !torrents.is_empty() {
            let folder = state.mgr.ctx.settings.lock().unwrap().default_folder.clone();
            spawn_add_and_maybe_open(state, torrents, folder, true, None, None, None);
        }
    }
}

unsafe extern "system" fn main_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut MainWinState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;

    if msg == state.taskbar_created_msg && state.taskbar_created_msg != 0 {
        tray_add(hwnd, state.app_icon);
        return 0;
    }

    match msg {
        WM_SIZE => {
            if wparam == SIZE_MINIMIZED as usize {
                if state.mgr.ctx.settings.lock().unwrap().minimize_to_tray {
                    ShowWindow(hwnd, SW_HIDE);
                    return 0;
                }
            }
            layout_children(state);
            0
        }
        WM_SETCURSOR => {
            if state.show_tree && (lparam & 0xFFFF) as u32 == HTCLIENT {
                let mut pt: POINT = std::mem::zeroed();
                GetCursorPos(&mut pt);
                windows_sys::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt);
                if (pt.x - state.splitter_x).abs() <= px(6) && pt.y >= state.tb_height {
                    SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_SIZEWE));
                    return 1;
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            if state.show_tree && (x - state.splitter_x).abs() <= px(6) && y >= state.tb_height {
                state.dragging_split = true;
                SetCapture(hwnd);
                return 0;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            if state.dragging_split {
                let x = (lparam & 0xFFFF) as i16 as i32;
                state.splitter_x = x;
                layout_children(state);
                return 0;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONUP => {
            if state.dragging_split {
                state.dragging_split = false;
                ReleaseCapture();
                return 0;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_COMMAND => {
            let cmd = (wparam & 0xFFFF) as u16;
            handle_command(state, cmd);
            0
        }
        WM_NOTIFY => {
            let nm = &*(lparam as *const NMHDR);
            if nm.hwndFrom == state.tree && nm.code == TVN_SELCHANGEDW {
                let nmtv = &*(lparam as *const NMTREEVIEWW);
                state.filter = TreeFilter::from_tag(nmtv.itemNew.lParam);
                refresh_ui(state);
            } else if nm.hwndFrom == state.list {
                if nm.code == NM_DBLCLK {
                    on_double_click(state);
                } else if nm.code == NM_RCLICK {
                    show_list_context_menu(state);
                } else if nm.code == LVN_KEYDOWN {
                    let kd = &*(lparam as *const NMLVKEYDOWN);
                    if kd.wVKey == VK_DELETE {
                        handle_command(state, IDM_REMOVE);
                    } else if kd.wVKey == VK_RETURN {
                        on_double_click(state);
                    } else if kd.wVKey == b'A' as u16 && GetKeyState(VK_CONTROL as i32) < 0 {
                        select_all_listview(state.list);
                    }
                } else if nm.code == LVN_GETINFOTIPW {
                    // Let default INFOTIP show truncated text cleanly
                }
            }
            0
        }
        WM_DROPFILES => {
            on_drop_files(state, wparam as HDROP);
            0
        }
        WM_TIMER => {
            if wparam == IDT_TICK {
                drain_pipe_messages(state);
                drain_completed(state);
                check_clipboard(state);
                refresh_ui(state);
            }
            0
        }
        WM_APP_PIPE => {
            drain_pipe_messages(state);
            0
        }
        WM_APP_COMPLETED => {
            drain_completed(state);
            refresh_ui(state);
            0
        }
        WM_APP_REFRESH => {
            refresh_ui(state);
            0
        }
        WM_APP_TRAY => {
            let ev = (lparam & 0xFFFF) as u32;
            match ev {
                WM_LBUTTONDBLCLK => restore_main_window(hwnd),
                WM_RBUTTONUP => show_tray_menu(state),
                NIN_BALLOONUSERCLICK => {
                    if let Some(u) = state.pending_clip_url.take() {
                        restore_main_window(hwnd);
                        prompt_add_url(state, Some(&u), true);
                    }
                }
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            if !state.exiting && state.mgr.ctx.settings.lock().unwrap().minimize_to_tray {
                ShowWindow(hwnd, SW_HIDE);
                return 0;
            }
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            KillTimer(hwnd, IDT_TICK);
            tray_delete(hwnd);
            state.hwnd_atomic.store(0, Ordering::Relaxed);
            state.rt.block_on(state.mgr.shutdown());
            ImageList_Destroy(state.tb_iml);
            ImageList_Destroy(state.tree_iml);
            ImageList_Destroy(state.list_iml);
            windows_sys::Win32::Graphics::Gdi::DeleteObject(state.ui_font);
            DestroyIcon(state.app_icon);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub fn run(rt: tokio::runtime::Runtime, mgr: Arc<DownloadManager>, args: Vec<String>) {
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_WIN95_CLASSES
                | ICC_BAR_CLASSES
                | ICC_LISTVIEW_CLASSES
                | ICC_TREEVIEW_CLASSES
                | ICC_PROGRESS_CLASS
                | ICC_TAB_CLASSES,
        };
        InitCommonControlsEx(&icc);

        let app_icon = win_util::create_app_hicon();
        let class_name = wide("SwiftGetMainWndClass");
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(main_wnd_proc),
            hInstance: hinst(),
            hIcon: app_icon,
            hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
            hbrBackground: (windows_sys::Win32::Graphics::Gdi::COLOR_BTNFACE + 1) as HBRUSH,
            lpszClassName: class_name.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);

        let (hmenu, hmenu_view) = build_menus();
        let title = wide("SwiftGet");
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            px(1020),
            px(600),
            std::ptr::null_mut(),
            hmenu,
            hinst(),
            std::ptr::null(),
        );
        SetMenu(hwnd, hmenu);
        DragAcceptFiles(hwnd, 1);

        let ui_font = win_util::create_ui_font(false, 9);
        let (toolbar, tb_iml, tb_height) = create_toolbar(hwnd);
        let (tree, tree_iml) = create_tree(hwnd, ui_font);
        let (list, list_iml) = create_listview(hwnd, ui_font);
        let (status, sb_height) = create_statusbar(hwnd, ui_font);

        let hwnd_atomic = Arc::new(AtomicIsize::new(hwnd as isize));
        let (pipe_tx, pipe_rx) = std::sync::mpsc::channel::<String>();
        ipc::spawn_pipe_server(pipe_tx, hwnd_atomic.clone(), WM_APP_PIPE);

        let (comp_tx, comp_rx) = tokio::sync::mpsc::unbounded_channel();
        {
            let _guard = rt.enter();
            mgr.set_completed_listener(comp_tx);
        }

        let taskbar_created_msg = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());

        let mut state = Box::new(MainWinState {
            rt,
            mgr,
            hwnd,
            toolbar,
            tree,
            list,
            status,
            hmenu,
            hmenu_view,
            ui_font,
            app_icon,
            tb_iml,
            tree_iml,
            list_iml,
            show_tree: true,
            splitter_x: px(190),
            dragging_split: false,
            tb_height,
            sb_height,
            filter: TreeFilter::All,
            row_ids: Vec::new(),
            row_cache: Vec::new(),
            row_img_cache: Vec::new(),
            selected_ids: HashSet::new(),
            trackers: Arc::new(Mutex::new(HashMap::new())),
            pipe_rx,
            completed_rx: comp_rx,
            hwnd_atomic,
            clipboard: None,
            last_clip: String::new(),
            last_clip_check: Instant::now(),
            pending_clip_url: None,
            taskbar_created_msg,
            exiting: false,
        });

        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &mut *state as *mut MainWinState as isize);
        layout_children(&mut state);
        refresh_ui(&mut state);
        tray_add(hwnd, app_icon);
        SetTimer(hwnd, IDT_TICK, 400, None);

        let start_tray = args.iter().any(|a| a.eq_ignore_ascii_case("--tray"));
        if !start_tray {
            ShowWindow(hwnd, SW_SHOW);
        }

        // Check if launched with a URL or .torrent file on CLI
        if let Some(cli_arg) = args.iter().skip(1).find(|a| {
            let low = a.to_ascii_lowercase();
            low.starts_with("http://")
                || low.starts_with("https://")
                || MagnetLink::is_magnet(a)
                || (low.ends_with(".torrent") && Path::new(a).exists())
        }) {
            prompt_add_url(&mut state, Some(cli_arg), false);
        }

        let accels = [
            ACCEL {
                fVirt: (FVIRTKEY | FCONTROL) as u8,
                key: b'N' as u16,
                cmd: IDM_ADD_URL,
            },
            ACCEL {
                fVirt: FVIRTKEY as u8,
                key: VK_F5,
                cmd: IDM_REFRESH,
            },
        ];
        let haccel = CreateAcceleratorTableW(accels.as_ptr(), accels.len() as i32);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            if !haccel.is_null() && TranslateAcceleratorW(hwnd, haccel, &msg) != 0 {
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if !haccel.is_null() {
            DestroyAcceleratorTable(haccel);
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(state);
    }
}
