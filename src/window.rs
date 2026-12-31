use std::ffi::c_void;
use std::path::PathBuf;
use std::pin::Pin;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tao::dpi::{LogicalSize, PhysicalPosition};
use tao::event_loop::{EventLoopProxy, EventLoopWindowTarget};
use tao::platform::windows::{WindowBuilderExtWindows, WindowExtWindows};
use tao::window::{Window, WindowBuilder, WindowId};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, POINT,
};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, VK_LBUTTON,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetCursorPos, GetForegroundWindow, PostMessageW, GA_ROOT, HTCAPTION, WA_INACTIVE,
    WM_ACTIVATE, WM_ENDSESSION, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_NCDESTROY, WM_NCLBUTTONDOWN,
    WM_QUERYENDSESSION,
};
use wry::{MemoryUsageLevel, WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows, WebViewExtWindows};

use crate::config::Config;
use crate::paste::{capture_foreground_window, restore_foreground_window, trim_process_memory};
use crate::translator::Candidate;

const POPUP_WIDTH_LOGICAL: f64 = 600.0;
const POPUP_DEFAULT_HEIGHT_LOGICAL: f64 = 440.0;
const POPUP_MIN_HEIGHT_LOGICAL: f64 = 68.0;
const POPUP_MAX_HEIGHT_LOGICAL: f64 = 540.0;

const WV2_BROWSER_ARGS: &str = "--disk-cache-size=1048576 --media-cache-size=1 --disable-gpu-shader-disk-cache --disable-background-networking";
const INDEX_HTML: &str = include_str!("../ui/index.html");

const POPUP_SUBCLASS_ID: usize = 0x515A_4845;

type SubclassProc = unsafe extern "system" fn(
    hwnd: HWND,
    u_msg: u32,
    w_param: usize,
    l_param: isize,
    u_id_subclass: usize,
    dw_ref_data: usize,
) -> isize;

#[link(name = "kernel32")]
extern "system" {
    fn CreateMutexW(
        lp_mutex_attributes: *const c_void,
        b_initial_owner: i32,
        lp_name: *const u16,
    ) -> HANDLE;
}

#[link(name = "comctl32")]
extern "system" {
    fn SetWindowSubclass(
        hwnd: HWND,
        pfn_subclass: SubclassProc,
        u_id_subclass: usize,
        dw_ref_data: usize,
    ) -> i32;
    fn RemoveWindowSubclass(
        hwnd: HWND,
        pfn_subclass: SubclassProc,
        u_id_subclass: usize,
    ) -> i32;
    fn DefSubclassProc(hwnd: HWND, u_msg: u32, w_param: usize, l_param: isize) -> isize;
}

/// Incoming IPC messages sent from `ui/index.html` via `window.ipc.postMessage(...)`.
#[derive(Debug, PartialEq, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcRequest {
    Query { id: u64, text: String },
    Select { text: String, paste: bool },
    Dismiss,
    Resize { height: f64 },
    SaveConfig { config: Config },
    TestOnlineProvider { config: Config },
    OpenSettings,
    StartDrag,
    SetPinned { pinned: bool },
}

/// Custom event loop messages dispatched on the `tao` event loop.
#[derive(Debug)]
pub enum UserEvent {
    TogglePopup,
    OpenPopup { open_settings: bool },
    TrayMenu(String),
    Ipc(IpcRequest),
    OnlineResult {
        id: u64,
        results: Vec<Candidate>,
        error: Option<String>,
    },
    ProviderTestResult {
        ok: bool,
        message: String,
        latency_ms: u64,
    },
    IdleTick,
    DictLoaded,
    WindowDeactivated,
    WindowActivated { prev_hwnd: isize },
}

/// Acquires the process-wide single-instance mutex.
/// Returns `None` if another QuickZhEn instance already holds the mutex.
pub fn acquire_single_instance_mutex() -> Option<isize> {
    let name: Vec<u16> = "Global\\QuickZhEn_SingleInstance_Mutex"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let handle = CreateMutexW(ptr::null(), 1, name.as_ptr());
        if handle.is_null() {
            return None;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(handle);
            return None;
        }
        Some(handle as isize)
    }
}

