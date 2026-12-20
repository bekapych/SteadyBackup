use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, Ordering};
use windows_sys::Win32::{
    Foundation::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Shell::*, WindowsAndMessaging::*},
};

static MAIN: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(null_mut());
static LOCK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn take_lock() -> bool {
    LOCK.swap(false, Ordering::AcqRel)
}
const OPEN: u32 = WM_APP + 10;
const ICON: u32 = WM_APP + 11;
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub fn elevate() -> bool {
    let Ok(path) = std::env::current_exe() else {
        return false;
    };
    let exe: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    // Передаём только путь собственного приложения и фиксированный флаг.
    unsafe {
        ShellExecuteW(
            null_mut(),
            wide("runas").as_ptr(),
            exe.as_ptr(),
            wide("--elevated").as_ptr(),
            null(),
            SW_SHOWNORMAL,
        ) as usize
            > 32
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_WTSSESSION_CHANGE
        && matches!(
            w as u32,
            WTS_REMOTE_DISCONNECT | WTS_SESSION_LOCK | WTS_CONSOLE_DISCONNECT
        )
    {
        LOCK.store(true, Ordering::Release);
        return 0;
    }
    if msg == OPEN || (msg == ICON && matches!(l as u32, WM_LBUTTONUP | WM_RBUTTONUP)) {
        let main = MAIN.load(Ordering::Acquire);
        if !main.is_null() {
            ShowWindowAsync(main, SW_RESTORE);
            SetForegroundWindow(main);
        }
        return 0;
    }
    DefWindowProcW(hwnd, msg, w, l)
}

pub struct Tray(HWND, HICON);
fn app_icon() -> HICON {
    let bytes = include_bytes!("../../../gui/res/steady.ico");
    // В каталоге ICO смещение и размер хранятся в каждой 16-байтовой записи.
    for entry in bytes[6..]
        .as_chunks::<16>()
        .0
        .iter()
        .take(bytes[4] as usize)
    {
        if entry[0] != 32 {
            continue;
        }
        let len = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]);
        let offset = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        if let Some(data) = bytes.get(offset..offset + len as usize) {
            return unsafe { CreateIconFromResourceEx(data.as_ptr(), len, 1, 0x30000, 32, 32, 0) };
        }
    }
    null_mut()
}
impl Tray {
    pub fn start() -> Option<Self> {
        let user = std::env::var("USERNAME").unwrap_or_default();
        let admin = std::env::args_os().any(|a| a == "--elevated");
        let class = wide(&format!(
            "SteadyBackup-{user}-{admin}-{}",
            crate::ipc::pipe()
        ));
        // Скрытое окно принимает события трея в основном цикле GPUI.
        unsafe {
            let other = FindWindowW(class.as_ptr(), null());
            if !other.is_null() {
                PostMessageW(other, OPEN, 0, 0);
                std::process::exit(0)
            }
            let instance = GetModuleHandleW(null());
            let wc = WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                ..Default::default()
            };
            if RegisterClassW(&wc) == 0 {
                return None;
            }
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                null(),
                0,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            if hwnd.is_null() {
                return None;
            }
            let icon = app_icon();
            let tray = Self(hwnd, icon);
            windows_sys::Win32::System::RemoteDesktop::WTSRegisterSessionNotification(hwnd, 0);
            let mut data = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: 1,
                uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE,
                uCallbackMessage: ICON,
                hIcon: if icon.is_null() {
                    LoadIconW(null_mut(), IDI_APPLICATION)
                } else {
                    icon
                },
                ..Default::default()
            };
            let tip = wide("SteadyBackup");
            data.szTip[..tip.len()].copy_from_slice(&tip);
            if Shell_NotifyIconW(NIM_ADD, &data) == 0 {
                return None;
            }
            Some(tray)
        }
    }
}
impl Drop for Tray {
    fn drop(&mut self) {
        let data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.0,
            uID: 1,
            ..Default::default()
        };
        unsafe {
            windows_sys::Win32::System::RemoteDesktop::WTSUnRegisterSessionNotification(self.0);
            Shell_NotifyIconW(NIM_DELETE, &data);
            DestroyWindow(self.0);
            if !self.1.is_null() {
                DestroyIcon(self.1);
            }
        }
    }
}
pub fn bind(window: &gpui::Window) -> bool {
    if let Ok(handle) = HasWindowHandle::window_handle(window) {
        if let RawWindowHandle::Win32(win) = handle.as_raw() {
            MAIN.store(win.hwnd.get() as HWND, Ordering::Release);
            return true;
        }
    }
    false
}
pub fn hide() {
    unsafe {
        ShowWindowAsync(MAIN.load(Ordering::Acquire), SW_HIDE);
    }
}
