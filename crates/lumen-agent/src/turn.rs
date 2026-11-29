//! 一个回合的完整编排：读上下文 → 调模型 → 执行工具 → 落库 → 发事件。
//!
//! 事件顺序（API 层按此渲染）：
//! `TurnStarted` → `MessageCreated`(用户) →
//! 每步：`MessageCreated`(助手, streaming) → `TextDelta`/`ReasoningDelta`/`ToolCallDelta`* →
//! `MessageUpdated` → `Usage`；如有工具：`ToolStarted` →（可能 `ApprovalRequired` → `ApprovalResolved`）→
//! `ToolFinished` → `MessageCreated`(tool) →
//! 定稿：`MessageUpdated` + `Usage` → `ContextUpdated` →（`BlockCreated` + `ContextUpdated`）→
//! （记忆变化后再一次 `ContextUpdated`）→（`SessionUpdated`）→ `TurnFinished`。
//!
//! 约定：
//! - `tx.send` 失败视为前端断开，等同一个取消信号，不再向外抛错；
//! - 步数上限来自 `settings.max_turn_steps`；
//! - 所有错误都走 `lumen_core::Error`，由外层统一发 `Error` 事件。

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use lumen_core::events::ChatEvent;
use lumen_core::models::{
    AppSettings, ApprovalDecision, ApprovalMode, ApprovalRequest, ContentPart, Message,
    MessageStatus, Persona, ProviderKind, Role, Session, ToolCall, TraceStatus, Usage,
};
use lumen_core::{ids, time, tokens, Error, Result};
use lumen_llm::{ChatRequest, StreamEvent};
use lumen_store::{NewAuditEvent, Store};
use lumen_tools::{ToolContext, ToolOutput};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::context::ContextManager;
use crate::governance::{estimate_prompt, ChainPlan, TurnGovernor, TurnTraceHandle};
use crate::prompt;
use crate::{AgentContextOps, AgentService, ApprovalHub, TurnOutcome, TurnRequest};

/// 等待用户审批的最长时间；超时按拒绝处理。
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(300);
/// 流式落库节流：时间间隔。
const FLUSH_INTERVAL: Duration = Duration::from_millis(200);
/// 流式落库节流：累计字符数。
const FLUSH_CHARS: usize = 800;
/// 步数硬上限，防止配置写错导致死循环。
const MAX_STEPS_CAP: usize = 64;
/// 自动标题的默认标题集合。
const DEFAULT_TITLES: [&str; 3] = ["新会话", "新对话", "New chat"];

/// 执行一个完整回合。
pub async fn run_turn(
    svc: &AgentService,
    req: TurnRequest,
    tx: mpsc::Sender<ChatEvent>,
) -> Result<TurnOutcome> {
    let session_id = req.session_id.trim().to_owned();
    let trace_id = ids::new_id();
    let result = async {
        if session_id.is_empty() {
            return Err(Error::bad_request("缺少 sessionId"));
        }
        let session = svc.store.get_session(&session_id).await?;
        let mut trace = TurnTraceHandle::begin(&svc.store, &session_id, &trace_id).await?;
        let outcome = drive(svc, &req, &tx, session, &mut trace).await;
        let (status, code) = match &outcome {
            Ok(outcome) if outcome.canceled => (TraceStatus::Canceled, None),
            Ok(_) => (TraceStatus::Complete, None),
            Err(err) => (TraceStatus::Error, Some(err.code())),
        };
        let finished = trace.finish(&svc.store, status, code).await;
        if let Err(err) = finished {
            tracing::warn!(error = %err, "回合 Trace 定稿失败");
        }
        outcome
    }
    .await;
    // 回合级 `turn.after`：成功或失败都通知订阅者，fire-and-forget，不阻塞收尾事件。
    spawn_turn_after_hook(
        svc,
        &session_id,
        result.as_ref().ok().map(|o| o.message_id.as_str()),
    );
    match result {
        Ok(outcome) => {
            let _ = tx
                .send(ChatEvent::TurnFinished {
                    trace_id: trace_id.clone(),
                    session_id: session_id.clone(),
                    message_id: outcome.message_id.clone(),
                    status: if outcome.canceled {
                        "canceled"
                    } else {
                        "complete"
                    }
                    .into(),
                    usage: Some(outcome.usage.clone()),
                    error: None,
                    steps: outcome.steps as u32,
                })
                .await;
            Ok(outcome)
        }
        Err(err) => {
            tracing::warn!(session = %session_id, error = %err, "回合失败");
            let _ = tx
                .send(ChatEvent::Error {
                    message: err.to_string(),
                    code: err.code().to_string(),
                })
                .await;
            let _ = tx
                .send(ChatEvent::TurnFinished {
                    trace_id: trace_id.clone(),
                    session_id: session_id.clone(),
                    message_id: String::new(),
                    status: "error".to_string(),
                    usage: None,
                    error: Some(err.to_string()),
                    steps: 0,
                })
                .await;
            mark_streaming_failed(svc, &session_id, &err).await;
            Err(err)
        }
    }
}

/// 把中断时仍处于 streaming 的消息标记为错误，避免前端一直转圈。
async fn mark_streaming_failed(svc: &AgentService, session_id: &str, err: &Error) {
    let Ok(messages) = svc.store.all_messages(session_id).await else {
        return;
    };
    for mut message in messages {
        if message.status != MessageStatus::Streaming {
            continue;
        }
        message.status = MessageStatus::Error;
        message.error = Some(err.to_string());
        message.token_estimate = message.estimate_tokens();
        let _ = svc.store.update_message(message).await;
    }
}

/// 事件发送器：把「前端断开」降级为取消，而不是错误。
struct Sink<'a> {
    tx: &'a mpsc::Sender<ChatEvent>,
    closed: bool,
}

impl<'a> Sink<'a> {
    fn new(tx: &'a mpsc::Sender<ChatEvent>) -> Self {
        Self { tx, closed: false }
    }

    async fn send(&mut self, event: ChatEvent) {
        if self.closed {
            return;
        }
        if self.tx.send(event).await.is_err() {
            self.closed = true;
            tracing::debug!("事件通道已关闭，按取消处理");
        }
    }

    fn is_closed(&self) -> bool {
        self.closed || self.tx.is_closed()
    }
}

/// 工具执行结果（含耗时，供 `ToolFinished` 使用）。
struct ToolExec {
    output: ToolOutput,
    duration_ms: u64,
}

