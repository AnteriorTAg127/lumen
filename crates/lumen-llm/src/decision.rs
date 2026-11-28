//! Jev 决策 API：一次请求回答一组结构化问题，不产出对话流。
//!
//! 协议见 <https://jevapi.net/zh/api-docs>：`POST /decisions`，Bearer 鉴权，
//! 请求体 `{model, state, questions}`，响应 `{code, message, data}`（`code == 0` 成功）。
//! 适合「一次判断」的场景：任务分流、优先级判定、批量打标——不需要多轮对话，
//! 也不消耗对话上下文。

use std::time::Duration;

use lumen_core::models::{Provider, ProviderKind};
use lumen_core::{Error, Result};
use serde_json::{json, Value};

use crate::util::{apply_headers, default_base_url, ensure_ok, http_client, trim_base};

/// 建连后的整体超时：决策通常会多想一会儿，但也不该无限等。
const DECISION_TIMEOUT: Duration = Duration::from_secs(90);
/// 单次请求体上限（官方限制 96 KB，留一点余量给 `model` 与包裹字段）。
pub const MAX_PAYLOAD_BYTES: usize = 96 * 1024;
/// 一次最多问多少个问题（官方 1–40）。
pub const MAX_QUESTIONS: usize = 40;

/// 一道问题。
#[derive(Debug, Clone)]
pub enum Question {
    /// 只要「是 / 否」。
    Bool { id: String, instructions: String },
    /// 从给定选项里挑一个。
    Choice {
        id: String,
        instructions: String,
        criteria: Vec<String>,
    },
    /// 打分（1–5）。
    Score {
        id: String,
        instructions: String,
        criteria: Vec<String>,
    },
    /// 自由文本。
    Text { id: String, instructions: String },
}

impl Question {
    pub fn id(&self) -> &str {
        match self {
            Question::Bool { id, .. }
            | Question::Choice { id, .. }
            | Question::Score { id, .. }
            | Question::Text { id, .. } => id,
        }
    }

    fn to_json(&self) -> Value {
        match self {
            Question::Bool { instructions, .. } => {
                json!({ "type": "noul", "instructions": instructions })
            }
            Question::Choice {
                instructions,
                criteria,
                ..
            } => json!({ "type": "choice", "instructions": instructions, "criteria": criteria }),
            Question::Score {
                instructions,
                criteria,
                ..
            } => json!({ "type": "score", "instructions": instructions, "criteria": criteria }),
            Question::Text { instructions, .. } => {
                json!({ "type": "text", "instructions": instructions })
            }
        }
    }
}

/// 一次决策的结果。
#[derive(Debug, Clone)]
pub struct Decision {
    /// `data` 原样返回：`{ "<问题 id>": { "answer": ..., "reasoning": ... } }`。
    pub answers: Value,
    /// 上游回传的模型名（有些站点会改写别名）。
    pub model: Option<String>,
    pub usage: Option<Value>,
    pub raw: Value,
}

/// 按问题 id 取答案。
pub fn answer_of<'a>(decision: &'a Decision, id: &str) -> Option<&'a Value> {
    decision
        .answers
        .get(id)
        .and_then(|item| item.get("answer").or(Some(item)))
}

/// 发起一次决策请求。
pub async fn decide(
    provider: &Provider,
    model: &str,
    state: Value,
    questions: Vec<Question>,
) -> Result<Decision> {
    if questions.is_empty() {
        return Err(Error::bad_request("决策请求至少要有一个问题"));
    }
    if questions.len() > MAX_QUESTIONS {
        return Err(Error::bad_request(format!(
            "决策请求最多 {MAX_QUESTIONS} 个问题，收到 {}",
            questions.len()
        )));
    }
    let mut map = serde_json::Map::new();
    let mut seen: Vec<&str> = Vec::new();
    for question in &questions {
        if seen.contains(&question.id()) {
            return Err(Error::bad_request(format!(
                "问题 id 重复：{}",
                question.id()
            )));
        }
        seen.push(question.id());
        map.insert(question.id().to_owned(), question.to_json());
    }

    let mut body = json!({ "model": model, "state": state, "questions": Value::Object(map) });
    let bytes = serde_json::to_vec(&body)
        .map_err(|err| Error::bad_request(format!("决策请求无法序列化：{err}")))?;
    if bytes.len() > MAX_PAYLOAD_BYTES {
        // 状态快照太大时先丢掉可选的上下文，而不是直接把请求发出去被 413 拒掉。
        if let Some(object) = body.as_object_mut() {
            object.remove("context");
        }
        let retry = serde_json::to_vec(&body)
            .map_err(|err| Error::bad_request(format!("决策请求无法序列化：{err}")))?;
        if retry.len() > MAX_PAYLOAD_BYTES {
            return Err(Error::bad_request(format!(
                "决策请求超过 {} KB，请精简 state",
                MAX_PAYLOAD_BYTES / 1024
            )));
        }
    }

    let url = endpoint(provider)?;
    let response = tokio::time::timeout(
        DECISION_TIMEOUT,
        apply_headers(
            http_client()
                .post(url)
                .header("content-type", "application/json")
                .bearer_auth(provider.api_key.as_deref().unwrap_or_default().trim())
                .json(&body),
            provider,
        )
        .send(),
    )
    .await
    .map_err(|_| Error::provider("决策请求超时"))?
    .map_err(|err| crate::util::classify_reqwest_error(&err, &provider.name, model))?;

    let mut response = response;
    ensure_ok(&mut response, &provider.name, model).await?;
    let raw: Value = response
        .json()
        .await
        .map_err(|err| Error::provider(format!("决策响应不是合法 JSON：{err}")))?;

    let code = raw.get("code").and_then(Value::as_i64).unwrap_or(0);
    if code != 0 {
        let message = raw
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("上游未说明原因");
        return Err(Error::provider(format!(
            "决策失败（code {code}）：{message}"
        )));
    }
    let answers = raw
        .get("data")
        .cloned()
        .ok_or_else(|| Error::provider("决策响应缺少 data 字段"))?;
    // 用量和费用可能在顶层，也可能塞在 data 里（官方文档写的是「位于 data」）。
    let usage = raw.get("usage").or_else(|| answers.get("usage")).cloned();
    Ok(Decision {
        model: raw.get("model").and_then(Value::as_str).map(str::to_owned),
        usage,
        answers,
        raw,
    })
}

/// 决策端点：`{base}/decisions`。允许用户把 base 直接写成完整的 `/decisions`。
fn endpoint(provider: &Provider) -> Result<reqwest::Url> {
    if !matches!(provider.kind, ProviderKind::Jev) {
        return Err(Error::config(
            "该提供商不是 Jev 决策 API，请新建一个 Jev 提供商",
        ));
    }
    let base = if provider.base_url.trim().is_empty() {
        default_base_url(provider.kind).to_owned()
    } else {
        trim_base(&provider.base_url)
    };
    let invalid = || Error::config("决策端点 URL 无效");
    let mut url = reqwest::Url::parse(&base).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return Err(invalid());
    }
    url.set_fragment(None);
    if !url.path().trim_end_matches('/').ends_with("/decisions") {
        let path = format!("{}/decisions", url.path().trim_end_matches('/'));
        url.set_path(&path);
    }
    Ok(url)
}