struct SubclassContext {
    proxy: EventLoopProxy<UserEvent>,
    in_size_move: Arc<AtomicBool>,
}

struct WindowSubclassGuard {
    hwnd: HWND,
    installed: bool,
}

impl Drop for WindowSubclassGuard {
    fn drop(&mut self) {
        if self.installed && !self.hwnd.is_null() {
            unsafe {
                let _ = RemoveWindowSubclass(self.hwnd, popup_subclass_proc, POPUP_SUBCLASS_ID);
            }
            self.installed = false;
        }
    }
}

unsafe extern "system" fn popup_subclass_proc(
    hwnd: HWND,
    u_msg: u32,
    w_param: usize,
    l_param: isize,
    u_id_subclass: usize,
    dw_ref_data: usize,
) -> isize {
    if u_msg == WM_QUERYENDSESSION {
        return 1;
    }
    if u_msg == WM_ENDSESSION {
        if should_exit_on_end_session(u_msg, w_param) {
            std::process::exit(0);
        }
        return 0;
    }
    if dw_ref_data != 0 {
        let ctx = &*(dw_ref_data as *const SubclassContext);
        match u_msg {
            WM_ENTERSIZEMOVE => {
                ctx.in_size_move.store(true, Ordering::Release);
            }
            WM_EXITSIZEMOVE => {
                ctx.in_size_move.store(false, Ordering::Release);
            }
            WM_ACTIVATE => {
                let state = (w_param & 0xFFFF) as u32;
                if state == WA_INACTIVE && !ctx.in_size_move.load(Ordering::Acquire) {
                    let _ = ctx.proxy.send_event(UserEvent::WindowDeactivated);
                } else if state != WA_INACTIVE && l_param != 0 {
                    let _ = ctx
                        .proxy
                        .send_event(UserEvent::WindowActivated { prev_hwnd: l_param });
                }
            }
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(hwnd, popup_subclass_proc, u_id_subclass);
            }
            _ => {}
        }
    }
    DefSubclassProc(hwnd, u_msg, w_param, l_param)
}

struct ActivePopup {
    // Declare `webview` first, then `_subclass` before `window`, and `_subclass_ctx` last
    // so the subclass is removed before the HWND or context are dropped.
    webview: WebView,
    _subclass: WindowSubclassGuard,
    window: Window,
    _web_context: WebContext,
    _subclass_ctx: Pin<Box<SubclassContext>>,
    in_size_move: Arc<AtomicBool>,
    visible: bool,
    last_shown_at: Option<Instant>,
    last_hidden_at: Option<Instant>,
}

/// Lazy-allocated Spotlight-style popup window hosting WebView2 (`None` until first open).
pub struct PopupWindow {
    proxy: EventLoopProxy<UserEvent>,
    active: Option<ActivePopup>,
    prev_hwnd: isize,
    pinned: bool,
}

impl PopupWindow {
    /// Creates a new `PopupWindow` with zero WebView2 processes spawned at startup.
    pub fn new(proxy: EventLoopProxy<UserEvent>) -> Self {
        Self {
            proxy,
            active: None,
            prev_hwnd: 0,
            pinned: false,
        }
    }

    /// Returns the `tao` `WindowId` of the active popup window, if currently instantiated.
    #[allow(dead_code)]
    pub fn window_id(&self) -> Option<WindowId> {
        self.active.as_ref().map(|a| a.window.id())
    }

    /// Returns the native `HWND` of the active popup window, if currently instantiated.
    #[allow(dead_code)]
    pub fn hwnd(&self) -> Option<isize> {
        self.active.as_ref().map(|a| a.window.hwnd())
    }

