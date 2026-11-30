//! 插件清单体检（lint）：装进去之前先看一眼「会不会白装」。
//!
//! [`PluginManifest::from_dir`](crate::manifest::PluginManifest::from_dir) 只能回答
//! 「清单本身合法吗」——语法、必填、命名冲突、路径越界。它看不见目录里到底有没有
//! 那些文件，也不知道宿主的上限与当前版本。体检补的就是这一段：
//!
//! | 级别 | 规则 | 为什么 |
//! | --- | --- | --- |
//! | Error | wasm 超过 [`MAX_WASM_BYTES`] | 宿主会拒绝实例化，装了也起不来 |
//! | Error | 页面 html 超过 [`MAX_PAGE_BYTES`] | `GET /api/plugins/{id}/pages/{name}` 直接 400 |
//! | Warning | wasm 缺失 / 0 字节 | 多半是打包漏了；装上会 `加载失败` |
//! | Warning | `[[pages]]` 的 entry 不存在 | 界面里会出现一个点开就 404 的入口 |
//! | Warning | `secret` 配置项没有 `description` | 用户不知道该填什么，密钥又不敢乱试 |
//! | Warning | `text` 没声明 `max_chars` | 长提示词可能在界面上被截断 |
//! | Warning | `file` 的默认值指向不存在的文件 | 界面一打开就是个选不中的值 |
//! | Warning | `json` 的默认值不是对象/数组 | 会被当成 `{}`，声明和实际不是一回事 |
//! | Warning | 声明了当前 kind 用不上的 `min`/`max`/`max_chars`/`max_bytes` | 静默忽略最容易踩 |
//! | Warning | `min_lumen` 高于当前宿主 | 装了也不会加载 |
//! | Error | 依赖声明非法 / 依赖自己 / 依赖不满足形状 | 装上去永远 `缺少依赖`，白装 |
//! | Warning | 工具没有 `description` | 模型挑工具全靠它 |
//! | Warning | 钩子没有 `description` | 市场和插件页只能显示名字，看不出它做什么 |
//! | Error | 钩子的 `reads` / `writes` 里有未知字段 | 裁剪按字段名逐字比对：写错等于没声明 |
//! | Warning | 钩子的 `kind` / `reads` / `writes` 与实际能力不符 | 让人以为能拦、能改，实际做不到 |
//! | Warning | 目录里有未声明的 `.wasm` / `.html` | 打包时最容易漏的那一个 |
//!
//! 体检**只读**：不建库、不安装、不改任何文件。所有规则都返回
//! [`LintIssue`]，CLI / HTTP / 前端各自决定怎么展示。
//!
//! ```no_run
//! let report = lumen_plugins::lint::lint_dir(std::path::Path::new("plugins/hello"))?;
//! for issue in &report.issues {
//!     println!("{:?} {} {}", issue.level, issue.field, issue.message);
//! }
//! # Ok::<(), lumen_core::Error>(())
//! ```

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use lumen_core::{Error, Result};

use crate::manifest::{
    path_within, PluginManifest, DEFAULT_TEXT_MAX_CHARS, MAX_CONFIG_FILE_BYTES, MAX_PAGE_BYTES,
};
use crate::runtime::MAX_WASM_BYTES;

/// 当前宿主版本（`min_lumen` 拿它比）。
pub const HOST_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 体检问题的级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LintLevel {
    /// 硬错误：这样装上去一定不好用。
    Error,
    /// 警告：能装、可能能跑，但大概率是打包/声明漏了东西。
    Warning,
}

impl LintLevel {
    /// JSON / CLI 用的短名（`error` / `warning`）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }

    /// 终端标记：错误 `✗`，警告 `⚠`。
    pub fn mark(self) -> &'static str {
        match self {
            Self::Error => "✗",
            Self::Warning => "⚠",
        }
    }
}

/// 一条体检问题。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LintIssue {
    /// 级别。
    pub level: LintLevel,
    /// 出问题的清单字段（`wasm` / `pages.docs.entry` / `config.api_key` …）。
    pub field: String,
    /// 给人看的一句话。
    pub message: String,
}

impl LintIssue {
    pub fn error(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            level: LintLevel::Error,
            field: field.into(),
            message: message.into(),
        }
    }

    pub fn warning(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            level: LintLevel::Warning,
            field: field.into(),
            message: message.into(),
        }
    }
}

/// 一次体检的结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LintReport {
    pub id: String,
    pub version: String,
    pub issues: Vec<LintIssue>,
    pub tool_count: usize,
    pub page_count: usize,
    pub config_count: usize,
}

impl LintReport {
    /// 没有 Error 级问题就算通过（警告不阻断）。
    pub fn ok(&self) -> bool {
        !self
            .issues
            .iter()
            .any(|issue| issue.level == LintLevel::Error)
    }

