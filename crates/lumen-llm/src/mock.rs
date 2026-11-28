//! 本地 Mock 提供商：零 API Key 即可完整体验 Lumen 的流式对话、工具调用、
//! 时间感知、Token 统计与上下文管理。
//!
//! 它不是"假回声"，而是一个可预测的确定性适配器：
//! - 检测到时间类问题且注册了 `time_now` 工具时，会先发起工具调用；
//! - 检测到"记住/记忆"且注册了 `memory_save` 时，会写入一条记忆；
//! - 拿到工具结果后，会总结工具输出；
//! - 其余情况生成一段带思维链的中文回复，并按小块流式输出。

use std::time::Duration;

use lumen_core::models::{ContentPart, Message, Role, Usage};
use lumen_core::{tokens, Result};
use tokio::time::sleep;

use crate::{ChatRequest, StreamEvent};

pub fn stream(req: ChatRequest) -> impl futures_util::Stream<Item = Result<StreamEvent>> + Send {
    async_stream::stream! {
        let system_tokens = tokens::estimate_tokens(&req.system) as u32;
        let history_tokens: u32 = req
            .messages
            .iter()
            .map(|m| m.estimate_tokens())
            .sum();
        // 模拟真实的前缀缓存：按「与本会话上一次请求的公共前缀」计算命中 token。
        //
        // 这一步不是随便估比例：它真的会随前缀稳定性变化——system 里塞了时间/记忆
        // 的话会话键每轮都变，命中率立刻归零；system 稳定、历史只追加时命中率很高。
        // 真实提供商由服务端返回 cached_tokens，这里只是让离线演示也有可验证的行为。
        let cached_tokens = simulate_prefix_cache(&req, system_tokens);
        let mut usage = Usage {
            prompt_tokens: system_tokens + history_tokens,
            cached_tokens,
            ..Default::default()
        };
        let model = req.model.clone();

        // 1. 已拿到工具结果：总结它。
        if let Some(last) = req.messages.last() {
            if last.role == Role::Tool {
                let tool_name = last.name.clone().unwrap_or_else(|| "工具".to_string());
                let output = last.text();
                let body = format!(
                    "工具 `{tool_name}` 已经返回结果：\n\n```\n{}\n```\n\n\
                     这是 Mock 提供商的演示回合——真实模型在这里会继续推理并给出结论。\
                     换成任意 OpenAI 兼容 / Anthropic / Gemini 提供商即可获得完整的推理能力。",
                    truncate(&output, 1200)
                );
                let mut produced = 0u32;
                for chunk in chunks(&body) {
                    produced += tokens::estimate_tokens(&chunk) as u32;
                    yield Ok(StreamEvent::Text(chunk));
                    sleep(Duration::from_millis(10)).await;
                }
                usage.completion_tokens = produced.max(1);
                usage.cost_usd = usage.price(&model);
                usage.finalize();
                yield Ok(StreamEvent::UsageSnapshot(usage.clone()));
                yield Ok(StreamEvent::Usage(usage));
                yield Ok(StreamEvent::Finish { reason: "stop".to_string() });
                return;
            }
        }

        let user_text = req
            .messages
            .iter()
            .rev()
            .find(|m| m.role == Role::User)
            .map(|m| strip_runtime_state(&m.text()))
            .unwrap_or_default();

        // 2. 时间感知演示。
        if wants_time(&user_text) && has_tool(&req, "time_now") {
            yield Ok(StreamEvent::Reasoning(
                "用户想知道当前时间，我应该调用 time_now 而不是凭记忆回答。".to_string(),
            ));
            yield Ok(StreamEvent::ToolCallStart {
                index: 0,
                id: "call_mock_time".to_string(),
                name: "time_now".to_string(),
            });
            yield Ok(StreamEvent::ToolCallArgs {
                index: 0,
                delta: "{}".to_string(),
            });
            usage.cost_usd = usage.price(&model);
            usage.finalize();
            yield Ok(StreamEvent::UsageSnapshot(usage.clone()));
            yield Ok(StreamEvent::Usage(usage));
            yield Ok(StreamEvent::Finish { reason: "tool_calls".to_string() });
            return;
        }

        // 3. 记忆写入演示。
        if wants_memory(&user_text) && has_tool(&req, "memory_save") {
            let content = user_text
                .trim()
                .trim_start_matches("记住")
                .trim_start_matches("请记住")
                .trim()
                .to_string();
            yield Ok(StreamEvent::Reasoning(
                "这句话包含需要长期保留的信息，先写入记忆再回答。".to_string(),
            ));
            yield Ok(StreamEvent::ToolCallStart {
                index: 0,
                id: "call_mock_memory".to_string(),
                name: "memory_save".to_string(),
            });
            let args = serde_json::json!({
                "content": if content.is_empty() { user_text.clone() } else { content },
                "kind": "fact",
                "importance": 0.7,
            })
            .to_string();
            for chunk in chunks(&args) {
                yield Ok(StreamEvent::ToolCallArgs { index: 0, delta: chunk });
            }
            usage.cost_usd = usage.price(&model);
            usage.finalize();
            yield Ok(StreamEvent::UsageSnapshot(usage.clone()));
            yield Ok(StreamEvent::Usage(usage));
            yield Ok(StreamEvent::Finish { reason: "tool_calls".to_string() });
            return;
        }

        // 3.5 插件工具演示：需要 hello_greet 时按“向 X 打个招呼”的句式取名字。
        if wants_hello(&user_text) && has_tool(&req, "hello_greet") {
            let name = hello_name(&user_text);
            yield Ok(StreamEvent::Reasoning(format!(
                "用户想让我和「{name}」打招呼，宿主里有 hello_greet 这个 WASM 插件工具，直接调用它。"
            )));
            yield Ok(StreamEvent::ToolCallStart {
                index: 0,
                id: "call_mock_hello".to_string(),
                name: "hello_greet".to_string(),
            });
            let args = serde_json::json!({ "name": name }).to_string();
            for chunk in chunks(&args) {
                yield Ok(StreamEvent::ToolCallArgs { index: 0, delta: chunk });
            }
            usage.completion_tokens = tokens::estimate_tokens(&args) as u32 + 8;
            usage.cost_usd = usage.price(&model);
            usage.finalize();
            yield Ok(StreamEvent::UsageSnapshot(usage.clone()));
            yield Ok(StreamEvent::Usage(usage));
            yield Ok(StreamEvent::Finish { reason: "tool_calls".to_string() });
            return;
        }

        // 3.6 审批演示：需要 shell 时给出一个无害的命令，方便验证 Ask 模式下的审批卡片。
        if wants_shell(&user_text) && has_tool(&req, "shell") {
            let command = shell_command(&user_text);
            yield Ok(StreamEvent::Reasoning(format!(
                "用户想执行命令「{command}」。shell 属于危险工具，Ask 模式下会先请求审批。"
            )));
            yield Ok(StreamEvent::ToolCallStart {
                index: 0,
                id: "call_mock_shell".to_string(),
                name: "shell".to_string(),
            });
            let args = serde_json::json!({ "command": command }).to_string();
            for chunk in chunks(&args) {
                yield Ok(StreamEvent::ToolCallArgs { index: 0, delta: chunk });
            }
            usage.completion_tokens = tokens::estimate_tokens(&args) as u32 + 10;
            usage.cost_usd = usage.price(&model);
            usage.finalize();
            yield Ok(StreamEvent::UsageSnapshot(usage.clone()));
            yield Ok(StreamEvent::Usage(usage));
            yield Ok(StreamEvent::Finish { reason: "tool_calls".to_string() });
            return;
        }

        // 4. 写文件演示：触发两阶段暂存 + diff 审批。
        if wants_write(&user_text) && has_tool(&req, "fs_write") {
            let (path, content) = write_target(&user_text);
            yield Ok(StreamEvent::Reasoning(format!(
                "用户要写文件 {path}。它会先暂存并生成 diff，Ask 模式下等你审批。"
            )));
            yield Ok(StreamEvent::ToolCallStart {
                index: 0,
                id: "call_mock_write".to_string(),
                name: "fs_write".to_string(),
            });
            let args = serde_json::json!({ "path": path, "content": content }).to_string();
            for chunk in chunks(&args) {
                yield Ok(StreamEvent::ToolCallArgs { index: 0, delta: chunk });
            }
            usage.completion_tokens = tokens::estimate_tokens(&args) as u32 + 10;
            usage.cost_usd = usage.price(&model);
            usage.finalize();
            yield Ok(StreamEvent::UsageSnapshot(usage.clone()));
            yield Ok(StreamEvent::Usage(usage));
            yield Ok(StreamEvent::Finish {
                reason: "tool_calls".to_string(),
            });
            return;
        }

        // 5. 普通回复。
        let reasoning = if user_text.trim().is_empty() {
            "用户没有输入内容，给出一个简短的能力介绍。".to_string()
        } else {
            format!(
                "这是 Mock 提供商的演示回合。用户问的是「{}」，我先说明当前运行状态，再给出可以继续做什么。",
                truncate(user_text.trim(), 60)
            )
        };
        for chunk in chunks(&reasoning) {
            yield Ok(StreamEvent::Reasoning(chunk));
            sleep(Duration::from_millis(6)).await;
        }

        let body = compose_reply(&req, &user_text);
        let mut produced = tokens::estimate_tokens(&reasoning) as u32;
        for chunk in chunks(&body) {
            produced += tokens::estimate_tokens(&chunk) as u32;
            yield Ok(StreamEvent::Text(chunk));
            sleep(Duration::from_millis(10)).await;
        }

        usage.completion_tokens = produced.max(1);
        usage.reasoning_tokens = tokens::estimate_tokens(&reasoning) as u32;
        usage.cost_usd = usage.price(&model);
        usage.finalize();
        yield Ok(StreamEvent::UsageSnapshot(usage.clone()));
        yield Ok(StreamEvent::Usage(usage));
        yield Ok(StreamEvent::Finish { reason: "stop".to_string() });
    }
}

