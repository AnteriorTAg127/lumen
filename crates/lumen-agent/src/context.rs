//! 上下文管理器：折叠、解压、搜索、用量统计（billion-context 风格）。
//!
//! 设计要点：
//! - 消息永不删除，只标记 `folded_block_id` 隐藏；
//! - 折叠产物是结构化摘要块 `bN`，可用 `decompress` 还原为原始消息；
//! - 自动折叠阈值来自 `AppSettings::auto_compact_threshold`，保留最近
//!   `compact_keep_recent` 条可见消息；
//! - 摘要生成失败时退化为机械摘要，绝不让一次折叠拖垮整个回合。

use std::collections::HashSet;
use std::sync::Arc;

use futures_util::StreamExt;
use lumen_core::config::AppConfig;
use lumen_core::models::{
    AppSettings, ContextBlock, Message, ModelSpec, Persona, Provider, ProviderKind, Role, Session,
    DEFAULT_CONTEXT_WINDOW,
};
use lumen_core::{ids, time, tokens, Error, Result};
use lumen_llm::{stream_chat, ChatRequest, StreamEvent};
use lumen_store::Store;
use serde_json::{json, Value};

/// 摘要生成使用的系统提示（固定文本）。
const SUMMARY_SYSTEM: &str = "\
你是上下文压缩器。把给定的对话片段压缩成结构化中文摘要，供后续回合替代原文使用。

要求：
- 只保留继续工作所必需的信息：目标、决定、产物、未决事项；不要客套，不要逐句复述。
- 保留具体的文件路径、命令、参数、数字、结论；不确定的内容标注“不确定”。
- 严格按下面的小标题输出，没有内容写“无”：
## 目标
## 已完成
## 关键决策与理由
## 产物（文件路径 / 命令 / 结论）
## 未决目标
## 重要原话（最多 3 条）
- 总长度控制在 800 字以内。";

/// 自动折叠时附带的关注点。
const AUTO_FOCUS: &str = "保留最近进展、未完成的步骤与关键结论，供下一轮继续。";

/// 上下文管理器。
#[derive(Clone)]
pub struct ContextManager {
    pub store: Store,
    pub config: AppConfig,
}

impl ContextManager {
    pub fn new(store: Store, config: AppConfig) -> Arc<Self> {
        Arc::new(Self { store, config })
    }

    // ------------------------------------------------------------------
    // 状态
    // ------------------------------------------------------------------

    /// 上下文用量概览（system token 记为 0）。
    pub async fn status(&self, session_id: &str) -> Result<Value> {
        self.status_with_system(session_id, None).await
    }

    /// 上下文用量概览，可传入 system prompt 的 token 数。
    pub async fn status_with_system(
        &self,
        session_id: &str,
        system_tokens: Option<u32>,
    ) -> Result<Value> {
        let session = self.store.get_session(session_id).await?;
        let settings = self.store.app_settings().await?;
        let context_window = self.context_window(&session, &settings).await;

        let all = self.store.all_messages(session_id).await?;
        let total = all.len();
        let folded = all.iter().filter(|m| m.folded_block_id.is_some()).count();
        let visible = total.saturating_sub(folded);

        let message_tokens = self.store.visible_token_total(session_id).await?;
        let block_tokens = self.store.blocks_token_total(session_id).await?;
        let blocks = self.store.list_blocks(session_id, true).await?;
        let memory_count = self.store.count_memory().await.unwrap_or(0);

        let persona = self.persona_for(&session, &settings).await;
        Ok(status_json(
            session_id,
            context_window,
            system_tokens.unwrap_or(0),
            message_tokens,
            block_tokens,
            total,
            visible,
            folded,
            &blocks,
            persona.auto_compact,
            settings.auto_compact_threshold,
            settings.compact_keep_recent,
            memory_count,
        ))
    }

    /// 会话模型对应的上下文窗口；找不到时回退 128k。
    async fn context_window(&self, session: &Session, settings: &AppSettings) -> u32 {
        let provider_id = session
            .provider_id
            .clone()
            .or_else(|| settings.default_provider_id.clone());
        let Some(provider_id) = provider_id else {
            return DEFAULT_CONTEXT_WINDOW;
        };
        let Ok(provider) = self.store.get_provider(&provider_id).await else {
            return DEFAULT_CONTEXT_WINDOW;
        };
        let model_id = session
            .model_id
            .clone()
            .or_else(|| settings.default_model_id.clone());
        let spec = match model_id {
            Some(id) => provider
                .model(&id)
                .cloned()
                .or_else(|| provider.default_model().cloned()),
            None => provider.default_model().cloned(),
        };
        match spec {
            Some(model) if model.context_window > 0 => model.context_window,
            _ => DEFAULT_CONTEXT_WINDOW,
        }
    }