    /// Error 级问题条数。
    pub fn error_count(&self) -> usize {
        self.issues
            .iter()
            .filter(|issue| issue.level == LintLevel::Error)
            .count()
    }

    /// Warning 级问题条数。
    pub fn warning_count(&self) -> usize {
        self.issues
            .iter()
            .filter(|issue| issue.level == LintLevel::Warning)
            .count()
    }

    /// 人类可读的规模摘要：`2 工具 / 1 页面 / 3 配置项`。
    pub fn summary(&self) -> String {
        format!(
            "{} 工具 / {} 页面 / {} 配置项",
            self.tool_count, self.page_count, self.config_count
        )
    }

    /// HTTP / `--json` 用的形状；`ok` 由 issues 现算，调用方不用自己判断。
    pub fn to_json(&self) -> Value {
        let issues: Vec<Value> = self
            .issues
            .iter()
            .map(|issue| {
                json!({
                    "level": issue.level.as_str(),
                    "field": issue.field,
                    "message": issue.message,
                })
            })
            .collect();
        json!({
            "ok": self.ok(),
            "id": self.id,
            "version": self.version,
            "toolCount": self.tool_count,
            "pageCount": self.page_count,
            "configCount": self.config_count,
            "issues": issues,
        })
    }
}

/// 体检一个插件目录。
///
/// 清单层面的硬错误（语法 / 必填 / 命名冲突 / 路径越界）由
/// [`PluginManifest::from_dir`] 直接返回 `Err`，不再包装成 issue：那一步失败时
/// 连 `id` / `version` 都拿不到，报告没有意义。
pub fn lint_dir(dir: &Path) -> Result<LintReport> {
    if !dir.is_dir() {
        return Err(Error::bad_request(format!("目录不存在：{}", dir.display())));
    }
    let manifest = PluginManifest::from_dir(dir)?;
    Ok(lint_manifest(dir, &manifest))
}

/// 对已经解析好的清单做体检（测试与宿主内复用，省一次读盘）。
pub fn lint_manifest(dir: &Path, manifest: &PluginManifest) -> LintReport {
    let mut issues = Vec::new();
    check_wasm(dir, manifest, &mut issues);
    check_pages(dir, manifest, &mut issues);
    check_secret_docs(manifest, &mut issues);
    check_config_kinds(dir, manifest, &mut issues);
    check_min_lumen(manifest, &mut issues);
    check_dependencies(manifest, &mut issues);
    check_tool_docs(manifest, &mut issues);
    check_hooks(manifest, &mut issues);
    check_stray_files(dir, manifest, &mut issues);
    LintReport {
        id: manifest.id.clone(),
        version: manifest.version.clone(),
        issues,
        tool_count: manifest.tools.len(),
        page_count: manifest.pages.len(),
        config_count: manifest.config.len(),
    }
}

/// ① wasm 必须存在、非空、不超过宿主上限。
fn check_wasm(dir: &Path, manifest: &PluginManifest, issues: &mut Vec<LintIssue>) {
    let wasm = manifest.wasm.trim().to_string();
    match std::fs::metadata(manifest.wasm_path(dir)) {
        Ok(meta) if meta.len() == 0 => issues.push(LintIssue::warning(
            "wasm",
            format!("wasm 文件 `{wasm}` 是 0 字节，装上会加载失败"),
        )),
        Ok(meta) if meta.len() > MAX_WASM_BYTES => issues.push(LintIssue::error(
            "wasm",
            format!(
                "wasm 文件 `{wasm}` 有 {} 字节，超过宿主上限 {} MiB，装不上",
                meta.len(),
                MAX_WASM_BYTES / (1024 * 1024)
            ),
        )),
        Ok(_) => {}
        Err(_) => issues.push(LintIssue::warning(
            "wasm",
            format!("wasm 文件 `{wasm}` 不存在（打包时漏了？）"),
        )),
    }
}

/// ② `[[pages]]` 的 entry 必须存在；存在但超上限是硬错误（接口会 400）。
fn check_pages(dir: &Path, manifest: &PluginManifest, issues: &mut Vec<LintIssue>) {
    for page in &manifest.pages {
        let entry = page.entry.trim();
        let field = format!("pages.{}.entry", page.name);
        match std::fs::metadata(dir.join(entry)) {
            Ok(meta) if meta.len() > MAX_PAGE_BYTES => issues.push(LintIssue::error(
                field,
                format!(
                    "页面 `{}` 的 entry `{entry}` 有 {} 字节，超过 {} KB 上限，宿主会拒绝提供",
                    page.name,
                    meta.len(),
                    MAX_PAGE_BYTES / 1024
                ),
            )),
            Ok(_) => {}
            Err(_) => issues.push(LintIssue::warning(
                field,
                format!("页面 `{}` 的 entry `{entry}` 不存在", page.name),
            )),
        }
    }
}

