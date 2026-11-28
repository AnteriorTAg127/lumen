//! 决策工具：把「一次判断」外包给绑定好的决策模型（如 Jev 的 `/decisions`）。
//!
//! 与对话工具的区别：不占上下文、不产出流，输入一个状态快照 + 一组问题，
//! 直接拿回结构化答案。适合任务分流、优先级判定、批量打标。

use std::sync::Arc;

use async_trait::async_trait;
use lumen_core::models::{ModelModality, ProviderKind, ToolSource, ToolSpec};
use lumen_core::{Error, Result};
use lumen_llm::decision::{decide, Question, MAX_QUESTIONS};
use serde_json::{json, Value};

use crate::{object_schema, truncate_chars, Tool, ToolContext, ToolOutput, ToolRegistry};

const MAX_STATE_CHARS: usize = 48_000;

pub fn register(reg: &mut ToolRegistry) {
    reg.register(Arc::new(DecisionAsk));
}

fn spec() -> ToolSpec {
    ToolSpec {
        name: "decision_ask".to_string(),
        description: "让决策模型对给定状态做一次结构化判断：questions 里每道题声明类型（noul=是非、choice=单选、score=1-5 打分、text=自由文本）与判定说明，返回逐题答案与理由。不占用对话上下文，适合分流、优先级、打标这类一次性判断。".to_string(),
        parameters: object_schema(
            json!({
                "state": {
                    "type": ["object", "string"],
                    "description": "要做判断的状态快照：可以是对象（推荐，结构化字段更准），也可以是纯文本"
                },
                "questions": {
                    "type": "object",
                    "description": "问题表：键是问题 id，值形如 {\"type\":\"noul\"|\"choice\"|\"score\"|\"text\",\"instructions\":\"判定说明\",\"criteria\":[...]}；choice 与 score 需要 criteria",
                    "additionalProperties": true
                }
            }),
            &["state", "questions"],
        ),
        read_only: true,
        dangerous: false,
        source: ToolSource::Builtin,
    }
}

struct DecisionAsk;

#[async_trait]
impl Tool for DecisionAsk {
    fn spec(&self) -> ToolSpec {
        spec()
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let state = args
            .get("state")
            .ok_or_else(|| Error::bad_request("缺少 state：要做判断的状态快照"))?;
        let state = normalize_state(state)?;
        let questions = parse_questions(
            args.get("questions")
                .ok_or_else(|| Error::bad_request("缺少 questions：问题表"))?,
        )?;

        let settings = ctx.store.app_settings().await?;
        let binding = settings
            .capabilities
            .decision
            .clone()
            .or_else(|| settings.capabilities.slot(ModelModality::Decision).cloned())
            .ok_or_else(|| {
                Error::config(
                    "还没有绑定决策模型：到「设置 → 能力模型 → 决策模型」里选一个（Jev 决策 API 需先建提供商，类别选 jev）。",
                )
            })?;
        let provider = ctx.store.get_provider(&binding.provider_id).await?;
        if !provider.enabled {
            return Err(Error::config(format!(
                "决策提供商 {} 已停用",
                provider.name
            )));
        }
        if provider.kind != ProviderKind::Jev {
            return Err(Error::config(format!(
                "提供商 {} 是 {}，决策工具需要 Jev 类型的提供商",
                provider.name,
                provider.kind.label()
            )));
        }

        let decision = decide(&provider, &binding.model_id, state, questions).await?;
        let text = serde_json::to_string_pretty(&decision.answers).unwrap_or_else(|_| "{}".into());
        let mut lines = vec![format!(
            "决策模型：{}{}",
            decision
                .model
                .clone()
                .unwrap_or_else(|| binding.model_id.clone()),
            decision
                .usage
                .as_ref()
                .map(|usage| format!("；用量 {usage}"))
                .unwrap_or_default()
        )];
        lines.push(truncate_chars(&text, 4000));
        Ok(ToolOutput::ok(lines.join("\n")).with_display(json!({ "answers": decision.answers, "model": decision.model, "usage": decision.usage })))
    }
}

fn normalize_state(value: &Value) -> Result<Value> {
    match value {
        Value::Object(_) => Ok(value.clone()),
        Value::String(text) => {
            if text.trim().is_empty() {
                return Err(Error::bad_request("state 不能为空"));
            }
            Ok(json!({ "note": truncate_chars(text, MAX_STATE_CHARS) }))
        }
        _ => Err(Error::bad_request("state 只接受对象或文本")),
    }
}

