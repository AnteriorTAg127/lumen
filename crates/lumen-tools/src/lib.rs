//! Lumen 工具层。
//!
//! 设计原则：**一切皆工具**。内置工具和 WASM 插件工具走同一个 [`Tool`] trait 与
//! [`ToolRegistry`]，agent 不关心工具来自哪里。
//!
//! 一个工具只需要：
//! 1. 提供 [`ToolSpec`]（名字、说明、JSON Schema、只读/危险标记）；
//! 2. 实现 [`Tool::call`]，拿到 [`ToolContext`] 与参数 JSON，返回 [`ToolOutput`]。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use lumen_core::config::AppConfig;
use lumen_core::models::ToolSpec;
use lumen_core::Result;
use lumen_store::Store;
use serde_json::{json, Value};

pub mod context_tools;
pub mod decision_tools;
pub mod fs_tools;
pub mod media_tools;
pub mod memory_tools;
pub mod search_tools;
pub mod shell_tools;
pub mod skill_tools;
pub mod staging;
pub mod time_tools;
pub mod todo_tools;
pub mod web_tools;

/// 工具执行上下文。
#[derive(Clone)]
pub struct ToolContext {
    pub store: Store,
    pub config: AppConfig,
    pub session_id: String,
    pub message_id: Option<String>,
    /// 工作区根目录（文件工具只能在此之下读写）。
    pub workspace: PathBuf,
    /// 上下文管理能力由 agent 注入，避免 tools -> agent 的反向依赖。
    pub context_ops: Option<Arc<dyn ContextOps>>,
}

impl ToolContext {
    pub fn new(store: Store, config: AppConfig, session_id: impl Into<String>) -> Self {
        let workspace = PathBuf::from(&config.workspace_root);
        Self {
            store,
            config,
            session_id: session_id.into(),
            message_id: None,
            workspace,
            context_ops: None,
        }
    }
}

/// 工具执行结果。
#[derive(Debug, Clone)]
pub struct ToolOutput {
    /// 回灌给模型的文本。
    pub content: String,
    /// 给前端渲染用的结构化数据（可选）。
    pub display: Option<Value>,
    pub is_error: bool,
}

impl ToolOutput {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            display: None,
            is_error: false,
        }
    }

    pub fn err(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            display: None,
            is_error: true,
        }
    }

    pub fn with_display(mut self, display: Value) -> Self {
        self.display = Some(display);
        self
    }

    pub fn truncated(mut self, max_chars: usize) -> Self {
        self.content = truncate_chars(&self.content, max_chars);
        self
    }
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput>;
}

/// 上下文管理接口：由 agent 实现并注入工具上下文。
#[async_trait]
pub trait ContextOps: Send + Sync {
    async fn status(&self) -> Result<Value>;
    async fn compress(&self, focus: Option<String>, keep_recent: Option<usize>) -> Result<Value>;
    async fn decompress(&self, block_ref: String) -> Result<Value>;
    async fn search(&self, query: String, limit: usize) -> Result<Value>;
}

/// 动态工具源：插件宿主在运行时安装/卸载/禁用插件后，注册表无需重建即可看到变化。
///
/// 由 `lumen-plugins` 实现；放在这里是为了避免 tools -> plugins 的反向依赖。
/// 同一份注册表里静态工具优先，找不到时才回落到动态源。
#[async_trait]
pub trait DynamicTools: Send + Sync {
    /// 当前可用的动态工具说明。
    fn dynamic_specs(&self) -> Vec<ToolSpec>;
    /// 是否存在某个动态工具。
    fn has_dynamic(&self, name: &str) -> bool;
    /// 执行动态工具；名字不存在时返回 `None`（让调用方给出统一错误）。
    async fn call_dynamic(
        &self,
        ctx: &ToolContext,
        name: &str,
        arguments: Value,
    ) -> Option<Result<ToolOutput>>;
    /// 该动态工具要求的审批强度（例如 MCP 服务器配置的 `approval`）。
    /// 返回 `None` 表示跟随会话设置；返回更强的模式时宿主会收紧审批。
    fn approval_for(&self, _name: &str) -> Option<lumen_core::models::ApprovalMode> {
        None
    }
}

