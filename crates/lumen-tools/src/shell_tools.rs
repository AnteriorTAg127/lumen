//! Shell 工具：在工作区内执行命令。
//!
//! 这是唯一能把任意代码带进运行时的工具，因此：
//! - 默认受审批策略约束（`ApprovalMode::Ask` 时前端会弹出确认）；
//! - cwd 被限制在工作区内；
//! - 标准输出/错误统一收割，超长截断，避免炸上下文。

use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use lumen_core::config;
use lumen_core::models::{ToolSource, ToolSpec};
use lumen_core::{Error, Result};
use serde_json::{json, Value};
use tokio::process::Command;

use crate::{
    arg_i64, arg_str, integer_prop, object_schema, require_str, string_prop, Tool, ToolContext,
    ToolOutput, ToolRegistry,
};

pub fn register(reg: &mut ToolRegistry) {
    reg.register(Arc::new(ShellExec));
}

struct ShellExec;

#[async_trait]
impl Tool for ShellExec {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "shell".to_string(),
            description:
                "在工作区内执行 shell 命令并返回 stdout/stderr。适合编译、测试、git、列目录等。\
                          命令默认在会话工作区根目录执行，可用 cwd 指定子目录。"
                    .to_string(),
            parameters: object_schema(
                json!({
                    "command": string_prop("要执行的命令，例如 cargo test"),
                    "cwd": string_prop("相对工作区的执行目录，默认工作区根目录"),
                    "timeout_secs": integer_prop("超时秒数，默认 120，最大 900"),
                }),
                &["command"],
            ),
            read_only: false,
            dangerous: true,
            source: ToolSource::Builtin,
        }
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let command = require_str(&args, &["command", "cmd"])?;
        let cwd_raw = arg_str(&args, &["cwd", "dir"]).unwrap_or_else(|| ".".to_string());
        let timeout_secs = arg_i64(&args, &["timeout_secs", "timeout"], 120).clamp(1, 900) as u64;
        let cwd = config::resolve_workspace_path(&ctx.workspace, &cwd_raw)?;
        if !config::path_within(&ctx.workspace, &cwd) {
            return Err(Error::bad_request("cwd 超出工作区范围"));
        }
        if !cwd.exists() {
            return Ok(ToolOutput::err(format!("目录不存在：{}", cwd.display())));
        }

        let mut cmd = build_command(&command);
        cmd.current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // 让子进程不要再交互式等待输入
        cmd.env("CI", "1");
        cmd.env("LUMEN_SESSION_ID", &ctx.session_id);
        cmd.env(
            "LUMEN_WORKSPACE",
            ctx.workspace.to_string_lossy().to_string(),
        );

        let started = Instant::now();
        let child = cmd
            .spawn()
            .map_err(|e| Error::tool(format!("无法启动命令: {e}")))?;

        let output =
            match tokio::time::timeout(Duration::from_secs(timeout_secs), child.wait_with_output())
                .await
            {
                Ok(Ok(out)) => out,
                Ok(Err(e)) => return Ok(ToolOutput::err(format!("命令执行失败: {e}"))),
                Err(_) => {
                    return Ok(ToolOutput::err(format!(
                        "命令超时（{timeout_secs}s）已终止：{command}"
                    )))
                }
            };
        let elapsed = started.elapsed();
        let code = output.status.code();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        let mut text = format!(
            "$ {command}\n(exit={:?}, {:.1}s)\n",
            code,
            elapsed.as_secs_f64()
        );
        if !stdout.trim().is_empty() {
            text.push_str("--- stdout ---\n");
            text.push_str(stdout.trim_end());
            text.push('\n');
        }
        if !stderr.trim().is_empty() {
            text.push_str("--- stderr ---\n");
            text.push_str(stderr.trim_end());
            text.push('\n');
        }
        if stdout.trim().is_empty() && stderr.trim().is_empty() {
            text.push_str("(无输出)\n");
        }

        let is_error = code.map(|c| c != 0).unwrap_or(true);
        let mut out = if is_error {
            ToolOutput::err(text)
        } else {
            ToolOutput::ok(text)
        };
        out = out.truncated(30_000);
        Ok(out.with_display(json!({
            "command": command,
            "exitCode": code,
            "durationMs": elapsed.as_millis() as u64,
            "cwd": cwd.strip_prefix(&ctx.workspace).unwrap_or(&cwd).to_string_lossy(),
        })))
    }
}

#[cfg(windows)]
fn build_command(command: &str) -> Command {
    let mut cmd = Command::new("cmd");
    cmd.arg("/C").arg(command);
    cmd
}

#[cfg(not(windows))]
fn build_command(command: &str) -> Command {
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(command);
    cmd
}