    /// Creates (if lazy-unloaded) and displays the popup centered on the cursor's monitor.
    pub fn show_or_create(
        &mut self,
        event_loop: &EventLoopWindowTarget<UserEvent>,
        config: &Config,
        open_settings: bool,
    ) -> Result<(), String> {
        let already_visible = self.active.as_ref().is_some_and(|a| a.visible);
        if !already_visible {
            let fg = capture_foreground_window();
            let own_hwnd = self.hwnd().unwrap_or(0);
            if fg != 0 && fg != own_hwnd {
                self.prev_hwnd = fg;
            }
        }

        let show_payload = serde_json::json!({
            "openSettings": open_settings,
            "config": config,
            "pinned": self.pinned,
        })
        .to_string();

        if self.active.is_none() {
            let created = create_active_popup(event_loop, self.proxy.clone(), &show_payload)?;
            self.active = Some(created);
        } else if let Some(active) = &self.active {
            let js = format!("window.__onShow && window.__onShow({show_payload});");
            let _ = active.webview.evaluate_script(&js);
        }

        if let Some(active) = &mut self.active {
            if !already_visible {
                position_on_cursor_monitor(&active.window);
            }
            let _ = active
                .webview
                .set_memory_usage_level(MemoryUsageLevel::Normal);
            active.window.set_visible(true);
            let _ = active.webview.set_visible(true);
            active.visible = true;
            active.in_size_move.store(false, Ordering::Release);
            active.last_shown_at = Some(Instant::now());
            active.last_hidden_at = None;
            focus_popup(&active.window, &active.webview);
        }

        Ok(())
    }

    /// Hides the popup without destroying WebView2, optionally restoring focus to `prev_hwnd`.
    pub fn hide(&mut self, restore_focus: bool) {
        self.pinned = false;
        if let Some(active) = &mut self.active {
            if !active.visible {
                return;
            }
            let _ = active.webview.set_visible(false);
            active.window.set_visible(false);
            let _ = active.webview.set_memory_usage_level(MemoryUsageLevel::Low);
            active.visible = false;
            active.in_size_move.store(false, Ordering::Release);
            active.last_hidden_at = Some(Instant::now());
        }
        if restore_focus && self.prev_hwnd != 0 {
            restore_foreground_window(self.prev_hwnd);
        }
    }