/// 工具注册表。
#[derive(Default, Clone)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
    order: Vec<String>,
    /// 动态工具源：WASM 插件、MCP 服务等，按注册顺序查询。
    dynamic: Vec<Arc<dyn DynamicTools>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册全部内置工具。
    pub fn with_builtins() -> Self {
        let mut reg = Self::new();
        fs_tools::register(&mut reg);
        shell_tools::register(&mut reg);
        web_tools::register(&mut reg);
        time_tools::register(&mut reg);
        memory_tools::register(&mut reg);
        todo_tools::register(&mut reg);
        search_tools::register(&mut reg);
        context_tools::register(&mut reg);
        #[path = "knowledge_tools.rs"]
        mod knowledge_tools;
        knowledge_tools::register(&mut reg);
        decision_tools::register(&mut reg);
        media_tools::register(&mut reg);
        skill_tools::register(&mut reg);
        reg
    }

    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        let name = tool.spec().name;
        if !self.tools.contains_key(&name) {
            self.order.push(name.clone());
        }
        self.tools.insert(name, tool);
    }

    /// 挂上一个动态工具源（插件、MCP 服务…）——之后来源内部的变化立刻生效。
    ///
    /// 可以挂多个来源；同名工具按「静态 → 先注册的动态源」优先级解析。
    pub fn add_dynamic(&mut self, source: Arc<dyn DynamicTools>) {
        self.dynamic.push(source);
    }

    /// 当前是否挂了动态工具源。
    pub fn has_dynamic_source(&self) -> bool {
        !self.dynamic.is_empty()
    }

    /// 已挂载的动态源数量。
    pub fn dynamic_source_count(&self) -> usize {
        self.dynamic.len()
    }

    pub fn extend(&mut self, other: ToolRegistry) {
        for name in other.order {
            if let Some(tool) = other.tools.get(&name) {
                self.register(tool.clone());
            }
        }
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    pub fn has(&self, name: &str) -> bool {
        if self.tools.contains_key(name) {
            return true;
        }
        self.dynamic.iter().any(|source| source.has_dynamic(name))
    }

    /// 某个工具要求的审批模式（来自动态源的服务器级配置）。
    pub fn required_approval(&self, name: &str) -> Option<lumen_core::models::ApprovalMode> {
        self.dynamic
            .iter()
            .find(|source| source.has_dynamic(name))
            .and_then(|source| source.approval_for(name))
    }

    /// 静态工具名 + 动态工具名（去重，静态在前，动态按源顺序）。
    pub fn names(&self) -> Vec<String> {
        let mut names = self.order.clone();
        for source in &self.dynamic {
            for spec in source.dynamic_specs() {
                if !names.contains(&spec.name) {
                    names.push(spec.name);
                }
            }
        }
        names
    }

    /// 全部动态工具说明（已按静态工具去重、动态源之间按先到先得去重）。
    fn dynamic_specs(&self) -> Vec<ToolSpec> {
        let mut specs: Vec<ToolSpec> = Vec::new();
        for source in &self.dynamic {
            for spec in source.dynamic_specs() {
                let taken = self.tools.contains_key(&spec.name)
                    || specs.iter().any(|existing| existing.name == spec.name);
                if !taken {
                    specs.push(spec);
                }
            }
        }
        specs
    }

    pub fn len(&self) -> usize {
        self.tools.len() + self.dynamic_specs().len()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty() && self.dynamic_specs().is_empty()
    }

    /// 全部工具说明（静态按注册顺序，动态接在后面）。
    pub fn specs(&self) -> Vec<ToolSpec> {
        let mut specs: Vec<ToolSpec> = self
            .order
            .iter()
            .filter_map(|name| self.tools.get(name))
            .map(|t| t.spec())
            .collect();
        specs.extend(self.dynamic_specs());
        specs
    }

    /// 按白名单过滤后的工具说明。空白名单表示全部可用。
    pub fn specs_for(&self, allowed: &[String]) -> Vec<ToolSpec> {
        let all = self.specs();
        if allowed.is_empty() {
            return all;
        }
        all.into_iter()
            .filter(|s| allowed.iter().any(|a| a == &s.name))
            .collect()
    }

    /// 执行工具：统一处理未知工具与 panic 边界。
    pub async fn call(&self, ctx: &ToolContext, name: &str, args: Value) -> Result<ToolOutput> {
        let Some(tool) = self.get(name) else {
            for source in &self.dynamic {
                if let Some(result) = source.call_dynamic(ctx, name, args.clone()).await {
                    return result;
                }
            }
            return Ok(ToolOutput::err(format!(
                "未知工具 `{name}`。可用工具：{}",
                self.names().join(", ")
            )));
        };
        match tool.call(ctx, args).await {
            Ok(out) => Ok(out),
            Err(e) => Ok(ToolOutput::err(format!("工具 `{name}` 执行失败: {e}"))),
        }
    }
}

// ---------------------------------------------------------------------------
// JSON Schema 小工具
// ---------------------------------------------------------------------------

/// 构造一个 object 类型的参数 schema。
pub fn object_schema(props: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": props,
        "required": required,
        "additionalProperties": true,
    })
}

pub fn string_prop(desc: &str) -> Value {
    json!({ "type": "string", "description": desc })
}

pub fn integer_prop(desc: &str) -> Value {
    json!({ "type": "integer", "description": desc })
}

