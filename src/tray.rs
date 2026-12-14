use std::sync::{Arc, Mutex, mpsc};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use eframe::egui::{self, ViewportCommand};

use crate::poller::PollerCommand;

#[derive(Debug, Clone, Copy)]
pub enum NotifyKind {
    Info,
    Warning,
    Error,
}

/// Handle to the Windows System Tray icon & native `NIF_INFO` toast notifications.
#[derive(Clone)]
pub struct TrayHandle {
    inner: Arc<TrayInner>,
}

struct TrayInner {
    hwnd: AtomicIsize,
    main_hwnd: AtomicIsize,
    auto_shutdown: AtomicBool,
    shutdown_active: AtomicBool,
    exit_requested: AtomicBool,
    window_visible: AtomicBool,
    mock: bool,
    egui_ctx: egui::Context,
    cmd_tx: mpsc::Sender<PollerCommand>,
    thread_handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl TrayHandle {
    pub fn spawn(
        egui_ctx: egui::Context,
        cmd_tx: mpsc::Sender<PollerCommand>,
        initial_auto_shutdown: bool,
        mock: bool,
    ) -> Self {
        let inner = Arc::new(TrayInner {
            hwnd: AtomicIsize::new(0),
            main_hwnd: AtomicIsize::new(0),
            auto_shutdown: AtomicBool::new(initial_auto_shutdown),
            shutdown_active: AtomicBool::new(false),
            exit_requested: AtomicBool::new(false),
            window_visible: AtomicBool::new(true),
            mock,
            egui_ctx,
            cmd_tx,
            thread_handle: Mutex::new(None),
        });

        #[cfg(windows)]
        win_impl::spawn_tray_thread(Arc::clone(&inner));

        Self { inner }
    }

    pub fn set_auto_shutdown_checked(&self, enabled: bool) {
        self.inner.auto_shutdown.store(enabled, Ordering::Relaxed);
    }

    pub fn set_shutdown_active(&self, active: bool) {
        self.inner.shutdown_active.store(active, Ordering::Release);
    }

    pub fn should_exit(&self) -> bool {
        self.inner.exit_requested.load(Ordering::Acquire)
    }

    pub fn is_window_visible(&self) -> bool {
        self.inner.window_visible.load(Ordering::Acquire)
    }

    pub fn set_window_visible(&self, visible: bool) {
        self.inner.window_visible.store(visible, Ordering::Release);
    }

    pub fn notify(&self, title: &str, body: &str, kind: NotifyKind) {
        #[cfg(windows)]
        win_impl::show_notification(&self.inner, title, body, kind);

        #[cfg(not(windows))]
        let _ = (title, body, kind);
    }

    pub fn set_tooltip(&self, tooltip: &str) {
        #[cfg(windows)]
        win_impl::update_tooltip(&self.inner, tooltip);

        #[cfg(not(windows))]
        let _ = tooltip;
    }

    pub fn shutdown_tray(&self) {
        #[cfg(windows)]
        win_impl::close_tray(&self.inner);
    }
}

/// RAII guard holding the Windows single-instance named mutex for the process lifetime.
pub struct SingleInstanceGuard {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.handle) };
        }
    }
}

/// Acquires the single-instance mutex; if another instance is already running, wakes its window
/// via the tray window and returns `None` so the caller can exit cleanly.
pub fn acquire_single_instance() -> Option<SingleInstanceGuard> {
    #[cfg(windows)]
    {
        win_impl::acquire_single_instance_win()
    }
    #[cfg(not(windows))]
    {
        Some(SingleInstanceGuard {})
    }
}