/// ③ 密钥类配置项没有说明：用户不知道该填什么。
fn check_secret_docs(manifest: &PluginManifest, issues: &mut Vec<LintIssue>) {
    for field in &manifest.config {
        if !field.secret {
            continue;
        }
        let described = field
            .description
            .as_deref()
            .map(str::trim)
            .is_some_and(|text| !text.is_empty());
        if !described {
            issues.push(LintIssue::warning(
                format!("config.{}", field.key),
                format!(
                    "配置项 `{}` 是密钥但没有 description（用户不知道该去哪里取）",
                    field.key
                ),
            ));
        }
    }
}

/// ③b 配置项的取值形态：声明与界面能不能对上。
///
/// 清单校验只管「这些声明自洽吗」；这一段管「装到界面上好不好用」：
/// `text` 没给字符上限、`file` 的默认值在目录里找不到、`json` 的默认值不是
/// 对象/数组、`dict` / `list` 这两个 AstrBot 写法该换成 `json`、以及给当前 kind
/// 用不上的参数。
fn check_config_kinds(dir: &Path, manifest: &PluginManifest, issues: &mut Vec<LintIssue>) {
    for field in &manifest.config {
        let name = format!("config.{}", field.key);
        match field.kind.as_str() {
            "text" => {
                if field.max_chars.is_none() {
                    issues.push(LintIssue::warning(
                        name.clone(),
                        format!(
                            "配置项 `{}` 是 text 但没声明 max_chars（默认 {} 字符，长提示词可能在界面上被截断）",
                            field.key, DEFAULT_TEXT_MAX_CHARS
                        ),
                    ));
                }
            }
            "json" => {
                if !field.default.is_null()
                    && !field.default.is_object()
                    && !field.default.is_array()
                {
                    issues.push(LintIssue::warning(
                        name.clone(),
                        format!(
                            "配置项 `{}` 是 json，但默认值不是对象或数组（会按 `{{}}` 处理）",
                            field.key
                        ),
                    ));
                }
            }
            // AstrBot 的 `_conf_schema.json` 用 `dict` / `list`，Lumen 收下它们当
            // `json` 的受限别名（只多一条顶层形态约束）。能用，但就别在新清单里写了。
            "dict" | "list" => {
                let (shape, sample) = if field.kind == "dict" {
                    ("JSON 对象", "{}")
                } else {
                    ("JSON 数组", "[]")
                };
                issues.push(LintIssue::warning(
                    name.clone(),
                    format!(
                        "配置项 `{}` 用的是 `{}`：这是 AstrBot 兼容写法，等价于 `json` 加顶层形态约束（只收 {shape}，默认值 {sample}）；新清单建议直接写 `json`",
                        field.key, field.kind
                    ),
                ));
            }
            "file" => {
                let raw = field.default.as_str().unwrap_or("").trim().to_string();
                if let Some(problem) = file_default_problem(dir, &raw) {
                    issues.push(LintIssue::warning(
                        name.clone(),
                        format!("配置项 `{}` 的默认值 `{raw}` 用不了：{problem}", field.key),
                    ));
                }
            }
            _ => {}
        }
        // 声明了当前 kind 用不上的参数：不报错，但要说一声，免得以为生效了。
        let unused = match field.kind.as_str() {
            "int" | "float" => field.max_chars.is_some() || field.max_bytes.is_some(),
            "text" => field.min.is_some() || field.max.is_some() || field.max_bytes.is_some(),
            "json" | "dict" | "list" => {
                field.min.is_some() || field.max.is_some() || field.max_chars.is_some()
            }
            _ => {
                field.min.is_some()
                    || field.max.is_some()
                    || field.max_chars.is_some()
                    || field.max_bytes.is_some()
            }
        };
        if unused {
            issues.push(LintIssue::warning(
                name,
                format!(
                    "配置项 `{}` 是 {}，多余的 min/max/max_chars/max_bytes 会被忽略",
                    field.key, field.kind
                ),
            ));
        }
    }
}

/// `file` 默认值能用吗：返回问题描述，`None` 表示没问题（空串 = 没选，也算没问题）。
fn file_default_problem(dir: &Path, raw: &str) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    let path = dir.join(raw);
    let meta = match std::fs::metadata(&path) {
        Ok(meta) => meta,
        Err(_) => return Some("不存在".to_string()),
    };
    if !meta.is_file() {
        return Some("不是文件".to_string());
    }
    if !path_within(dir, &path) {
        return Some("解析后跑到了插件目录外".to_string());
    }
    if meta.len() > MAX_CONFIG_FILE_BYTES {
        return Some(format!(
            "有 {} 字节，超过 {MAX_CONFIG_FILE_BYTES} 字节上限",
            meta.len()
        ));
    }
    None
}