/// 斜杠指令的短路执行（AstrBot「Star 注册命令」）。
///
/// 命中时按**和普通回合同一条事件序列**把工具输出当成助手消息下发：
/// `TurnStarted` → `MessageCreated`(用户) → `MessageCreated`(助手, streaming) →
/// `TextDelta` → `MessageUpdated` → `Usage` → `ContextUpdated`。
/// 与普通回合的差别只有：没有 provider 请求、没有工具调用事件、没有记忆抽取/自动折叠，
/// 以及 `Usage` 是一条 tokens 全 0 的账（`provider_id`/`model_id` 都是 `plugin-command`），
/// 让统计与轨迹不出现空窗。返回 `Ok(None)` 表示「不是已注册的指令」，调用方继续走模型。
///
/// 清单声明了参数模板而用户给少了时，走同一套事件序列，只是正文换成用法行
/// （`用法：/deploy <env> <replicas>`）、`status = error`、`meta.pluginCommand.usage = true`，
/// 并且**不执行工具**。
async fn run_plugin_command(
    svc: &AgentService,
    req: &TurnRequest,
    sink: &mut Sink<'_>,
    session: &Session,
    turn_id: &str,
    user_message: Message,
    system: &str,
) -> Result<Option<TurnOutcome>> {
    // 重新生成、带附件的消息都不走指令通道：那种输入本来就要进模型。
    if req.regenerate_message_id.is_some() || !req.parts.is_empty() {
        return Ok(None);
    }
    let Some((name, args)) = split_slash_command(&req.text) else {
        return Ok(None);
    };
    let Some(host) = lumen_plugins::current_host() else {
        return Ok(None);
    };
    // 没有注册这个指令 → None → 按普通消息继续走模型。
    let Some(outcome) = host.run_command(name, args).await else {
        return Ok(None);
    };

    let (text, status, usage_only) = match outcome {
        lumen_plugins::CommandOutcome::Usage(line) => (line, MessageStatus::Error, true),
        lumen_plugins::CommandOutcome::Done(Ok(output)) => {
            (output.content, MessageStatus::Complete, false)
        }
        lumen_plugins::CommandOutcome::Done(Err(err)) => (
            format!("插件指令 `/{name}` 执行失败：{err}"),
            MessageStatus::Error,
            false,
        ),
    };

    let session_id = session.id.clone();
    let mut user_message = user_message;
    user_message.seq = svc.store.next_message_seq(&session_id).await?;
    let user_message = svc.store.insert_message(user_message).await?;
    svc.store
        .touch_session(&session_id, &time::now_iso())
        .await?;

    let assistant_id = ids::new_id();
    sink.send(ChatEvent::TurnStarted {
        turn_id: turn_id.to_string(),
        trace_id: turn_id.to_string(),
        session_id: session_id.clone(),
        user_message: Some(user_message.clone()),
        assistant_message_id: assistant_id.clone(),
    })
    .await;
    sink.send(ChatEvent::MessageCreated {
        message: user_message.clone(),
    })
    .await;

    // 助手消息：先以 streaming 形态落库并下发，再补一个整段 delta，最后定稿——
    // 前端不需要为指令写第二套渲染。
    let seq = svc.store.next_message_seq(&session_id).await?;
    let mut assistant = Message::new(&session_id, seq, Role::Assistant);
    assistant.id = assistant_id;
    assistant.status = MessageStatus::Streaming;
    let mut command_meta = serde_json::json!({"name": name});
    if usage_only {
        command_meta["usage"] = serde_json::Value::Bool(true);
    }
    assistant.meta = serde_json::json!({"traceId": turn_id, "pluginCommand": command_meta});
    assistant.model = Some("plugin-command".to_string());
    assistant.parts.push(ContentPart::text(&text));
    assistant.token_estimate = assistant.estimate_tokens();
    let assistant = svc.store.insert_message(assistant).await?;
    sink.send(ChatEvent::MessageCreated {
        message: assistant.clone(),
    })
    .await;
    sink.send(ChatEvent::TextDelta {
        message_id: assistant.id.clone(),
        delta: text.clone(),
    })
    .await;

    let mut final_message = assistant;
    final_message.status = status;
    final_message.token_estimate = final_message.estimate_tokens();
    let final_message = svc.store.update_message(final_message).await?;
    sink.send(ChatEvent::MessageUpdated {
        message: final_message.clone(),
    })
    .await;

    // 零用量账：请求数 +1，prompt/completion/cost 全是 0——统计看得见「这一回合用了指令，不是模型」。
    let mut usage = Usage::default();
    usage.finalize();
    sink.send(ChatEvent::Usage {
        message_id: final_message.id.clone(),
        usage: usage.clone(),
    })
    .await;
    let event = svc
        .store
        .new_usage_event(
            &session_id,
            Some(final_message.id.clone()),
            "plugin-command",
            "plugin-command",
            &usage,
        )
        .await;
    if let Err(err) = svc.store.insert_usage_event(event).await {
        tracing::warn!(error = %err, "用量事件写入失败");
    }

    let manager = ContextManager::new(svc.store.clone(), svc.config.clone());
    let system_tokens = tokens::estimate_tokens(system);
    if let Ok(status) = manager
        .status_with_system(&session_id, Some(system_tokens))
        .await
    {
        sink.send(context_event(&status)).await;
    }

    Ok(Some(TurnOutcome {
        message_id: final_message.id,
        usage,
        steps: 0,
        canceled: false,
        created_blocks: Vec::new(),
    }))
}

/// 把 `/hello 世界 你好` 拆成 `("hello", "世界 你好")`。
///
/// 只认最简单的形状：`/` 打头、第一段非空；`/` 后面直接是空白不算命中。
fn split_slash_command(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let name = &rest[..end];
    if name.is_empty() {
        return None;
    }
    Some((name, rest[end..].trim_start()))
}