#[cfg(windows)]
mod win_impl {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    use std::ptr::{null, null_mut};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU32, Ordering};

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT,
        WPARAM,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::{CreateMutexW, GetCurrentProcessId};
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIIF_WARNING, NIM_ADD,
        NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
        DestroyWindow, DispatchMessageW, EnumWindows, FindWindowW, GetCursorPos, GetMessageW,
        GetWindowTextW, GetWindowThreadProcessId, IMAGE_ICON, IsWindow, LR_DEFAULTSIZE,
        LR_SHARED, LoadImageW, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG,
        PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SW_RESTORE,
        SetForegroundWindow, ShowWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD,
        TrackPopupMenu, TranslateMessage, WM_APP, WM_CLOSE, WM_DESTROY, WM_LBUTTONDBLCLK,
        WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPED,
    };

    use super::*;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
    const WM_TRAY_SHOW: u32 = WM_APP + 2;
    const TRAY_CLASS_NAME: &str = "Q1monTrayWindow";
    const TRAY_ICON_ID: u32 = 1;
    const CMD_SHOW: usize = 1001;
    const CMD_TOGGLE_AUTO_SHUTDOWN: usize = 1002;
    const CMD_EXIT: usize = 1003;

    static TRAY_STATE: OnceLock<Arc<TrayInner>> = OnceLock::new();
    static WM_TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

    pub fn acquire_single_instance_win() -> Option<SingleInstanceGuard> {
        let mutex_name = to_wide("Local\\Q1mon_SingleInstance");
        let handle: HANDLE = unsafe { CreateMutexW(null(), 0, mutex_name.as_ptr()) };
        if !handle.is_null() && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe { CloseHandle(handle) };
            let class_name = to_wide(TRAY_CLASS_NAME);
            let existing_hwnd = unsafe { FindWindowW(class_name.as_ptr(), null()) };
            if !existing_hwnd.is_null() {
                unsafe { PostMessageW(existing_hwnd, WM_TRAY_SHOW, 0, 0) };
            }
            return None;
        }
        Some(SingleInstanceGuard { handle })
    }

    pub fn spawn_tray_thread(inner: Arc<TrayInner>) {
        let _ = TRAY_STATE.set(Arc::clone(&inner));
        let thread_inner = Arc::clone(&inner);
        let handle = std::thread::Builder::new()
            .name("q1mon-tray".to_string())
            .spawn(move || unsafe { run_tray_loop(thread_inner) })
            .expect("failed to spawn tray thread");
        if let Ok(mut guard) = inner.thread_handle.lock() {
            *guard = Some(handle);
        }
    }

    unsafe fn add_tray_icon(hwnd: HWND) {
        let hinstance = unsafe { GetModuleHandleW(null()) };
        // Resource ID 1 is the application icon embedded by winresource in build.rs
        let hicon = unsafe {
            LoadImageW(
                hinstance,
                std::ptr::without_provenance::<u16>(1),
                IMAGE_ICON,
                0,
                0,
                LR_DEFAULTSIZE | LR_SHARED,
            )
        };

        let mut nid = make_nid(hwnd);
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY_CALLBACK;
        nid.hIcon = hicon;
        copy_wide_slice(&mut nid.szTip, "Q1mon — UPS Monitor");
        unsafe { Shell_NotifyIconW(NIM_ADD, &nid) };
    }

    unsafe fn run_tray_loop(inner: Arc<TrayInner>) {
        let hinstance = unsafe { GetModuleHandleW(null()) };
        let class_name = to_wide(TRAY_CLASS_NAME);

        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wnd_proc),
            hInstance: hinstance,
            lpszClassName: class_name.as_ptr(),
            ..Default::default()
        };
        unsafe { RegisterClassW(&wc) };

        let tb_msg = unsafe { RegisterWindowMessageW(to_wide("TaskbarCreated").as_ptr()) };
        WM_TASKBAR_CREATED.store(tb_msg, Ordering::Relaxed);

        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                class_name.as_ptr(),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                hinstance,
                null(),
            )
        };
        if hwnd.is_null() {
            return;
        }
        inner.hwnd.store(hwnd as isize, Ordering::Release);

        unsafe { add_tray_icon(hwnd) };

        let mut msg: MSG = unsafe { std::mem::zeroed() };
        while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        inner.hwnd.store(0, Ordering::Release);
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let tb_msg = WM_TASKBAR_CREATED.load(Ordering::Relaxed);
        if tb_msg != 0 && msg == tb_msg {
            unsafe { add_tray_icon(hwnd) };
            return 0;
        }

        match msg {
            WM_TRAY_CALLBACK => {
                let event = (lparam & 0xFFFF) as u32;
                match event {
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                        if let Some(state) = TRAY_STATE.get() {
                            restore_main_window(state);
                        }
                    }
                    WM_RBUTTONUP => {
                        if let Some(state) = TRAY_STATE.get() {
                            unsafe { show_context_menu(hwnd, state) };
                        }
                    }
                    _ => {}
                }
                0
            }
            WM_TRAY_SHOW => {
                if let Some(state) = TRAY_STATE.get() {
                    restore_main_window(state);
                }
                0
            }
            WM_CLOSE => {
                unsafe { DestroyWindow(hwnd) };
                0
            }
            WM_DESTROY => {
                let nid_del = make_nid(hwnd);
                unsafe {
                    Shell_NotifyIconW(NIM_DELETE, &nid_del);
                    PostQuitMessage(0);
                }
                0
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    unsafe fn show_context_menu(hwnd: HWND, state: &TrayInner) {
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return;
        }

        let show_lbl = to_wide("Show Q1mon");
        let auto_lbl = to_wide("Auto-Shutdown (<= 25%)");
        let exit_lbl = to_wide("Exit");

        let checked_flag = if state.auto_shutdown.load(Ordering::Relaxed) {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        };

        unsafe {
            AppendMenuW(menu, MF_STRING, CMD_SHOW, show_lbl.as_ptr());
            AppendMenuW(
                menu,
                MF_STRING | checked_flag,
                CMD_TOGGLE_AUTO_SHUTDOWN,
                auto_lbl.as_ptr(),
            );
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            AppendMenuW(menu, MF_STRING, CMD_EXIT, exit_lbl.as_ptr());

            let mut pt = POINT { x: 0, y: 0 };
            GetCursorPos(&mut pt);
            SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD,
                pt.x,
                pt.y,
                0,
                hwnd,
                null(),
            ) as usize;
            PostMessageW(hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);

            match cmd {
                CMD_SHOW => restore_main_window(state),
                CMD_TOGGLE_AUTO_SHUTDOWN => {
                    let next = !state.auto_shutdown.load(Ordering::Relaxed);
                    state.auto_shutdown.store(next, Ordering::Relaxed);
                    let _ = state.cmd_tx.send(PollerCommand::SetAutoShutdown(next));
                    state.egui_ctx.request_repaint();
                }
                CMD_EXIT => {
                    state.exit_requested.store(true, Ordering::Release);
                    if !state.mock && state.shutdown_active.load(Ordering::Acquire) {
                        let _ = Command::new("shutdown")
                            .arg("/a")
                            .creation_flags(CREATE_NO_WINDOW)
                            .status();
                        state.shutdown_active.store(false, Ordering::Release);
                    }
                    if !state.window_visible.load(Ordering::Acquire) {
                        let nid_del = make_nid(hwnd);
                        Shell_NotifyIconW(NIM_DELETE, &nid_del);
                        std::process::exit(0);
                    }
                    let main_hwnd = resolve_main_hwnd(state);
                    if !main_hwnd.is_null() {
                        PostMessageW(main_hwnd, WM_CLOSE, 0, 0);
                    }
                    state.egui_ctx.send_viewport_cmd(ViewportCommand::Close);
                    state.egui_ctx.request_repaint();
                }
                _ => {}
            }
        }
    }

    unsafe fn find_own_main_window(tray_hwnd: HWND) -> HWND {
        struct Ctx {
            pid: u32,
            tray_hwnd: HWND,
            found: HWND,
        }
        unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> i32 {
            let ctx = unsafe { &mut *(lparam as *mut Ctx) };
            if hwnd == ctx.tray_hwnd {
                return 1;
            }
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
            if pid == ctx.pid {
                let mut buf = [0u16; 32];
                let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
                if len > 0 && String::from_utf16_lossy(&buf[..len as usize]) == "Q1mon" {
                    ctx.found = hwnd;
                    return 0;
                }
            }
            1
        }
        let mut ctx = Ctx {
            pid: unsafe { GetCurrentProcessId() },
            tray_hwnd,
            found: null_mut(),
        };
        unsafe { EnumWindows(Some(enum_proc), (&mut ctx as *mut Ctx) as LPARAM) };
        ctx.found
    }

    fn resolve_main_hwnd(state: &TrayInner) -> HWND {
        let tray_hwnd = state.hwnd.load(Ordering::Acquire) as HWND;
        let mut main_hwnd = state.main_hwnd.load(Ordering::Acquire) as HWND;
        if main_hwnd.is_null() || unsafe { IsWindow(main_hwnd) } == 0 {
            main_hwnd = unsafe { find_own_main_window(tray_hwnd) };
            if !main_hwnd.is_null() {
                state.main_hwnd.store(main_hwnd as isize, Ordering::Release);
            }
        }
        main_hwnd
    }

    fn restore_main_window(state: &TrayInner) {
        state.window_visible.store(true, Ordering::Release);
        // Wake Win32 HWND directly in case winit stopped delivering redraws while hidden
        let main_hwnd = resolve_main_hwnd(state);
        if !main_hwnd.is_null() {
            unsafe {
                ShowWindow(main_hwnd, SW_RESTORE);
                SetForegroundWindow(main_hwnd);
            }
        }
        state.egui_ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        state
            .egui_ctx
            .send_viewport_cmd(ViewportCommand::Minimized(false));
        state.egui_ctx.send_viewport_cmd(ViewportCommand::Focus);
        state.egui_ctx.request_repaint();
    }

    pub fn show_notification(state: &TrayInner, title: &str, body: &str, kind: NotifyKind) {
        let hwnd = state.hwnd.load(Ordering::Acquire) as HWND;
        if hwnd.is_null() {
            return;
        }
        let mut nid = make_nid(hwnd);
        nid.uFlags = NIF_INFO;
        nid.dwInfoFlags = match kind {
            NotifyKind::Info => NIIF_INFO,
            NotifyKind::Warning => NIIF_WARNING,
            NotifyKind::Error => NIIF_ERROR,
        };
        copy_wide_slice(&mut nid.szInfoTitle, title);
        copy_wide_slice(&mut nid.szInfo, body);
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
    }

    pub fn update_tooltip(state: &TrayInner, tooltip: &str) {
        let hwnd = state.hwnd.load(Ordering::Acquire) as HWND;
        if hwnd.is_null() {
            return;
        }
        let mut nid = make_nid(hwnd);
        nid.uFlags = NIF_TIP;
        copy_wide_slice(&mut nid.szTip, tooltip);
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
    }

    pub fn close_tray(state: &TrayInner) {
        let hwnd = state.hwnd.load(Ordering::Acquire) as HWND;
        if !hwnd.is_null() {
            unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
        }
        if let Ok(mut guard) = state.thread_handle.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }

    fn make_nid(hwnd: HWND) -> NOTIFYICONDATAW {
        let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_ICON_ID;
        nid
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn copy_wide_slice(dst: &mut [u16], src: &str) {
        dst.fill(0);
        if dst.is_empty() {
            return;
        }
        let max_len = dst.len() - 1;
        for (i, ch) in src.encode_utf16().take(max_len).enumerate() {
            dst[i] = ch;
        }
    }
}