/// 统计最后一条用户消息里的图片：给"贴图提问"一个能看见的回应，
/// 即使 Mock 读不懂画面，也能验证图片确实走到了模型请求里。
fn image_digest(req: &ChatRequest) -> Option<String> {
    let last = req
        .messages
        .iter()
        .rev()
        .find(|m| m.role == lumen_core::models::Role::User)?;
    let sizes: Vec<String> = last
        .parts
        .iter()
        .filter_map(|part| match part {
            lumen_core::models::ContentPart::Image { mime, data, name } => {
                let payload_len = data.rsplit(',').next().unwrap_or(data).len();
                let bytes = payload_len * 3 / 4;
                let label = name.clone().unwrap_or_else(|| "未命名图片".into());
                Some(format!("{label}（{mime}，约 {} KB）", bytes / 1024))
            }
            _ => None,
        })
        .collect();
    if sizes.is_empty() {
        return None;
    }
    Some(format!(
        "**收到 {} 张图片**：{}。Mock 提供商不会真的看图，但图片已经随消息进入请求体；\
         换成支持视觉的真实模型（勾选 `supportsVision`）就能识别内容。",
        sizes.len(),
        sizes.join("、")
    ))
}

/// 逐会话记录上一条请求的消息哈希，用于估算前缀缓存命中。
fn simulate_prefix_cache(req: &ChatRequest, system_tokens: u32) -> u32 {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    static TABLE: OnceLock<Mutex<HashMap<String, Vec<String>>>> = OnceLock::new();
    let table = TABLE.get_or_init(|| Mutex::new(HashMap::new()));

    // 会话键 = system 指纹 + 第一条消息（会话的第一个用户输入）。
    let system_hash = fnv1a(req.system.as_bytes());
    let first = req
        .messages
        .first()
        .map(|message| strip_runtime_state(&message.text()))
        .unwrap_or_default();
    let key = format!("{system_hash:016x}:{:016x}", fnv1a(first.as_bytes()));

    let current: Vec<String> = req
        .messages
        .iter()
        .map(|message| format!("{}:{}", message.role.as_str(), message.text()))
        .collect();

    let mut guard = table.lock().unwrap_or_else(|poison| poison.into_inner());
    let previous = guard.insert(key, current.clone());
    let Some(previous) = previous else {
        return 0;
    };
    // 公共前缀（不含最后一条：它是本轮新内容，不可能已被缓存）。
    let limit = current.len().saturating_sub(1);
    let mut cached = system_tokens;
    for index in 0..limit.min(previous.len()) {
        if previous[index] != current[index] {
            break;
        }
        cached += req.messages[index].estimate_tokens();
    }
    cached
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn compose_reply(req: &ChatRequest, user_text: &str) -> String {
    let tool_count = req.tools.len();
    let mut out = String::new();
    if user_text.trim().is_empty() {
        out.push_str("你好，我是 **Lumen** 的本地 Mock 提供商。\n\n");
    } else {
        out.push_str(&format!(
            "收到：「{}」。\n\n",
            truncate(user_text.trim(), 120)
        ));
    }
    if let Some(images) = image_digest(req) {
        out.push_str(&format!("{images}\n\n"));
    }
    out.push_str(
        "当前这条回复由 **Mock Provider** 生成，用来在没有任何 API Key 的情况下验证整条链路：\
         流式输出、思维链、Token 计数、耗时与速度统计、上下文折叠、记忆检索，都是真实执行的。\n\n",
    );
    out.push_str(&format!(
        "本次请求携带了 **{tool_count}** 个工具定义，系统提示约 **{}** token。\n\n",
        tokens::estimate_tokens(&req.system)
    ));
    out.push_str("你可以试试：\n\n");
    out.push_str("1. 问我「现在几点」，我会调用 `time_now` 工具再回答；\n");
    out.push_str("2. 说「记住我在做一个 Rust + TypeScript 的对话服务」，我会写入长期记忆；\n");
    out.push_str(
        "3. 在设置里换成真实的 OpenAI 兼容 / Anthropic / Gemini 提供商，立刻获得真实模型能力。\n\n",
    );
    out.push_str(
        "> 提示：Mock 提供商的所有数字都是本地估算的，接真实模型后会由服务端返回的 usage 覆盖。",
    );
    out
}

fn has_tool(req: &ChatRequest, name: &str) -> bool {
    req.tools.iter().any(|t| t.name == name)
}

/// 去掉系统注入的 `<runtime_state>` 段：那是背景信息，不是用户发言。
fn strip_runtime_state(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<runtime_state>") {
        out.push_str(&rest[..start]);
        match rest[start..].find("</runtime_state>") {
            Some(end) => rest = &rest[start + end + "</runtime_state>".len()..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

fn wants_time(text: &str) -> bool {
    let t = text.to_lowercase();
    [
        "几点",
        "现在时间",
        "当前时间",
        "日期",
        "星期几",
        "what time",
        "current time",
        "today",
    ]
    .iter()
    .any(|k| t.contains(k))
}

fn wants_memory(text: &str) -> bool {
    let t = text.to_lowercase();
    ["记住", "记一下", "remember that", "remember:"]
        .iter()
        .any(|k| t.contains(k))
}

fn wants_write(text: &str) -> bool {
    let t = text.to_lowercase();
    [
        "写个文件",
        "写文件",
        "保存到文件",
        "写一个文件",
        "create a file",
        "write a file",
        "save to file",
    ]
    .iter()
    .any(|keyword| t.contains(keyword))
}

/// 从「写个文件 notes/a.txt」里取路径；取不到用默认演示文件。
fn write_target(text: &str) -> (String, String) {
    let path = text
        .split_whitespace()
        .find(|word| {
            word.contains('/')
                || word.ends_with(".md")
                || word.ends_with(".txt")
                || word.ends_with(".rs")
        })
        .map(|word| {
            word.trim_matches(|c: char| {
                !c.is_alphanumeric() && c != '/' && c != '.' && c != '_' && c != '-'
            })
        })
        .filter(|word| !word.is_empty())
        .unwrap_or("notes/mock-demo.md")
        .to_string();
    let content = format!(
        "# Mock 写入演示\n\n这个文件由 Lumen 的 Mock 提供商创建，用来演示两阶段写入。\n\n原始请求：{}\n\n- 第一步：暂存到数据目录，生成 diff\n- 第二步：审批通过后提交到工作区\n",
        text.trim()
    );
    (path, content)
}

fn wants_shell(text: &str) -> bool {
    let t = text.to_lowercase();
    [
        "跑个命令",
        "执行命令",
        "执行 shell",
        "跑个 shell",
        "run a command",
        "run shell",
    ]
    .iter()
    .any(|k| t.contains(k))
}

/// 命令行取「：」或「:」之后的内容；没有就用一个无害的默认值。
fn shell_command(text: &str) -> String {
    for separator in ['：', ':'] {
        if let Some((_, rest)) = text.split_once(separator) {
            let command = rest.trim();
            if !command.is_empty() {
                return command.to_string();
            }
        }
    }
    "echo lumen".to_string()
}

fn wants_hello(text: &str) -> bool {
    let t = text.to_lowercase();
    ["打个招呼", "打个招乎", "招呼一下", "greet", "hello_greet"]
        .iter()
        .any(|k| t.contains(k))
}

/// 从「向 Lumen 打个招呼」这类句式里取名字；取不到就用 Lumen。
fn hello_name(text: &str) -> String {
    for marker in ["向", "给", "和"] {
        if let Some(idx) = text.find(marker) {
            let rest = text[idx + marker.len()..].trim();
            let rest = rest
                .trim_end_matches(|c: char| c.is_whitespace() || "，。！？、,.!?".contains(c))
                .trim_end_matches("打个招呼")
                .trim_end_matches("打个招乎")
                .trim_end_matches("问候一下")
                .trim_end_matches("打个招呼吧")
                .trim();
            if !rest.is_empty() {
                return truncate(rest, 40);
            }
        }
    }
    "Lumen".to_string()
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    s.chars().take(max).collect::<String>() + "…"
}

/// 按标点/长度切块，模拟 token 级流式输出。
fn chunks(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let mut size = 0;
        while size < 6 && i + size < chars.len() {
            let c = chars[i + size];
            size += 1;
            if matches!(c, '。' | '，' | '！' | '？' | '\n' | '：' | ';' | '、') {
                break;
            }
        }
        out.push(chars[i..i + size].iter().collect::<String>());
        i += size;
    }
    out
}

/// 供历史消息补全使用：给 Mock 的 assistant 消息附加说明。
pub fn annotate(msg: &Message) -> String {
    let text = msg
        .parts
        .iter()
        .filter_map(|p| match p {
            ContentPart::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<String>();
    text
}