    /// Drops the popup window and its WebView2 processes if hidden for at least `idle_secs`.
    pub fn unload_if_idle(&mut self, idle_secs: u64) -> bool {
        if idle_secs == 0 {
            return false;
        }
        let should_unload = match &self.active {
            Some(active) if !active.visible => active
                .last_hidden_at
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(idle_secs)),
            _ => false,
        };
        if should_unload {
            self.active = None;
            trim_process_memory();
            return true;
        }
        false
    }

    /// Resizes the popup height in logical pixels (clamped to `[68.0, 440.0]`).
    pub fn resize_height(&mut self, height: f64) {
        if !height.is_finite() {
            return;
        }
        let clamped = height.clamp(POPUP_MIN_HEIGHT_LOGICAL, POPUP_MAX_HEIGHT_LOGICAL);
        if let Some(active) = &self.active {
            active
                .window
                .set_inner_size(LogicalSize::new(POPUP_WIDTH_LOGICAL, clamped));
        }
    }

    /// Returns `true` when the popup is currently created and visible.
    pub fn is_visible(&self) -> bool {
        self.active.as_ref().is_some_and(|a| a.visible)
    }

    /// Returns `true` if the popup was shown within the last `ms` milliseconds (blur grace period).
    pub fn recently_shown(&self, ms: u64) -> bool {
        self.active
            .as_ref()
            .and_then(|a| a.last_shown_at)
            .is_some_and(|t| t.elapsed() < Duration::from_millis(ms))
    }

    /// Initiates native Windows window dragging via `ReleaseCapture` + `WM_NCLBUTTONDOWN(HTCAPTION)`.
    pub fn start_drag(&mut self) {
        let Some(active) = &self.active else {
            return;
        };
        if !active.visible {
            return;
        }
        // Only enter the native OS drag loop if the left mouse button is still physically held down;
        // avoids hanging in a modal move loop on a rapid click-release before IPC delivery.
        let lbutton_down = unsafe { (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) != 0 };
        if !lbutton_down {
            return;
        }

        let hwnd = active.window.hwnd() as HWND;
        unsafe {
            let mut pt = POINT { x: 0, y: 0 };
            let _ = GetCursorPos(&mut pt);
            let lparam =
                (((pt.y as i16 as u16 as u32) << 16) | (pt.x as i16 as u16 as u32)) as isize;
            let _ = ReleaseCapture();
            let _ = PostMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION as usize, lparam);
        }
    }

    /// Returns `true` when the popup is currently pinned on top of other windows.
    pub fn is_pinned(&self) -> bool {
        self.pinned
    }

    /// Enables or disables pin-on-top mode (prevents auto-hide on deactivate/select while pinned).
    pub fn set_pinned(&mut self, pinned: bool) {
        self.pinned = pinned;
        if let Some(active) = &self.active {
            if pinned {
                active.window.set_always_on_top(true);
            }
        }
    }

    /// Returns `true` when the popup (or its child WebView2) owns the current foreground window.
    pub fn is_foreground(&self) -> bool {
        let Some(active) = &self.active else {
            return false;
        };
        let own_hwnd = active.window.hwnd() as HWND;
        let fg = unsafe { GetForegroundWindow() };
        is_foreground_owned_by(fg, own_hwnd)
    }

    /// Brings an already-visible pinned popup back to focus in place without repositioning it.
    pub fn focus_in_place(&mut self) {
        let Some(active) = &self.active else {
            return;
        };
        if !active.visible {
            return;
        }
        let own_hwnd = active.window.hwnd() as HWND;
        let fg = capture_foreground_window();
        if fg != 0 && !is_foreground_owned_by(fg as HWND, own_hwnd) {
            self.prev_hwnd = fg;
        }
        focus_popup(&active.window, &active.webview);
        let _ = active
            .webview
            .evaluate_script("window.__onFocusInput && window.__onFocusInput();");
    }

    /// Updates `prev_hwnd` when switching from another app into the popup (useful while pinned).
    pub fn handle_activated(&mut self, prev_hwnd: isize) {
        let Some(active) = &self.active else {
            return;
        };
        let own_hwnd = active.window.hwnd() as HWND;
        if prev_hwnd != 0 && !is_foreground_owned_by(prev_hwnd as HWND, own_hwnd) {
            self.prev_hwnd = prev_hwnd;
        }
    }

    /// Hides the popup when the top-level window is deactivated to another application,
    /// ignoring pinned mode, in-flight OS drag moves, initial focus handoff grace, and child WebView2 focus.
    pub fn handle_deactivated(&mut self) {
        let (visible, in_size_move, own_hwnd) = match &self.active {
            Some(active) => (
                active.visible,
                active.in_size_move.load(Ordering::Acquire),
                active.window.hwnd() as HWND,
            ),
            None => return,
        };
        let recently_shown = self.recently_shown(150);
        let fg = unsafe { GetForegroundWindow() };
        let fg_is_own = is_foreground_owned_by(fg, own_hwnd);

        if should_hide_on_deactivate(
            visible,
            self.pinned,
            in_size_move,
            recently_shown,
            fg_is_own,
        ) {
            self.hide(false);
        }
    }

    /// Returns the last captured foreground `HWND` from before the popup was shown.
    pub fn last_prev_hwnd(&self) -> isize {
        self.prev_hwnd
    }

    /// Evaluates JavaScript inside the popup WebView if currently instantiated.
    pub fn eval_script(&self, js: &str) {
        if let Some(active) = &self.active {
            let _ = active.webview.evaluate_script(js);
        }
    }
}

fn webview_data_dir() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        PathBuf::from(local).join("quick-zh-en").join("wv2")
    } else {
        std::env::temp_dir().join("quick-zh-en").join("wv2")
    }
}

