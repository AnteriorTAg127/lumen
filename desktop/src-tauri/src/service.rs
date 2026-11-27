use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use lumen_core::models::{DesktopSettings, Message, MessageStatus, Role};
use lumen_desktop::{
    choose_port, generate_token, loopback_client, poll_health, valid_session_id, DeepLink,
    HEALTH_INTERVAL, HEALTH_TIMEOUT,
};
use serde::Deserialize;
use tauri::{AppHandle, Manager, Url};
use tauri_plugin_notification::NotificationExt;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, ChildStderr, Command},
    sync::mpsc,
    task::JoinHandle,
};

use crate::{
    navigate_panel, register_shortcut, reveal, sync_autostart, warn, Action, ServiceStatus, Shell,
    MAIN,
};

const PREFERRED_PORT: u16 = 7787;
const LOG_LINES: usize = 200;
const MAX_LOG_LINE: usize = 4096;
const NOTIFY_INTERVAL: Duration = Duration::from_secs(2);

type Logs = Arc<Mutex<VecDeque<String>>>;

#[derive(Clone)]
struct Connection {
    client: reqwest::Client,
    port: u16,
    token: String,
}

impl Connection {
    fn url(&self, path: &str) -> Url {
        Url::parse(&format!("http://127.0.0.1:{}{path}", self.port)).expect("valid loopback URL")
    }