async fn drive(
    svc: &AgentService,
    req: &TurnRequest,
    tx: &mpsc::Sender<ChatEvent>,
    mut session: Session,
    trace: &mut TurnTraceHandle,
) -> Result<TurnOutcome> {
    let mut sink = Sink::new(tx);
    let turn_id = trace.id.clone();
    let session_id = session.id.clone();
    let settings = svc.store.app_settings().await?;
    let persona = resolve_persona(svc, req, &session, &settings).await?;
    let approval_mode = effective_approval_mode(req.approval_mode, &persona);

    // Validate the initial route over the history that will actually be sent.
    let regenerate_from = if let Some(message_id) = req.regenerate_message_id.as_deref() {
        let target = svc.store.get_message(message_id).await?;
        if target.session_id != session_id {
            return Err(Error::bad_request("要重新生成的消息不属于该会话"));
        }
        Some(target.seq)
    } else {
        None
    };
    let mut user_message = Message::new(&session_id, 0, Role::User);
    if !req.text.trim().is_empty() {
        user_message.parts.push(ContentPart::text(req.text.clone()));
    }
    for part in &req.parts {
        user_message.parts.push(part.clone());
    }
    if user_message.parts.is_empty() {
        return Err(Error::bad_request("消息内容为空"));
    }
    user_message.token_estimate = user_message.estimate_tokens();
    // ---- 4. 组装 system prompt ---------------------------------------
    let system = prompt::build_system_prompt(
        &svc.store,
        &svc.config,
        &session,
        &persona,
        &settings,
        &svc.registry,
    )
    .await?;
    // ---- 4.5 插件斜杠指令：命中即本地执行，一个 provider 请求都不发 ----
    //
    // 放在 system prompt 之后、`turn.before` 与路由规划之前：这里还没有任何模型请求，
    // 也不该为一句话的快捷指令去跑钩子和计费链路。没命中就原样往下走（`/foo 你好`
    // 只是普通文本），所以这里返回 `None` 不是错误。
    if let Some(outcome) = run_plugin_command(
        svc,
        req,
        &mut sink,
        &session,
        &turn_id,
        user_message.clone(),
        &system,
    )
    .await?
    {
        return Ok(outcome);
    }
    // 运行时状态不进 system：拼到本轮第一条用户消息最前面，保持 system 与历史前缀字节稳定。
    let mut turn_state =
        prompt::build_turn_state(&svc.store, &svc.config, &session, &settings).await;
    // `turn.before` 的 note 只追加在这份动态状态的末尾——走同一条 `<runtime_state>` 通道，
    // system 与历史消息一个字节都不动。每回合只收集一次，本回合多步复用同一份。
    let turn_notes = collect_turn_notes_for(&session_id, &req.text).await;
    prompt::append_plugin_notes(&mut turn_state, &turn_notes);
    let state_block = if turn_state.trim().is_empty() {
        String::new()
    } else {
        format!(
            "<runtime_state>\n{}\n</runtime_state>\n\n",
            turn_state.trim()
        )
    };
    let tool_specs = svc.registry.specs_for(&persona.allowed_tools);

    let max_steps = (settings.max_turn_steps as usize).clamp(1, MAX_STEPS_CAP);
    let mut initial_history = svc.store.visible_messages(&session_id).await?;
    initial_history.retain(|message| regenerate_from.is_none_or(|seq| message.seq < seq));
    initial_history.push(user_message.clone());
    let input0 = estimate_prompt(&system, &initial_history, &tool_specs);
    let plan = ChainPlan::resolve(&svc.store, &session, &persona, &settings, req, input0).await?;
    let governor = TurnGovernor::new(&svc.store, &session_id, &plan, &svc.governance_cooldowns);
    let initial_tools = !tool_specs.is_empty() && max_steps > 1;
    plan.validate_initial(initial_tools, input0, &initial_history, persona.max_tokens)?;
    let (initial_provider, initial_model) = plan.first(ChainPlan::phase(0, initial_tools))?;
    if let Some(seq) = regenerate_from {
        svc.store.delete_messages_from(&session_id, seq).await?;
    }
    user_message.seq = svc.store.next_message_seq(&session_id).await?;
    let user_message = svc.store.insert_message(user_message).await?;
    svc.store
        .touch_session(&session_id, &time::now_iso())
        .await?;

    let assistant_id = ids::new_id();
    sink.send(ChatEvent::TurnStarted {
        turn_id: turn_id.clone(),
        trace_id: turn_id.clone(),
        session_id: session_id.clone(),
        user_message: Some(user_message.clone()),
        assistant_message_id: assistant_id.clone(),
    })
    .await;
    sink.send(ChatEvent::MessageCreated {
        message: user_message.clone(),
    })
    .await;

    let mut usage = Usage::default();
    let mut steps = 0usize;
    let mut canceled = false;
    let mut created_blocks: Vec<String> = Vec::new();
    let mut last_assistant: Option<Message> = None;

    let mut force_final = false;
    let mut last_target = (initial_provider.clone(), initial_model.clone());
    let cancel = || req.is_canceled();
    for step in 0..max_steps {
        if sink.is_closed() || req.is_canceled() {
            canceled = true;
            break;
        }

        // 每步重新读取可见历史：上一轮的工具结果已经落库。
        let history = svc.store.visible_messages(&session_id).await?;
        let tools_available = !force_final && !tool_specs.is_empty() && step + 1 < max_steps;
        let (_, model) = plan.first(ChainPlan::phase(step, tools_available))?;
        let used_provider_id = last_target.0.id.clone();
        let used_model_id = model.id.clone();
        let mut outbound = history;
        if step == 0 && !state_block.is_empty() {
            if let Some(last) = outbound.last_mut() {
                last.parts.insert(0, ContentPart::text(state_block.clone()));
                last.token_estimate = last.estimate_tokens();
            }
        }
        let request = ChatRequest {
            provider: last_target.0.clone(),
            model: model.clone(),
            system: system.clone(),
            messages: outbound,
            tools: if tools_available {
                tool_specs.clone()
            } else {
                Vec::new()
            },
            temperature: persona.temperature,
            top_p: persona.top_p,
            max_tokens: persona.max_tokens,
            enable_cache: true,
        };

        // assistant 占位消息
        let seq = svc.store.next_message_seq(&session_id).await?;
        let mut assistant = Message::new(&session_id, seq, Role::Assistant);
        if step == 0 {
            assistant.id = assistant_id.clone();
        }
        assistant.status = MessageStatus::Streaming;
        assistant.meta = serde_json::json!({"traceId":turn_id});
        assistant.model = Some(model.id.clone());
        let mut assistant = svc.store.insert_message(assistant).await?;
        sink.send(ChatEvent::MessageCreated {
            message: assistant.clone(),
        })
        .await;

        // 消费流
        let mut text = String::new();
        let mut reasoning = String::new();
        let mut calls: Vec<ToolCall> = Vec::new();
        let mut last_flush = Instant::now();
        let mut pending_chars = 0usize;
        let (mut stream, stats) = governor
            .step_stream(step, request, tools_available, trace, tx, &cancel)
            .await?;
        let mut stream_error = None;
        while let Some(item) = stream.next().await {
            match item {
                Ok(StreamEvent::Text(delta)) => {
                    pending_chars += delta.chars().count();
                    text.push_str(&delta);
                    sink.send(ChatEvent::TextDelta {
                        message_id: assistant.id.clone(),
                        delta,
                    })
                    .await;
                }
                Ok(StreamEvent::Reasoning(delta)) => {
                    reasoning.push_str(&delta);
                    sink.send(ChatEvent::ReasoningDelta {
                        message_id: assistant.id.clone(),
                        delta,
                    })
                    .await;
                }
                Ok(StreamEvent::ToolCallStart {
                    index,
                    id: call_id,
                    name,
                }) => {
                    ensure_calls(&mut calls, index);
                    if let Some(slot) = calls.get_mut(index) {
                        slot.id = call_id.clone();
                        slot.name = name.clone();
                    }
                    sink.send(ChatEvent::ToolCallDelta {
                        message_id: assistant.id.clone(),
                        index,
                        id: call_id,
                        name,
                        arguments_delta: String::new(),
                    })
                    .await;
                }
                Ok(StreamEvent::ToolCallArgs { index, delta }) => {
                    ensure_calls(&mut calls, index);
                    if let Some(slot) = calls.get_mut(index) {
                        slot.arguments.push_str(&delta);
                    }
                    let (call_id, name) = calls
                        .get(index)
                        .map(|call| (call.id.clone(), call.name.clone()))
                        .unwrap_or_default();
                    sink.send(ChatEvent::ToolCallDelta {
                        message_id: assistant.id.clone(),
                        index,
                        id: call_id,
                        name,
                        arguments_delta: delta,
                    })
                    .await;
                }
                Ok(StreamEvent::UsageSnapshot(_) | StreamEvent::Usage(_)) => {}
                Ok(StreamEvent::Finish { reason }) => {
                    tracing::debug!(reason = %reason, step, "模型流结束");
                    break;
                }
                Err(err) => {
                    stream_error = Some(err);
                    break;
                }
            }

            // 节流落库，前端能看到进度又不会写爆库。
            if pending_chars >= FLUSH_CHARS || last_flush.elapsed() >= FLUSH_INTERVAL {
                if let Err(err) = flush_message(svc, &mut assistant, &reasoning, &text, &[]).await {
                    stream_error = Some(err);
                    // Drain so the in-flight attempt always gets settled.
                    while stream.next().await.is_some() {}
                    break;
                }
                sink.send(ChatEvent::MessageUpdated {
                    message: assistant.clone(),
                })
                .await;
                pending_chars = 0;
                last_flush = Instant::now();
            }
        }

        drop(stream);
        steps = step + 1;
        let (step_usage, attempt_usage, governed, last_model, step_canceled) = {
            let stats = stats.lock();
            (
                stats.usage.clone(),
                stats.total_usage.clone(),
                stats.result.clone(),
                stats.last_model.clone(),
                stats.canceled,
            )
        };
        canceled |= step_canceled || sink.is_closed() || req.is_canceled();
        if let Some(model) = last_model {
            assistant.model = Some(model.id);
        }
        if let Some(governed) = governed {
            last_target = (governed.provider, governed.model);
        }
        if !tools_available || canceled || stream_error.is_some() {
            calls.clear();
        }
        if let Some(err) = stream_error {
            assistant.parts = parts_from(&reasoning, &text);
            assistant.tool_calls.clear();
            assistant.usage = Some(step_usage);
            assistant.status = MessageStatus::Error;
            assistant.error = Some(err.to_string());
            assistant.token_estimate = assistant.estimate_tokens();
            let saved = svc.store.update_message(assistant).await?;
            sink.send(ChatEvent::MessageUpdated { message: saved })
                .await;
            return Err(err);
        }
        accumulate_usage(&mut usage, &attempt_usage);
        if plan.phased() && tools_available && calls.is_empty() && !canceled {
            force_final = true;
            assistant.status = MessageStatus::Complete;
            assistant.usage = Some(step_usage);
            let saved = svc.store.update_message(assistant).await?;
            sink.send(ChatEvent::MessageUpdated { message: saved })
                .await;
            continue;
        }

        // 收尾本步：落库 + 发事件
        assistant.parts = parts_from(&reasoning, &text);
        assistant.tool_calls = calls.clone();
        assistant.token_estimate = assistant.estimate_tokens();
        assistant.usage = Some(step_usage.clone());
        if canceled {
            assistant.status = MessageStatus::Cancelled;
            let saved = svc.store.update_message(assistant.clone()).await?;
            sink.send(ChatEvent::MessageUpdated {
                message: saved.clone(),
            })
            .await;
            last_assistant = Some(saved);
            break;
        }
        assistant.status = MessageStatus::Complete;
        let saved = svc.store.update_message(assistant.clone()).await?;
        assistant = saved;
        sink.send(ChatEvent::MessageUpdated {
            message: assistant.clone(),
        })
        .await;
        sink.send(ChatEvent::Usage {
            message_id: assistant.id.clone(),
            usage: step_usage.clone(),
        })
        .await;
        // 统计口径：每个远程步都记一条，供 /api/stats 与预算复盘使用。
        let event = svc
            .store
            .new_usage_event(
                &session_id,
                Some(assistant.id.clone()),
                &used_provider_id,
                &used_model_id,
                &step_usage,
            )
            .await;
        if let Err(err) = svc.store.insert_usage_event(event).await {
            tracing::warn!(error = %err, "用量事件写入失败");
        }
        last_assistant = Some(assistant.clone());

        if calls.is_empty() {
            break;
        }

        // ---- 执行工具 ----
        for call in calls.iter().filter(|call| !call.name.trim().is_empty()) {
            if sink.is_closed() || req.is_canceled() {
                canceled = true;
                break;
            }
            let tool_started = tokio::time::Instant::now();
            let exec = execute_tool(
                svc,
                &session,
                &persona,
                approval_mode,
                &mut sink,
                &assistant.id,
                call,
            )
            .await;
            let tool_status = if exec.as_ref().is_ok_and(|exec| !exec.output.is_error) {
                "ok"
            } else {
                "error"
            };
            trace.span(
                "tool",
                tool_started,
                tool_status,
                serde_json::json!({"step":step,"tool":if svc.registry.get(&call.name).is_some() {
                    call.name.as_str()
                } else {
                    "unknown"
                }}),
            );
            let exec = exec?;

            let tool_seq = svc.store.next_message_seq(&session_id).await?;
            let mut tool_message = Message::new(&session_id, tool_seq, Role::Tool);
            tool_message.tool_call_id = Some(call.id.clone());
            tool_message.name = Some(call.name.clone());
            let content = if exec.output.content.trim().is_empty() {
                "（无输出）".to_string()
            } else {
                exec.output.content.clone()
            };
            tool_message.parts.push(ContentPart::text(format!(
                "[{} 结果]\n{}",
                call.name, content
            )));
            tool_message.token_estimate = tool_message.estimate_tokens();
            tool_message.status = MessageStatus::Complete;
            let tool_message = svc.store.insert_message(tool_message).await?;
            sink.send(ChatEvent::MessageCreated {
                message: tool_message,
            })
            .await;
            sink.send(ChatEvent::ToolFinished {
                call_id: call.id.clone(),
                name: call.name.clone(),
                content,
                is_error: exec.output.is_error,
                duration_ms: exec.duration_ms,
                truncated: false,
                display: exec.output.display.clone(),
            })
            .await;
        }
        if canceled {
            break;
        }
    }

    // ---- 6. 定稿 ------------------------------------------------------
    // 极端情况（一开始就被取消 / 断开）下仍然补一条助手消息，保证前端有落点。
    if last_assistant.is_none() {
        let seq = svc.store.next_message_seq(&session_id).await?;
        let mut placeholder = Message::new(&session_id, seq, Role::Assistant);
        placeholder.status = if canceled {
            MessageStatus::Cancelled
        } else {
            MessageStatus::Complete
        };
        placeholder.model = Some(last_target.1.id.clone());
        placeholder.meta = serde_json::json!({"traceId":turn_id});
        last_assistant = Some(svc.store.insert_message(placeholder).await?);
    }
    let mut final_message = last_assistant
        .clone()
        .ok_or_else(|| Error::internal("回合没有产生任何助手消息"))?;

    usage.finalize();
    if usage.total_tokens == 0 {
        usage.total_tokens = usage.prompt_tokens.saturating_add(usage.completion_tokens);
    }
    final_message.token_estimate = final_message.estimate_tokens();
    if canceled {
        final_message.status = MessageStatus::Cancelled;
    } else if final_message.status != MessageStatus::Error {
        final_message.status = MessageStatus::Complete;
    }
    let final_message = svc.store.update_message(final_message.clone()).await?;
    sink.send(ChatEvent::MessageUpdated {
        message: final_message.clone(),
    })
    .await;
    sink.send(ChatEvent::Usage {
        message_id: final_message.id.clone(),
        usage: usage.clone(),
    })
    .await;

    // ---- 7. 上下文状态 -------------------------------------------------
    let manager = ContextManager::new(svc.store.clone(), svc.config.clone());
    let system_tokens = tokens::estimate_tokens(&system);
    if let Ok(status) = manager
        .status_with_system(&session_id, Some(system_tokens))
        .await
    {
        sink.send(context_event(&status)).await;
    }

    // ---- 8. 自动折叠 ---------------------------------------------------
    let (provider, model) = last_target;
    let auto_block = if !canceled && persona.auto_compact {
        let started = tokio::time::Instant::now();
        let result = manager
            .auto_compact_if_needed(&session_id, &model, &persona, &settings)
            .await;
        trace.span(
            "compact",
            started,
            if result.is_ok() { "ok" } else { "error" },
            serde_json::json!({}),
        );
        result.unwrap_or_else(|err| {
            tracing::warn!(error = %err, "自动折叠失败");
            None
        })
    } else {
        None
    };
    if let Some(block) = auto_block {
        created_blocks.push(block.id.clone());
        sink.send(ChatEvent::BlockCreated {
            block: block.clone(),
        })
        .await;
        if let Ok(status) = manager
            .status_with_system(&session_id, Some(system_tokens))
            .await
        {
            sink.send(context_event(&status)).await;
        }
    }

    // ---- 9. 记忆提取（降频：累计 N 轮 / 空闲 5 分钟 / 刚折叠过）---------
    if !canceled && settings.memory_auto_extract && provider.kind != ProviderKind::Mock {
        let memory_seq = session
            .meta
            .get("memorySeq")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let idle_secs = session
            .last_message_at
            .as_deref()
            .and_then(time::parse_iso)
            .map(|at| (chrono::Utc::now() - at).num_seconds().max(0))
            .unwrap_or(0);

        let backlog: Vec<lumen_core::models::Message> = svc
            .store
            .visible_messages(&session_id)
            .await?
            .into_iter()
            .filter(|message| message.seq > memory_seq)
            .collect();
        let user_turns = backlog
            .iter()
            .filter(|message| message.role == lumen_core::models::Role::User)
            .count() as i64;

        let folded = !created_blocks.is_empty();
        let due = memory_due(user_turns, idle_secs, folded, settings.memory_extract_every);
        if due {
            let mut transcript = String::new();
            for message in &backlog {
                let text = message.text();
                if text.trim().is_empty() {
                    continue;
                }
                let speaker = match message.role {
                    lumen_core::models::Role::User => "用户",
                    lumen_core::models::Role::Assistant => "助手",
                    lumen_core::models::Role::System => "系统",
                    lumen_core::models::Role::Tool => "工具",
                };
                transcript.push_str(&format!("【{speaker}】{text}\n"));
                if transcript.chars().count() > 4000 {
                    break;
                }
            }

            let started = tokio::time::Instant::now();
            let result = crate::memory::extract_transcript(
                &svc.store,
                &provider,
                &model,
                &session_id,
                &transcript,
                settings.memory_min_importance,
            )
            .await;
            trace.span(
                "memory",
                started,
                if result.is_ok() { "ok" } else { "error" },
                serde_json::json!({ "turns": user_turns, "idleSecs": idle_secs, "folded": folded }),
            );
            match result {
                Ok(count) => {
                    if let Some(last_user) = backlog
                        .iter()
                        .rev()
                        .find(|message| message.role == lumen_core::models::Role::User)
                    {
                        let mut updated_session = session.clone();
                        updated_session.meta["memorySeq"] = Value::from(last_user.seq);
                        updated_session.meta["memoryAt"] = Value::from(time::now_iso());
                        if let Ok(updated) = svc.store.update_session(updated_session).await {
                            sink.send(ChatEvent::SessionUpdated { session: updated })
                                .await;
                        }
                    }
                    if count > 0 {
                        if let Ok(status) = manager
                            .status_with_system(&session_id, Some(system_tokens))
                            .await
                        {
                            sink.send(context_event(&status)).await;
                        }
                    }
                }
                Err(err) => tracing::warn!(error = %err, "记忆提取失败"),
            }
        }
    }

    // ---- 10. 自动标题 --------------------------------------------------
    if DEFAULT_TITLES.contains(&session.title.as_str()) || session.title.trim().is_empty() {
        let first_text = {
            let text = user_message.text();
            if text.trim().is_empty() {
                req.text.clone()
            } else {
                text
            }
        };
        let title = lumen_store::auto_title(&first_text);
        if !title.trim().is_empty() && title != session.title {
            if let Err(err) = svc.store.rename_session(&session_id, &title).await {
                tracing::warn!(error = %err, "自动标题失败");
            } else if let Ok(updated) = svc.store.get_session(&session_id).await {
                session = updated;
                sink.send(ChatEvent::SessionUpdated {
                    session: session.clone(),
                })
                .await;
            }
        }
    }

    // ---- 10.5 知识库记忆关联（可选，后台执行，不阻塞 SSE 结束）--------
    if !canceled {
        if let Some(knowledge) = svc.knowledge.get() {
            let knowledge = Arc::clone(knowledge);
            let sid = session_id.clone();
            let user_text = user_message.text();
            let assistant_text = final_message.text();
            tokio::spawn(async move {
                if let Err(err) = knowledge
                    .after_turn(&sid, &user_text, &assistant_text)
                    .await
                {
                    tracing::warn!(error = %err, "知识库记忆关联失败");
                }
            });
        }
    }

    Ok(TurnOutcome {
        message_id: final_message.id,
        usage,
        steps,
        canceled,
        created_blocks,
    })
}

