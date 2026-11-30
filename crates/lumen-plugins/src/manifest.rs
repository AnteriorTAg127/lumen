//! `plugin.toml` 解析与校验。
//!
//! 一个插件目录至少包含：
//!
//! ```text
//! my-plugin/
//!   plugin.toml   # 清单
//!   my.wasm       # wasm 产物（文件名由 `wasm` 字段指定）
//! ```
//!
//! 清单字段：
//!
//! | 字段 | 必填 | 说明 |
//! | --- | --- | --- |
//! | `id` | 是 | 插件唯一 ID，`[A-Za-z0-9_-]`，≤ 64 字符，同时用作目录名 |
//! | `name` | 是 | 展示名 |
//! | `version` | 是 | 合法 semver |
//! | `description` | 否 | 简介 |
//! | `author` | 否 | 作者 |
//! | `homepage` | 否 | 主页 |
//! | `repository` | 否 | 源码仓库地址（市场条目据此展示来源） |
//! | `license` | 否 | 许可证短名，如 `MIT` |
//! | `min_lumen` | 否 | 需要的最低 Lumen 版本（semver）；宿主更低时拒绝加载 |
//! | `wasm` | 是 | 相对 `plugin.toml` 的 wasm 文件，必须以 `.wasm` 结尾，禁止绝对路径 / `..` |
//! | `permissions` | 否 | 允许的宿主能力：`kv` / `time` / `http` / `log` |
//! | `[[tools]]` | 否 | 工具声明，见 [`PluginToolDecl`] |
//! | `[[config]]` | 否 | 用户可配置项，见 [`PluginConfigField`]。宿主按它生成表单、校验取值 |
//! | `[[pages]]` | 否 | 插件自带页面，见 [`PluginPageDecl`]。宿主用 sandbox iframe 打开 |
//! | `[[hooks]]` | 否 | 订阅的宿主钩子，见 [`PluginHookDecl`]。宿主在工具调用前后回调，见 [`crate::hooks`] |
//! | `[dependencies]` | 否 | 依赖的其它插件：键是插件 id，值是版本约束（`*` / `>=1.2.3` / `=1.2.3`） |
//!
//! `[dependencies]` 只声明「我需要谁」，宿主负责算安装顺序、拦住缺失依赖、发现环：
//!
//! ```toml
//! [dependencies]
//! base-tools = ">=0.2.0"   # 不低于 0.2.0
//! other = "*"              # 装了就行
//! exact = "=1.2.3"         # 正好这一版
//! ```
//!
//! `[[config]]` 借鉴 AstrBot 的 `_conf_schema.json`：插件声明、宿主渲染并校验，用户不碰代码。
//!
//! ```toml
//! [[config]]
//! key = "api_key"
//! kind = "string"
//! label = "API Key"
//! secret = true
//!
//! [[config]]
//! key = "mode"
//! kind = "select"
//! default = "fast"
//! options = ["fast", "thorough"]
//! ```

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use lumen_core::models::{ToolSource, ToolSpec};
use lumen_core::{Error, Result};

/// `plugin.toml` 最大字节数（防止误把大文件当清单读进内存）。
pub const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

/// 插件 ID / 工具名最大长度。
pub const MAX_NAME_LEN: usize = 64;

/// 单个插件允许声明的页面数量上限。
pub const MAX_PAGES: usize = 8;

/// 单个页面允许声明多少个动作（可调用的只读工具）。
pub const MAX_PAGE_ACTIONS: usize = 8;

/// 单个插件页面 html 的最大字节数。
pub const MAX_PAGE_BYTES: u64 = 512 * 1024;

/// 单个插件允许声明的工具数量上限。
pub const MAX_TOOLS: usize = 64;

/// 单个插件允许声明的钩子数量上限。
pub const MAX_HOOKS: usize = 4;

/// 单个插件允许声明的斜杠指令上限。
pub const MAX_COMMANDS: usize = 16;

/// 指令名长度上限（不含前导 `/`）。
pub const MAX_COMMAND_NAME_LEN: usize = 32;

/// 单条指令允许声明的参数名数量上限。
pub const MAX_COMMAND_ARGS: usize = 8;

/// 单个参数名的长度上限（含首字母）。
pub const MAX_COMMAND_ARG_NAME_LEN: usize = 24;

/// 单个插件允许声明的依赖数量上限。
pub const MAX_DEPENDENCIES: usize = 16;

/// 工具声明。
///
/// `parameters` 在 TOML 里用内联表书写，最终被解析成 JSON Schema：
///
/// ```toml
/// parameters = { type = "object", properties = { name = { type = "string" } }, required = ["name"] }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginToolDecl {
    /// 工具名（同一插件内唯一，`[A-Za-z0-9_.-]`，≤ 64）。
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// JSON Schema。缺省为空对象 schema。
    #[serde(default = "default_parameters")]
    pub parameters: Value,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub dangerous: bool,
}

fn default_parameters() -> Value {
    json!({ "type": "object", "properties": {} })
}

impl PluginToolDecl {
    /// 转成内核的 [`ToolSpec`]，并把来源标记为插件。
    pub fn to_spec(&self, plugin_id: &str, plugin_name: &str) -> ToolSpec {
        ToolSpec {
            name: self.name.clone(),
            description: self.description.clone(),
            parameters: self.parameters.clone(),
            read_only: self.read_only,
            dangerous: self.dangerous,
            source: ToolSource::Plugin {
                plugin_id: plugin_id.to_string(),
                plugin_name: plugin_name.to_string(),
            },
        }
    }
}

/// `plugin.toml` 的完整结构。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    /// 源码仓库（市场条目的来源，便于用户核对）。
    #[serde(default)]
    pub repository: Option<String>,
    /// 许可证标识（SPDX 短名，如 `MIT`）。
    #[serde(default)]
    pub license: Option<String>,
    /// 需要的最低 Lumen 版本；宿主低于它时拒绝加载。
    #[serde(default)]
    pub min_lumen: Option<String>,
    /// 相对 `plugin.toml` 的 wasm 文件。
    pub wasm: String,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub tools: Vec<PluginToolDecl>,
    /// 用户可配置项。宿主据此渲染表单并在保存时校验。
    #[serde(default)]
    pub config: Vec<PluginConfigField>,
    /// 插件自带的页面（AstrBot 的 plugin pages）：宿主用 sandbox iframe 打开。
    #[serde(default)]
    pub pages: Vec<PluginPageDecl>,
    /// 订阅的宿主钩子（AstrBot 事件模型的最小对等物）：
    /// `tool.before` / `tool.after` / `turn.before` / `turn.after`。
    #[serde(default)]
    pub hooks: Vec<PluginHookDecl>,
    /// 斜杠指令（AstrBot「Star 注册命令」的最小对等物）：
    /// 用户发 `/name 参数` 时宿主直接调 `tool`，一个模型请求都不发。
    #[serde(default)]
    pub commands: Vec<PluginCommandDecl>,
    /// 需要哪些别的插件：键是插件 id，值是版本约束。
    ///
    /// 只接受三种形状：`*`、`>=1.2.3`、`=1.2.3`。宿主据此算安装顺序
    /// （[`crate::registry::resolve_order`]）、拦住缺失依赖、发现环。
    #[serde(default)]
    pub dependencies: BTreeMap<String, String>,
}