    async fn persona_for(&self, session: &Session, settings: &AppSettings) -> Persona {
        let id = session
            .persona_id
            .clone()
            .or_else(|| settings.default_persona_id.clone());
        if let Some(id) = id {
            if let Ok(persona) = self.store.get_persona(&id).await {
                return persona;
            }
        }
        self.store
            .default_persona()
            .await
            .unwrap_or_else(|_| Persona::builtin_default())
    }

    // ------------------------------------------------------------------
    // 折叠
    // ------------------------------------------------------------------

    /// 手动折叠：保留最近 `keep_recent` 条可见消息，其余压成摘要块。
    pub async fn compact(
        &self,
        session_id: &str,
        focus: Option<String>,
        keep_recent: Option<usize>,
    ) -> Result<ContextBlock> {
        self.compact_inner(session_id, focus, keep_recent, "manual")
            .await
    }

    async fn compact_inner(
        &self,
        session_id: &str,
        focus: Option<String>,
        keep_recent: Option<usize>,
        origin: &str,
    ) -> Result<ContextBlock> {
        let session = self.store.get_session(session_id).await?;
        let settings = self.store.app_settings().await?;
        let visible = self.store.visible_messages(session_id).await?;

        let keep = keep_recent.unwrap_or(settings.compact_keep_recent as usize);
        let cut = visible.len().saturating_sub(keep);
        if cut == 0 {
            return Err(Error::bad_request("没有可折叠的消息"));
        }
        let candidates: Vec<Message> = visible[..cut].to_vec();
        let (start_seq, end_seq) = match (candidates.first(), candidates.last()) {
            (Some(first), Some(last)) => (first.seq, last.seq),
            _ => return Err(Error::bad_request("没有可折叠的消息")),
        };

        let transcript = render_transcript(&candidates);
        let summary = match self
            .llm_summary(&session, &settings, &transcript, focus.as_deref())
            .await
        {
            Some(text) => text,
            None => mechanical_summary(&candidates),
        };

        let ordinal = self.store.next_block_ordinal(session_id).await?;
        let now = time::now_iso();
        let block = ContextBlock {
            id: ids::new_id(),
            session_id: session_id.to_string(),
            ordinal,
            level: 1,
            title: block_title(&summary, ordinal),
            summary: summary.clone(),
            start_seq,
            end_seq,
            token_estimate: tokens::estimate_tokens(&summary),
            source_count: candidates.len() as i64,
            parent_block_id: None,
            active: true,
            origin: origin.to_string(),
            created_at: now.clone(),
            updated_at: now,
        };
        let block = self.store.insert_block(block).await?;
        self.store
            .mark_messages_folded(session_id, block.start_seq, block.end_seq, &block.id)
            .await?;
        Ok(block)
    }