// ----------------------------------------------------------------------
// 工具执行
// ----------------------------------------------------------------------

async fn execute_tool(
    svc: &AgentService,
    session: &Session,
    persona: &Persona,
    approval_mode: ApprovalMode,
    sink: &mut Sink<'_>,
    message_id: &str,
    call: &ToolCall,
) -> Result<ToolExec> {
    let name = call.name.trim().to_string();
    let args = call.args();

    let Some(spec) = svc
        .registry
        .specs()
        .into_iter()
        .find(|spec| spec.name == name)
    else {
        return Ok(ToolExec {
            output: ToolOutput::err(format!("未知工具：{name}，请改用可用工具列表中的工具")),
            duration_ms: 0,
        });
    };

    // 人设白名单
    if !persona.allowed_tools.is_empty()
        && !persona.allowed_tools.iter().any(|allowed| allowed == &name)
    {
        return Ok(ToolExec {
            output: ToolOutput::err(format!("工具 {name} 不在当前人设的允许列表中，已跳过")),
            duration_ms: 0,
        });
    }

    // 只读模式：写文件类工具直接拒绝，连暂存都不做
    if approval_mode == ApprovalMode::ReadOnly && !spec.read_only {
        return Ok(ToolExec {
            output: ToolOutput::err(format!("当前为只读模式，已拒绝执行写入类工具 {name}")),
            duration_ms: 0,
        });
    }

    // 写文件类工具一律先暂存：审批弹窗要先看到 diff 才能决策，
    // 自动模式下也顺带留下变更记录（提交后 stage 会被删除）。
    let write_tool = lumen_tools::staging::is_write_tool(&name);
    let mut args = args;
    if write_tool {
        if let Some(object) = args.as_object_mut() {
            object.insert("staged".to_string(), Value::Bool(true));
        }
    }

    let mut started_sent = false;

    let log_id = svc
        .store
        .log_tool_start(&session.id, Some(message_id), &call.id, &name, &call.args())
        .await
        .ok();

    let started = Instant::now();
    let mut ctx = ToolContext::new(svc.store.clone(), svc.config.clone(), session.id.clone());
    ctx.message_id = Some(message_id.to_string());
    ctx.workspace = prompt::workspace_for(&svc.config, session);
    ctx.context_ops = Some(Arc::new(AgentContextOps::new(
        svc.clone(),
        session.id.clone(),
    )));

    // 暂存写入必须在审批前执行：审批弹窗要展示 diff。
    // 其它工具先等审批，再 emit ToolStarted，避免 UI 显示"正在执行"却卡在审批上。
    let staged_run = if write_tool {
        emit_tool_started(sink, call, &name, &mut started_sent).await;
        Some(match svc.registry.call(&ctx, &name, args.clone()).await {
            Ok(output) => output,
            Err(err) => ToolOutput::err(format!("工具执行失败：{err}")),
        })
    } else {
        None
    };

    let first = match staged_run {
        Some(output) => output,
        None => {
            // 审批前的占位，稍后真正执行时覆盖
            ToolOutput::ok(String::new())
        }
    };
    let staged_id = if write_tool {
        lumen_tools::staging::stage_id_of(&first)
    } else {
        None
    };
    let mut output = first.clone();

    // 动态工具（MCP 等）可以在服务器配置里指定更严格的审批强度；
    // 会话模式与服务器配置取"更严"的那个，任何一方要求只读/询问都不会被放宽。
    let approval_mode = match svc.registry.required_approval(&name) {
        Some(required) => strictest(approval_mode, required),
        None => approval_mode,
    };
    if approval_mode == ApprovalMode::ReadOnly && !spec.read_only {
        if let Some(stage_id) = lumen_tools::staging::stage_id_of(&first) {
            let _ = lumen_tools::staging::discard(&ctx, &stage_id);
        }
        let duration_ms = started.elapsed().as_millis() as u64;
        if let Some(log_id) = log_id.as_deref() {
            let _ = svc
                .store
                .log_tool_finish(log_id, "该工具要求只读审批，已拒绝", true, duration_ms)
                .await;
        }
        return Ok(ToolExec {
            output: ToolOutput::err(format!("工具 {name} 的服务器配置要求只读审批，已拒绝执行")),
            duration_ms,
        });
    }

    let needs_approval = approval_mode == ApprovalMode::Ask
        && spec.dangerous
        && !svc.approvals.is_always_allowed(&session.id, &name);

    if needs_approval {
        let preview = first.display.as_ref().and_then(|value| {
            serde_json::from_value::<lumen_core::models::FileDiff>(value.clone()).ok()
        });
        let request = ApprovalRequest {
            id: ids::new_id(),
            session_id: session.id.clone(),
            call_id: call.id.clone(),
            tool: name.clone(),
            arguments: call.args(),
            reason: Some(truncate_reason(&spec.description)),
            preview,
            created_at: time::now_iso(),
        };
        let rx = svc.approvals.register(request.clone());
        sink.send(ChatEvent::ApprovalRequired {
            request: request.clone(),
        })
        .await;
        let decision = ApprovalHub::wait(rx, APPROVAL_TIMEOUT).await;
        sink.send(ChatEvent::ApprovalResolved {
            approval_id: request.id.clone(),
            decision,
        })
        .await;
        // 审批决定要能事后查：写一条 `kind=tool` 的审计事件。
        // 这里是回合主链路，写库用 `.await`（不 fire-and-forget），但失败只告警——
        // 账本坏了不该让用户正在等的这次工具调用跟着失败。
        record_tool_approval(svc, &session.id, &name, call, &request.id, decision).await;
        if matches!(decision, ApprovalDecision::Deny) {
            if let Some(stage_id) = staged_id.as_deref() {
                let _ = lumen_tools::staging::discard(&ctx, stage_id);
            }
            let rejected = ToolOutput::err(format!(
                "用户拒绝执行工具 {name}，请说明原因或换一种不需要该工具的做法"
            ));
            let duration_ms = started.elapsed().as_millis() as u64;
            if let Some(log_id) = log_id.as_deref() {
                let _ = svc
                    .store
                    .log_tool_finish(log_id, &rejected.content, true, duration_ms)
                    .await;
            }
            return Ok(ToolExec {
                output: rejected,
                duration_ms,
            });
        }
    }

    // 插件钩子 `tool.before`：审批判定之后、真正调用之前问一遍订阅者。
    // 任何一方 deny 就整次失败——走和工具失败同一条路径（进消息历史、模型能看到），
    // 真实调用与暂存提交都不发生（写工具已经暂存过，这里顺手丢掉，不留副作用）。
    let hook_arguments = call.args();
    let hook_outcome = tool_before_hook(&name, &hook_arguments, &session.id).await;
    if let Some(outcome) = hook_outcome.filter(|outcome| !outcome.allowed) {
        if let Some(stage_id) = staged_id.as_deref() {
            let _ = lumen_tools::staging::discard(&ctx, stage_id);
        }
        let rejected = ToolOutput::err(outcome.message());
        let duration_ms = started.elapsed().as_millis() as u64;
        if let Some(log_id) = log_id.as_deref() {
            let _ = svc
                .store
                .log_tool_finish(log_id, &rejected.content, true, duration_ms)
                .await;
        }
        return Ok(ToolExec {
            output: rejected,
            duration_ms,
        });
    }

    if !write_tool {
        emit_tool_started(sink, call, &name, &mut started_sent).await;
        output = match svc.registry.call(&ctx, &name, args).await {
            Ok(result) => result,
            Err(err) => ToolOutput::err(format!("工具执行失败：{err}")),
        };
    }

    if let Some(stage_id) = staged_id.as_deref() {
        let commit_args = serde_json::json!({ "stage_id": stage_id });
        match svc
            .registry
            .call(&ctx, "fs_commit_stage", commit_args)
            .await
        {
            Ok(committed) => {
                output = ToolOutput::ok(format!("{}\n\n{}", first.content, committed.content))
                    .with_display(merge_stage_display(&first, &committed));
            }
            Err(err) => {
                output = ToolOutput::err(format!("提交暂存失败：{err}"));
            }
        }
    }

    let duration_ms = started.elapsed().as_millis() as u64;
    if let Some(log_id) = log_id.as_deref() {
        let _ = svc
            .store
            .log_tool_finish(log_id, &output.content, output.is_error, duration_ms)
            .await;
    }
    // 钩子 `tool.after`：无论成败都通知订阅者，返回值忽略、fire-and-forget，
    // 钩子慢或挂掉都不该拖住回合。
    spawn_tool_after_hook(&name, &call.args(), &session.id, &output);
    Ok(ToolExec {
        output,
        duration_ms,
    })
}