    fn api(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, self.url(path))
            .bearer_auth(&self.token)
    }

    async fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> reqwest::Result<T> {
        self.api(reqwest::Method::GET, path)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
    }

    async fn settings(&self) -> reqwest::Result<DesktopSettings> {
        self.get::<SettingsEnvelope>("/api/settings")
            .await
            .map(|s| s.desktop)
    }

    async fn save_settings(&self, desktop: &DesktopSettings) -> reqwest::Result<DesktopSettings> {
        self.api(reqwest::Method::PATCH, "/api/settings")
            .json(&serde_json::json!({ "desktop": desktop }))
            .send()
            .await?
            .error_for_status()?
            .json::<SettingsEnvelope>()
            .await
            .map(|s| s.desktop)
    }

    async fn new_session(&self) -> reqwest::Result<SessionSummary> {
        self.api(reqwest::Method::POST, "/api/sessions")
            .json(&serde_json::json!({}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
    }

    fn navigate(&self, app: &AppHandle, path: &str, session: Option<&str>) {
        let mut url = self.url(path);
        url.query_pairs_mut().append_pair("token", &self.token);
        if let Some(id) = session {
            url.query_pairs_mut().append_pair("session", id);
        }
        if let Some(window) = app.get_webview_window(MAIN) {
            warn(window.navigate(url));
        }
    }
}

#[derive(Deserialize)]
struct SettingsEnvelope {
    #[serde(default)]
    desktop: DesktopSettings,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionSummary {
    id: String,
    title: String,
    last_message_at: Option<String>,
}

struct Sidecar {
    connection: Connection,
    child: Child,
    logs: Logs,
    stderr: JoinHandle<()>,
}

fn binary_path() -> Result<PathBuf, String> {
    let name = if cfg!(windows) { "lumen.exe" } else { "lumen" };
    let executable = std::env::current_exe().map_err(|err| err.to_string())?;
    if let Some(parent) = executable.parent() {
        let bundled = parent.join(name);
        if bundled.is_file() {
            return Ok(bundled);
        }
    }
    if cfg!(debug_assertions) {
        let developer = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/release")
            .join(name);
        if developer.is_file() {
            return Ok(developer);
        }
    }
    Err(format!(
        "未找到服务程序 {name}；请先运行 scripts/build-desktop.sh"
    ))
}

fn push_log(logs: &Logs, line: &[u8], token: &str) {
    let line = String::from_utf8_lossy(line).replace(token, "[令牌已隐藏]");
    let mut logs = logs.lock().expect("stderr buffer");
    if logs.len() == LOG_LINES {
        logs.pop_front();
    }
    logs.push_back(line.trim_end_matches('\r').to_string());
}

async fn collect_stderr(stderr: ChildStderr, logs: Logs, token: String) {
    let mut reader = BufReader::new(stderr);
    let mut line = Vec::new();
    // Keep both the history and individual lines bounded, even for malformed output.
    while let Ok(chunk) = reader.fill_buf().await {
        if chunk.is_empty() {
            break;
        }
        let mut start = 0;
        for (end, byte) in chunk.iter().enumerate() {
            if *byte == b'\n' {
                let keep = (end - start).min(MAX_LOG_LINE - line.len());
                line.extend_from_slice(&chunk[start..start + keep]);
                push_log(&logs, &line, &token);
                line.clear();
                start = end + 1;
            }
        }
        let keep = (chunk.len() - start).min(MAX_LOG_LINE - line.len());
        line.extend_from_slice(&chunk[start..start + keep]);
        let consumed = chunk.len();
        reader.consume(consumed);
    }
    if !line.is_empty() {
        push_log(&logs, &line, &token);
    }
}

impl Sidecar {
    fn spawn(previous_port: Option<u16>) -> Result<Self, String> {
        let mut port = choose_port(PREFERRED_PORT).map_err(|err| err.to_string())?;
        // Avoid reusing the old WebView origin, including its former bearer cache, on restart.
        if Some(port) == previous_port {
            port = choose_port(0).map_err(|err| err.to_string())?;
        }
        let token = generate_token().map_err(|err| format!("生成访问令牌失败：{err}"))?;
        let client = loopback_client().map_err(|err| err.to_string())?;
        let mut command = Command::new(binary_path()?);
        command
            .args([
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
                "--token",
                &token,
            ])
            .env("LUMEN_OPEN", "0")
            .env("LUMEN_DESKTOP", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        let mut child = command
            .spawn()
            .map_err(|err| format!("启动服务失败：{err}"))?;
        let stderr = child.stderr.take().expect("stderr piped");
        let logs = Logs::default();
        let stderr = tokio::spawn(collect_stderr(stderr, Arc::clone(&logs), token.clone()));
        Ok(Self {
            connection: Connection {
                client,
                port,
                token,
            },
            child,
            logs,
            stderr,
        })
    }

    async fn stop(self, kill: bool) -> String {
        let Self {
            mut child,
            mut stderr,
            logs,
            ..
        } = self;
        if kill {
            if let Err(err) = child.kill().await {
                eprintln!("Lumen 桌面：停止服务失败：{err}");
            }
        }
        if tokio::time::timeout(Duration::from_millis(250), &mut stderr)
            .await
            .is_err()
        {
            stderr.abort();
        }
        logs.lock()
            .expect("stderr buffer")
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn status(view: &Shell, phase: &'static str, error: String, stderr: String) {
    view.lock().expect("view state").status = ServiceStatus {
        phase,
        error,
        stderr,
    };
}

fn error_panel(app: &AppHandle, view: &Shell, error: String, stderr: String) {
    view.lock().expect("view state").port = None;
    status(view, "failed", error, stderr);
    navigate_panel(app, "index.html");
    let visible = app
        .get_webview_window(MAIN)
        .is_some_and(|win| win.is_visible().unwrap_or(false));
    if !visible {
        if let Err(err) = app
            .notification()
            .builder()
            .title("Lumen 服务已停止")
            .body("请从托盘打开 Lumen 并重启服务。")
            .show()
        {
            eprintln!("Lumen 桌面：{err}");
        }
    }
}

async fn wait_failed(
    app: &AppHandle,
    rx: &mut mpsc::UnboundedReceiver<Action>,
    queued: &mut VecDeque<Action>,
) -> bool {
    while let Some(action) = rx.recv().await {
        match action {
            Action::Restart => return true,
            Action::Quit => return false,
            Action::Save(_, reply) => {
                let _ = reply.send(Err("服务尚未启动".into()));
            }
            action => {
                enqueue(queued, action);
                reveal(app, false);
            }
        }
    }
    false
}

fn enqueue(queued: &mut VecDeque<Action>, action: Action) {
    if queued.len() == 32 {
        queued.pop_front();
    }
    queued.push_back(action);
}

pub(super) async fn supervise(
    app: AppHandle,
    view: Shell,
    mut rx: mpsc::UnboundedReceiver<Action>,
) {
    let mut queued = VecDeque::new();
    let mut previous_port = None;
    let mut shortcut = None;
    'service: loop {
        status(&view, "starting", String::new(), String::new());
        navigate_panel(&app, "index.html");
        let mut sidecar = match Sidecar::spawn(previous_port) {
            Ok(sidecar) => sidecar,
            Err(err) => {
                error_panel(&app, &view, err, String::new());
                if wait_failed(&app, &mut rx, &mut queued).await {
                    continue;
                }
                break;
            }
        };
        let connection = sidecar.connection.clone();
        previous_port = Some(connection.port);
        let health = poll_health(
            || async {
                connection.client.get(connection.url("/api/health")).timeout(Duration::from_millis(500))
                .send().await.is_ok_and(|response| response.status().is_success())
                // A different process can win the released port; verify our token before
                // navigating the WebView to the server that answered the public health probe.
                && connection.api(reqwest::Method::GET, "/api/settings").timeout(Duration::from_millis(500))
                    .send().await.is_ok_and(|response| response.status().is_success())
            },
            HEALTH_TIMEOUT,
            HEALTH_INTERVAL,
        );
        tokio::pin!(health);
        loop {
            tokio::select! {
                exit = sidecar.child.wait() => {
                    let logs = sidecar.stop(false).await;
                    error_panel(&app, &view, format!("服务启动时退出：{exit:?}"), logs);
                    if wait_failed(&app, &mut rx, &mut queued).await { continue 'service; }
                    break 'service;
                }
                ready = &mut health => {
                    if ready { break; }
                    let logs = sidecar.stop(true).await;
                    error_panel(&app, &view, "服务未在 5 秒内就绪".into(), logs);
                    if wait_failed(&app, &mut rx, &mut queued).await { continue 'service; }
                    break 'service;
                }
                action = rx.recv() => match action {
                    Some(Action::Restart) => { sidecar.stop(true).await; continue 'service; }
                    Some(Action::Quit) | None => { sidecar.stop(true).await; break 'service; }
                    Some(action) => enqueue(&mut queued, action),
                }
            }
        }
        let mut settings = connection.settings().await.unwrap_or_default();
        register_shortcut(&app, &mut shortcut, &settings.shortcut);
        warn(sync_autostart(&app, settings.autostart));
        {
            let mut state = view.lock().expect("view state");
            state.settings = settings.clone();
            state.port = Some(connection.port);
        }
        status(&view, "ready", String::new(), String::new());
        connection.navigate(&app, "/", None);
        let monitor = tokio::spawn(monitor_turns(
            app.clone(),
            connection.clone(),
            Arc::clone(&view),
        ));
        loop {
            let action = if let Some(action) = queued.pop_front() {
                Some(action)
            } else {
                tokio::select! {
                    exit = sidecar.child.wait() => {
                        monitor.abort();
                        let logs = sidecar.stop(false).await;
                        error_panel(&app, &view, format!("服务已退出：{exit:?}"), logs);
                        if wait_failed(&app, &mut rx, &mut queued).await { continue 'service; }
                        break 'service;
                    }
                    action = rx.recv() => action,
                }
            };
            match action {
                Some(Action::Home) => {
                    connection.navigate(&app, "/", None);
                    reveal(&app, false);
                }
                Some(Action::Settings) => {
                    connection.navigate(&app, "/settings", None);
                    reveal(&app, false);
                }
                Some(Action::NativeSettings) => {
                    navigate_panel(&app, "desktop.html");
                    reveal(&app, false);
                }
                Some(Action::DeepLink(DeepLink::Session(id))) => {
                    connection.navigate(&app, "/", Some(&id));
                    reveal(&app, false);
                }
                Some(Action::DeepLink(DeepLink::New)) => {
                    match connection.new_session().await {
                        Ok(session) => connection.navigate(&app, "/", Some(&session.id)),
                        Err(err) => eprintln!("Lumen 桌面：新建对话失败：{err}"),
                    }
                    reveal(&app, false);
                }
                Some(Action::Save(requested, reply)) => {
                    let saved = save(
                        &app,
                        &view,
                        &connection,
                        &mut settings,
                        &mut shortcut,
                        requested,
                    )
                    .await;
                    let _ = reply.send(saved);
                }
                Some(Action::Restart) => {
                    monitor.abort();
                    view.lock().expect("view state").port = None;
                    navigate_panel(&app, "index.html");
                    reveal(&app, false);
                    sidecar.stop(true).await;
                    continue 'service;
                }
                Some(Action::Quit) | None => {
                    monitor.abort();
                    sidecar.stop(true).await;
                    break 'service;
                }
            }
        }
    }
    app.exit(0);
}

async fn save(
    app: &AppHandle,
    view: &Shell,
    connection: &Connection,
    settings: &mut DesktopSettings,
    shortcut: &mut Option<tauri_plugin_global_shortcut::Shortcut>,
    requested: DesktopSettings,
) -> Result<DesktopSettings, String> {
    if !requested.shortcut.trim().is_empty() {
        requested
            .shortcut
            .parse::<tauri_plugin_global_shortcut::Shortcut>()
            .map_err(|err| err.to_string())?;
    } else {
        return Err("请输入快捷键，例如 Ctrl+Alt+Space".into());
    }
    let next = connection
        .save_settings(&requested)
        .await
        .map_err(|err| err.to_string())?;
    let autostart = if next.autostart != settings.autostart {
        sync_autostart(app, next.autostart)
    } else {
        Ok(())
    };
    register_shortcut(app, shortcut, &next.shortcut);
    *settings = next.clone();
    view.lock().expect("view state").settings = next.clone();
    autostart.map_err(|err| format!("偏好已保存；应用开机自启失败：{err}"))?;
    Ok(next)
}

#[derive(Default)]
struct ObservedTurn {
    stamp: Option<String>,
    completion: Option<String>,
    pending: bool,
}

async fn monitor_turns(app: AppHandle, connection: Connection, view: Shell) {
    let mut observed = HashMap::<String, ObservedTurn>::new();
    let mut primed = false;
    let mut timer = tokio::time::interval(NOTIFY_INTERVAL);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        timer.tick().await;
        let Ok(mut sessions) = connection
            .get::<Vec<SessionSummary>>("/api/sessions?includeArchived=true&limit=500")
            .await
        else {
            continue;
        };
        sessions.retain(|s| s.last_message_at.is_some() && valid_session_id(&s.id));
        sessions.sort_unstable_by(|a, b| b.last_message_at.cmp(&a.last_message_at));
        // Only recent or already pending turns need a history request. The API does not
        // publish GlobalEvent and Session.status describes archive state, not turn state.
        let enabled = view.lock().expect("view state").settings.notify_on_finish;
        for (index, session) in sessions.into_iter().enumerate() {
            let entry = observed.entry(session.id.clone()).or_default();
            let changed = entry.stamp != session.last_message_at;
            if !entry.pending && !changed {
                continue;
            }
            if !primed && index >= 12 {
                entry.stamp = session.last_message_at;
                continue;
            }
            let Ok(messages) = connection
                .get::<Vec<Message>>(&format!("/api/sessions/{}/messages", session.id))
                .await
            else {
                continue;
            };
            let Some(user) = messages.iter().rfind(|m| m.role == Role::User) else {
                entry.stamp = session.last_message_at;
                entry.pending = false;
                continue;
            };
            let terminal = messages.iter().find(|m| {
                m.seq > user.seq
                    && m.role == Role::Assistant
                    && (matches!(m.status, MessageStatus::Error | MessageStatus::Cancelled)
                        || (m.status == MessageStatus::Complete && m.usage.is_some()))
            });
            let completion = terminal.map(|m| m.id.clone());
            let finished = completion.is_some() && completion != entry.completion;
            entry.pending = completion.is_none();
            entry.stamp = session.last_message_at;
            entry.completion = completion;
            let background = app
                .get_webview_window(MAIN)
                .is_some_and(|win| !win.is_focused().unwrap_or(true));
            if primed && enabled && background && finished {
                warn(
                    app.notification()
                        .builder()
                        .title("Lumen · 回合已结束")
                        .body(session.title)
                        .extra("lumenLink", format!("lumen://session/{}", session.id))
                        .show(),
                );
            }
        }
        primed = true;
    }
}
