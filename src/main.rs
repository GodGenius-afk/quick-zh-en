#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod config;
mod hotkey;
mod paste;
mod translator;
mod tray;
mod window;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use global_hotkey::{GlobalHotKeyEvent, HotKeyState};
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tray_icon::menu::MenuEvent;
use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};

use config::Config;
use hotkey::HotkeyController;
use translator::{OnlineConfig, Translator};
use tray::TrayController;
use window::{IpcRequest, PopupWindow, UserEvent};

fn main() {
    let instance_mutex = match window::acquire_single_instance_mutex() {
        Some(handle) => handle,
        None => return,
    };

    let mut show_on_launch = false;
    let mut no_autostart_sync = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--show" => show_on_launch = true,
            "--no-autostart-sync" => no_autostart_sync = true,
            _ => {}
        }
    }

    let (mut config, is_first_run) = Config::load();
    if is_first_run && !no_autostart_sync {
        let _ = autostart::sync_with_config(config.auto_start);
    }

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let mut hotkey_ctrl = HotkeyController::new(&config.hotkey).ok();
    let active_hotkey_id = Arc::new(AtomicU64::new(
        hotkey_ctrl
            .as_ref()
            .map(|c| c.hotkey_id() as u64)
            .unwrap_or(u64::MAX),
    ));

    let tray_ctrl = TrayController::new(&config.hotkey, config.auto_start, config.auto_paste).ok();

    let proxy_online = proxy.clone();
    let proxy_dict = proxy.clone();
    let translator = Translator::new(
        Box::new(move |id, results, error| {
            let _ = proxy_online.send_event(UserEvent::OnlineResult { id, results, error });
        }),
        Some(Box::new(move || {
            paste::trim_process_memory();
            let _ = proxy_dict.send_event(UserEvent::DictLoaded);
        })),
    );
    translator.set_sort_by_frequency(config.sort_by_frequency);
    translator.update_online_config(OnlineConfig::from(&config));

    let proxy_hk = proxy.clone();
    let hk_id_ref = Arc::clone(&active_hotkey_id);
    GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
        if event.state == HotKeyState::Pressed
            && (event.id as u64) == hk_id_ref.load(Ordering::Acquire)
        {
            let _ = proxy_hk.send_event(UserEvent::TogglePopup);
        }
    }));

    let proxy_menu = proxy.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        let _ = proxy_menu.send_event(UserEvent::TrayMenu(event.id.0));
    })));

    let proxy_tray = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            let _ = proxy_tray.send_event(UserEvent::OpenPopup {
                open_settings: false,
            });
        }
    }));

    let proxy_tick = proxy.clone();
    let _ = std::thread::Builder::new()
        .name("idle-ticker".to_string())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_secs(30));
            if proxy_tick.send_event(UserEvent::IdleTick).is_err() {
                break;
            }
        });

    let proxy_test = proxy.clone();
    let mut popup = PopupWindow::new(proxy);
    if show_on_launch {
        let _ = popup.show_or_create(&event_loop, &config, false);
    }

    event_loop.run(move |event, event_loop, control_flow| {
        let _keep_mutex_alive = instance_mutex;
        let _keep_tray_alive = &tray_ctrl;

        match event {
            Event::NewEvents(StartCause::Init) => {
                *control_flow = ControlFlow::Wait;
            }
            Event::WindowEvent {
                window_id,
                event: win_event,
                ..
            } if popup.window_id() == Some(window_id) => match win_event {
                WindowEvent::CloseRequested => {
                    popup.hide(false);
                }
                _ => {}
            },
            Event::UserEvent(user_event) => match user_event {
                UserEvent::TogglePopup => {
                    if popup.is_visible() {
                        if popup.is_pinned() && !popup.is_foreground() {
                            popup.focus_in_place();
                        } else {
                            popup.hide(true);
                        }
                    } else {
                        let _ = popup.show_or_create(event_loop, &config, false);
                    }
                }
                UserEvent::OpenPopup { open_settings } => {
                    let _ = popup.show_or_create(event_loop, &config, open_settings);
                }
                UserEvent::IdleTick => {
                    if popup.unload_if_idle(config.idle_unload_secs) {
                        translator.unload_lazy_dicts();
                        paste::trim_process_memory();
                    }
                }
                UserEvent::DictLoaded => {}
                UserEvent::WindowDeactivated => {
                    popup.handle_deactivated();
                }
                UserEvent::WindowActivated { prev_hwnd } => {
                    popup.handle_activated(prev_hwnd);
                }
                UserEvent::OnlineResult { id, results, error } => {
                    let payload = serde_json::json!({
                        "id": id,
                        "results": results,
                        "error": error,
                    });
                    let js = format!(
                        "window.__onOnlineResults && window.__onOnlineResults({payload});"
                    );
                    popup.eval_script(&js);
                }
                UserEvent::ProviderTestResult {
                    ok,
                    message,
                    latency_ms,
                } => {
                    let payload = serde_json::json!({
                        "ok": ok,
                        "message": message,
                        "latency_ms": latency_ms,
                    });
                    let js = format!(
                        "window.__onProviderTestResult && window.__onProviderTestResult({payload});"
                    );
                    popup.eval_script(&js);
                }
                UserEvent::TrayMenu(id) => match id.as_str() {
                    tray::MENU_ID_OPEN => {
                        let _ = popup.show_or_create(event_loop, &config, false);
                    }
                    tray::MENU_ID_SETTINGS => {
                        let _ = popup.show_or_create(event_loop, &config, true);
                    }
                    tray::MENU_ID_AUTOSTART => {
                        config.auto_start = !config.auto_start;
                        if !no_autostart_sync {
                            let _ = autostart::sync_with_config(config.auto_start);
                        }
                        let _ = config.save();
                        if let Some(tray) = &tray_ctrl {
                            tray.set_autostart_checked(config.auto_start);
                        }
                    }
                    tray::MENU_ID_AUTOPASTE => {
                        config.auto_paste = !config.auto_paste;
                        let _ = config.save();
                        if let Some(tray) = &tray_ctrl {
                            tray.set_autopaste_checked(config.auto_paste);
                        }
                    }
                    tray::MENU_ID_QUIT => {
                        *control_flow = ControlFlow::Exit;
                    }
                    _ => {}
                },
                UserEvent::Ipc(req) => match req {
                    IpcRequest::Query { id, text } => {
                        let offline = translator.search_offline(&text, config.sort_by_frequency);
                        let payload = serde_json::json!({
                            "id": id,
                            "results": offline,
                        });
                        let js = format!(
                            "window.__onOfflineResults && window.__onOfflineResults({payload});"
                        );
                        popup.eval_script(&js);
                        if config.online_enabled && !text.trim().is_empty() {
                            translator.request_online(id, text);
                        }
                    }
                    IpcRequest::Select { text, paste } => {
                        let prev_hwnd = popup.last_prev_hwnd();
                        if !popup.is_pinned() {
                            popup.hide(false);
                        }
                        paste::copy_and_paste(&text, prev_hwnd, paste);
                    }
                    IpcRequest::Dismiss => {
                        popup.hide(true);
                    }
                    IpcRequest::Resize { height } => {
                        popup.resize_height(height);
                    }
                    IpcRequest::SaveConfig { config: mut new_cfg } => {
                        let hotkey_changed = new_cfg.hotkey.trim() != config.hotkey.trim();
                        let hotkey_res = if hotkey_changed || hotkey_ctrl.is_none() {
                            match &mut hotkey_ctrl {
                                Some(ctrl) => ctrl.update_hotkey(&new_cfg.hotkey),
                                None => match HotkeyController::new(&new_cfg.hotkey) {
                                    Ok(ctrl) => {
                                        hotkey_ctrl = Some(ctrl);
                                        Ok(())
                                    }
                                    Err(e) => Err(e),
                                },
                            }
                        } else {
                            Ok(())
                        };

                        if let Err(err) = hotkey_res {
                            let payload = serde_json::json!({
                                "ok": false,
                                "error": err,
                                "config": config,
                            });
                            let js = format!(
                                "window.__onConfigResult && window.__onConfigResult({payload});"
                            );
                            popup.eval_script(&js);
                        } else {
                            if let Some(ctrl) = &hotkey_ctrl {
                                new_cfg.hotkey = ctrl.current_spec().to_string();
                            }
                            if let Err(err) = new_cfg.save() {
                                if hotkey_changed {
                                    if let Some(ctrl) = &mut hotkey_ctrl {
                                        let _ = ctrl.update_hotkey(&config.hotkey);
                                    }
                                }
                                let payload = serde_json::json!({
                                    "ok": false,
                                    "error": err,
                                    "config": config,
                                });
                                let js = format!(
                                    "window.__onConfigResult && window.__onConfigResult({payload});"
                                );
                                popup.eval_script(&js);
                            } else {
                                if let Some(ctrl) = &hotkey_ctrl {
                                    active_hotkey_id
                                        .store(ctrl.hotkey_id() as u64, Ordering::Release);
                                }
                                if !no_autostart_sync {
                                    let _ = autostart::sync_with_config(new_cfg.auto_start);
                                }
                                if let Some(tray) = &tray_ctrl {
                                    tray.set_autostart_checked(new_cfg.auto_start);
                                    tray.set_autopaste_checked(new_cfg.auto_paste);
                                    tray.update_hotkey_label(&new_cfg.hotkey);
                                }
                                config = new_cfg;
                                translator.set_sort_by_frequency(config.sort_by_frequency);
                                translator.update_online_config(OnlineConfig::from(&config));
                                let payload = serde_json::json!({
                                    "ok": true,
                                    "config": config,
                                });
                                let js = format!(
                                    "window.__onConfigResult && window.__onConfigResult({payload});"
                                );
                                popup.eval_script(&js);
                            }
                        }
                    }
                    IpcRequest::TestOnlineProvider { config: test_cfg } => {
                        let online_cfg = OnlineConfig::from(&test_cfg);
                        let tx = proxy_test.clone();
                        let _ = std::thread::Builder::new()
                            .name("provider-test".to_string())
                            .spawn(move || {
                                let event = match translator::online::test_provider_connection(&online_cfg) {
                                    Ok(res) => UserEvent::ProviderTestResult {
                                        ok: true,
                                        message: format!(
                                            "{} 連線成功（{} ms）：{} → {}",
                                            res.provider_label,
                                            res.latency_ms,
                                            res.sample_query,
                                            res.sample_translation
                                        ),
                                        latency_ms: res.latency_ms,
                                    },
                                    Err(err) => UserEvent::ProviderTestResult {
                                        ok: false,
                                        message: format!("連線失敗：{err}"),
                                        latency_ms: 0,
                                    },
                                };
                                let _ = tx.send_event(event);
                            });
                    }
                    IpcRequest::OpenSettings => {
                        let _ = popup.show_or_create(event_loop, &config, true);
                    }
                    IpcRequest::StartDrag => {
                        popup.start_drag();
                    }
                    IpcRequest::SetPinned { pinned } => {
                        popup.set_pinned(pinned);
                    }
                },
            },
            _ => {}
        }
    });
}