/// 把一次工具审批决定写进统一审计账本（`approval_events`，`kind='tool'`）。
///
/// 三种决定都记：允许一次 → `allow`，总是允许 → `always`，拒绝 → `deny`。
/// 超时与「停止回合」在 `ApprovalHub::wait` 里同样落成 `Deny`，这里如实记为拒绝，
/// 备注里点明可能是超时或主动停止，避免误读成用户明确点了拒绝。
async fn record_tool_approval(
    svc: &AgentService,
    session_id: &str,
    tool: &str,
    call: &ToolCall,
    approval_id: &str,
    decision: ApprovalDecision,
) {
    let (action, note) = match decision {
        ApprovalDecision::Approve => ("allow", "允许一次"),
        ApprovalDecision::AlwaysAllow => ("always", "总是允许（本会话后续不再询问）"),
        ApprovalDecision::Deny => ("deny", "拒绝（含审批超时或主动停止）"),
    };
    // 参数也记一份：`plugin hooks try --from-audit` 靠它把审批还原成一次调用。
    // 太大就只记字节数 + 截断标记，取样时明确拒绝（半份参数重放只会骗自己）。
    let (arguments, arguments_bytes, arguments_truncated) =
        crate::hooks::audit_arguments(&call.args());
    let mut meta = serde_json::Map::new();
    meta.insert("tool".to_string(), serde_json::json!(tool));
    meta.insert("callId".to_string(), serde_json::json!(call.id));
    meta.insert("approvalId".to_string(), serde_json::json!(approval_id));
    meta.insert("mode".to_string(), serde_json::json!("ask"));
    meta.insert(
        "argumentsBytes".to_string(),
        serde_json::json!(arguments_bytes),
    );
    meta.insert(
        "argumentsTruncated".to_string(),
        serde_json::json!(arguments_truncated),
    );
    if let Some(arguments) = arguments {
        meta.insert("arguments".to_string(), arguments);
    }
    let meta = serde_json::Value::Object(meta).to_string();
    let event = NewAuditEvent::new("tool", tool, action)
        .session(session_id)
        .note(note)
        .meta(meta);
    if let Err(err) = svc.store.record_audit(event).await {
        tracing::warn!(%err, tool, "写审批审计事件失败（回合继续）");
    }
}