    /// 用 LLM 生成摘要；任何失败都返回 None（调用方降级为机械摘要）。
    async fn llm_summary(
        &self,
        session: &Session,
        settings: &AppSettings,
        transcript: &str,
        focus: Option<&str>,
    ) -> Option<String> {
        let (provider, model) = self.resolve_provider_model(session, settings).await.ok()?;
        // Mock 提供商只会回显请求，作为摘要器毫无价值：直接走机械摘要，
        // 保证零密钥演示时折叠出来的块仍然可读。
        if provider.kind == ProviderKind::Mock {
            return None;
        }
        let system = match focus.filter(|f| !f.trim().is_empty()) {
            Some(focus) => format!("{SUMMARY_SYSTEM}\n\n本次折叠的关注点：{}", focus.trim()),
            None => SUMMARY_SYSTEM.to_string(),
        };

        let mut user_message = Message::new(&session.id, 1, Role::User);
        user_message
            .parts
            .push(lumen_core::models::ContentPart::text(format!(
                "以下是需要压缩的对话片段（每条带 m 编号与角色）：\n\n{transcript}"
            )));
        user_message.token_estimate = user_message.estimate_tokens();

        let request = ChatRequest {
            provider,
            model,
            system,
            messages: vec![user_message],
            tools: Vec::new(),
            temperature: 0.2,
            top_p: 1.0,
            max_tokens: 1200,
            enable_cache: false,
        };

        let mut stream = stream_chat(request);
        let mut text = String::new();
        while let Some(item) = stream.next().await {
            match item {
                Ok(StreamEvent::Text(delta)) => text.push_str(&delta),
                Ok(StreamEvent::Finish { .. }) => break,
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(error = %err, "上下文摘要生成失败，降级为机械摘要");
                    return None;
                }
            }
        }
        let text = text.trim().to_string();
        if text.is_empty() {
            return None;
        }
        Some(clip_chars(&text, 6000))
    }

    async fn resolve_provider_model(
        &self,
        session: &Session,
        settings: &AppSettings,
    ) -> Result<(Provider, ModelSpec)> {
        let provider_id = session
            .provider_id
            .clone()
            .or_else(|| settings.default_provider_id.clone())
            .ok_or_else(|| Error::bad_request("会话未配置提供商"))?;
        let provider = self.store.get_provider(&provider_id).await?;
        let model_id = session
            .model_id
            .clone()
            .or_else(|| settings.default_model_id.clone())
            .unwrap_or_default();
        let model = lumen_llm::resolve_model(&provider, &model_id)?;
        Ok((provider, model))
    }

    /// 解压一个块，返回恢复的消息条数。
    pub async fn decompress(&self, session_id: &str, block_ref: &str) -> Result<usize> {
        let block = self
            .store
            .find_block_by_ref(session_id, block_ref)
            .await?
            .ok_or_else(|| Error::not_found(format!("上下文块 {}", block_ref.trim())))?;
        let restored = self.store.block_messages(&block).await?.len();
        self.store.remove_block_and_unfold(&block.id).await?;
        Ok(restored)
    }

    // ------------------------------------------------------------------
    // 搜索
    // ------------------------------------------------------------------

    /// 在摘要块与会话消息中搜索，合并去重。
    pub async fn search(&self, session_id: &str, query: &str, limit: i64) -> Result<Vec<Value>> {
        let needle = query.trim();
        if needle.is_empty() {
            return Ok(Vec::new());
        }
        let limit = limit.clamp(1, 50) as usize;
        let needle_lower = needle.to_lowercase();
        let mut out: Vec<Value> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        // 1. 摘要块：标题或摘要命中。
        for block in self.store.list_blocks(session_id, true).await? {
            let hit = block.summary.to_lowercase().contains(&needle_lower)
                || block.title.to_lowercase().contains(&needle_lower);
            if hit && seen.insert(format!("block:{}", block.id)) {
                out.push(json!({
                    "type": "block",
                    "ref": block.display_ref(),
                    "snippet": clip_chars(&first_line(&block.summary), 220),
                    "seq": block.start_seq,
                    "endSeq": block.end_seq,
                    "sessionId": session_id,
                }));
                if out.len() >= limit {
                    return Ok(out);
                }
            }
        }

        // 2. 会话内消息（含已折叠的归档消息）。
        for hit in self
            .store
            .search_context(session_id, needle, limit as i64)
            .await?
        {
            if seen.insert(format!("message:{}", hit.message_id)) {
                out.push(json!({
                    "type": "message",
                    "ref": ids::message_ref(hit.seq),
                    "snippet": clip_chars(&hit.snippet, 220),
                    "seq": hit.seq,
                    "sessionId": hit.session_id,
                }));
                if out.len() >= limit {
                    return Ok(out);
                }
            }
        }

        // 3. 全局消息搜索（只保留当前会话，保持会话内语义）。
        for hit in self.store.search_messages(needle, limit as i64).await? {
            if hit.session_id != session_id {
                continue;
            }
            if seen.insert(format!("message:{}", hit.message_id)) {
                out.push(json!({
                    "type": "message",
                    "ref": ids::message_ref(hit.seq),
                    "snippet": clip_chars(&hit.snippet, 220),
                    "seq": hit.seq,
                    "sessionId": hit.session_id,
                }));
                if out.len() >= limit {
                    return Ok(out);
                }
            }
        }

        Ok(out)
    }

    // ------------------------------------------------------------------
    // 自动折叠
    // ------------------------------------------------------------------

    /// 超过阈值时自动折叠；未超阈值或没有可折叠消息时返回 None。
    pub async fn auto_compact_if_needed(
        &self,
        session_id: &str,
        model: &ModelSpec,
        persona: &Persona,
        settings: &AppSettings,
    ) -> Result<Option<ContextBlock>> {
        if !persona.auto_compact {
            return Ok(None);
        }
        let window = if model.context_window > 0 {
            model.context_window as u64
        } else {
            DEFAULT_CONTEXT_WINDOW as u64
        };
        let used = self.store.visible_token_total(session_id).await?
            + self.store.blocks_token_total(session_id).await?;
        let threshold = settings.auto_compact_threshold.clamp(0.05, 1.0);
        if (used as f64) < (window as f64) * threshold {
            return Ok(None);
        }

        let keep = settings.compact_keep_recent.max(2) as usize;
        match self
            .compact_inner(session_id, Some(AUTO_FOCUS.to_string()), Some(keep), "auto")
            .await
        {
            Ok(block) => Ok(Some(block)),
            Err(err) => {
                // 自动折叠失败不应打断回合：记录并继续。
                tracing::warn!(error = %err, session = %session_id, "自动折叠跳过");
                Ok(None)
            }
        }
    }
}