/// ④ `min_lumen` 高于当前宿主：装了也不会加载。
fn check_min_lumen(manifest: &PluginManifest, issues: &mut Vec<LintIssue>) {
    let Some(min) = manifest
        .min_lumen
        .as_deref()
        .map(str::trim)
        .filter(|min| !min.is_empty())
    else {
        return;
    };
    if !crate::registry::meets_min_lumen(HOST_VERSION, min) {
        issues.push(LintIssue::warning(
            "min_lumen",
            format!("min_lumen `{min}` 高于当前 Lumen {HOST_VERSION}，装了也不会加载"),
        ));
    }
}

/// ⑤ 依赖声明写错了：id 形状、依赖自己、版本约束不是 `*` / `>=x.y.z` / `=x.y.z`。
///
/// 清单校验（[`PluginManifest::validate`]）已经拦过一轮，这里再查一遍是给
/// 手写 / 生成的清单留一条可读的体检项：`lumen plugin validate` 会把它列成 Error。
fn check_dependencies(manifest: &PluginManifest, issues: &mut Vec<LintIssue>) {
    if manifest.dependencies.len() > crate::manifest::MAX_DEPENDENCIES {
        issues.push(LintIssue::error(
            "dependencies",
            format!(
                "声明了 {} 个依赖，超过上限 {}",
                manifest.dependencies.len(),
                crate::manifest::MAX_DEPENDENCIES
            ),
        ));
    }
    for (key, constraint) in &manifest.dependencies {
        if let Err(err) = crate::manifest::check_dependency(&manifest.id, key, constraint) {
            issues.push(LintIssue::error(
                format!("dependencies.{key}"),
                err.to_string(),
            ));
        }
    }
}

/// ⑥ 工具没有 `description`：模型挑工具全靠它。
fn check_tool_docs(manifest: &PluginManifest, issues: &mut Vec<LintIssue>) {
    for tool in &manifest.tools {
        if tool.description.trim().is_empty() {
            issues.push(LintIssue::warning(
                format!("tools.{}", tool.name),
                format!(
                    "工具 `{}` 没有 description（模型靠它决定用不用）",
                    tool.name
                ),
            ));
        }
    }
}

/// ⑦ 钩子要说得清：没有 description、声明面写超能力是警告，写了不存在的字段是错误。
///
/// `reads` / `writes` 从 0.40 起**就是**运行时约束：裁剪按字段名逐字比对，未知字段
/// 会被静默丢掉，插件以为自己读得到、实际拿到的是少一个键的载荷。所以这里升级成
/// Error——发布前拦住，别等运行时才发现。`kind` 与实际能力不符仍然是 Warning：
/// 宿主永远按钩子点决定能不能拦，那只是语义没对齐，不影响任何行为。
fn check_hooks(manifest: &PluginManifest, issues: &mut Vec<LintIssue>) {
    for hook in &manifest.hooks {
        let name = hook.name.trim();
        let field = format!("hooks.{name}");
        if !hook
            .description
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty())
        {
            issues.push(LintIssue::warning(
                &field,
                format!(
                    "钩子 `{name}` 没有 description：市场和插件页只能显示名字，用户看不出它做什么"
                ),
            ));
        }
        if let Some(message) = hook.kind_mismatch() {
            issues.push(LintIssue::warning(&field, message));
        }
        for message in hook.field_errors() {
            issues.push(LintIssue::error(&field, message));
        }
        for message in hook.field_warnings() {
            issues.push(LintIssue::warning(&field, message));
        }
    }
}

/// ⑧ 目录里有未声明的 `.wasm` / `.html`：多半是打包漏写清单。
fn check_stray_files(dir: &Path, manifest: &PluginManifest, issues: &mut Vec<LintIssue>) {
    let declared_wasm = manifest.wasm.trim();
    let declared_pages: Vec<&str> = manifest
        .pages
        .iter()
        .map(|page| page.entry.trim())
        .collect();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut stray: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".wasm") {
            if name != declared_wasm {
                stray.push(name);
            }
        } else if lower.ends_with(".html") && !declared_pages.contains(&name.as_str()) {
            stray.push(name);
        }
    }
    stray.sort();
    for name in stray {
        issues.push(LintIssue::warning(
            "files",
            format!("目录里有未声明的文件 `{name}`（打包时容易漏，删掉或写进清单）"),
        ));
    }
}