/// 问一遍 `tool.before` 订阅者。
///
/// 没有插件宿主（没装插件、单测没构造宿主）时返回 `None`，钩子层完全不介入；
/// 钩子自己出错（非法 JSON / 超时 / 插件报错）在 [`lumen_plugins::run_tool_before`]
/// 内部已经按「放行」处理，这里只关心真拒绝。
async fn tool_before_hook(
    tool: &str,
    arguments: &Value,
    session_id: &str,
) -> Option<lumen_plugins::HookOutcome> {
    let host = lumen_plugins::current_host()?;
    Some(lumen_plugins::run_tool_before(&host, tool, arguments, session_id).await)
}

/// 通知 `tool.after` 订阅者：丢进后台任务，回合不等它。
fn spawn_tool_after_hook(tool: &str, arguments: &Value, session_id: &str, output: &ToolOutput) {
    let Some(host) = lumen_plugins::current_host() else {
        return;
    };
    let tool = tool.to_string();
    let arguments = arguments.clone();
    let session_id = session_id.to_string();
    let is_error = output.is_error;
    // 预览按字符截断在 `run_tool_after` 里做，这里只负责把结果搬进 'static 任务。
    let content = output.content.clone();
    tokio::spawn(async move {
        lumen_plugins::run_tool_after(&host, &tool, &arguments, &session_id, is_error, &content)
            .await;
    });
}

/// 问一遍 `turn.before` 订阅者，收集本回合要注入动态段的插件提示。
///
/// 没有插件宿主时直接返回空；单个插件的非法返回 / 超时 / trap 在
/// [`lumen_plugins::collect_turn_notes`] 内部按「没有 note」处理，绝不挡住回合。
async fn collect_turn_notes_for(session_id: &str, user_text: &str) -> Vec<(String, String)> {
    let Some(host) = lumen_plugins::current_host() else {
        return Vec::new();
    };
    lumen_plugins::collect_turn_notes(&host, session_id, user_text).await
}

/// 通知 `turn.after` 订阅者：成功或失败都发，丢进后台任务，回合不等它。
fn spawn_turn_after_hook(svc: &AgentService, session_id: &str, message_id: Option<&str>) {
    let Some(host) = lumen_plugins::current_host() else {
        return;
    };
    let store = svc.store.clone();
    let session_id = session_id.to_string();
    let message_id = message_id.map(str::to_string);
    tokio::spawn(async move {
        // 预览取本轮助手消息的正文；回合失败时没有消息，给空串（插件仍能知道这轮结束了）。
        // 截断（200 字符）在 `run_turn_after` 里做。
        let preview = match message_id {
            Some(id) => store
                .get_message(&id)
                .await
                .map(|message| message.text())
                .unwrap_or_default(),
            None => String::new(),
        };
        lumen_plugins::run_turn_after(&host, &session_id, &preview).await;
    });
}

/// 审批强度排序：只读 > 询问 > 自动。取两者中更严的一个。
fn strictest(a: ApprovalMode, b: ApprovalMode) -> ApprovalMode {
    fn rank(mode: ApprovalMode) -> u8 {
        match mode {
            ApprovalMode::Auto => 1,
            ApprovalMode::Ask => 2,
            ApprovalMode::ReadOnly => 3,
        }
    }
    if rank(a) >= rank(b) {
        a
    } else {
        b
    }
}

/// 只发一次 `ToolStarted`：暂存写入在审批前发，其它工具在审批通过后发。
async fn emit_tool_started(sink: &mut Sink<'_>, call: &ToolCall, name: &str, sent: &mut bool) {
    if *sent {
        return;
    }
    *sent = true;
    sink.send(ChatEvent::ToolStarted {
        call_id: call.id.clone(),
        name: name.to_string(),
        arguments: call.args(),
    })
    .await;
}

/// 把"暂存时的 diff"和"提交后的结果"合成一张卡片，前端只渲染这一个 display。
fn merge_stage_display(staged: &ToolOutput, committed: &ToolOutput) -> Value {
    let mut merged = committed
        .display
        .clone()
        .unwrap_or_else(|| serde_json::json!({}));
    if let (Some(target), Some(source)) = (merged.as_object_mut(), staged.display.as_ref()) {
        for key in ["diff", "added", "removed", "baseHash", "path"] {
            let Some(value) = source.get(key) else {
                continue;
            };
            let skip = value.is_null() || (key == "diff" && value.as_str() == Some(""));
            if !skip {
                target.insert(key.to_string(), value.clone());
            }
        }
    }
    merged
}

// ----------------------------------------------------------------------
// 辅助
// ----------------------------------------------------------------------

async fn resolve_persona(
    svc: &AgentService,
    req: &TurnRequest,
    session: &Session,
    settings: &AppSettings,
) -> Result<Persona> {
    let candidate = req
        .persona_id
        .clone()
        .or_else(|| session.persona_id.clone())
        .or_else(|| settings.default_persona_id.clone());
    if let Some(id) = candidate {
        if let Ok(persona) = svc.store.get_persona(&id).await {
            return Ok(persona);
        }
        tracing::warn!(persona = %id, "会话人设不存在，回退默认人设");
    }
    Ok(svc
        .store
        .default_persona()
        .await
        .unwrap_or_else(|_| Persona::builtin_default()))
}

/// 生效的审批模式：请求未显式指定（Auto）时沿用会话人设的配置。
fn effective_approval_mode(requested: ApprovalMode, persona: &Persona) -> ApprovalMode {
    match requested {
        ApprovalMode::Auto => persona.approval,
        other => other,
    }
}

fn ensure_calls(calls: &mut Vec<ToolCall>, index: usize) {
    while calls.len() <= index {
        calls.push(ToolCall {
            id: String::new(),
            name: String::new(),
            arguments: String::new(),
        });
    }
}

fn parts_from(reasoning: &str, text: &str) -> Vec<ContentPart> {
    let mut parts = Vec::new();
    if !reasoning.trim().is_empty() {
        parts.push(ContentPart::reasoning(reasoning.to_string()));
    }
    if !text.is_empty() {
        parts.push(ContentPart::text(text.to_string()));
    }
    parts
}

async fn flush_message(
    svc: &AgentService,
    message: &mut Message,
    reasoning: &str,
    text: &str,
    calls: &[ToolCall],
) -> Result<()> {
    message.parts = parts_from(reasoning, text);
    if !calls.is_empty() {
        message.tool_calls = calls.to_vec();
    }
    message.token_estimate = message.estimate_tokens();
    let saved = svc.store.update_message(message.clone()).await?;
    *message = saved;
    Ok(())
}