/// 纯函数：构造 status JSON（便于单测形状）。
#[allow(clippy::too_many_arguments)]
fn status_json(
    session_id: &str,
    context_window: u32,
    system_tokens: u32,
    message_tokens: u64,
    block_tokens: u64,
    messages_total: usize,
    messages_visible: usize,
    messages_folded: usize,
    blocks: &[ContextBlock],
    auto_compact_enabled: bool,
    auto_compact_threshold: f64,
    keep_recent: u32,
    memory_count: i64,
) -> Value {
    let total = system_tokens as u64 + message_tokens + block_tokens;
    let percent = if context_window == 0 {
        0.0
    } else {
        ((total as f64 / context_window as f64) * 10_000.0).round() / 100.0
    };

    let block_items: Vec<Value> = blocks
        .iter()
        .map(|block| {
            json!({
                "ref": block.display_ref(),
                "level": block.level,
                "startSeq": block.start_seq,
                "endSeq": block.end_seq,
                "summary": clip_chars(&first_line(&block.summary), 400),
                "tokens": block.token_estimate,
                "createdAt": block.created_at,
            })
        })
        .collect();

    json!({
        "sessionId": session_id,
        "contextWindow": context_window,
        "tokens": {
            "system": system_tokens,
            "messages": message_tokens,
            "blocks": block_tokens,
            "total": total,
            "percent": percent,
        },
        "messages": {
            "total": messages_total,
            "visible": messages_visible,
            "folded": messages_folded,
        },
        "blocks": block_items,
        "autoCompact": {
            "enabled": auto_compact_enabled,
            "threshold": auto_compact_threshold,
            "keepRecent": keep_recent,
        },
        "memory": { "count": memory_count },
    })
}

/// 块的 JSON 表示（供 lib.rs 返回给 API）。
pub fn block_to_json(block: &ContextBlock) -> Value {
    let mut value = json!({
        "id": block.id,
        "ref": block.display_ref(),
        "sessionId": block.session_id,
        "ordinal": block.ordinal,
        "level": block.level,
        "title": block.title,
        "summary": block.summary,
        "startSeq": block.start_seq,
        "endSeq": block.end_seq,
        "tokens": block.token_estimate,
        "sourceCount": block.source_count,
        "origin": block.origin,
        "createdAt": block.created_at,
    });
    if let Value::Object(map) = &mut value {
        map.insert("active".into(), Value::Bool(block.active));
    }
    value
}

/// 消息 -> 摘要输入的文本表示：`mNNNNN 角色: 正文`。
fn render_transcript(messages: &[Message]) -> String {
    let mut out = String::new();
    for message in messages {
        let body = lumen_llm::message_plain_text(message);
        if body.trim().is_empty() {
            continue;
        }
        let body = tokens::truncate_middle(&body, 1500, "\n…（已截断）");
        out.push_str(&format!(
            "{} {}: {}\n\n",
            ids::message_ref(message.seq),
            role_label(message.role),
            body.trim()
        ));
    }
    out.trim_end().to_string()
}

/// 机械摘要：模型不可用时的兜底，保留每条消息的角色与首行。
fn mechanical_summary(messages: &[Message]) -> String {
    let mut out = String::from(
        "## 目标\n（自动降级摘要：模型摘要生成失败，以下为原始消息首行）\n\n## 已完成\n",
    );
    for message in messages.iter().take(24) {
        let body = lumen_llm::message_plain_text(message);
        let first = body.lines().next().unwrap_or("").trim();
        out.push_str(&format!(
            "- {} {}: {}\n",
            ids::message_ref(message.seq),
            role_label(message.role),
            clip_chars(first, 140)
        ));
    }
    out.push_str(
        "\n## 关键决策与理由\n（无）\n\n## 产物（文件路径 / 命令 / 结论）\n（无）\n\n## 未决目标\n（无）\n\n## 重要原话（最多 3 条）\n（无）\n",
    );
    out
}

