#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod service;

use std::sync::{Arc, Mutex};

use lumen_core::models::DesktopSettings;
use lumen_desktop::{parse_deep_link, DeepLink};
use serde::Serialize;
use tauri::{
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
    webview::NewWindowResponse,
    AppHandle, Manager, RunEvent, Url, WebviewWindow, WebviewWindowBuilder, WindowEvent,
};
use tauri_plugin_autostart::AutoLaunchManager;
use tauri_plugin_deep_link::DeepLinkExt;
use tauri_plugin_global_shortcut::{GlobalShortcut, GlobalShortcutExt, Shortcut, ShortcutState};
use tauri_plugin_notification::NotificationExt;
use tokio::sync::{mpsc, oneshot};

const MAIN: &str = "main";

type Shell = Arc<Mutex<ViewState>>;

struct Desktop {
    tx: mpsc::UnboundedSender<Action>,
    view: Shell,
}

#[derive(Default)]
struct ViewState {
    status: ServiceStatus,
    settings: DesktopSettings,
    port: Option<u16>,
    tray_available: bool,
}

#[derive(Clone, Default, Serialize)]
struct ServiceStatus {
    phase: &'static str,
    error: String,
    stderr: String,
}

enum Action {
    Home,
    Settings,
    NativeSettings,
    DeepLink(DeepLink),
    Save(
        DesktopSettings,
        oneshot::Sender<Result<DesktopSettings, String>>,
    ),
    Restart,
    Quit,
}

fn warn(result: Result<(), impl std::fmt::Display>) {
    if let Err(err) = result {
        eprintln!("Lumen 桌面：{err}");
    }
}

fn send(app: &AppHandle, action: Action) {
    if let Some(desktop) = app.try_state::<Desktop>() {
        let _ = desktop.tx.send(action);
    }
}

fn reveal(app: &AppHandle, floating: bool) {
    if let Some(window) = app.get_webview_window(MAIN) {
        warn(window.set_always_on_top(floating));
        warn(window.unminimize());
        warn(window.show());
        warn(window.set_focus());
    }
}

fn toggle(app: &AppHandle, floating: bool) {
    if let Some(window) = app.get_webview_window(MAIN) {
        if window.is_visible().unwrap_or(true) && window.is_focused().unwrap_or(false) {
            warn(window.hide());
        } else {
            reveal(app, floating);
        }
    }
}

fn local_panel(path: &str) -> Url {
    let base = if cfg!(windows) {
        "http://tauri.localhost"
    } else {
        "tauri://localhost"
    };
    Url::parse(&format!("{base}/{path}")).expect("valid application asset URL")
}

fn is_panel(url: &Url) -> bool {
    // Tauri's default WebviewUrl::App strips the index.html component on startup.
    (!cfg!(windows) && url.as_str() == "tauri://localhost")
        || ["", "index.html", "desktop.html"]
            .iter()
            .any(|path| url == &local_panel(path))
}

fn navigate_panel(app: &AppHandle, path: &str) {
    if let Some(window) = app.get_webview_window(MAIN) {
        warn(window.navigate(local_panel(path)));
    }
}

fn create_window(app: &AppHandle, view: Shell) -> tauri::Result<WebviewWindow> {
    // The existing web client reads only localStorage, not the query string. Install the
    // fresh token before the SPA runs without changing the embedded frontend or exposing IPC.
    let init = r#"
        if (window === window.top && location.protocol === 'http:' && location.hostname === '127.0.0.1') {
          const url = new URL(location.href);
          const token = url.searchParams.get('token');
          if (token && /^[a-f0-9]{64}$/.test(token)) {
            localStorage.setItem('lumen_token', token);
            url.searchParams.delete('token');
            history.replaceState(history.state, '', url);
          }
        }
    "#;
    let config = &app.config().app.windows[0];
    WebviewWindowBuilder::from_config(app, config)?
        .on_navigation(move |url| {
            is_panel(url)
                || (url.scheme() == "http"
                    && url.host_str() == Some("127.0.0.1")
                    && url.username().is_empty()
                    && url.password().is_none()
                    && view.lock().expect("view state").port == url.port()
                    && url.port().is_some())
        })
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .initialization_script(init)
        .build()
}

fn create_tray(app: &AppHandle) -> tauri::Result<()> {
    let mut items = Vec::new();
    for (id, title) in [
        ("toggle", "显示 / 隐藏"),
        ("new", "新建对话"),
        ("settings", "设置"),
        ("desktop", "桌面偏好…"),
        ("restart", "重启服务"),
        ("quit", "退出"),
    ] {
        items.push(MenuItem::with_id(app, id, title, true, None::<&str>)?);
    }
    let menu = Menu::new(app)?;
    for item in &items {
        menu.append(item)?;
    }
    let tray = TrayIconBuilder::with_id("lumen-tray")
        .menu(&menu)
        .tooltip("Lumen")
        .on_menu_event(|app, event| match event.id().as_ref() {
            "toggle" => toggle(app, false),
            "new" => send(app, Action::DeepLink(DeepLink::New)),
            "settings" => send(app, Action::Settings),
            "desktop" => send(app, Action::NativeSettings),
            "restart" => send(app, Action::Restart),
            "quit" => send(app, Action::Quit),
            _ => {}
        });
    let tray = match app.default_window_icon() {
        Some(icon) => tray.icon(icon.clone()),
        None => tray,
    };
    tray.build(app)?;
    Ok(())
}