/// 钩子声明。
///
/// ```toml
/// [[hooks]]
/// name = "tool.before"   # tool.before | tool.after | turn.before | turn.after
/// description = "工作目录外的写入一律拒绝"   # 可选，≤200 字符，市场/插件页直接展示
/// kind = "gate"                             # gate | notify，缺省按钩子点推导
/// reads = ["tool.name", "tool.args"]        # 能拿到什么（声明面，不是安全边界）
/// writes = []                               # 能改什么（目前只有 turn.before 能写 note）
/// ```
///
/// 同名钩子允许多个插件同时订阅：宿主按插件 id 字典序依次回调。
/// `tool.before` 遇到第一个 `deny` 立即短路；`turn.before` 只取每个插件的 `note`（最多 4 条）。
///
/// 后四个字段都是**可选声明**，老清单不带它们照样加载。它们的作用是让用户在安装前
/// 就知道这个钩子会干什么、能拿到什么、能不能拦；`kind` 不改变宿主行为——能不能拦
/// 始终由 [`crate::hooks::HookPoint::can_deny`] 说了算，声明与能力不符只会被 lint 与
/// 加载日志指出来。契约见 `docs/features/plugin-hook-contract.md`。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginHookDecl {
    /// 钩子名，必须在白名单内（见 [`crate::hooks::HookPoint`]）。
    pub name: String,
    /// 人读的一句话：它做什么。市场条目与插件页直接展示。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// `gate`（会拦截）/ `notify`（只通知）。缺省按钩子点推导。
    ///
    /// 只是**声明**：宿主仍按钩子点决定是否采纳返回值，声明写错不会让 `tool.after`
    /// 突然拦得住调用，只会被 lint 与加载日志标出来。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// 这个钩子能读到的 payload 字段（白名单见 [`crate::hooks::HOOK_FIELDS`]）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<String>,
    /// 这个钩子能改写的宿主状态。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub writes: Vec<String>,
}

/// `[[hooks]] description` 的最大字符数（按 `char` 计）。
///
/// 市场条目一行放不下一段话：200 字符够写「做什么 + 什么条件下拦」，再长就该进 README。
pub const MAX_HOOK_DESCRIPTION_LEN: usize = 200;

impl PluginHookDecl {
    /// 作者声明的 `kind`（去空白、转小写）；没写或写空视为没声明。
    pub fn declared_kind(&self) -> Option<String> {
        let kind = self
            .kind
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if kind.is_empty() {
            None
        } else {
            Some(kind)
        }
    }

    /// 声明对应的钩子点；名字不在白名单里时返回 `None`（校验层会先报错）。
    pub fn point(&self) -> Option<crate::hooks::HookPoint> {
        crate::hooks::HookPoint::parse(&self.name)
    }

    /// **实际**能力：按钩子点推导，不看声明。
    pub fn effective_kind(&self) -> &'static str {
        self.point().map(|p| p.kind()).unwrap_or("notify")
    }

    /// 声明的 `kind` 与钩子点的实际能力不符时的说法。
    pub fn kind_mismatch(&self) -> Option<String> {
        let declared = self.declared_kind()?;
        let point = self.point()?;
        if declared == point.kind() {
            return None;
        }
        let consequence = if point.can_deny() {
            "宿主会采纳它的 deny"
        } else {
            "它的返回值被忽略"
        };
        Some(format!(
            "钩子 `{}` 声明 kind = \"{declared}\"，但这个点的实际能力是 `{}`（{consequence}）；改成 \"{}\" 或删掉这个字段",
            self.name.trim(),
            point.kind(),
            point.kind()
        ))
    }

    /// `reads` / `writes` 里根本不存在的字段名，逐条给一句人话。
    ///
    /// 这是**错误**级：裁剪会把它们当「没有声明」，插件以为自己读得到、实际拿到的是
    /// 一个不带这个键的载荷——发布前就该拦住，不该留到运行时才发现。
    pub fn field_errors(&self) -> Vec<String> {
        let mut errors = Vec::new();
        for (label, fields) in [("reads", &self.reads), ("writes", &self.writes)] {
            for field in fields {
                let field = field.trim();
                if field.is_empty() || crate::hooks::field_known(field) {
                    continue;
                }
                errors.push(format!(
                    "钩子 `{}` 的 {label} 里有未知字段 `{field}`；可用 {}",
                    self.name.trim(),
                    crate::hooks::HOOK_FIELDS.join(" / ")
                ));
            }
        }
        errors
    }

    /// `reads` / `writes` 里写对名字、但这个点读不到 / 写不了的字段（**警告**级）。
    ///
    /// 字段名是合法的，只是声明超出了钩子点的能力：不影响加载（`warnings()` 会把这些
    /// 和 [`Self::field_errors`] 一起列出来），运行时按「读不到」处理。
    pub fn field_warnings(&self) -> Vec<String> {
        let mut notes = Vec::new();
        let Some(point) = self.point() else {
            return notes;
        };
        let available = point.reads();
        for field in &self.reads {
            let field = field.trim();
            if field.is_empty() || !crate::hooks::field_known(field) {
                continue;
            }
            if !available.contains(&field) && !crate::hooks::ALWAYS_READS.contains(&field) {
                notes.push(format!(
                    "钩子 `{}` 读不到 `{field}`：这个点只带 {}",
                    self.name.trim(),
                    available.join(" / ")
                ));
            }
        }
        for field in &self.writes {
            let field = field.trim();
            if field.is_empty() || !crate::hooks::field_known(field) {
                continue;
            }
            if !point.writes().contains(&field) {
                let hint = if point.writes().is_empty() {
                    format!("{} 的返回值被丢弃，改不了任何东西", self.name.trim())
                } else {
                    format!("这个点只能写 {}", point.writes().join(" / "))
                };
                notes.push(format!(
                    "钩子 `{}` 写不了 `{field}`：{hint}",
                    self.name.trim()
                ));
            }
        }
        notes
    }

    /// `reads` / `writes` 的全部字段问题（错误在前、警告在后），按声明顺序。
    ///
    /// 加载日志用它：未知字段会让裁剪静默丢键，所以即便只是日志也要说出来。
    pub fn field_notes(&self) -> Vec<String> {
        let mut notes = self.field_errors();
        notes.extend(self.field_warnings());
        notes
    }

    /// 这个钩子声明的全部问题（kind 不符 + 字段超能力），按声明顺序。
    pub fn warnings(&self) -> Vec<String> {
        let mut warnings = self.kind_mismatch().into_iter().collect::<Vec<_>>();
        warnings.extend(self.field_notes());
        warnings
    }
}

/// 斜杠指令声明（AstrBot「Star 注册命令」的对等物）。
///
/// ```toml
/// [[commands]]
/// name = "hello"          # `/hello 世界`
/// description = "打个招呼"
/// tool = "hello_greet"    # 必须是本插件 [[tools]] 里声明过的工具
/// args = ["env"]          # 可选：按位置把词映射成具名入参
/// ```
///
/// 命中后宿主直接执行 `tool`，**不调用模型**。
///
/// 没声明 `args` 时保持旧契约：参数以
/// `{"text": "<args 原文>", "args": ["<按空白切分的词>"]}` 传给工具，怎么解释由插件决定。
///
/// 声明了 `args` 时按位置映射：`/deploy staging 2` →
/// `{"env": "staging", "replicas": "2", "args": ["staging", "2"], "raw": "staging 2"}`；
/// 参数不够则不调用工具，回合层直接回 [`crate::host::usage_line`]。
/// 指令名在宿主侧全局唯一：重名按插件 id 字典序先到先得。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginCommandDecl {
    /// 指令名（不含 `/`）：`^[a-z][a-z0-9_-]{0,31}$`，插件内唯一。
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// 命中的工具名，必须在本插件的 `[[tools]]` 里声明过。
    pub tool: String,
    /// 参数名（顺序即位置）：`^[a-z][a-z0-9_]{0,23}$`，最多 8 个、不能重复。
    ///
    /// 缺省为空数组，表示「不解析位置，整段原文交给插件」。
    #[serde(default)]
    pub args: Vec<String>,
}

impl PluginCommandDecl {
    /// 参数占位串：`<env> <replicas>`；没声明参数时是空串。
    pub fn placeholders(&self) -> String {
        self.args
            .iter()
            .map(|arg| format!(" <{}>", arg.trim()))
            .collect()
    }

    /// 调用形状：`/deploy <env> <replicas>`（不含说明）。
    pub fn invocation(&self) -> String {
        format!("/{}{}", self.name.trim(), self.placeholders())
    }