fn parse_questions(value: &Value) -> Result<Vec<Question>> {
    let map = value
        .as_object()
        .ok_or_else(|| Error::bad_request("questions 必须是对象：键为问题 id"))?;
    if map.is_empty() {
        return Err(Error::bad_request("questions 至少要有一道题"));
    }
    if map.len() > MAX_QUESTIONS {
        return Err(Error::bad_request(format!(
            "一次最多 {MAX_QUESTIONS} 道题，收到 {}",
            map.len()
        )));
    }
    let mut out = Vec::with_capacity(map.len());
    for (id, spec) in map {
        let instructions = spec
            .get("instructions")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if instructions.is_empty() {
            return Err(Error::bad_request(format!("问题 {id} 缺少 instructions")));
        }
        let kind = spec
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("noul")
            .to_ascii_lowercase();
        let question = match kind.as_str() {
            "noul" | "bool" | "boolean" | "yes_no" => Question::Bool {
                id: id.clone(),
                instructions,
            },
            "choice" | "select" | "enum" => Question::Choice {
                id: id.clone(),
                instructions,
                criteria: criteria(spec, id)?,
            },
            "score" | "rating" => Question::Score {
                id: id.clone(),
                instructions,
                criteria: criteria(spec, id)?,
            },
            "text" | "free" => Question::Text {
                id: id.clone(),
                instructions,
            },
            other => {
                return Err(Error::bad_request(format!(
                    "问题 {id} 的类型 {other} 不支持（可用 noul / choice / score / text）"
                )))
            }
        };
        out.push(question);
    }
    Ok(out)
}

/// `criteria` 两种写法都接受：字符串数组，或 `{"billing": null, "infra": null}` 这种映射
/// （官方示例用的是后者）。
fn criteria(spec: &Value, id: &str) -> Result<Vec<String>> {
    let value = spec
        .get("criteria")
        .ok_or_else(|| Error::bad_request(format!("问题 {id} 的 choice/score 需要 criteria")))?;
    let list: Vec<String> = match value {
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            })
            .collect(),
        Value::Object(map) => map.keys().cloned().collect(),
        _ => {
            return Err(Error::bad_request(format!(
                "问题 {id} 的 criteria 只接受数组或对象"
            )))
        }
    };
    if list.len() < 2 {
        return Err(Error::bad_request(format!(
            "问题 {id} 的 criteria 至少两项"
        )));
    }
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_four_question_kinds() {
        let questions = json!({
            "is_bug": { "type": "noul", "instructions": "这是不是一个缺陷？" },
            "team": { "type": "choice", "instructions": "该由谁处理？", "criteria": ["billing", "infra"] },
            "urgency": { "type": "score", "instructions": "有多急？", "criteria": ["Low", "Medium", "High"] },
            "note": { "type": "text", "instructions": "还有什么要注意？" }
        });
        let parsed = parse_questions(&questions).expect("解析成功");
        assert_eq!(parsed.len(), 4);
        // serde_json 默认按 B 树排序，所以按 id 找而不是按下标。
        let find = |id: &str| {
            parsed
                .iter()
                .find(|item| item.id() == id)
                .expect("题目存在")
        };
        assert!(matches!(find("is_bug"), Question::Bool { .. }));
        assert!(matches!(find("team"), Question::Choice { .. }));
        assert!(matches!(find("urgency"), Question::Score { .. }));
        assert!(matches!(find("note"), Question::Text { .. }));
    }

    #[test]
    fn criteria_accepts_object_map() {
        // 官方示例用的是 {"billing": null, "infra": null}。
        let parsed = parse_questions(&json!({
            "team": { "type": "choice", "instructions": "谁处理？", "criteria": { "billing": null, "infra": null } }
        }))
        .expect("解析成功");
        assert_eq!(parsed.len(), 1);
    }

    #[test]
    fn rejects_bad_questions() {
        let empty = parse_questions(&json!({})).expect_err("不能没有题目");
        assert_eq!(empty.code(), "bad_request");
        let no_instructions =
            parse_questions(&json!({ "a": { "type": "noul" } })).expect_err("缺说明");
        assert!(no_instructions.to_string().contains("instructions"));
        let no_criteria =
            parse_questions(&json!({ "a": { "type": "choice", "instructions": "选" } }))
                .expect_err("缺选项");
        assert!(no_criteria.to_string().contains("criteria"));
        let unknown = parse_questions(&json!({ "a": { "type": "magic", "instructions": "选" } }))
            .expect_err("未知类型");
        assert!(unknown.to_string().contains("magic"));
    }

    #[test]
    fn state_accepts_object_and_text_only() {
        assert_eq!(
            normalize_state(&json!({"title": "崩溃"})).expect("对象"),
            json!({"title": "崩溃"})
        );
        assert_eq!(
            normalize_state(&json!("一段日志")).expect("文本"),
            json!({"note": "一段日志"})
        );
        assert_eq!(
            normalize_state(&json!("  ")).expect_err("空文本").code(),
            "bad_request"
        );
        assert_eq!(
            normalize_state(&json!(3)).expect_err("数字").code(),
            "bad_request"
        );
    }

    #[test]
    fn spec_is_read_only_and_declares_required_fields() {
        let spec = spec();
        assert_eq!(spec.name, "decision_ask");
        assert!(spec.read_only);
        assert!(!spec.dangerous);
        let required = spec.parameters["required"].as_array().expect("required");
        assert_eq!(required.len(), 2);
    }
}