pub fn bool_prop(desc: &str) -> Value {
    json!({ "type": "boolean", "description": desc })
}

pub fn number_prop(desc: &str) -> Value {
    json!({ "type": "number", "description": desc })
}

/// 按字符数截断，保留开头与结尾。
pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars || max_chars < 64 {
        return text.to_string();
    }
    let head = max_chars * 2 / 3;
    let tail = max_chars - head - 20;
    let mut out: String = text.chars().take(head).collect();
    out.push_str(&format!("\n…（省略 {} 字符）…\n", count - head - tail));
    out.extend(text.chars().skip(count - tail));
    out
}

/// 从参数里取字符串（支持别名），空串视为缺失。
pub fn arg_str(args: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(v) = args.get(*key) {
            if let Some(s) = v.as_str() {
                if !s.trim().is_empty() {
                    return Some(s.to_string());
                }
            }
            if v.is_number() || v.is_boolean() {
                return Some(v.to_string());
            }
        }
    }
    None
}

pub fn arg_i64(args: &Value, keys: &[&str], default: i64) -> i64 {
    for key in keys {
        if let Some(v) = args.get(*key) {
            if let Some(n) = v.as_i64() {
                return n;
            }
            if let Some(s) = v.as_str() {
                if let Ok(n) = s.trim().parse::<i64>() {
                    return n;
                }
            }
        }
    }
    default
}

pub fn arg_f64(args: &Value, keys: &[&str], default: f64) -> f64 {
    for key in keys {
        if let Some(v) = args.get(*key) {
            if let Some(n) = v.as_f64() {
                return n;
            }
        }
    }
    default
}

pub fn arg_bool(args: &Value, keys: &[&str], default: bool) -> bool {
    for key in keys {
        if let Some(v) = args.get(*key) {
            if let Some(b) = v.as_bool() {
                return b;
            }
        }
    }
    default
}

pub fn require_str(args: &Value, keys: &[&str]) -> Result<String> {
    arg_str(args, keys)
        .ok_or_else(|| lumen_core::Error::bad_request(format!("缺少必填参数: {}", keys[0])))
}

#[cfg(test)]
mod registry_tests {
    use super::*;

    struct FakeSource {
        name: String,
        text: String,
    }

    #[async_trait]
    impl DynamicTools for FakeSource {
        fn dynamic_specs(&self) -> Vec<ToolSpec> {
            vec![ToolSpec {
                name: self.name.clone(),
                description: "dynamic".into(),
                parameters: object_schema(serde_json::json!({}), &[]),
                read_only: true,
                dangerous: false,
                source: lumen_core::models::ToolSource::Mcp {
                    server: "fake".into(),
                    tool: self.name.clone(),
                },
            }]
        }

        fn has_dynamic(&self, name: &str) -> bool {
            name == self.name
        }

        async fn call_dynamic(
            &self,
            _ctx: &ToolContext,
            name: &str,
            _args: Value,
        ) -> Option<Result<ToolOutput>> {
            (name == self.name).then(|| Ok(ToolOutput::ok(self.text.clone())))
        }
    }

    #[test]
    fn multiple_dynamic_sources_dedupe_and_order() {
        let mut reg = ToolRegistry::new();
        reg.add_dynamic(Arc::new(FakeSource {
            name: "shared".into(),
            text: "first".into(),
        }));
        reg.add_dynamic(Arc::new(FakeSource {
            name: "shared".into(),
            text: "second".into(),
        }));
        reg.add_dynamic(Arc::new(FakeSource {
            name: "only_second".into(),
            text: "x".into(),
        }));

        assert_eq!(reg.dynamic_source_count(), 3);
        assert_eq!(reg.names(), vec!["shared", "only_second"]);
        assert_eq!(reg.len(), 2);
        let specs = reg.specs();
        assert_eq!(specs.len(), 2);
        assert!(matches!(
            specs[0].source,
            lumen_core::models::ToolSource::Mcp { .. }
        ));
    }

    #[tokio::test]
    async fn first_dynamic_source_wins() {
        let mut reg = ToolRegistry::new();
        reg.add_dynamic(Arc::new(FakeSource {
            name: "shared".into(),
            text: "first".into(),
        }));
        reg.add_dynamic(Arc::new(FakeSource {
            name: "shared".into(),
            text: "second".into(),
        }));
        let store = lumen_store::Store::open(std::path::Path::new(":memory:")).expect("内存库");
        let config = lumen_core::config::AppConfig::resolve(None, None).expect("配置");
        let ctx = ToolContext::new(store, config, "s_test");
        let out = reg
            .call(&ctx, "shared", serde_json::json!({}))
            .await
            .expect("调用成功");
        assert_eq!(out.content, "first");
    }
}