    /// 命令行的展示行：`/name <env> <replicas> — description`。
    pub fn display(&self) -> String {
        let invocation = self.invocation();
        if self.description.trim().is_empty() {
            invocation
        } else {
            format!("{invocation} — {}", self.description.trim())
        }
    }
}

/// 插件页面声明。
///
/// 页面是插件目录里的一个 html 文件，由宿主以 `sandbox="allow-scripts"` 的 iframe 打开：
/// 它能画自己的界面、通过 `postMessage` 向宿主索取只读数据，但拿不到宿主 DOM、Cookie 或 API。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginPageDecl {
    /// 页面标识，`[A-Za-z0-9_-]`，插件内唯一；也是 URL 的最后一段。
    pub name: String,
    /// 展示标题。
    pub title: String,
    /// 相对 `plugin.toml` 的 html 文件，必须以 `.html` 结尾，禁止绝对路径 / `..`。
    pub entry: String,
    /// 页面可以调用的动作：本插件已声明的工具名，只读与否都行。
    ///
    /// 只读工具直接执行；会改动机器的工具必须先由**宿主界面**二次确认，条目必须同时写进
    /// [`confirm`](Self::confirm)，否则清单校验失败。这里列不出来的工具，页面就算在
    /// `postMessage` 里点名也会被宿主与 API 拒绝。旧清单没有这个键，按空数组处理。
    #[serde(default)]
    pub actions: Vec<String>,
    /// `actions` 中需要二次确认的工具名子集。
    ///
    /// 只读工具不需要确认；非只读工具必须列在这里，否则清单硬错误。确认发生在宿主界面，
    /// 不是插件页面自己——iframe 里的「已确认」不算数。
    #[serde(default)]
    pub confirm: Vec<String>,
}

/// 插件配置项声明（AstrBot `_conf_schema.json` 的最小对等物）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginConfigField {
    /// 配置键，`[A-Za-z0-9_.-]`，插件内唯一。
    pub key: String,
    /// 控件类型，取值见 [`CONFIG_KINDS`]。
    ///
    /// 也接受 `type`（AstrBot 的 `_conf_schema.json` 用这个名字）。
    #[serde(alias = "type")]
    pub kind: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// 默认值；缺省按类型取空值。
    #[serde(default)]
    pub default: Value,
    /// `select` 的候选值。
    #[serde(default)]
    pub options: Vec<String>,
    /// 密钥类字段：读接口不回显，只回 `hasValue`。
    #[serde(default)]
    pub secret: bool,
    /// `text`：字符上限（按 `char` 计）。缺省 [`DEFAULT_TEXT_MAX_CHARS`]，硬上限
    /// [`MAX_TEXT_MAX_CHARS`]。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_chars: Option<usize>,
    /// `json`：序列化成 JSON 文本后的字节上限。缺省 [`DEFAULT_JSON_MAX_BYTES`]，
    /// 硬上限 [`MAX_JSON_MAX_BYTES`]。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<usize>,
    /// `int` / `float`：下界（含）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<Value>,
    /// `int` / `float`：上界（含）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<Value>,
}

/// 允许的控件类型。
///
/// | kind | 值形态 | 额外声明 |
/// | --- | --- | --- |
/// | `string` | 字符串 | — |
/// | `text` | 多行字符串 | `max_chars` |
/// | `number` | 任意数字 | — |
/// | `int` | `i64` | `min` / `max` |
/// | `float` | `f64`（整数输入也收） | `min` / `max` |
/// | `boolean` | 布尔 | — |
/// | `select` | `options` 之一 | `options` |
/// | `json` | 对象或数组 | `max_bytes` |
/// | `dict` | 只有对象（`json` 的受限别名，AstrBot 写法） | `max_bytes` |
/// | `list` | 只有数组（`json` 的受限别名，AstrBot 写法） | `max_bytes` |
/// | `file` | 插件目录内的相对路径 | — |
///
/// `dict` / `list` 不是独立的存储类型：落盘、注入 ABI、字节上限都走 `json` 那一套，
/// 只多一条「顶层形态」的约束（`dict` 只收对象、`list` 只收数组）。名字是 AstrBot
/// `_conf_schema.json` 的叫法，从那边抄清单的人会直接写它们。
///
/// 解析后 [`PluginConfigField::kind`] **保留声明名**（`"dict"` / `"list"` 不会被改写成
/// `"json"`）：界面和 `GET .../config` 才能说清「dict / list（AstrBot 兼容写法）」，
/// 而不是把它显示成 `json`。
pub const CONFIG_KINDS: [&str; 11] = [
    "string", "text", "number", "int", "float", "boolean", "select", "json", "dict", "list", "file",
];
/// 单个插件允许声明的配置项上限。
pub const MAX_CONFIG_FIELDS: usize = 32;
/// `text` 未声明 `max_chars` 时的默认字符上限。
pub const DEFAULT_TEXT_MAX_CHARS: usize = 8_000;
/// `text` 的 `max_chars` 硬上限。
pub const MAX_TEXT_MAX_CHARS: usize = 20_000;
/// `json` 未声明 `max_bytes` 时的默认字节上限。
pub const DEFAULT_JSON_MAX_BYTES: usize = 16 * 1024;
/// `json` 的 `max_bytes` 硬上限。
pub const MAX_JSON_MAX_BYTES: usize = 64 * 1024;
/// `file` 指向的文件大小上限（2 MiB，和插件页面同一量级）。
pub const MAX_CONFIG_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// 取值的中文类型名，用于「收到 X」这类错误文案。
pub fn value_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "空值",
        Value::Bool(_) => "布尔值",
        Value::Number(number) if number.is_f64() => "浮点数",
        Value::Number(_) => "整数",
        Value::String(_) => "字符串",
        Value::Array(_) => "数组",
        Value::Object(_) => "对象",
    }
}