fn register_shortcut(app: &AppHandle, previous: &mut Option<Shortcut>, requested: &str) {
    if app.try_state::<GlobalShortcut<tauri::Wry>>().is_none() {
        return;
    }
    let next = requested.trim().parse::<Shortcut>();
    match next {
        Ok(next) if previous.as_ref() == Some(&next) => return,
        Ok(next) => match app.global_shortcut().register(next) {
            Ok(()) => {
                if let Some(old) = previous.replace(next) {
                    warn(app.global_shortcut().unregister(old));
                }
                return;
            }
            Err(err) => eprintln!("Lumen 桌面：快捷键 {requested} 注册失败：{err}"),
        },
        Err(err) => eprintln!("Lumen 桌面：快捷键 {requested} 格式无效：{err}"),
    }
    if previous.is_none() {
        let default = DesktopSettings::default()
            .shortcut
            .parse::<Shortcut>()
            .expect("default shortcut");
        if let Ok(()) = app.global_shortcut().register(default) {
            *previous = Some(default);
        }
    }
}

fn sync_autostart(app: &AppHandle, enable: bool) -> Result<(), String> {
    let auto = app
        .try_state::<AutoLaunchManager>()
        .ok_or("本环境的开机自启不可用")?;
    let current = auto.is_enabled().map_err(|e| e.to_string())?;
    if current == enable {
        return Ok(());
    }
    (if enable {
        auto.enable()
    } else {
        auto.disable()
    })
    .map_err(|e| e.to_string())
}

#[tauri::command]
fn service_status(desktop: tauri::State<'_, Desktop>) -> ServiceStatus {
    desktop.view.lock().expect("view state").status.clone()
}

#[tauri::command]
fn restart_service(app: AppHandle) {
    send(&app, Action::Restart);
}

#[tauri::command]
fn open_home(app: AppHandle) {
    send(&app, Action::Home);
}

#[tauri::command]
fn desktop_settings(desktop: tauri::State<'_, Desktop>) -> DesktopSettings {
    desktop.view.lock().expect("view state").settings.clone()
}

#[tauri::command]
async fn save_desktop_settings(
    app: AppHandle,
    settings: DesktopSettings,
) -> Result<DesktopSettings, String> {
    let (reply, rx) = oneshot::channel();
    send(&app, Action::Save(settings, reply));
    rx.await.map_err(|_| "服务已退出".to_string())?
}

fn handle_link(app: &AppHandle, url: &str) {
    if let Some(link) = parse_deep_link(url) {
        send(app, Action::DeepLink(link));
    }
}

fn run() -> tauri::Result<()> {
    tauri::Builder::default()
        // The first plugin must own the single-instance lock. Its deep-link feature forwards
        // argv to the deep-link plugin, so `lumen://new` is not processed twice.
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            reveal(app, false)
        }))
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_window_state::Builder::default().build())
        .invoke_handler(tauri::generate_handler![
            service_status,
            restart_service,
            open_home,
            desktop_settings,
            save_desktop_settings
        ])
        .setup(|app| {
            let handle = app.handle();
            let (tx, rx) = mpsc::unbounded_channel();
            let view = Shell::default();
            app.manage(Desktop {
                tx,
                view: Arc::clone(&view),
            });
            let _window = create_window(handle, Arc::clone(&view))?;
            view.lock().expect("view state").tray_available = match create_tray(handle) {
                Ok(()) => true,
                Err(err) => {
                    eprintln!("Lumen 桌面：托盘不可用：{err}");
                    false
                }
            };
            // Install optional plugins late: even initialization can fail on headless or
            // unsupported desktops; that must not abort the rest of the shell.
            warn(
                handle.plugin(
                    tauri_plugin_global_shortcut::Builder::new()
                        .with_handler(|app, _, event| {
                            if event.state() == ShortcutState::Pressed {
                                let floating = app
                                    .state::<Desktop>()
                                    .view
                                    .lock()
                                    .expect("view state")
                                    .settings
                                    .float_window;
                                toggle(app, floating);
                            }
                        })
                        .build(),
                ),
            );
            warn(handle.plugin(tauri_plugin_autostart::Builder::new().build()));
            #[cfg(target_os = "linux")]
            warn(handle.deep_link().register_all());
            let link_app = handle.clone();
            handle.deep_link().on_open_url(move |event| {
                for url in event.urls() {
                    handle_link(&link_app, url.as_str());
                }
            });
            if let Some(urls) = handle.deep_link().get_current()? {
                for url in urls {
                    handle_link(handle, url.as_str());
                }
            }
            let notification_app = handle.clone();
            warn(handle.notification().on_action(move |action| {
                if let Some(link) = action
                    .notification()
                    .and_then(|notification| notification.extra().get("lumenLink"))
                    .and_then(serde_json::Value::as_str)
                {
                    handle_link(&notification_app, link);
                }
            }));
            tauri::async_runtime::spawn(service::supervise(handle.clone(), view, rx));
            Ok(())
        })
        .on_window_event(|window, event| {
            let view = &window.state::<Desktop>().view;
            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    api.prevent_close();
                    let state = view.lock().expect("view state");
                    let hide = state.tray_available && state.settings.close_to_tray;
                    drop(state);
                    if hide {
                        warn(window.hide());
                    } else {
                        send(window.app_handle(), Action::Quit);
                    }
                }
                WindowEvent::Focused(false) => warn(window.set_always_on_top(false)),
                _ => {}
            }
        })
        .build(tauri::generate_context!())?
        .run(|app, event| {
            if let RunEvent::ExitRequested {
                code: None, api, ..
            } = event
            {
                api.prevent_exit();
                send(app, Action::Quit);
            }
        });
    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("Lumen 桌面启动失败：{err}");
        std::process::exit(1);
    }
}