pub(crate) fn accumulate_usage(total: &mut Usage, step: &Usage) {
    total.prompt_tokens = total.prompt_tokens.saturating_add(step.prompt_tokens);
    total.completion_tokens = total
        .completion_tokens
        .saturating_add(step.completion_tokens);
    total.cached_tokens = total.cached_tokens.saturating_add(step.cached_tokens);
    total.cache_write_tokens = total
        .cache_write_tokens
        .saturating_add(step.cache_write_tokens);
    total.reasoning_tokens = total.reasoning_tokens.saturating_add(step.reasoning_tokens);
    total.total_tokens = total.total_tokens.saturating_add(step.total_tokens);
    total.cost_usd += step.cost_usd;
    if let Some(ttft) = step.ttft_ms {
        total.ttft_ms = Some(total.ttft_ms.unwrap_or(0) + ttft);
    }
    if let Some(duration) = step.duration_ms {
        total.duration_ms = Some(total.duration_ms.unwrap_or(0) + duration);
    }
}

fn context_event(status: &Value) -> ChatEvent {
    ChatEvent::ContextUpdated {
        used_tokens: status["tokens"]["total"].as_u64().unwrap_or(0),
        context_window: status["contextWindow"].as_u64().unwrap_or(0) as u32,
        blocks: status["blocks"]
            .as_array()
            .map(|blocks| blocks.len())
            .unwrap_or(0),
    }
}

fn truncate_reason(description: &str) -> String {
    let text = description.trim();
    if text.chars().count() <= 200 {
        return text.to_string();
    }
    let clipped: String = text.chars().take(199).collect();
    format!("{clipped}…")
}

/// 取消标志的原子读取（供外部取消入口使用）。
pub fn is_cancel_requested(cancel: &Option<Arc<std::sync::atomic::AtomicBool>>) -> bool {
    cancel
        .as_ref()
        .map(|flag| flag.load(Ordering::Relaxed))
        .unwrap_or(false)
}