impl PluginConfigField {
    /// 展示名：优先 `label`，否则用 key。
    pub fn display(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.key)
    }

    /// 控件类型的中文名（用于错误文案与界面提示）。
    ///
    /// ASCII 开头的标签（`json（对象或数组）`、`select 的候选值之一`）前面留一个空格，
    /// 让「需要 json（对象或数组）」读起来不挤；中文标签（`整数`）紧贴动词。
    pub fn kind_label(&self) -> String {
        let mut label = match self.kind.as_str() {
            "string" => "字符串".to_string(),
            "text" => "多行字符串".to_string(),
            "number" => "数字".to_string(),
            "int" => "整数".to_string(),
            "float" => "浮点数".to_string(),
            "boolean" => "布尔值 true/false".to_string(),
            "select" => format!("select 的候选值之一（{}）", self.options.join(" / ")),
            "json" => "json（对象或数组）".to_string(),
            // `dict` / `list` 保留声明名：错误文案说的是清单里真正写的那个词。
            "dict" => "dict（JSON 对象）".to_string(),
            "list" => "list（JSON 数组）".to_string(),
            "file" => "插件目录内的相对路径".to_string(),
            other => format!("`{other}`"),
        };
        if label.starts_with(|c: char| c.is_ascii_alphanumeric()) {
            label.insert(0, ' ');
        }
        label
    }

    /// `text` 生效的字符上限：声明的 `max_chars`，缺省 8000，最多 20000。
    pub fn text_limit(&self) -> usize {
        self.max_chars
            .unwrap_or(DEFAULT_TEXT_MAX_CHARS)
            .min(MAX_TEXT_MAX_CHARS)
    }

    /// `json` / `dict` / `list` 生效的字节上限：声明的 `max_bytes`，缺省 16 KiB，最多 64 KiB。
    pub fn json_limit(&self) -> usize {
        self.max_bytes
            .unwrap_or(DEFAULT_JSON_MAX_BYTES)
            .min(MAX_JSON_MAX_BYTES)
    }

    /// 是不是 `json` 家族（`json` 本体或它的两个受限别名 `dict` / `list`）。
    ///
    /// 三者共用同一套存储、字节上限与控件；区别只在顶层形态（见 [`Self::check`]）。
    pub fn is_json_family(&self) -> bool {
        matches!(self.kind.as_str(), "json" | "dict" | "list")
    }

    /// 该字段的默认值（没有就按类型给空值）。
    ///
    /// `int` / `float` 是 0（落在声明的 `min`/`max` 里），`json` / `dict` 是 `{}`、
    /// `list` 是 `[]`，`text` / `file` 是空串（= 没填 / 没选文件）。
    pub fn default_value(&self) -> Value {
        if !self.default.is_null() {
            // 声明的默认值优先。`json` 写坏了（不是对象/数组）降级成 `{}`，
            // 让清单还能加载、`lumen plugin lint` 去给 Warning；`dict` / `list` 是
            // 受限别名，"声明什么形态就只收什么形态"正是它们的用处，所以默认值
            // 写错在清单校验阶段（`declaration_error`）就是硬错误，不降级。
            if self.kind == "json" && self.check(&self.default).is_err() {
                return json!({});
            }
            return self.default.clone();
        }
        match self.kind.as_str() {
            "number" => json!(0),
            "int" => json!(self.clamped_int()),
            "float" => json!(self.clamped_float()),
            "json" | "dict" => json!({}),
            "list" => json!([]),
            "boolean" => json!(false),
            "select" => self
                .options
                .first()
                .map(|v| json!(v))
                .unwrap_or_else(|| json!("")),
            // string / text / file：空串表示没填、没选文件。
            _ => json!(""),
        }
    }

    /// 声明自洽性：`min`/`max` 的形状与大小、`max_chars`/`max_bytes` 的硬上限。
    ///
    /// 返回一句可直接拼在「插件 `id` 的」后面的问题描述；`None` 表示声明没问题。
    pub fn declaration_error(&self) -> Option<String> {
        let key = &self.key;
        match self.kind.as_str() {
            "text" => {
                let max = self.max_chars?;
                if max == 0 || max > MAX_TEXT_MAX_CHARS {
                    return Some(format!(
                        "配置项 `{key}` 的 `max_chars` 是 {max}，必须在 1..={MAX_TEXT_MAX_CHARS} 之间"
                    ));
                }
            }
            "json" | "dict" | "list" => {
                if let Some(max) = self.max_bytes {
                    if max == 0 || max > MAX_JSON_MAX_BYTES {
                        return Some(format!(
                            "配置项 `{key}` 的 `max_bytes` 是 {max}，必须在 1..={MAX_JSON_MAX_BYTES} 之间"
                        ));
                    }
                }
                // `dict` / `list` 的默认值必须符合各自的顶层形态。`json` 写坏了会降级
                // 成 `{}` 并只给 lint Warning，这两个别名不降级——它们的全部意义就是
                // 「声明什么形态就只收什么形态」，默认值不合形在声明期就得拦下。
                if self.kind != "json" && !self.default.is_null() {
                    let shape_ok = if self.kind == "dict" {
                        self.default.is_object()
                    } else {
                        self.default.is_array()
                    };
                    if !shape_ok {
                        return Some(format!(
                            "配置项 `{key}` 的默认值需要{}，收到{}",
                            self.kind_label(),
                            value_kind(&self.default)
                        ));
                    }
                }
            }
            "int" | "float" => {
                let noun = if self.kind == "int" {
                    "整数"
                } else {
                    "数字"
                };
                let mut bounds = Vec::new();
                for (name, bound) in [("min", &self.min), ("max", &self.max)] {
                    let Some(value) = bound else { continue };
                    let Some(number) = self.bound_value(value) else {
                        return Some(format!(
                            "配置项 `{key}` 的 `{name}` 必须是{noun}，现在是 {value}"
                        ));
                    };
                    bounds.push(number);
                }
                if bounds.len() == 2 && bounds[0] > bounds[1] {
                    let min = self.min.as_ref().map(Value::to_string).unwrap_or_default();
                    let max = self.max.as_ref().map(Value::to_string).unwrap_or_default();
                    return Some(format!(
                        "配置项 `{key}` 的 `min`（{min}）比 `max`（{max}）大"
                    ));
                }
            }
            _ => {}
        }
        None
    }

    /// 校验一个用户取值（不带插件目录：`file` 只做形状校验）。
    pub fn check(&self, value: &Value) -> Result<()> {
        self.check_with_dir(value, None)
    }

    /// 校验一个用户取值，`dir` 是插件目录。
    ///
    /// 比 [`Self::check`] 多查 `file` 字段：文件存在、是文件、规范化后仍在插件目录内、
    /// 不超过 [`MAX_CONFIG_FILE_BYTES`]。
    pub fn check_in(&self, dir: &Path, value: &Value) -> Result<()> {
        self.check_with_dir(value, Some(dir))
    }

    /// 把一个通过校验的取值归一化后再落盘：`float` 统一按 f64 存（`3` 存成 `3.0`）。
    pub fn normalize(&self, value: &Value) -> Value {
        if self.kind == "float" {
            if let Some(number) = value.as_f64() {
                return json!(number);
            }
        }
        value.clone()
    }

    fn check_with_dir(&self, value: &Value, dir: Option<&Path>) -> Result<()> {
        let key = &self.key;
        match self.kind.as_str() {
            "string" => {
                if !value.is_string() {
                    return Err(self.type_error(value));
                }
            }
            "text" => {
                let Some(text) = value.as_str() else {
                    return Err(self.type_error(value));
                };
                let chars = text.chars().count();
                let limit = self.text_limit();
                if chars > limit {
                    return Err(Error::bad_request(format!(
                        "配置项 `{key}` 有 {chars} 个字符，超过上限 {limit}（`max_chars` 最 {MAX_TEXT_MAX_CHARS}）"
                    )));
                }
            }
            "number" => {
                if !value.is_number() {
                    return Err(self.type_error(value));
                }
            }
            "int" => {
                let Some(number) = value.as_i64() else {
                    return Err(self.type_error(value));
                };
                let too_small = self
                    .min
                    .as_ref()
                    .and_then(Value::as_i64)
                    .is_some_and(|min| number < min);
                let too_big = self
                    .max
                    .as_ref()
                    .and_then(Value::as_i64)
                    .is_some_and(|max| number > max);
                if too_small || too_big {
                    return Err(Error::bad_request(format!(
                        "配置项 `{key}` 需要{}，收到 {number}",
                        self.bounds_text("整数")
                    )));
                }
            }
            "float" => {
                let Some(number) = value.as_f64() else {
                    return Err(self.type_error(value));
                };
                if !number.is_finite() {
                    return Err(self.type_error(value));
                }
                let too_small = self
                    .min
                    .as_ref()
                    .and_then(Value::as_f64)
                    .is_some_and(|min| number < min);
                let too_big = self
                    .max
                    .as_ref()
                    .and_then(Value::as_f64)
                    .is_some_and(|max| number > max);
                if too_small || too_big {
                    return Err(Error::bad_request(format!(
                        "配置项 `{key}` 需要{}，收到 {number}",
                        self.bounds_text("数字")
                    )));
                }
            }
            "boolean" => {
                if !value.is_boolean() {
                    return Err(self.type_error(value));
                }
            }
            "select" => {
                let hit = value
                    .as_str()
                    .is_some_and(|v| self.options.iter().any(|o| o == v));
                if !hit {
                    return Err(self.type_error(value));
                }
            }
            "json" | "dict" | "list" => {
                // 三者共用存储和字节上限，只有顶层形态不同：`dict` 只收对象、
                // `list` 只收数组（这正是它们相对 `json` 的用处），`json` 两种都收。
                self.check_json(value)?;
            }
            "file" => {
                let Some(raw) = value.as_str() else {
                    return Err(self.type_error(value));
                };
                self.check_relative_path(raw)?;
                if let Some(dir) = dir {
                    self.check_file_in(dir, raw)?;
                }
            }
            other => {
                return Err(Error::bad_request(format!(
                    "配置项 `{key}` 的 kind `{other}` 不受支持"
                )))
            }
        }
        Ok(())
    }

    /// `json` / `dict` / `list` 的取值校验：先看顶层形态，再量序列化后的字节数。
    ///
    /// `dict` 只收对象、`list` 只收数组，`json` 两种都收——这三条共用 `max_bytes`
    /// （缺省 16 KiB、硬顶 64 KiB），所以「等价于 json 加顶层形态约束」。
    fn check_json(&self, value: &Value) -> Result<()> {
        let key = &self.key;
        let shape_ok = match self.kind.as_str() {
            "dict" => value.is_object(),
            "list" => value.is_array(),
            _ => value.is_object() || value.is_array(),
        };
        if !shape_ok {
            return Err(self.type_error(value));
        }
        let bytes = serde_json::to_vec(value).map(|raw| raw.len()).unwrap_or(0);
        let limit = self.json_limit();
        if bytes > limit {
            return Err(Error::bad_request(format!(
                "配置项 `{key}` 序列化后 {bytes} 字节，超过上限 {limit}（`max_bytes` 最大 {MAX_JSON_MAX_BYTES}）"
            )));
        }
        Ok(())
    }

    fn type_error(&self, value: &Value) -> Error {
        Error::bad_request(format!(
            "配置项 `{}` 需要{}，收到{}",
            self.key,
            self.kind_label(),
            value_kind(value)
        ))
    }

    /// 「1 到 10 之间的整数」「不小于 1 的整数」…（范围错误文案）。
    fn bounds_text(&self, noun: &str) -> String {
        match (self.min.as_ref(), self.max.as_ref()) {
            (Some(min), Some(max)) => format!(" {min} 到 {max} 之间的{noun}"),
            (Some(min), None) => format!("不小于 {min} 的{noun}"),
            (None, Some(max)) => format!("不大于 {max} 的{noun}"),
            (None, None) => noun.to_string(),
        }
    }

    /// 声明的边界值（`int` 只认整数，`float` 认任意数字）。
    fn bound_value(&self, value: &Value) -> Option<f64> {
        if self.kind == "int" {
            value.as_i64().map(|v| v as f64)
        } else {
            value.as_f64()
        }
    }

    fn clamped_int(&self) -> i64 {
        let mut value = 0i64;
        if let Some(min) = self.min.as_ref().and_then(Value::as_i64) {
            value = value.max(min);
        }
        if let Some(max) = self.max.as_ref().and_then(Value::as_i64) {
            value = value.min(max);
        }
        value
    }

    fn clamped_float(&self) -> f64 {
        let mut value = 0f64;
        if let Some(min) = self.min.as_ref().and_then(Value::as_f64) {
            value = value.max(min);
        }
        if let Some(max) = self.max.as_ref().and_then(Value::as_f64) {
            value = value.min(max);
        }
        value
    }

    /// `file` 的形状检查：原样、相对路径、不含 `..`。空串表示没选文件。
    fn check_relative_path(&self, raw: &str) -> Result<()> {
        let key = &self.key;
        if raw.is_empty() {
            return Ok(());
        }
        if raw.trim() != raw {
            return Err(Error::bad_request(format!(
                "配置项 `{key}` 的路径首尾有空白：`{raw}`"
            )));
        }
        let path = Path::new(raw);
        if path.is_absolute() {
            return Err(Error::bad_request(format!(
                "配置项 `{key}` 需要插件目录内的相对路径，不能用绝对路径：`{raw}`"
            )));
        }
        if path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::Prefix(_)))
        {
            return Err(Error::bad_request(format!(
                "配置项 `{key}` 是相对插件目录的路径，不能包含 `..`：`{raw}`"
            )));
        }
        Ok(())
    }

    /// `file` 的存在性与边界检查（需要插件目录）。
    fn check_file_in(&self, dir: &Path, raw: &str) -> Result<()> {
        if raw.is_empty() {
            return Ok(());
        }
        let key = &self.key;
        let path = dir.join(raw);
        let meta = std::fs::metadata(&path).map_err(|_| {
            Error::bad_request(format!(
                "配置项 `{key}` 指向的文件 `{raw}` 不存在（相对插件目录 `{}`）",
                dir.display()
            ))
        })?;
        if !meta.is_file() {
            return Err(Error::bad_request(format!(
                "配置项 `{key}` 的 `{raw}` 是目录，不是文件"
            )));
        }
        if !path_within(dir, &path) {
            return Err(Error::bad_request(format!(
                "配置项 `{key}` 的 `{raw}` 解析后跑到了插件目录外"
            )));
        }
        if meta.len() > MAX_CONFIG_FILE_BYTES {
            return Err(Error::bad_request(format!(
                "配置项 `{key}` 的文件 `{raw}` 有 {} 字节，超过上限 {MAX_CONFIG_FILE_BYTES}",
                meta.len()
            )));
        }
        Ok(())
    }
}

