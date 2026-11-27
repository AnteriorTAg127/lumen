//! MCP 服务生命周期、状态快照及动态工具入口。

pub mod config;
mod http;
pub mod protocol;
mod stdio;
mod tool;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Weak},
    time::Duration,
};

use async_trait::async_trait;
use lumen_core::{
    events::GlobalEvent,
    models::{ApprovalMode, ToolSource, ToolSpec},
    Error, Result,
};
use lumen_store::Store;
use lumen_tools::{DynamicTools, ToolContext, ToolOutput};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::Value;
use tokio::{
    sync::{broadcast, mpsc, oneshot, Notify},
    task::{JoinHandle, JoinSet},
    time::{sleep, timeout, Instant},
};
use uuid::Uuid;

pub use config::{Approval, McpConfig, ServerConfig};
use protocol::{CallResult, McpTool, Transport, TIMEOUT};
use stdio::{StderrTail, Stdio};

const BACKOFF: [u64; 5] = [1, 2, 4, 8, 16];
const MAX_CALLS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Connecting,
    Connected,
    Failed,
    Disabled,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Failed => "failed",
            Self::Disabled => "disabled",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerStatus {
    pub name: String,
    pub transport: &'static str,
    pub enabled: bool,
    pub status: Status,
    pub tool_count: u32,
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stderr_tail: Vec<String>,
}

struct ToolCall {
    name: String,
    arguments: Value,
    reply: oneshot::Sender<Result<CallResult>>,
}

struct ServerHandle {
    id: Uuid,
    config: ServerConfig,
    status: Status,
    error: Option<String>,
    stderr: StderrTail,
    tools: BTreeMap<String, ToolSpec>,
    calls: mpsc::Sender<ToolCall>,
    task: Option<JoinHandle<()>>,
}