/// 估算一轮对话的历史 token（供 API 层探测，不落库）。
pub async fn estimate_history_tokens(store: &Store, session_id: &str) -> Result<u64> {
    store.visible_token_total(session_id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_core::config::AppConfig;
    use lumen_tools::ToolRegistry;

    #[test]
    fn ensure_calls_pads_missing_indices() {
        let mut calls = Vec::new();
        ensure_calls(&mut calls, 2);
        assert_eq!(calls.len(), 3);
        assert!(calls[0].name.is_empty());
        calls[1].name = "fs_read".into();
        assert_eq!(calls[1].name, "fs_read");
    }

    #[test]
    fn parts_from_keeps_reasoning_first() {
        let parts = parts_from("思考", "答案");
        assert_eq!(parts.len(), 2);
        assert!(matches!(parts[0], ContentPart::Reasoning { .. }));
        assert!(matches!(parts[1], ContentPart::Text { .. }));
        assert!(parts_from("  ", "").is_empty());
    }

    #[test]
    fn accumulate_sums_steps_and_finalize_fills_total() {
        let mut total = Usage::default();
        let step = Usage {
            prompt_tokens: 100,
            completion_tokens: 20,
            cached_tokens: 40,
            total_tokens: 120,
            cost_usd: 0.001,
            ..Default::default()
        };
        accumulate_usage(&mut total, &step);
        accumulate_usage(&mut total, &step);
        total.finalize();
        assert_eq!(total.prompt_tokens, 200);
        assert_eq!(total.completion_tokens, 40);
        assert_eq!(total.cached_tokens, 80);
        assert_eq!(total.total_tokens, 240);
        assert!((total.cost_usd - 0.002).abs() < 1e-9);
    }

    async fn fixture() -> (AgentService, Session, AppConfig) {
        let dir = std::env::temp_dir().join(format!("lumen-agent-turn-{}", ids::new_id()));
        let config = AppConfig::resolve(Some(dir), None).expect("配置");
        let store = Store::open(config.db_path()).expect("库");
        let session = store
            .create_session(Session::new("新会话"))
            .await
            .expect("会话");
        let svc = AgentService::new(store, config.clone(), ToolRegistry::with_builtins());
        (svc, session, config)
    }

    async fn drain(mut rx: mpsc::Receiver<ChatEvent>) -> Vec<ChatEvent> {
        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        events
    }

    #[tokio::test]
    async fn plain_turn_emits_ordered_events_and_auto_title() {
        let (svc, session, _config) = fixture().await;
        let (tx, rx) = mpsc::channel(512);
        let req = TurnRequest::new(&session.id, "你好，介绍一下你能做什么");

        let outcome = svc.run_turn(req, tx).await.expect("回合成功");
        assert!(!outcome.canceled);
        assert_eq!(outcome.steps, 1);
        assert!(!outcome.message_id.is_empty());

        let events = drain(rx).await;
        assert!(matches!(
            events.first(),
            Some(ChatEvent::TurnStarted { .. })
        ));
        assert!(matches!(
            events.last(),
            Some(ChatEvent::TurnFinished { .. })
        ));
        assert!(events
            .iter()
            .any(|event| matches!(event, ChatEvent::TextDelta { .. })));
        assert!(events.iter().any(|event| matches!(
            event,
            ChatEvent::MessageCreated { message } if message.role == Role::User
        )));
        assert!(events
            .iter()
            .any(|event| matches!(event, ChatEvent::ContextUpdated { .. })));
        assert!(events
            .iter()
            .any(|event| matches!(event, ChatEvent::SessionUpdated { .. })));

        // 消息永久保留，最后一条助手消息为 complete。
        let all = svc.store.all_messages(&session.id).await.expect("消息");
        assert_eq!(all.len(), 2);
        let assistant = all.last().expect("助手消息");
        assert_eq!(assistant.status, MessageStatus::Complete);
        assert!(!assistant.text().trim().is_empty());

        // 自动标题不再是占位标题。
        let updated = svc.store.get_session(&session.id).await.expect("会话");
        assert_ne!(updated.title, "新会话");
        assert!(!updated.title.is_empty());

        // 新回合仅使用尝试账本，避免重复记费。
        assert!(assistant.usage.is_some());
        let attempts = svc
            .store
            .list_attempts(lumen_store::AttemptFilter {
                session_id: Some(session.id.clone()),
                ..Default::default()
            })
            .await
            .expect("查询用量");
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].outcome.as_deref(), Some("ok"));
    }

    #[tokio::test]
    async fn tool_turn_runs_tool_and_keeps_tool_message() {
        let (svc, session, _config) = fixture().await;
        let (tx, rx) = mpsc::channel(1024);
        let req = TurnRequest::new(&session.id, "现在几点了？帮我看看今天星期几");

        let outcome = svc.run_turn(req, tx).await.expect("回合成功");
        assert!(
            outcome.steps >= 2,
            "应当先调工具再回答，steps={}",
            outcome.steps
        );

        let events = drain(rx).await;
        let started = events
            .iter()
            .filter(|event| matches!(event, ChatEvent::ToolStarted { .. }))
            .count();
        let finished = events
            .iter()
            .filter(|event| matches!(event, ChatEvent::ToolFinished { .. }))
            .count();
        assert_eq!(started, 1, "应当有一次 ToolStarted");
        assert_eq!(finished, 1, "应当有一次 ToolFinished");
        assert!(events.iter().any(
            |event| matches!(event, ChatEvent::ToolCallDelta { arguments_delta, .. } if arguments_delta.is_empty())
        ));

        let all = svc.store.all_messages(&session.id).await.expect("消息");
        assert!(all.iter().any(|message| message.role == Role::Tool));
        assert!(all
            .iter()
            .filter(|message| message.role == Role::Assistant)
            .all(|message| message.status == MessageStatus::Complete));
        // 工具调用记录已写入 tool_call_log。
        let logs = svc
            .store
            .list_tool_calls(&session.id, 10)
            .await
            .expect("日志");
        assert_eq!(logs.len(), 1);
    }

    #[tokio::test]
    async fn canceled_turn_marks_message_cancelled() {
        let (svc, session, _config) = fixture().await;
        let (tx, rx) = mpsc::channel(256);
        let mut req = TurnRequest::new(&session.id, "讲个长故事");
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(true));
        req.cancel = Some(flag);

        let outcome = svc.run_turn(req, tx).await.expect("取消也要正常返回");
        assert!(outcome.canceled);
        assert_eq!(outcome.steps, 0);
        assert!(!outcome.message_id.is_empty());

        let events = drain(rx).await;
        assert!(matches!(
            events.last(),
            Some(ChatEvent::TurnFinished { status, .. }) if status == "canceled"
        ));
        let message = svc
            .store
            .get_message(&outcome.message_id)
            .await
            .expect("消息");
        assert_eq!(message.status, MessageStatus::Cancelled);
    }

    #[tokio::test]
    async fn ask_mode_asks_for_dangerous_tool_and_honors_deny() {
        let (svc, session, _config) = fixture().await;
        let (tx, rx) = mpsc::channel(64);
        let mut sink = Sink::new(&tx);
        let persona = Persona::builtin_default();
        let call = ToolCall {
            id: "call_1".into(),
            name: "shell".into(),
            arguments: "{\"command\":\"echo hi\"}".into(),
        };

        // 后台等审批出现后拒绝。
        let hub = svc.approvals.clone();
        let resolver = tokio::spawn(async move {
            for _ in 0..200 {
                if let Some(pending) = hub.pending().first() {
                    let id = pending.request.id.clone();
                    if hub.resolve(&id, ApprovalDecision::Deny) {
                        return true;
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            false
        });

        let exec = execute_tool(
            &svc,
            &session,
            &persona,
            ApprovalMode::Ask,
            &mut sink,
            "m00001",
            &call,
        )
        .await
        .expect("工具执行不报错");
        assert!(resolver.await.expect("审批线程"), "应当出现过待审批请求");
        assert!(exec.output.is_error);
        assert!(
            exec.output.content.contains("拒绝"),
            "{}",
            exec.output.content
        );

        let events = drain(rx).await;
        assert!(events
            .iter()
            .any(|event| matches!(event, ChatEvent::ApprovalRequired { .. })));
        assert!(events.iter().any(
            |event| matches!(event, ChatEvent::ApprovalResolved { decision, .. } if *decision == ApprovalDecision::Deny)
        ));
        assert!(!events
            .iter()
            .any(|event| matches!(event, ChatEvent::ToolStarted { .. })));
    }

    #[tokio::test]
    async fn ask_mode_write_tool_stages_diff_then_commits() {
        let (svc, session, _config) = fixture().await;
        let (tx, rx) = mpsc::channel(128);
        let mut sink = Sink::new(&tx);
        let persona = Persona::builtin_default();
        let call = ToolCall {
            id: "call_w".into(),
            name: "fs_write".into(),
            arguments: "{\"path\":\"notes/hello.txt\",\"content\":\"hello\\nworld\\n\"}".into(),
        };

        let hub = svc.approvals.clone();
        let resolver = tokio::spawn(async move {
            for _ in 0..300 {
                if let Some(pending) = hub.pending().first() {
                    let id = pending.request.id.clone();
                    let preview = pending.request.preview.clone();
                    if hub.resolve(&id, ApprovalDecision::Approve) {
                        return preview;
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            None
        });

        let exec = execute_tool(
            &svc,
            &session,
            &persona,
            ApprovalMode::Ask,
            &mut sink,
            "m00002",
            &call,
        )
        .await
        .expect("工具执行不报错");

        let preview = resolver.await.expect("审批线程").expect("应带上 diff 预览");
        assert!(preview.diff.contains("+world"), "{}", preview.diff);
        assert_eq!(preview.added, 2);
        assert!(!exec.output.is_error, "{}", exec.output.content);

        let workspace = prompt::workspace_for(&svc.config, &session);
        let written =
            std::fs::read_to_string(workspace.join("notes/hello.txt")).expect("文件已写入");
        assert_eq!(written, "hello\nworld\n");

        // 提交后暂存条目被清理。
        let staging = svc.config.data_dir.join("staging");
        let leftovers = std::fs::read_dir(&staging)
            .map(|dir| dir.flatten().count())
            .unwrap_or(0);
        assert_eq!(leftovers, 0, "提交后不应留下暂存文件");

        let events = drain(rx).await;
        let started = events
            .iter()
            .position(|event| matches!(event, ChatEvent::ToolStarted { .. }))
            .expect("应有 ToolStarted");
        let required = events
            .iter()
            .position(|event| matches!(event, ChatEvent::ApprovalRequired { .. }))
            .expect("应有审批请求");
        assert!(started < required, "暂存要在审批前执行，才能带 diff");
    }

    #[tokio::test]
    async fn ask_mode_write_tool_denied_leaves_target_untouched() {
        let (svc, session, _config) = fixture().await;
        let (tx, _rx) = mpsc::channel(128);
        let mut sink = Sink::new(&tx);
        let persona = Persona::builtin_default();
        let call = ToolCall {
            id: "call_d".into(),
            name: "fs_write".into(),
            arguments: "{\"path\":\"notes/denied.txt\",\"content\":\"nope\\n\"}".into(),
        };

        let hub = svc.approvals.clone();
        let resolver = tokio::spawn(async move {
            for _ in 0..300 {
                if let Some(pending) = hub.pending().first() {
                    let id = pending.request.id.clone();
                    if hub.resolve(&id, ApprovalDecision::Deny) {
                        return true;
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            false
        });

        let exec = execute_tool(
            &svc,
            &session,
            &persona,
            ApprovalMode::Ask,
            &mut sink,
            "m00003",
            &call,
        )
        .await
        .expect("工具执行不报错");
        assert!(resolver.await.expect("审批线程"), "应当出现过审批请求");
        assert!(exec.output.is_error);

        let workspace = prompt::workspace_for(&svc.config, &session);
        assert!(
            !workspace.join("notes/denied.txt").exists(),
            "拒绝后不应写入文件"
        );
        let staging = svc.config.data_dir.join("staging");
        let leftovers = std::fs::read_dir(&staging)
            .map(|dir| dir.flatten().count())
            .unwrap_or(0);
        assert_eq!(leftovers, 0, "拒绝后应清理暂存");
    }

    #[tokio::test]
    async fn auto_mode_write_tool_commits_without_approval() {
        let (svc, session, _config) = fixture().await;
        let (tx, rx) = mpsc::channel(64);
        let mut sink = Sink::new(&tx);
        let persona = Persona::builtin_default();
        let call = ToolCall {
            id: "call_a".into(),
            name: "fs_write".into(),
            arguments: "{\"path\":\"notes/auto.txt\",\"content\":\"auto\\n\"}".into(),
        };

        let exec = execute_tool(
            &svc,
            &session,
            &persona,
            ApprovalMode::Auto,
            &mut sink,
            "m00004",
            &call,
        )
        .await
        .expect("工具执行不报错");
        assert!(!exec.output.is_error, "{}", exec.output.content);

        let workspace = prompt::workspace_for(&svc.config, &session);
        assert_eq!(
            std::fs::read_to_string(workspace.join("notes/auto.txt")).expect("文件已写入"),
            "auto\n"
        );

        let events = drain(rx).await;
        assert!(!events
            .iter()
            .any(|event| matches!(event, ChatEvent::ApprovalRequired { .. })));
    }

    #[test]
    fn approval_mode_falls_back_to_persona() {
        let persona = Persona::builtin_default();
        assert_eq!(
            effective_approval_mode(ApprovalMode::Auto, &persona),
            persona.approval
        );
        assert_eq!(
            effective_approval_mode(ApprovalMode::ReadOnly, &persona),
            ApprovalMode::ReadOnly
        );
    }
}

/// 记忆抽取的触发判定：攒够轮数、空闲够久、或刚发生折叠时整理一次。
///
/// 旧实现每回合都调用一次模型抽取，长会话下这部分开销能占到总消耗的三成；
/// 现在默认每 4 轮一次，并在「用户离开一会儿回来」或「刚折叠过上下文」时补一次。
pub fn memory_due(user_turns: i64, idle_secs: i64, folded: bool, every: u32) -> bool {
    let every = i64::from(every.max(1));
    if user_turns <= 0 {
        return false;
    }
    user_turns >= every || idle_secs >= MEMORY_IDLE_SECS || folded
}

/// 空闲多久算「上一个话题告一段落」。
pub const MEMORY_IDLE_SECS: i64 = 300;

#[cfg(test)]
mod memory_cadence_tests {
    use super::{memory_due, MEMORY_IDLE_SECS};

    #[test]
    fn waits_for_enough_turns() {
        assert!(!memory_due(1, 0, false, 4));
        assert!(!memory_due(3, 0, false, 4));
        assert!(memory_due(4, 0, false, 4));
        assert!(memory_due(9, 0, false, 4));
    }

    #[test]
    fn idle_break_triggers_early() {
        assert!(memory_due(1, MEMORY_IDLE_SECS, false, 4));
        assert!(!memory_due(1, MEMORY_IDLE_SECS - 1, false, 4));
        // 没有任何新内容时不该抽取。
        assert!(!memory_due(0, 10_000, true, 4));
    }

    #[test]
    fn compaction_triggers_consolidation() {
        assert!(memory_due(2, 0, true, 4));
    }
}
