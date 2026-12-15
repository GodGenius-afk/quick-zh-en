use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr;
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
    GetCursorPos, PostMessageW, HTCAPTION, WM_NCLBUTTONDOWN,
};
use wry::{MemoryUsageLevel, WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows, WebViewExtWindows};

use crate::config::Config;
use crate::paste::{capture_foreground_window, restore_foreground_window, trim_process_memory};
use crate::translator::Candidate;

const POPUP_WIDTH_LOGICAL: f64 = 600.0;
const POPUP_DEFAULT_HEIGHT_LOGICAL: f64 = 440.0;
const POPUP_MIN_HEIGHT_LOGICAL: f64 = 68.0;
const POPUP_MAX_HEIGHT_LOGICAL: f64 = 440.0;

const WV2_BROWSER_ARGS: &str = "--disk-cache-size=1048576 --media-cache-size=1 --disable-gpu-shader-disk-cache --disable-background-networking";
const INDEX_HTML: &str = include_str!("../ui/index.html");

#[link(name = "kernel32")]
extern "system" {
    fn CreateMutexW(
        lp_mutex_attributes: *const c_void,
        b_initial_owner: i32,
        lp_name: *const u16,
    ) -> HANDLE;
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
    OpenSettings,
    StartDrag,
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
    IdleTick,
    DictLoaded,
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

struct ActivePopup {
    // Declare `webview` before `window` and `_web_context` so it drops cleanly first.
    webview: WebView,
    window: Window,
    _web_context: WebContext,
    visible: bool,
    dragging: bool,
    last_shown_at: Option<Instant>,
    last_hidden_at: Option<Instant>,
    last_drag_at: Option<Instant>,
}

/// Lazy-allocated Spotlight-style popup window hosting WebView2 (`None` until first open).
pub struct PopupWindow {
    proxy: EventLoopProxy<UserEvent>,
    active: Option<ActivePopup>,
    prev_hwnd: isize,
}

impl PopupWindow {
    /// Creates a new `PopupWindow` with zero WebView2 processes spawned at startup.
    pub fn new(proxy: EventLoopProxy<UserEvent>) -> Self {
        Self {
            proxy,
            active: None,
            prev_hwnd: 0,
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
            active.dragging = false;
            active.last_shown_at = Some(Instant::now());
            active.last_hidden_at = None;
            focus_popup(&active.window, &active.webview);
        }

        Ok(())
    }

    /// Hides the popup without destroying WebView2, optionally restoring focus to `prev_hwnd`.
    pub fn hide(&mut self, restore_focus: bool) {
        if let Some(active) = &mut self.active {
            if !active.visible {
                return;
            }
            let _ = active.webview.set_visible(false);
            active.window.set_visible(false);
            let _ = active.webview.set_memory_usage_level(MemoryUsageLevel::Low);
            active.visible = false;
            active.dragging = false;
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
    /// Protected against accidental focus-loss hiding during and immediately after the drag loop.
    pub fn start_drag(&mut self) {
        let Some(active) = &mut self.active else {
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

        active.dragging = true;
        active.last_drag_at = Some(Instant::now());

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

    /// Refreshes the active drag timestamp while the user moves the popup window.
    pub fn on_window_moved(&mut self) {
        if let Some(active) = &mut self.active {
            if active.dragging {
                active.last_drag_at = Some(Instant::now());
            }
        }
    }

    /// Detects completion of the native OS drag loop once the left mouse button is released,
    /// clears the dragging flag with a post-drag grace timestamp, and restores WebView2 focus.
    pub fn poll_drag_end(&mut self) {
        let Some(active) = &mut self.active else {
            return;
        };
        if !active.dragging {
            return;
        }
        let lbutton_down = unsafe { (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) != 0 };
        if !lbutton_down {
            active.dragging = false;
            active.last_drag_at = Some(Instant::now());
            if active.visible {
                focus_popup(&active.window, &active.webview);
            }
        }
    }

    /// Returns `true` while dragging or within `grace_ms` after drag ends (prevents blur auto-hide).
    pub fn is_dragging_or_recently_dragged(&self, grace_ms: u64) -> bool {
        self.active.as_ref().is_some_and(|a| {
            a.dragging
                || a.last_drag_at
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(grace_ms))
        })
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
                let _ = proxy.send_event(UserEvent::Ipc(parsed));
            }
        })
        .build(&window)
        .map_err(|e| format!("Failed to create WebView2 instance: {e}"))?;

    Ok(ActivePopup {
        webview,
        window,
        _web_context: web_context,
        visible: false,
        dragging: false,
        last_shown_at: None,
        last_hidden_at: None,
        last_drag_at: None,
    })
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
    }
}