impl PluginManifest {
    /// 解析并校验清单文本。
    pub fn parse(text: &str) -> Result<Self> {
        let manifest: PluginManifest = toml::from_str(text)
            .map_err(|e| Error::bad_request(format!("解析 plugin.toml 失败: {e}")))?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// 从目录里的 `plugin.toml` 读取。
    pub fn from_dir(dir: &Path) -> Result<Self> {
        let path = dir.join("plugin.toml");
        let meta = std::fs::metadata(&path).map_err(|e| {
            Error::bad_request(format!("读取插件清单 {} 失败: {e}", path.display()))
        })?;
        if meta.len() > MAX_MANIFEST_BYTES {
            return Err(Error::bad_request(format!(
                "插件清单 {} 过大（{} 字节，上限 {}）",
                path.display(),
                meta.len(),
                MAX_MANIFEST_BYTES
            )));
        }
        let text = std::fs::read_to_string(&path)?;
        Self::parse(&text)
    }

    /// 结构 / 安全校验。
    pub fn validate(&self) -> Result<()> {
        validate_ident("插件 id", &self.id)?;
        if self.name.trim().is_empty() {
            return Err(Error::bad_request("plugin.toml 缺少 `name`"));
        }
        semver::Version::parse(self.version.trim()).map_err(|e| {
            Error::bad_request(format!(
                "插件 `{}` 的 version `{}` 不是合法 semver: {e}",
                self.id, self.version
            ))
        })?;
        validate_wasm_file(&self.wasm)?;
        if let Some(min) = self
            .min_lumen
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            semver::Version::parse(min).map_err(|e| {
                Error::bad_request(format!(
                    "插件 `{}` 的 min_lumen `{min}` 不是合法 semver: {e}",
                    self.id
                ))
            })?;
        }
        if self.pages.len() > MAX_PAGES {
            return Err(Error::bad_request(format!(
                "插件 `{}` 声明了 {} 个页面，超过上限 {MAX_PAGES}",
                self.id,
                self.pages.len()
            )));
        }
        let mut page_names = std::collections::BTreeSet::new();
        for page in &self.pages {
            validate_ident("页面名", &page.name)?;
            if page.title.trim().is_empty() {
                return Err(Error::bad_request(format!(
                    "插件 `{}` 的页面 `{}` 缺少 title",
                    self.id, page.name
                )));
            }
            if !page_names.insert(page.name.as_str()) {
                return Err(Error::bad_request(format!(
                    "插件 `{}` 的页面名 `{}` 重复",
                    self.id, page.name
                )));
            }
            validate_page_entry(&page.entry)?;
            if page.actions.len() > MAX_PAGE_ACTIONS {
                return Err(Error::bad_request(format!(
                    "插件 `{}` 的页面 `{}` 声明了 {} 个动作，超过上限 {MAX_PAGE_ACTIONS}",
                    self.id,
                    page.name,
                    page.actions.len()
                )));
            }
            let mut action_names = std::collections::BTreeSet::new();
            for action in &page.actions {
                if action.trim().is_empty() {
                    return Err(Error::bad_request(format!(
                        "插件 `{}` 的页面 `{}` 有一个空的动作名",
                        self.id, page.name
                    )));
                }
                if action.trim() != action {
                    return Err(Error::bad_request(format!(
                        "插件 `{}` 的页面 `{}` 的动作名 `{action}` 首尾不能有空白",
                        self.id, page.name
                    )));
                }
                if !action_names.insert(action.as_str()) {
                    return Err(Error::bad_request(format!(
                        "插件 `{}` 的页面 `{}` 的动作 `{action}` 重复",
                        self.id, page.name
                    )));
                }
                // 动作必须是本插件自己声明过的工具（只读与否分别处理）。
                if !self.tools.iter().any(|tool| tool.name == *action) {
                    return Err(Error::bad_request(format!(
                        "插件 `{}` 的页面 `{}` 的动作 `{action}` 不存在",
                        self.id, page.name
                    )));
                }
            }
            let mut confirm_names = std::collections::BTreeSet::new();
            for name in &page.confirm {
                if name.trim().is_empty() {
                    return Err(Error::bad_request(format!(
                        "插件 `{}` 的页面 `{}` 有一个空的 confirm 条目",
                        self.id, page.name
                    )));
                }
                if name.trim() != name {
                    return Err(Error::bad_request(format!(
                        "插件 `{}` 的页面 `{}` 的 confirm 条目 `{name}` 首尾不能有空白",
                        self.id, page.name
                    )));
                }
                if !confirm_names.insert(name.as_str()) {
                    return Err(Error::bad_request(format!(
                        "插件 `{}` 的页面 `{}` 的 confirm 条目 `{name}` 重复",
                        self.id, page.name
                    )));
                }
                if !action_names.contains(name.as_str()) {
                    return Err(Error::bad_request(format!(
                        "插件 `{}` 的页面 `{}` 的 confirm 条目 `{name}` 不在 actions 里",
                        self.id, page.name
                    )));
                }
            }
            // 会改动机器的动作必须显式列入 confirm：没写就是清单错误，不给默认放行。
            for action in &page.actions {
                let read_only = self
                    .tools
                    .iter()
                    .find(|tool| tool.name == *action)
                    .map(|tool| tool.read_only)
                    .unwrap_or(false);
                if !read_only && !confirm_names.contains(action.as_str()) {
                    return Err(Error::bad_request(format!(
                        "插件 `{}` 的页面 `{}` 的动作 `{action}` 会改动机器，必须同时写进 confirm",
                        self.id, page.name
                    )));
                }
            }
        }
        for (label, value) in [
            ("repository", &self.repository),
            ("homepage", &self.homepage),
        ] {
            if let Some(url) = value.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
                if !(url.starts_with("https://") || url.starts_with("http://")) {
                    return Err(Error::bad_request(format!(
                        "插件 `{}` 的 {label} `{url}` 必须是 http(s) 地址",
                        self.id
                    )));
                }
            }
        }

