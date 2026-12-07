use std::mem;
use std::ptr;
use std::time::Duration;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcess, GetCurrentThreadId, SetProcessWorkingSetSize,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU,
    VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_V,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
};

/// Captures the current Windows foreground window handle as an `isize` (`0` if none).
pub fn capture_foreground_window() -> isize {
    unsafe { GetForegroundWindow() as isize }
}

/// Restores focus to a previously captured foreground `HWND`.
pub fn restore_foreground_window(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    let target = hwnd as HWND;

    unsafe {
        let current_fg = GetForegroundWindow();
        if current_fg == target {
            return;
        }

        let current_tid = GetCurrentThreadId();
        let fg_tid = if !current_fg.is_null() {
            GetWindowThreadProcessId(current_fg, ptr::null_mut())
        } else {
            0
        };
        let target_tid = GetWindowThreadProcessId(target, ptr::null_mut());

        let attached_fg =
            fg_tid != 0 && fg_tid != current_tid && AttachThreadInput(current_tid, fg_tid, 1) != 0;
        let attached_target = target_tid != 0
            && target_tid != current_tid
            && target_tid != fg_tid
            && AttachThreadInput(current_tid, target_tid, 1) != 0;

        let _ = SetForegroundWindow(target);

        if attached_target {
            let _ = AttachThreadInput(current_tid, target_tid, 0);
        }
        if attached_fg {
            let _ = AttachThreadInput(current_tid, fg_tid, 0);
        }
    }
}

/// Copies UTF-8 text into the Windows clipboard using `arboard`.
pub fn copy_to_clipboard(text: &str) -> Result<(), String> {
    let mut last_err = None;
    for attempt in 0..3 {
        match arboard::Clipboard::new().and_then(|mut cb| cb.set_text(text)) {
            Ok(()) => return Ok(()),
            Err(err) => {
                last_err = Some(err.to_string());
                if attempt < 2 {
                    std::thread::sleep(Duration::from_millis(12));
                }
            }
        }
    }
    Err(format!(
        "Failed to write text to clipboard: {}",
        last_err.unwrap_or_else(|| "unknown error".to_string())
    ))
}

/// Copies `text` to the clipboard and, when `auto_paste && prev_hwnd != 0`, restores
/// `prev_hwnd` and simulates `Ctrl+V` on a short-lived background thread.
pub fn copy_and_paste(text: &str, prev_hwnd: isize, auto_paste: bool) {
    if copy_to_clipboard(text).is_err() {
        return;
    }
    if !auto_paste || prev_hwnd == 0 {
        return;
    }

    let _ = std::thread::Builder::new()
        .name("auto-paste".to_string())
        .spawn(move || {
            std::thread::sleep(Duration::from_millis(45));
            restore_foreground_window(prev_hwnd);
            std::thread::sleep(Duration::from_millis(35));
            release_held_modifiers();
            send_ctrl_v();
        });
}

/// Hints Windows to trim the working set of the current process (`-1, -1`).
pub fn trim_process_memory() {
    unsafe {
        let process = GetCurrentProcess();
        let _ = SetProcessWorkingSetSize(process, usize::MAX, usize::MAX);
    }
}

fn keyboard_input(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn release_held_modifiers() {
    const MODIFIER_VKS: [VIRTUAL_KEY; 11] = [
        VK_LMENU,
        VK_RMENU,
        VK_MENU,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_SHIFT,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_CONTROL,
        VK_LWIN,
        VK_RWIN,
    ];

    let mut releases = Vec::new();
    for vk in MODIFIER_VKS {
        let state = unsafe { GetAsyncKeyState(vk as i32) };
        if (state as u16 & 0x8000) != 0 {
            releases.push(keyboard_input(vk, KEYEVENTF_KEYUP));
        }
    }

    if !releases.is_empty() {
        unsafe {
            SendInput(
                releases.len() as u32,
                releases.as_ptr(),
                mem::size_of::<INPUT>() as i32,
            );
        }
    }
}

fn send_ctrl_v() {
    let inputs = [
        keyboard_input(VK_CONTROL, 0),
        keyboard_input(VK_V, 0),
        keyboard_input(VK_V, KEYEVENTF_KEYUP),
        keyboard_input(VK_CONTROL, KEYEVENTF_KEYUP),
    ];
    unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            mem::size_of::<INPUT>() as i32,
        );
    }
}