fn create_active_popup(
    event_loop: &EventLoopWindowTarget<UserEvent>,
    proxy: EventLoopProxy<UserEvent>,
    initial_show_payload_json: &str,
) -> Result<ActivePopup, String> {
    std::env::set_var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", WV2_BROWSER_ARGS);

    let data_dir = webview_data_dir();
    let _ = std::fs::create_dir_all(&data_dir);
    let mut web_context = WebContext::new(Some(data_dir));

    let window = WindowBuilder::new()
        .with_title("QuickZhEn")
        .with_inner_size(LogicalSize::new(
            POPUP_WIDTH_LOGICAL,
            POPUP_DEFAULT_HEIGHT_LOGICAL,
        ))
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top(true)
        .with_resizable(false)
        .with_visible(false)
        .with_skip_taskbar(true)
        .with_undecorated_shadow(false)
        .build(event_loop)
        .map_err(|e| format!("Failed to create popup window: {e}"))?;

    position_on_cursor_monitor(&window);

    let init_script = format!(
        "window.__pendingShow = {initial_show_payload_json};\n\
         window.addEventListener('DOMContentLoaded', function() {{\n\
           if (window.__onShow && window.__pendingShow) {{\n\
             window.__onShow(window.__pendingShow);\n\
             window.__pendingShow = null;\n\
           }}\n\
         }});"
    );

    let webview_proxy = proxy.clone();
    let webview = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_transparent(true)
        .with_focused(true)
        .with_additional_browser_args(format!(
            "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection {WV2_BROWSER_ARGS}"
        ))
        .with_initialization_script(init_script)
        .with_html(INDEX_HTML)
        .with_ipc_handler(move |req| {
            if let Ok(parsed) = serde_json::from_str::<IpcRequest>(req.body()) {
                let _ = webview_proxy.send_event(UserEvent::Ipc(parsed));
            }
        })
        .build(&window)
        .map_err(|e| format!("Failed to create WebView2 instance: {e}"))?;

    let in_size_move = Arc::new(AtomicBool::new(false));
    let subclass_ctx = Box::pin(SubclassContext {
        proxy,
        in_size_move: Arc::clone(&in_size_move),
    });
    let hwnd = window.hwnd() as HWND;
    let ctx_ptr = Pin::as_ref(&subclass_ctx).get_ref() as *const SubclassContext as usize;
    let installed = unsafe {
        SetWindowSubclass(hwnd, popup_subclass_proc, POPUP_SUBCLASS_ID, ctx_ptr) != 0
    };

    Ok(ActivePopup {
        webview,
        _subclass: WindowSubclassGuard { hwnd, installed },
        window,
        _web_context: web_context,
        _subclass_ctx: subclass_ctx,
        in_size_move,
        visible: false,
        last_shown_at: None,
        last_hidden_at: None,
    })
}

#[inline]
fn is_foreground_owned_by(fg: HWND, own_hwnd: HWND) -> bool {
    if fg.is_null() {
        return false;
    }
    if fg == own_hwnd {
        return true;
    }
    unsafe { GetAncestor(fg, GA_ROOT) == own_hwnd }
}

#[inline]
fn should_exit_on_end_session(u_msg: u32, w_param: usize) -> bool {
    u_msg == WM_ENDSESSION && w_param != 0
}

#[inline]
fn should_hide_on_deactivate(
    visible: bool,
    pinned: bool,
    in_size_move: bool,
    recently_shown: bool,
    fg_is_own: bool,
) -> bool {
    visible && !pinned && !in_size_move && !recently_shown && !fg_is_own
}

fn position_on_cursor_monitor(window: &Window) {
    let mut pt = POINT { x: 0, y: 0 };
    unsafe {
        if GetCursorPos(&mut pt) == 0 {
            return;
        }
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(hmon, &mut mi) == 0 {
            return;
        }

        let work = mi.rcWork;
        let work_w = (work.right - work.left).max(1);
        let work_h = (work.bottom - work.top).max(1);

        let win_w = window.outer_size().width as i32;
        let x = work.left + ((work_w - win_w) / 2).max(0);
        let y = work.top + ((work_h as f64) * 0.22).round() as i32;
        window.set_outer_position(PhysicalPosition::new(x, y.max(work.top)));
    }
}