        if self.tools.len() > MAX_TOOLS {
            return Err(Error::bad_request(format!(
                "插件 `{}` 声明了 {} 个工具，超过上限 {MAX_TOOLS}",
                self.id,
                self.tools.len()
            )));
        }
        let mut seen = std::collections::BTreeSet::new();
        for tool in &self.tools {
            validate_tool_name(&tool.name)?;
            if !seen.insert(tool.name.as_str()) {
                return Err(Error::bad_request(format!(
                    "插件 `{}` 的工具名 `{}` 重复",
                    self.id, tool.name
                )));
            }
            if !tool.parameters.is_object() {
                return Err(Error::bad_request(format!(
                    "插件 `{}` 的工具 `{}` 的 parameters 必须是 JSON Schema 对象",
                    self.id, tool.name
                )));
            }
        }

        if self.commands.len() > MAX_COMMANDS {
            return Err(Error::bad_request(format!(
                "插件 `{}` 声明了 {} 个指令，超过上限 {MAX_COMMANDS}",
                self.id,
                self.commands.len()
            )));
        }
        let mut command_names = std::collections::BTreeSet::new();
        for command in &self.commands {
            validate_command_name(&command.name)?;
            if !command_names.insert(command.name.as_str()) {
                return Err(Error::bad_request(format!(
                    "插件 `{}` 的指令名 `{}` 重复",
                    self.id, command.name
                )));
            }
            if self.tool(&command.tool).is_none() {
                let available: Vec<&str> = self.tools.iter().map(|t| t.name.as_str()).collect();
                return Err(Error::bad_request(format!(
                    "插件 `{}` 的指令 `{}` 指向未声明的工具 `{}`；已声明工具：{}",
                    self.id,
                    command.name,
                    command.tool,
                    available.join("、")
                )));
            }
            if command.args.len() > MAX_COMMAND_ARGS {
                return Err(Error::bad_request(format!(
                    "插件 `{}` 的指令 `{}` 声明了 {} 个参数，超过上限 {MAX_COMMAND_ARGS}",
                    self.id,
                    command.name,
                    command.args.len()
                )));
            }
            let mut arg_names = std::collections::BTreeSet::new();
            for arg in &command.args {
                validate_command_arg_name(&self.id, &command.name, arg)?;
                if !arg_names.insert(arg.as_str()) {
                    return Err(Error::bad_request(format!(
                        "插件 `{}` 的指令 `{}` 的参数名 `{}` 重复",
                        self.id, command.name, arg
                    )));
                }
            }
        }

        if self.hooks.len() > MAX_HOOKS {
            return Err(Error::bad_request(format!(
                "插件 `{}` 声明了 {} 个钩子，超过上限 {MAX_HOOKS}",
                self.id,
                self.hooks.len()
            )));
        }
        let mut hook_names = std::collections::BTreeSet::new();
        for hook in &self.hooks {
            let name = hook.name.trim();
            if crate::hooks::HookPoint::parse(name).is_none() {
                return Err(Error::bad_request(format!(
                    "不支持的钩子 `{name}`；可用 {}",
                    crate::hooks::HookPoint::list()
                )));
            }
            if !hook_names.insert(name) {
                return Err(Error::bad_request(format!(
                    "插件 `{}` 的钩子 `{name}` 重复声明",
                    self.id
                )));
            }
            // description 与 kind 是清单的**硬**约束：写坏就报错，别让市场条目
            // 拿到半截文案。reads/writes 只是声明面，写错走 lint（见 lint.rs）。
            if let Some(description) = hook.description.as_deref() {
                let chars = description.trim().chars().count();
                if chars > MAX_HOOK_DESCRIPTION_LEN {
                    return Err(Error::bad_request(format!(
                        "插件 `{}` 的钩子 `{name}` description 有 {chars} 字符，超过上限 {MAX_HOOK_DESCRIPTION_LEN}",
                        self.id
                    )));
                }
            }
            if let Some(kind) = hook.declared_kind() {
                if !crate::hooks::HOOK_KINDS.contains(&kind.as_str()) {
                    return Err(Error::bad_request(format!(
                        "插件 `{}` 的钩子 `{name}` kind = \"{kind}\" 不认识；可用 {}",
                        self.id,
                        crate::hooks::HOOK_KINDS.join(" / ")
                    )));
                }
            }
        }

        if self.dependencies.len() > MAX_DEPENDENCIES {
            return Err(Error::bad_request(format!(
                "插件 `{}` 声明了 {} 个依赖，超过上限 {MAX_DEPENDENCIES}",
                self.id,
                self.dependencies.len()
            )));
        }
        for (key, constraint) in &self.dependencies {
            check_dependency(&self.id, key, constraint)?;
        }