impl ServerHandle {
    fn snapshot(&self, name: &str) -> ServerStatus {
        ServerStatus {
            name: name.into(),
            transport: if self.config.url.is_some() {
                "http"
            } else {
                "stdio"
            },
            enabled: self.config.enabled,
            status: self.status,
            tool_count: self.tools.len() as u32,
            last_error: self.error.clone(),
            stderr_tail: self
                .stderr
                .lock()
                .iter()
                .map(|line| redact(&self.config, line))
                .collect(),
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

#[derive(Default)]
struct ToolNames {
    assigned: HashMap<(String, String), String>,
    used: HashSet<String>,
}

impl ToolNames {
    fn name(&mut self, server: &str, tool: &str) -> String {
        let key = (server.to_owned(), tool.to_owned());
        self.assigned
            .entry(key)
            .or_insert_with(|| {
                let base = tool::base_name(server, tool);
                if self.used.insert(base.clone()) {
                    return base;
                }
                // 保留旧名字的归属，防止重连或删除后让既有审批指向别的工具。
                for suffix in 2.. {
                    let name = format!("{base}_{suffix}");
                    if self.used.insert(name.clone()) {
                        return name;
                    }
                }
                unreachable!()
            })
            .clone()
    }
}

pub struct McpManager {
    store: Arc<Store>,
    path: PathBuf,
    servers: Mutex<HashMap<String, ServerHandle>>,
    names: Mutex<ToolNames>,
    events: broadcast::Sender<GlobalEvent>,
}

impl McpManager {
    pub fn new(
        store: Arc<Store>,
        path: PathBuf,
        events: broadcast::Sender<GlobalEvent>,
    ) -> Arc<Self> {
        Arc::new(Self {
            store,
            path,
            servers: Mutex::default(),
            names: Mutex::default(),
            events,
        })
    }

    pub fn event_sender(&self) -> broadcast::Sender<GlobalEvent> {
        self.events.clone()
    }

    pub fn start_all(self: &Arc<Self>) {
        let mut servers = self.servers.lock();
        let config = match McpConfig::load(&self.path) {
            Ok(config) => config,
            Err(err) => {
                tracing::warn!(error = %err, "读取 MCP 配置失败，继续启动 Lumen");
                return;
            }
        };
        for (name, config) in config.servers {
            let error = config.validate(&name).err().map(|err| err.to_string());
            self.install(&mut servers, name, config, error);
        }
    }

    pub fn upsert(
        self: &Arc<Self>,
        name: String,
        mut config: ServerConfig,
    ) -> Result<ServerStatus> {
        config.validate(&name)?;
        let mut servers = self.servers.lock();
        let mut stored = McpConfig::load(&self.path)?;
        config.restore_masks(stored.servers.get(&name))?;
        validate_for_write(&name, &config)?;
        stored.servers.insert(name.clone(), config.clone());
        stored.save(&self.path)?;
        Ok(self.install(&mut servers, name, config, None))
    }

    pub fn remove(&self, name: &str) -> Result<()> {
        let mut servers = self.servers.lock();
        let mut stored = McpConfig::load(&self.path)?;
        if stored.servers.remove(name).is_none() && !servers.contains_key(name) {
            return Err(missing(name));
        }
        // 先持久化，写失败时保留运行中的连接；同一把锁让外部看不到中间状态。
        stored.save(&self.path)?;
        servers.remove(name);
        self.emit(name, Status::Disabled, 0, None);
        Ok(())
    }

    pub fn reload(self: &Arc<Self>, name: &str) -> Result<ServerStatus> {
        let mut servers = self.servers.lock();
        let handle = servers.get(name).ok_or_else(|| missing(name))?;
        let config = handle.config.clone();
        config.validate(name)?;
        Ok(self.install(&mut servers, name.into(), config, None))
    }

    pub fn statuses(&self) -> Vec<ServerStatus> {
        let mut statuses: Vec<_> = self
            .servers
            .lock()
            .iter()
            .map(|(name, handle)| handle.snapshot(name))
            .collect();
        statuses.sort_by(|lhs, rhs| lhs.name.cmp(&rhs.name));
        statuses
    }

    pub fn server_tools(&self, name: &str) -> Result<Vec<ToolSpec>> {
        let servers = self.servers.lock();
        let handle = servers.get(name).ok_or_else(|| missing(name))?;
        Ok(handle.tools.values().cloned().collect())
    }

    pub fn config_text(&self) -> Result<String> {
        let _serial = self.servers.lock();
        McpConfig::load(&self.path)?.masked_text()
    }

    pub fn replace_config(self: &Arc<Self>, text: &str) -> Result<Vec<ServerStatus>> {
        let mut new = McpConfig::parse(text)?;
        let mut servers = self.servers.lock();
        // 完整替换也允许修复损坏的配置；只有沿用脱敏占位符时才依赖旧配置。
        let previous = McpConfig::load(&self.path).unwrap_or_default();
        for (name, entry) in &mut new.servers {
            entry.restore_masks(previous.servers.get(name))?;
            validate_for_write(name, entry)?;
        }
        new.save(&self.path)?;
        servers.retain(|name, _| {
            let retained = new.servers.contains_key(name);
            if !retained {
                self.emit(name, Status::Disabled, 0, None);
            }
            retained
        });
        Ok(new
            .servers
            .into_iter()
            .map(|(name, config)| self.install(&mut servers, name, config, None))
            .collect())
    }

    fn install(
        self: &Arc<Self>,
        servers: &mut HashMap<String, ServerHandle>,
        name: String,
        config: ServerConfig,
        error: Option<String>,
    ) -> ServerStatus {
        let (calls, receiver) = mpsc::channel(MAX_CALLS);
        let id = Uuid::new_v4();
        let stderr = StderrTail::default();
        let status = if !config.enabled {
            Status::Disabled
        } else if error.is_some() {
            Status::Failed
        } else {
            Status::Connecting
        };
        let task = (status == Status::Connecting).then(|| {
            let worker = Worker {
                name: name.clone(),
                id,
                config: config.clone(),
                stderr: stderr.clone(),
                manager: Arc::downgrade(self),
            };
            tokio::spawn(worker.run(receiver))
        });
        let handle = ServerHandle {
            id,
            config,
            status,
            error,
            stderr,
            tools: BTreeMap::new(),
            calls,
            task,
        };
        let snapshot = handle.snapshot(&name);
        let old = servers.insert(name.clone(), handle);
        drop(old);
        self.emit(&name, status, 0, snapshot.last_error.clone());
        snapshot
    }

    fn emit(&self, name: &str, status: Status, tool_count: u32, error: Option<String>) {
        tracing::info!(
            name,
            status = status.as_str(),
            tool_count,
            "MCP 服务状态更新"
        );
        let _ = self.events.send(GlobalEvent::McpServerChanged {
            name: name.into(),
            status: status.as_str().into(),
            tool_count,
            error,
        });
    }
}

fn validate_for_write(name: &str, config: &ServerConfig) -> Result<()> {
    config.validate(name)?;
    if config.command.is_some() && config.enabled {
        config
            .executable()
            .map_err(|err| Error::config(format!("MCP 服务 {name}：{err}")))?;
    }
    Ok(())
}

fn missing(name: &str) -> Error {
    Error::not_found(format!("MCP 服务 {name}"))
}

fn redact(config: &ServerConfig, text: &str) -> String {
    let mut redacted = text.to_owned();
    let mut secrets: Vec<_> = config
        .env
        .values()
        .chain(config.headers.values())
        .filter(|secret| !secret.is_empty())
        .collect();
    secrets.sort_unstable_by_key(|secret| std::cmp::Reverse(secret.len()));
    for secret in secrets {
        redacted = redacted.replace(secret, "********");
    }
    redacted
}

struct Worker {
    name: String,
    id: Uuid,
    config: ServerConfig,
    stderr: StderrTail,
    manager: Weak<McpManager>,
}

impl Worker {
    fn publish(&self, status: Status, error: Option<String>, tools: Vec<McpTool>) {
        let Some(manager) = self.manager.upgrade() else {
            return;
        };
        let mut servers = manager.servers.lock();
        let Some(server) = servers
            .get_mut(&self.name)
            .filter(|server| server.id == self.id)
        else {
            return;
        };
        let previous = (server.status, server.tools.len());
        let refresh =
            status == Status::Connected && previous.0 == Status::Connected && error.is_none();
        if status != Status::Connected || error.is_none() {
            let mut names = manager.names.lock();
            let mut tools = tools;
            tools.sort_by(|lhs, rhs| lhs.name.cmp(&rhs.name));
            server.tools = tools
                .into_iter()
                .map(|tool| {
                    let name = names.name(&self.name, &tool.name);
                    (name.clone(), tool::spec(&self.name, name, tool))
                })
                .collect();
        }
        server.status = status;
        let error = error.map(|err| redact(&self.config, &err));
        if refresh || previous != (status, server.tools.len()) || server.error != error {
            server.error = error.clone();
            manager.emit(&self.name, status, server.tools.len() as u32, error);
        }
    }

    async fn run(self, mut calls: mpsc::Receiver<ToolCall>) {
        let mut attempts = 0;
        loop {
            let err = self.connect(&mut calls, &mut attempts).await;
            self.publish(Status::Failed, Some(err.to_string()), vec![]);
            // 不把在旧连接排队的请求交给下一条连接，尤其是带副作用的调用。
            while let Ok(call) = calls.try_recv() {
                let _ = call.reply.send(Err(Error::tool("MCP 服务连接已断开")));
            }
            let Some(delay) = BACKOFF.get(attempts) else {
                return;
            };
            attempts += 1;
            tokio::select! {
                _ = sleep(Duration::from_secs(*delay)) => {},
                _ = wait_for_callers_to_close(&mut calls) => return,
            }
            self.publish(Status::Connecting, None, vec![]);
        }
    }

    async fn connect(&self, calls: &mut mpsc::Receiver<ToolCall>, attempts: &mut usize) -> Error {
        let changed = Arc::new(Notify::new());
        let http = self.config.url.is_some();
        let connection: Result<Connection> = if http {
            http::Http::new(&self.config, changed.clone())
                .map(|transport| Connection::Http(Arc::new(transport)))
        } else {
            Stdio::spawn(&self.config, changed.clone(), self.stderr.clone())
                .map(|transport| Connection::Stdio(Arc::new(transport)))
        };
        let transport = match connection {
            Ok(transport) => transport,
            Err(err) => return err,
        };
        let list = async {
            protocol::initialize(transport.as_ref()).await?;
            protocol::list_tools(transport.as_ref(), http).await
        }
        .await;
        let tools = match list {
            Ok(tools) => tools,
            Err(err) => return err,
        };
        self.publish(Status::Connected, None, tools);
        let connected_at = Instant::now();
        let mut active = JoinSet::new();
        let mut refresh = JoinSet::new();
        let err = loop {
            tokio::select! {
                reason = transport.closed() => break Error::tool(reason),
                _ = changed.notified(), if refresh.is_empty() => {
                    let transport = transport.clone();
                    refresh.spawn(async move { protocol::list_tools(transport.as_ref(), http).await });
                },
                Some(result) = refresh.join_next() => {
                    match result {
                        Ok(Ok(tools)) => self.publish(Status::Connected, None, tools),
                        Ok(Err(err)) => self.publish(Status::Connected, Some(err.to_string()), vec![]),
                        Err(err) => self.publish(Status::Connected, Some(format!("刷新 MCP 工具列表失败：{err}")), vec![]),
                    }
                },
                call = calls.recv(), if active.len() < MAX_CALLS => {
                    let Some(call) = call else { break Error::tool("MCP 服务已停止") };
                    if call.reply.is_closed() { continue; }
                    let transport = transport.clone();
                    active.spawn(async move {
                        let result = protocol::call_tool(transport.as_ref(), &call.name, call.arguments).await;
                        let _ = call.reply.send(result);
                    });
                },
                Some(_) = active.join_next() => {},
            }
        };
        // 握手后立刻崩溃也算连续失败；健康运行过的连接则重新获得重试预算。
        if connected_at.elapsed() >= Duration::from_secs(60) {
            *attempts = 0;
        }
        err
    }
}

async fn wait_for_callers_to_close(calls: &mut mpsc::Receiver<ToolCall>) {
    while let Some(call) = calls.recv().await {
        let _ = call.reply.send(Err(Error::tool("MCP 服务正在重连")));
    }
}

#[derive(Clone)]
enum Connection {
    Stdio(Arc<Stdio>),
    Http(Arc<http::Http>),
}

impl Connection {
    fn as_ref(&self) -> &dyn Transport {
        match self {
            Self::Stdio(transport) => transport.as_ref(),
            Self::Http(transport) => transport.as_ref(),
        }
    }

    async fn closed(&self) -> String {
        match self {
            Self::Stdio(transport) => transport.closed().await,
            Self::Http(transport) => transport.closed().await,
        }
    }
}

#[async_trait]
impl DynamicTools for McpManager {
    fn dynamic_specs(&self) -> Vec<ToolSpec> {
        let mut specs: Vec<_> = self
            .servers
            .lock()
            .values()
            .flat_map(|server| server.tools.values().cloned())
            .collect();
        specs.sort_by(|lhs, rhs| lhs.name.cmp(&rhs.name));
        specs
    }

    fn has_dynamic(&self, name: &str) -> bool {
        self.servers
            .lock()
            .values()
            .any(|server| server.tools.contains_key(name))
    }

    fn approval_for(&self, name: &str) -> Option<ApprovalMode> {
        let servers = self.servers.lock();
        let server = servers
            .values()
            .find(|server| server.tools.contains_key(name))?;
        match server.config.approval {
            Approval::ReadOnly => Some(ApprovalMode::ReadOnly),
            Approval::Ask => Some(ApprovalMode::Ask),
            Approval::Inherit | Approval::Auto => None,
        }
    }

    async fn call_dynamic(
        &self,
        ctx: &ToolContext,
        name: &str,
        arguments: Value,
    ) -> Option<Result<ToolOutput>> {
        let (calls, remote_name, config) = {
            let servers = self.servers.lock();
            let (server, spec) = servers
                .values()
                .find_map(|server| server.tools.get(name).map(|spec| (server, spec)))?;
            if server.config.approval == Approval::ReadOnly && !spec.read_only {
                return Some(Ok(ToolOutput::err("MCP 服务处于只读模式，未执行此工具")));
            }
            let ToolSource::Mcp { tool, .. } = &spec.source else {
                return None;
            };
            (server.calls.clone(), tool.clone(), server.config.clone())
        };
        let (reply, result) = oneshot::channel();
        let disconnected = || Error::tool("MCP 服务已断开");
        let call = async {
            calls
                .send(ToolCall {
                    name: remote_name,
                    arguments,
                    reply,
                })
                .await
                .map_err(|_| disconnected())?;
            result.await.map_err(|_| disconnected())?
        };
        Some(match timeout(TIMEOUT, call).await {
            Ok(Ok(result)) => Ok(tool::output(result, &ctx.config.files_dir()).await),
            Ok(Err(err)) => Err(Error::tool(redact(&config, &err.to_string()))),
            Err(_) => Err(Error::tool("MCP 工具调用超时")),
        })
    }
}

impl McpManager {
    pub fn store(&self) -> &Store {
        &self.store
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_tool_names_and_reserves_collisions() {
        let mut names = ToolNames::default();
        assert_eq!(names.name("a-b", "查.找"), "mcp__a_b_____");
        assert_eq!(names.name("a-b", "read.file"), "mcp__a_b__read_file");
        assert_eq!(names.name("a_b", "read-file"), "mcp__a_b__read_file_2");
        assert_eq!(names.name("a-b", "read-file"), "mcp__a_b__read_file_3");
        assert_eq!(names.name("a_b", "read-file"), "mcp__a_b__read_file_2");
    }
}
