//! 通过子进程标准流传送逐行 JSON。

use std::{
    collections::{HashMap, VecDeque},
    process::Stdio as Pipe,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

use async_trait::async_trait;
use lumen_core::{Error, Result};
use parking_lot::Mutex;
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, Command},
    sync::{oneshot, watch, Mutex as AsyncMutex, Notify},
    task::JoinHandle,
    time::timeout,
};

use crate::{
    config::ServerConfig,
    protocol::{Notification, Request, Response, Transport, TIMEOUT},
};

pub(crate) type StderrTail = Arc<Mutex<VecDeque<String>>>;
type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>;

pub(crate) struct Stdio {
    stdin: AsyncMutex<ChildStdin>,
    next_id: AtomicU64,
    pending: Pending,
    closed: watch::Receiver<Option<String>>,
    task: AbortOnDrop,
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct PendingRequest<'a>(&'a Pending, u64);

impl Drop for PendingRequest<'_> {
    fn drop(&mut self) {
        self.0.lock().remove(&self.1);
    }
}

impl Stdio {
    pub(crate) fn spawn(
        config: &ServerConfig,
        changed: Arc<Notify>,
        stderr_tail: StderrTail,
    ) -> Result<Self> {
        let mut command = Command::new(config.executable()?);
        command
            .args(&config.args)
            .envs(&config.env)
            .env_remove("LUMEN_TOKEN")
            .stdin(Pipe::piped())
            .stdout(Pipe::piped())
            .stderr(Pipe::piped())
            .kill_on_drop(true);
        if let Some(cwd) = &config.cwd {
            command.current_dir(cwd);
        }
        #[cfg(windows)]
        command.creation_flags(0x0800_0000);
        let mut child = command
            .spawn()
            .map_err(|err| Error::tool(format!("启动 MCP 子进程失败：{err}")))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| Error::internal("MCP 子进程缺少 stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| Error::internal("MCP 子进程缺少 stdout"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| Error::internal("MCP 子进程缺少 stderr"))?;
        let pending: Pending = Arc::default();
        let reader_pending = pending.clone();
        let (closed_tx, closed) = watch::channel(None);
        let task = AbortOnDrop(tokio::spawn(async move {
            let mut stderr_task = AbortOnDrop(tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let mut tail = stderr_tail.lock();
                    if tail.len() == 20 {
                        tail.pop_front();
                    }
                    tail.push_back(line.chars().take(4096).collect());
                }
            }));
            let mut lines = BufReader::new(stdout).lines();
            let reason = loop {
                let line = match lines.next_line().await {
                    Ok(Some(line)) => line,
                    Ok(None) => {
                        break match child.try_wait() {
                            Ok(Some(status)) => format!("MCP 子进程已退出：{status}"),
                            _ => "MCP 子进程已关闭 stdout".into(),
                        }
                    }
                    Err(err) => break format!("读取 MCP 子进程失败：{err}"),
                };
                if let Ok(response) = serde_json::from_str::<Response>(&line) {
                    if let Some(id) = response.id {
                        if let Some(reply) = reader_pending.lock().remove(&id) {
                            let _ = reply.send(response.into_result());
                        }
                    }
                } else if let Ok(notification) = serde_json::from_str::<Notification>(&line) {
                    if notification.jsonrpc == "2.0"
                        && notification.method == "notifications/tools/list_changed"
                    {
                        changed.notify_one();
                    }
                }
            };
            // 给已经进入管道的 stderr 一点时间，失败状态才能带上退出前的诊断。
            let _ = timeout(Duration::from_millis(100), &mut stderr_task.0).await;
            closed_tx.send_replace(Some(reason.clone()));
            for (_, reply) in reader_pending.lock().drain() {
                let _ = reply.send(Err(Error::tool(reason.clone())));
            }
        }));
        Ok(Self {
            stdin: AsyncMutex::new(stdin),
            next_id: AtomicU64::new(1),
            pending,
            closed,
            task,
        })
    }

    pub(crate) async fn closed(&self) -> String {
        let mut closed = self.closed.clone();
        let reason = closed.wait_for(Option::is_some).await;
        match reason {
            Ok(reason) => reason.clone().unwrap_or_default(),
            Err(_) => "MCP 子进程读取任务已结束".into(),
        }
    }

    async fn write(&self, mut line: Vec<u8>) -> Result<()> {
        line.push(b'\n');
        timeout(TIMEOUT, async {
            let mut stdin = self.stdin.lock().await;
            stdin.write_all(&line).await
        })
        .await
        .map_err(|_| {
            // 写入被截断后无法继续信任逐行边界，重连比复用该流更可靠。
            self.task.0.abort();
            Error::tool("MCP 子进程写入超时")
        })?
        .map_err(|err| Error::tool(format!("写入 MCP 子进程失败：{err}")))
    }
}

#[async_trait]
impl Transport for Stdio {
    async fn request(&self, method: &str, params: Option<Value>) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let line = serde_json::to_vec(&Request::new(id, method, params))?;
        let (sender, receiver) = oneshot::channel();
        {
            let mut pending = self.pending.lock();
            if let Some(reason) = self.closed.borrow().as_ref() {
                return Err(Error::tool(reason.clone()));
            }
            if self.task.0.is_finished() {
                return Err(Error::tool("MCP 子进程读取任务已结束"));
            }
            pending.insert(id, sender);
        }
        let _guard = PendingRequest(&self.pending, id);
        self.write(line).await?;
        timeout(TIMEOUT, receiver)
            .await
            .map_err(|_| Error::tool(format!("MCP 请求 {method} 超时")))?
            .map_err(|_| Error::tool("MCP 子进程已断开"))?
    }

    async fn notify(&self, message: Notification) -> Result<()> {
        self.write(serde_json::to_vec(&message)?).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol;
    use serde_json::json;

    #[tokio::test]
    async fn handshake_paginated_list_and_call() {
        let cfg: ServerConfig = serde_json::from_value(json!({"command":"python3","args":[concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/mcp_echo.py")]})).unwrap();
        let changed = Arc::new(Notify::new());
        let stderr = StderrTail::default();
        let transport = Stdio::spawn(&cfg, changed.clone(), stderr.clone()).unwrap();
        protocol::initialize(&transport).await.unwrap();
        let tools = protocol::list_tools(&transport, false).await.unwrap();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0].input_schema["type"], "object");
        let result = protocol::call_tool(&transport, "ping", json!({}))
            .await
            .unwrap();
        assert_eq!(result.content[0]["text"], "pong");
        timeout(Duration::from_secs(2), changed.notified())
            .await
            .unwrap();
        let result = protocol::call_tool(&transport, "fail", json!({}))
            .await
            .unwrap();
        assert!(result.is_error);
        assert_eq!(stderr.lock().len(), 20);
        assert_eq!(stderr.lock().back().unwrap(), "fixture 24");
    }
}