        if self.config.len() > MAX_CONFIG_FIELDS {
            return Err(Error::bad_request(format!(
                "插件 `{}` 声明了 {} 个配置项，超过上限 {MAX_CONFIG_FIELDS}",
                self.id,
                self.config.len()
            )));
        }
        let mut keys = std::collections::BTreeSet::new();
        for field in &self.config {
            validate_ident("配置项 key", &field.key)?;
            if !keys.insert(field.key.as_str()) {
                return Err(Error::bad_request(format!(
                    "插件 `{}` 的配置项 `{}` 重复",
                    self.id, field.key
                )));
            }
            if !CONFIG_KINDS.contains(&field.kind.as_str()) {
                return Err(Error::bad_request(format!(
                    "插件 `{}` 的配置项 `{}` 的 kind `{}` 无效（可选 {}）",
                    self.id,
                    field.key,
                    field.kind,
                    CONFIG_KINDS.join(" / ")
                )));
            }
            if field.kind == "select" && field.options.is_empty() {
                return Err(Error::bad_request(format!(
                    "插件 `{}` 的配置项 `{}` 是 select，但没有 options",
                    self.id, field.key
                )));
            }
            if let Some(problem) = field.declaration_error() {
                return Err(Error::bad_request(format!(
                    "插件 `{}` 的{problem}",
                    self.id
                )));
            }
            // 默认值自检：`json` 的坏默认值已经降级成 `{}`（lint 会给 Warning），
            // 其余类型写错了在这里就是硬错误。
            field.check(&field.default_value())?;
        }

        for cap in &self.permissions {
            if !crate::abi::Permissions::is_known(cap) {
                tracing::warn!(
                    plugin = %self.id,
                    permission = %cap,
                    "plugin.toml 声明了未知能力，宿主不会授予（已知：kv/time/http/log）"
                );
            }
        }
        Ok(())
    }

    /// wasm 文件的绝对路径（未做规范化，调用方仍需检查越界）。
    pub fn wasm_path(&self, dir: &Path) -> PathBuf {
        dir.join(self.wasm.trim())
    }

    pub fn permissions(&self) -> crate::abi::Permissions {
        crate::abi::Permissions::from_list(self.permissions.iter().cloned())
    }

    /// 全部工具声明转成 [`ToolSpec`]。
    pub fn tool_specs(&self) -> Vec<ToolSpec> {
        self.tools
            .iter()
            .map(|t| t.to_spec(&self.id, &self.name))
            .collect()
    }

    /// 查找工具声明。
    pub fn tool(&self, name: &str) -> Option<&PluginToolDecl> {
        self.tools.iter().find(|t| t.name == name)
    }

    /// 是否订阅了某个钩子（按去空白后的名字比较）。
    pub fn hook_subscribed(&self, hook: &str) -> bool {
        self.hooks.iter().any(|h| h.name.trim() == hook)
    }

    /// 声明的指令（保持清单顺序）。
    pub fn command(&self, name: &str) -> Option<&PluginCommandDecl> {
        self.commands.iter().find(|c| c.name == name)
    }

    /// 声明的指令名（保持清单顺序）。
    pub fn command_names(&self) -> Vec<String> {
        self.commands.iter().map(|c| c.name.clone()).collect()
    }

    /// 声明的钩子名（去空白，保持清单顺序）。
    pub fn hook_names(&self) -> Vec<String> {
        self.hooks
            .iter()
            .map(|h| h.name.trim().to_string())
            .filter(|name| !name.is_empty())
            .collect()
    }

    /// 声明的钩子（按名字查找，比较时去首尾空白）。
    pub fn hook(&self, name: &str) -> Option<&PluginHookDecl> {
        self.hooks.iter().find(|h| h.name.trim() == name.trim())
    }

    /// 钩子声明面本身的问题（kind 与钩子点不符、reads/writes 写超能力）。
    ///
    /// 不阻断加载：声明面写错不会让插件变危险（安全边界是能力授权），只是白写。
    /// 加载时打 warning 日志（`PluginHost::sync_one`），体检时进 [`crate::lint`]
    /// ——其中未知字段在体检里是 Error，因为 0.40 起 `reads` / `writes` 就是裁剪依据。
    pub fn hook_warnings(&self) -> Vec<String> {
        self.hooks.iter().flat_map(|hook| hook.warnings()).collect()
    }

    /// 落库用的 manifest JSON（保留 tools / permissions，供 [`lumen_store::Store::list_plugins`] 回读）。
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// 指令名必须是 `^[a-z][a-z0-9_-]{0,31}$`。
fn validate_command_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(Error::bad_request("指令 name 不能为空"));
    }
    if name.chars().count() > MAX_COMMAND_NAME_LEN {
        return Err(Error::bad_request(format!(
            "指令 name `{name}` 超过 {MAX_COMMAND_NAME_LEN} 个字符"
        )));
    }
    let mut chars = name.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_lowercase()) {
        return Err(Error::bad_request(format!(
            "指令 name `{name}` 必须以小写字母开头"
        )));
    }
    if let Some(bad) =
        chars.find(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_' || *c == '-'))
    {
        return Err(Error::bad_request(format!(
            "指令 name `{name}` 含非法字符 `{bad}`：只允许小写字母、数字、`_`、`-`"
        )));
    }
    Ok(())
}

/// 参数名必须是 `^[a-z][a-z0-9_]{0,23}$`。
fn validate_command_arg_name(plugin_id: &str, command: &str, name: &str) -> Result<()> {
    let prefix = format!("插件 `{plugin_id}` 的指令 `{command}` 的参数名 `{name}`");
    if name.is_empty() {
        return Err(Error::bad_request(format!("{prefix} 不能为空")));
    }
    if name.chars().count() > MAX_COMMAND_ARG_NAME_LEN {
        return Err(Error::bad_request(format!(
            "{prefix} 超过 {MAX_COMMAND_ARG_NAME_LEN} 个字符"
        )));
    }
    let mut chars = name.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_lowercase()) {
        return Err(Error::bad_request(format!("{prefix} 必须以小写字母开头")));
    }
    if let Some(bad) = chars.find(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_'))
    {
        return Err(Error::bad_request(format!(
            "{prefix} 含非法字符 `{bad}`：只允许小写字母、数字、`_`"
        )));
    }
    Ok(())
}

/// 页面入口必须是插件目录内的 `.html` 相对路径。
fn validate_page_entry(entry: &str) -> Result<()> {
    let entry = entry.trim();
    if entry.is_empty() {
        return Err(Error::bad_request("页面 entry 不能为空"));
    }
    if !entry.ends_with(".html") {
        return Err(Error::bad_request(format!(
            "页面 entry `{entry}` 必须以 .html 结尾"
        )));
    }
    let path = Path::new(entry);
    if path.is_absolute() {
        return Err(Error::bad_request(format!(
            "页面 entry `{entry}` 不能是绝对路径"
        )));
    }
    for part in path.components() {
        match part {
            Component::Normal(_) | Component::CurDir => {}
            _ => {
                return Err(Error::bad_request(format!(
                    "页面 entry `{entry}` 不能包含 `..` 或根路径"
                )))
            }
        }
    }
    Ok(())
}

/// 校验一条依赖声明：id 形状、不能依赖自己、版本约束形状。
///
/// 清单校验（[`PluginManifest::validate`]）和 `lumen plugin validate`
/// 的体检规则共用这一份判断，两边文案因此一致。
pub fn check_dependency(plugin_id: &str, key: &str, constraint: &str) -> Result<()> {
    validate_ident("依赖的插件 id", key)?;
    if key.trim() == plugin_id.trim() {
        return Err(Error::bad_request(format!(
            "插件 `{plugin_id}` 不能依赖自己"
        )));
    }
    crate::registry::parse_constraint(constraint)
        .map_err(|err| Error::bad_request(err.message(key.trim())))?;
    Ok(())
}

fn validate_ident(what: &str, id: &str) -> Result<()> {
    let id = id.trim();
    if id.is_empty() {
        return Err(Error::bad_request(format!("{what}不能为空")));
    }
    if id.len() > MAX_NAME_LEN {
        return Err(Error::bad_request(format!(
            "{what} `{id}` 超过 {MAX_NAME_LEN} 字符"
        )));
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(Error::bad_request(format!(
            "{what} `{id}` 只能包含字母、数字、`_`、`-`"
        )));
    }
    Ok(())
}

