use tray_icon::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

pub const MENU_ID_OPEN: &str = "open";
pub const MENU_ID_AUTOSTART: &str = "autostart";
pub const MENU_ID_AUTOPASTE: &str = "autopaste";
pub const MENU_ID_SETTINGS: &str = "settings";
pub const MENU_ID_QUIT: &str = "quit";

const TRAY_ICON_RGBA: &[u8] = include_bytes!("../assets/tray_icon_rgba.bin");
const ICON_SIZE: u32 = 32;

/// Owns the Windows system tray icon and its interactive context menu items.
pub struct TrayController {
    tray_icon: TrayIcon,
    open_item: MenuItem,
    autostart_item: CheckMenuItem,
    autopaste_item: CheckMenuItem,
}

impl TrayController {
    /// Builds and installs the system tray icon and context menu.
    pub fn new(hotkey: &str, auto_start: bool, auto_paste: bool) -> Result<Self, String> {
        let icon = load_tray_icon()?;

        let open_item = MenuItem::with_id(MENU_ID_OPEN, format_open_label(hotkey), true, None);
        let autostart_item =
            CheckMenuItem::with_id(MENU_ID_AUTOSTART, "開機自動啟動", true, auto_start, None);
        let autopaste_item =
            CheckMenuItem::with_id(MENU_ID_AUTOPASTE, "選詞後自動貼上", true, auto_paste, None);
        let settings_item = MenuItem::with_id(MENU_ID_SETTINGS, "設定...", true, None);
        let quit_item = MenuItem::with_id(MENU_ID_QUIT, "結束 QuickZhEn", true, None);

        let sep1 = PredefinedMenuItem::separator();
        let sep2 = PredefinedMenuItem::separator();

        let menu = Menu::new();
        menu.append_items(&[
            &open_item,
            &sep1,
            &autostart_item,
            &autopaste_item,
            &settings_item,
            &sep2,
            &quit_item,
        ])
        .map_err(|e| format!("Failed to populate tray menu: {e}"))?;

        let tray_icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(format_tooltip(hotkey))
            .with_icon(icon)
            .with_menu_on_left_click(false)
            .build()
            .map_err(|e| format!("Failed to create system tray icon: {e}"))?;

        Ok(Self {
            tray_icon,
            open_item,
            autostart_item,
            autopaste_item,
        })
    }

    /// Synchronizes the "開機自動啟動" check item state.
    pub fn set_autostart_checked(&self, checked: bool) {
        self.autostart_item.set_checked(checked);
    }

    /// Synchronizes the "選詞後自動貼上" check item state.
    pub fn set_autopaste_checked(&self, checked: bool) {
        self.autopaste_item.set_checked(checked);
    }

    /// Updates both the `"開啟翻譯框 (<hotkey>)"` menu label and tray icon tooltip.
    pub fn update_hotkey_label(&self, hotkey: &str) {
        self.open_item.set_text(format_open_label(hotkey));
        let _ = self.tray_icon.set_tooltip(Some(format_tooltip(hotkey)));
    }
}

fn format_open_label(hotkey: &str) -> String {
    format!("開啟翻譯框 ({hotkey})")
}

fn format_tooltip(hotkey: &str) -> String {
    format!("QuickZhEn 快捷中英翻譯 ({hotkey})")
}

fn load_tray_icon() -> Result<Icon, String> {
    let expected_bytes = (ICON_SIZE * ICON_SIZE * 4) as usize;
    if TRAY_ICON_RGBA.len() == expected_bytes {
        if let Ok(icon) = Icon::from_rgba(TRAY_ICON_RGBA.to_vec(), ICON_SIZE, ICON_SIZE) {
            return Ok(icon);
        }
    }

    // Safe 32x32 fallback RGBA badge in case the asset bytes are missing or malformed.
    let mut fallback = Vec::with_capacity(expected_bytes);
    for _ in 0..(ICON_SIZE * ICON_SIZE) {
        fallback.extend_from_slice(&[0x4F, 0x46, 0xE5, 0xFF]);
    }
    Icon::from_rgba(fallback, ICON_SIZE, ICON_SIZE)
        .map_err(|e| format!("Failed to construct fallback tray icon: {e}"))
}