fn block_title(summary: &str, ordinal: i64) -> String {
    let first = summary
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .unwrap_or("");
    if first.is_empty() {
        format!("b{ordinal} 上下文摘要")
    } else {
        clip_chars(first, 40)
    }
}

fn role_label(role: Role) -> &'static str {
    match role {
        Role::System => "系统",
        Role::User => "用户",
        Role::Assistant => "助手",
        Role::Tool => "工具",
    }
}

fn first_line(text: &str) -> String {
    text.lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .trim()
        .to_string()
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_core::models::ContentPart;

    fn block(ordinal: i64) -> ContextBlock {
        ContextBlock {
            id: format!("blk{ordinal}"),
            session_id: "s1".into(),
            ordinal,
            level: 1,
            title: "摘要".into(),
            summary: "## 目标\n实现上下文折叠".into(),
            start_seq: 1,
            end_seq: 6,
            token_estimate: 300,
            source_count: 6,
            parent_block_id: None,
            active: true,
            origin: "manual".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            updated_at: "2026-01-01T00:00:00Z".into(),
        }
    }

    #[test]
    fn status_json_has_expected_shape() {
        let value = status_json(
            "s1",
            128_000,
            0,
            1234,
            800,
            20,
            8,
            12,
            &[block(1)],
            true,
            0.72,
            12,
            12,
        );
        assert_eq!(value["sessionId"], "s1");
        assert_eq!(value["contextWindow"], 128_000);
        assert_eq!(value["tokens"]["messages"], 1234);
        assert_eq!(value["tokens"]["blocks"], 800);
        assert_eq!(value["tokens"]["total"], 2034);
        assert_eq!(value["tokens"]["percent"], 1.59);
        assert_eq!(value["messages"]["folded"], 12);
        assert_eq!(value["blocks"][0]["ref"], "b1");
        assert_eq!(value["blocks"][0]["startSeq"], 1);
        assert_eq!(value["autoCompact"]["keepRecent"], 12);
        assert_eq!(value["memory"]["count"], 12);
    }

    #[test]
    fn mechanical_summary_keeps_structure() {
        let mut msg = Message::new("s1", 1, Role::User);
        msg.parts
            .push(ContentPart::text("帮我修一下登录 bug\n第二行细节"));
        let summary = mechanical_summary(&[msg]);
        assert!(summary.contains("## 目标"));
        assert!(summary.contains("## 未决目标"));
        assert!(summary.contains("m00001 用户: 帮我修一下登录 bug"));
        assert!(summary.contains("## 重要原话"));
    }

    #[tokio::test]
    async fn compact_folds_older_messages_and_decompress_restores() {
        let dir = std::env::temp_dir().join(format!("lumen-agent-ctx-{}", ids::new_id()));
        let config = AppConfig::resolve(Some(dir), None).expect("配置");
        let store = Store::open(config.db_path()).expect("库");
        let session = store
            .create_session(Session::new("上下文测试"))
            .await
            .expect("会话");

        for seq in 1..=4 {
            let mut msg = Message::new(&session.id, seq, Role::User);
            msg.parts.push(ContentPart::text(format!(
                "第 {seq} 条消息的内容，用来测试折叠"
            )));
            msg.token_estimate = msg.estimate_tokens();
            store.insert_message(msg).await.expect("插入");
        }

        let manager = ContextManager::new(store.clone(), config);
        let block = manager
            .compact(&session.id, None, Some(2))
            .await
            .expect("折叠成功");
        assert_eq!(block.start_seq, 1);
        assert_eq!(block.end_seq, 2);
        assert_eq!(block.level, 1);
        assert!(!block.summary.trim().is_empty());

        let visible = store.visible_messages(&session.id).await.expect("可见消息");
        assert_eq!(visible.len(), 2);

        let status = manager.status(&session.id).await.expect("状态");
        assert_eq!(status["messages"]["folded"], 2);
        assert_eq!(status["blocks"][0]["ref"], block.display_ref());

        let restored = manager
            .decompress(&session.id, &block.display_ref())
            .await
            .expect("解压");
        assert_eq!(restored, 2);
        let visible = store.visible_messages(&session.id).await.expect("可见消息");
        assert_eq!(visible.len(), 4);
    }
}