fn focus_popup(window: &Window, webview: &WebView) {
    restore_foreground_window(window.hwnd());
    window.set_focus();
    let _ = webview.focus();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserializes_start_drag_ipc_request() {
        let req: IpcRequest = serde_json::from_str(r#"{"type":"start_drag"}"#).unwrap();
        assert_eq!(req, IpcRequest::StartDrag);
    }

    #[test]
    fn deserializes_other_ipc_requests_without_regression() {
        let query: IpcRequest =
            serde_json::from_str(r#"{"type":"query","id":7,"text":"bank"}"#).unwrap();
        assert_eq!(
            query,
            IpcRequest::Query {
                id: 7,
                text: "bank".to_string()
            }
        );

        let dismiss: IpcRequest = serde_json::from_str(r#"{"type":"dismiss"}"#).unwrap();
        assert_eq!(dismiss, IpcRequest::Dismiss);

        let open_settings: IpcRequest =
            serde_json::from_str(r#"{"type":"open_settings"}"#).unwrap();
        assert_eq!(open_settings, IpcRequest::OpenSettings);

        let select_paste: IpcRequest =
            serde_json::from_str(r#"{"type":"select","text":"銀行","paste":true}"#).unwrap();
        assert_eq!(
            select_paste,
            IpcRequest::Select {
                text: "銀行".to_string(),
                paste: true
            }
        );

        let test_provider: IpcRequest = serde_json::from_str(
            r#"{"type":"test_online_provider","config":{"hotkey":"Alt+Space","auto_start":true,"auto_paste":true,"online_enabled":true,"sort_by_frequency":true,"idle_unload_secs":180,"online_provider":"deepl","online_api_key":"k:fx","online_api_base_url":"","online_api_model":""}}"#,
        )
        .unwrap();
        assert!(matches!(
            test_provider,
            IpcRequest::TestOnlineProvider { .. }
        ));
    }

    #[test]
    fn deserializes_set_pinned_ipc_request() {
        let pin_on: IpcRequest =
            serde_json::from_str(r#"{"type":"set_pinned","pinned":true}"#).unwrap();
        assert_eq!(pin_on, IpcRequest::SetPinned { pinned: true });

        let pin_off: IpcRequest =
            serde_json::from_str(r#"{"type":"set_pinned","pinned":false}"#).unwrap();
        assert_eq!(pin_off, IpcRequest::SetPinned { pinned: false });
    }

    #[test]
    fn deactivate_hide_logic_handles_post_drag_pin_and_own_focus_cleanly() {
        // After drag finishes (in_size_move = false) and user clicks another app (fg_is_own = false),
        // an unpinned popup must hide immediately.
        assert!(should_hide_on_deactivate(true, false, false, false, false));

        // When pinned on top, clicking another app or after drag must NOT hide the popup.
        assert!(!should_hide_on_deactivate(true, true, false, false, false));

        // While actively inside Windows size/move modal drag loop, never hide.
        assert!(!should_hide_on_deactivate(true, false, true, false, false));

        // Clicking back inside our own popup/WebView2 input keeps foreground owned by popup -> never hide.
        assert!(!should_hide_on_deactivate(true, false, false, false, true));

        // Initial show focus-handoff grace period protects against transient deactivate.
        assert!(!should_hide_on_deactivate(true, false, false, true, false));

        // Already hidden popup does nothing.
        assert!(!should_hide_on_deactivate(false, false, false, false, false));
    }

    #[test]
    fn end_session_shutdown_helper_only_exits_when_ending_true() {
        assert!(should_exit_on_end_session(WM_ENDSESSION, 1));
        assert!(!should_exit_on_end_session(WM_ENDSESSION, 0));
        assert!(!should_exit_on_end_session(WM_QUERYENDSESSION, 1));
    }
}