fn validate_tool_name(name: &str) -> Result<()> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::bad_request("工具名不能为空"));
    }
    if name.len() > MAX_NAME_LEN {
        return Err(Error::bad_request(format!(
            "工具名 `{name}` 超过 {MAX_NAME_LEN} 字符"
        )));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return Err(Error::bad_request(format!(
            "工具名 `{name}` 只能包含字母、数字、`_`、`-`、`.`"
        )));
    }
    Ok(())
}

fn validate_wasm_file(raw: &str) -> Result<()> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(Error::bad_request("plugin.toml 缺少 `wasm` 字段"));
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return Err(Error::bad_request(format!(
            "`wasm` 必须是相对 plugin.toml 的路径，不能是绝对路径：{raw}"
        )));
    }
    for comp in path.components() {
        match comp {
            Component::Normal(_) => {}
            _ => {
                return Err(Error::bad_request(format!(
                    "`wasm` 不能包含 `..` / 根目录等路径段：{raw}"
                )))
            }
        }
    }
    if !raw.to_ascii_lowercase().ends_with(".wasm") {
        return Err(Error::bad_request(format!(
            "`wasm` 必须指向 .wasm 文件：{raw}"
        )));
    }
    Ok(())
}

/// 判断 `target` 是否位于 `root` 内部（用规范化路径比较，避免符号链接逃逸）。
pub fn path_within(root: &Path, target: &Path) -> bool {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let target = match target.canonicalize() {
        Ok(p) => p,
        Err(_) => return false,
    };
    target.starts_with(&root)
}

// ---------------------------------------------------------------------------
// 用户取值：存放与校验
// ---------------------------------------------------------------------------

/// 插件配置目录：`<data_dir>/plugin-config`。
pub fn config_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("plugin-config")
}

/// 读取某个插件已保存的取值（文件不存在视为空）。
pub fn load_values(data_dir: &Path, plugin_id: &str) -> Result<Value> {
    let path = config_dir(data_dir).join(format!("{plugin_id}.json"));
    if !path.is_file() {
        return Ok(json!({}));
    }
    let text = std::fs::read_to_string(&path)?;
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| Error::bad_request(format!("读取插件配置 {} 失败: {e}", path.display())))?;
    Ok(value)
}

/// 按清单校验并落盘，返回合并了默认值的完整取值。
///
/// 写盘成功后会在 `<data>/plugin-config/history/<id>/` 留一份快照（[`crate::config_history`]）；
/// 值没变则不记。快照逻辑放在这里，API / CLI / 导入 / 设备同步就都自动有历史。
pub fn save_values(data_dir: &Path, manifest: &PluginManifest, values: &Value) -> Result<Value> {
    Ok(save_values_with_snapshot(data_dir, None, manifest, values)?.0)
}

/// 同 [`save_values`]，但知道插件目录：`file` 字段会额外校验「存在、是文件、
/// 规范化后仍在插件目录内、不超过 [`MAX_CONFIG_FILE_BYTES`]」。
///
/// 手里有插件目录的调用方（HTTP API）走这个；只剩清单的路径（设备同步、配置回滚）
/// 走 [`save_values`]——那里没有可信目录，不猜、只做形状校验。
pub fn save_values_in(
    data_dir: &Path,
    plugin_dir: &Path,
    manifest: &PluginManifest,
    values: &Value,
) -> Result<Value> {
    Ok(save_values_with_snapshot(data_dir, Some(plugin_dir), manifest, values)?.0)
}

/// 同 [`save_values`]，另外返回本次新快照的 `savedAt`（值没变、没记快照时为 `None`）。
pub(crate) fn save_values_with_snapshot(
    data_dir: &Path,
    plugin_dir: Option<&Path>,
    manifest: &PluginManifest,
    values: &Value,
) -> Result<(Value, Option<String>)> {
    let input = values
        .as_object()
        .ok_or_else(|| Error::bad_request("`values` 必须是对象"))?;
    let mut merged = serde_json::Map::new();
    for field in &manifest.config {
        match input.get(&field.key) {
            Some(value) => {
                match plugin_dir {
                    Some(dir) => field.check_in(dir, value)?,
                    None => field.check(value)?,
                }
                merged.insert(field.key.clone(), field.normalize(value));
            }
            None => {
                merged.insert(field.key.clone(), field.default_value());
            }
        }
    }
    if let Some(unknown) = input
        .keys()
        .find(|key| !manifest.config.iter().any(|field| &field.key == *key))
    {
        return Err(Error::bad_request(format!(
            "插件 `{}` 没有配置项 `{unknown}`",
            manifest.id
        )));
    }

    let dir = config_dir(data_dir);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.json", manifest.id));
    // 「跟上一次比有没有变」按清单视角比较（旧文件缺的键按默认值算），
    // 这样只补默认值不算一次改动；旧文件读坏了也照样能保存修好。
    let previous = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let unchanged = previous
        .map(|previous| normalized_values(manifest, &previous) == merged)
        .unwrap_or(false);
    let tmp = dir.join(format!("{}.json.tmp", manifest.id));
    std::fs::write(
        &tmp,
        serde_json::to_vec_pretty(&Value::Object(merged.clone()))?,
    )?;
    std::fs::rename(&tmp, &path)?;
    let saved_at = if unchanged {
        None
    } else {
        Some(crate::config_history::record_snapshot(
            data_dir,
            &manifest.id,
            &Value::Object(merged.clone()),
        )?)
    };
    Ok((Value::Object(merged), saved_at))
}

/// 把一份取值按清单归一化：缺的键补默认值，清单外的键忽略。
fn normalized_values(manifest: &PluginManifest, values: &Value) -> serde_json::Map<String, Value> {
    let mut normalized = serde_json::Map::new();
    for field in &manifest.config {
        let value = values
            .get(&field.key)
            .cloned()
            .unwrap_or_else(|| field.default_value());
        normalized.insert(field.key.clone(), field.normalize(&value));
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
id = "hello"
name = "Hello 插件"
version = "0.1.0"
description = "示例插件"
author = "Lumen"
homepage = ""
wasm = "hello.wasm"
permissions = ["kv", "time"]

[[tools]]
name = "hello_greet"
description = "向指定名字打招呼"
read_only = true
dangerous = false
parameters = { type = "object", properties = { name = { type = "string", description = "名字" } }, required = ["name"] }
"#;

    #[test]
    fn parses_inline_parameters_as_json_schema() {
        let m = PluginManifest::parse(SAMPLE).expect("清单应可解析");
        assert_eq!(m.id, "hello");
        assert_eq!(m.tools.len(), 1);
        let params = &m.tools[0].parameters;
        assert_eq!(params["type"], "object");
        assert_eq!(params["properties"]["name"]["type"], "string");
        assert_eq!(params["required"][0], "name");
        assert!(m.permissions().allows("kv"));
        assert!(!m.permissions().allows("http"));

        let specs = m.tool_specs();
        match &specs[0].source {
            ToolSource::Plugin { plugin_id, .. } => assert_eq!(plugin_id, "hello"),
            other => panic!("source 应为 Plugin，实际 {other:?}"),
        }
    }

    #[test]
    fn rejects_path_traversal_and_bad_version() {
        let traversal = SAMPLE.replace("wasm = \"hello.wasm\"", "wasm = \"../../etc/passwd.wasm\"");
        assert!(PluginManifest::parse(&traversal).is_err());

        let bad_version = SAMPLE.replace("version = \"0.1.0\"", "version = \"latest\"");
        assert!(PluginManifest::parse(&bad_version).is_err());

        let bad_id = SAMPLE.replace("id = \"hello\"", "id = \"../hello\"");
        assert!(PluginManifest::parse(&bad_id).is_err());
    }
}
