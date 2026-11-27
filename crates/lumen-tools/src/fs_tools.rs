//! 文件系统工具：读取、写入、编辑、列目录、glob、grep。
//!
//! 所有路径都被限制在工作区根目录之内（`config.workspace_root`），越界直接报错。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use lumen_core::config;
use lumen_core::models::{ToolSource, ToolSpec};
use lumen_core::{Error, Result};
use serde_json::{json, Value};

use crate::{
    arg_bool, arg_i64, arg_str, bool_prop, integer_prop, object_schema, require_str, string_prop,
    Tool, ToolContext, ToolOutput, ToolRegistry,
};

pub fn register(reg: &mut ToolRegistry) {
    reg.register(Arc::new(FsRead));
    reg.register(Arc::new(FsWrite));
    reg.register(Arc::new(FsEdit));
    reg.register(Arc::new(FsList));
    reg.register(Arc::new(FsGlob));
    reg.register(Arc::new(FsGrep));
    crate::staging::register(reg);
}

fn spec(name: &str, description: &str, parameters: Value, read_only: bool) -> ToolSpec {
    ToolSpec {
        name: name.to_string(),
        description: description.to_string(),
        parameters,
        read_only,
        dangerous: !read_only,
        source: ToolSource::Builtin,
    }
}

fn resolve(ctx: &ToolContext, raw: &str) -> Result<PathBuf> {
    let path = config::resolve_workspace_path(&ctx.workspace, raw)?;
    if !config::path_within(&ctx.workspace, &path) {
        return Err(Error::bad_request(format!(
            "路径超出工作区范围：{raw}（工作区 {}）",
            ctx.workspace.display()
        )));
    }
    Ok(path)
}

pub(crate) fn display_path(ctx: &ToolContext, path: &Path) -> String {
    path.strip_prefix(&ctx.workspace)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

// ---------------------------------------------------------------------------

struct FsRead;

#[async_trait]
impl Tool for FsRead {
    fn spec(&self) -> ToolSpec {
        spec(
            "fs_read",
            "读取工作区内文本文件，返回带行号的内容。大文件请用 offset/limit 分段读取。",
            object_schema(
                json!({
                    "path": string_prop("相对工作区的路径，例如 src/main.rs"),
                    "offset": integer_prop("起始行号（1 开始），默认 1"),
                    "limit": integer_prop("最多读取行数，默认 300"),
                }),
                &["path"],
            ),
            true,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let raw = require_str(&args, &["path", "file"])?;
        let path = resolve(ctx, &raw)?;
        let offset = arg_i64(&args, &["offset", "start"], 1).max(1) as usize;
        let limit = arg_i64(&args, &["limit", "lines"], 300).clamp(1, 4000) as usize;
        let text = tokio::fs::read_to_string(&path)
            .await
            .map_err(|e| Error::bad_request(format!("读取 {raw} 失败: {e}")))?;
        let lines: Vec<&str> = text.lines().collect();
        let total = lines.len();
        let end = (offset - 1 + limit).min(total);
        let mut out = String::new();
        for (i, line) in lines.iter().enumerate().take(end).skip(offset - 1) {
            out.push_str(&format!("{:>6}\t{}\n", i + 1, line));
        }
        if end < total {
            out.push_str(&format!(
                "\n… 还有 {} 行未显示（offset={} 继续读）\n",
                total - end,
                end + 1
            ));
        }
        Ok(ToolOutput::ok(out).with_display(json!({
            "path": display_path(ctx, &path),
            "totalLines": total,
            "offset": offset,
            "endLine": end,
        })))
    }
}

struct FsWrite;

#[async_trait]
impl Tool for FsWrite {
    fn spec(&self) -> ToolSpec {
        spec(
            "fs_write",
            "把内容完整写入工作区内的文件（覆盖），目录不存在会自动创建。",
            object_schema(
                json!({
                    "path": string_prop("相对工作区的文件路径"),
                    "content": string_prop("要写入的完整内容"),
                    "staged": bool_prop("是否走两阶段写入：先暂存并返回 diff，审批通过后再提交"),
                }),
                &["path", "content"],
            ),
            false,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let raw = require_str(&args, &["path", "file"])?;
        let content = arg_str(&args, &["content", "text"]).unwrap_or_default();
        let staged = arg_bool(&args, &["staged", "twoPhase"], false);
        let path = resolve(ctx, &raw)?;
        if staged {
            let base = tokio::fs::read_to_string(&path).await.unwrap_or_default();
            return crate::staging::stage_change(ctx, &path, &base, &content, false, 1, "写入");
        }
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| Error::bad_request(format!("创建目录失败: {e}")))?;
        }
        tokio::fs::write(&path, content.as_bytes())
            .await
            .map_err(|e| Error::bad_request(format!("写入 {raw} 失败: {e}")))?;
        Ok(ToolOutput::ok(format!(
            "已写入 {}（{} 字节，{} 行）",
            display_path(ctx, &path),
            content.len(),
            content.lines().count()
        ))
        .with_display(json!({
            "path": display_path(ctx, &path),
            "bytes": content.len(),
        })))
    }
}

struct FsEdit;

#[async_trait]
impl Tool for FsEdit {
    fn spec(&self) -> ToolSpec {
        spec(
            "fs_edit",
            "在文件里把 old_string 替换成 new_string。默认只替换第一处；replace_all=true 时替换全部。",
            object_schema(
                json!({
                    "path": string_prop("相对工作区的文件路径"),
                    "old_string": string_prop("要被替换的原文（需精确匹配，含缩进）"),
                    "new_string": string_prop("替换后的内容"),
                    "replace_all": bool_prop("是否替换全部匹配，默认 false"),
                    "staged": bool_prop("是否走两阶段写入：先暂存并返回 diff，审批通过后再提交"),
                }),
                &["path", "old_string", "new_string"],
            ),
            false,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let raw = require_str(&args, &["path", "file"])?;
        let old = require_str(&args, &["old_string", "oldText"])?;
        let new = arg_str(&args, &["new_string", "newText"]).unwrap_or_default();
        let replace_all = arg_bool(&args, &["replace_all", "replaceAll"], false);
        let staged = arg_bool(&args, &["staged", "twoPhase"], false);
        let path = resolve(ctx, &raw)?;
        let text = tokio::fs::read_to_string(&path)
            .await
            .map_err(|e| Error::bad_request(format!("读取 {raw} 失败: {e}")))?;
        let count = text.matches(&old).count();
        if count == 0 {
            return Ok(ToolOutput::err(format!(
                "在 {raw} 中没有找到要替换的文本。请先 fs_read 确认精确内容。"
            )));
        }
        let updated = if replace_all {
            text.replace(&old, &new)
        } else {
            text.replacen(&old, &new, 1)
        };
        if staged {
            return crate::staging::stage_change(
                ctx,
                &path,
                &text,
                &updated,
                replace_all,
                if replace_all { count } else { 1 },
                "替换",
            );
        }
        tokio::fs::write(&path, updated.as_bytes())
            .await
            .map_err(|e| Error::bad_request(format!("写入 {raw} 失败: {e}")))?;
        Ok(ToolOutput::ok(format!(
            "已替换 {} 处（命中 {count} 处）于 {}",
            if replace_all { count } else { 1 },
            display_path(ctx, &path)
        ))
        .with_display(json!({ "path": display_path(ctx, &path), "matches": count })))
    }
}

struct FsList;

#[async_trait]
impl Tool for FsList {
    fn spec(&self) -> ToolSpec {
        spec(
            "fs_list",
            "列出工作区某个目录下的文件与子目录（默认只列一层）。",
            object_schema(
                json!({
                    "path": string_prop("相对工作区的目录路径，默认 ."),
                    "depth": integer_prop("递归深度，1 表示只列当前层，默认 1"),
                }),
                &[],
            ),
            true,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let raw = arg_str(&args, &["path", "dir"]).unwrap_or_else(|| ".".to_string());
        let depth = arg_i64(&args, &["depth"], 1).clamp(1, 5) as usize;
        let path = resolve(ctx, &raw)?;
        if !path.is_dir() {
            return Ok(ToolOutput::err(format!("{raw} 不是目录")));
        }
        let root = path.clone();
        let entries = tokio::task::spawn_blocking(move || collect_entries(&root, depth, 400))
            .await
            .map_err(|e| Error::internal(format!("列目录失败: {e}")))??;
        let mut out = String::new();
        for e in &entries {
            out.push_str(&format!("{:<8} {:>10} {}\n", e.kind, e.size, e.path));
        }
        if entries.is_empty() {
            out.push_str("（空目录）\n");
        }
        Ok(ToolOutput::ok(out)
            .with_display(json!({ "path": display_path(ctx, &path), "entries": entries.len() })))
    }
}

#[derive(serde::Serialize)]
struct EntryInfo {
    path: String,
    kind: String,
    size: u64,
}

fn collect_entries(root: &Path, depth: usize, max: usize) -> Result<Vec<EntryInfo>> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, level)) = stack.pop() {
        if out.len() >= max {
            break;
        }
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = read.filter_map(|e| e.ok().map(|e| e.path())).collect();
        children.sort();
        for child in children {
            let rel = child
                .strip_prefix(root)
                .unwrap_or(&child)
                .to_string_lossy()
                .to_string();
            let meta = std::fs::metadata(&child).ok();
            let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
            out.push(EntryInfo {
                path: if is_dir { format!("{rel}/") } else { rel },
                kind: if is_dir { "dir".into() } else { "file".into() },
                size: meta.map(|m| m.len()).unwrap_or(0),
            });
            if is_dir && level + 1 < depth {
                stack.push((child, level + 1));
            }
            if out.len() >= max {
                break;
            }
        }
    }
    Ok(out)
}

struct FsGlob;

#[async_trait]
impl Tool for FsGlob {
    fn spec(&self) -> ToolSpec {
        spec(
            "fs_glob",
            "用 glob 模式（如 **/*.rs、src/**/*.ts）在工作区内查找文件。",
            object_schema(
                json!({
                    "pattern": string_prop("glob 模式，例如 **/*.rs"),
                    "limit": integer_prop("最多返回条数，默认 200"),
                }),
                &["pattern"],
            ),
            true,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let pattern = require_str(&args, &["pattern", "glob"])?;
        let limit = arg_i64(&args, &["limit"], 200).clamp(1, 2000) as usize;
        let root = ctx.workspace.clone();
        let pattern_clone = pattern.clone();
        let files = tokio::task::spawn_blocking(move || -> Result<Vec<String>> {
            let glob = globset::GlobBuilder::new(&pattern_clone)
                .literal_separator(false)
                .build()
                .map_err(|e| Error::bad_request(format!("glob 语法错误: {e}")))?
                .compile_matcher();
            let mut out = Vec::new();
            for entry in walkdir::WalkDir::new(&root)
                .max_depth(12)
                .into_iter()
                .filter_map(|e| e.ok())
            {
                if !entry.file_type().is_file() {
                    continue;
                }
                let rel = entry
                    .path()
                    .strip_prefix(&root)
                    .unwrap_or(entry.path())
                    .to_string_lossy()
                    .to_string();
                if glob.is_match(&rel) {
                    out.push(rel);
                    if out.len() >= limit {
                        break;
                    }
                }
            }
            out.sort();
            Ok(out)
        })
        .await
        .map_err(|e| Error::internal(format!("glob 失败: {e}")))??;
        if files.is_empty() {
            return Ok(ToolOutput::ok(format!("没有匹配 `{pattern}` 的文件")));
        }
        Ok(ToolOutput::ok(files.join("\n")).with_display(json!({ "count": files.len() })))
    }
}

struct FsGrep;

#[async_trait]
impl Tool for FsGrep {
    fn spec(&self) -> ToolSpec {
        spec(
            "fs_grep",
            "在工作区文件内容里做正则搜索，返回 文件:行号: 内容。适合定位代码。",
            object_schema(
                json!({
                    "pattern": string_prop("正则表达式，例如 fn main"),
                    "include": string_prop("只搜索匹配该 glob 的文件，例如 *.rs，默认全部文本文件"),
                    "path": string_prop("搜索起点目录，默认工作区根目录"),
                    "max_matches": integer_prop("最多返回条数，默认 80"),
                }),
                &["pattern"],
            ),
            true,
        )
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let pattern = require_str(&args, &["pattern", "query"])?;
        let include = arg_str(&args, &["include", "glob"]);
        let start_raw = arg_str(&args, &["path", "dir"]).unwrap_or_else(|| ".".to_string());
        let max = arg_i64(&args, &["max_matches", "limit"], 80).clamp(1, 500) as usize;
        let start = resolve(ctx, &start_raw)?;
        let root = ctx.workspace.clone();
        let pattern_for_re = pattern.clone();
        let matches = tokio::task::spawn_blocking(move || -> Result<Vec<String>> {
            let re = regex::Regex::new(&pattern_for_re)
                .map_err(|e| Error::bad_request(format!("正则语法错误: {e}")))?;
            let include_matcher = match include.as_deref() {
                Some(pat) if !pat.trim().is_empty() => Some(
                    globset::GlobBuilder::new(pat)
                        .build()
                        .map_err(|e| Error::bad_request(format!("include glob 语法错误: {e}")))?
                        .compile_matcher(),
                ),
                _ => None,
            };
            let mut out = Vec::new();
            for entry in walkdir::WalkDir::new(&start)
                .max_depth(12)
                .into_iter()
                .filter_map(|e| e.ok())
            {
                if out.len() >= max {
                    break;
                }
                if !entry.file_type().is_file() {
                    continue;
                }
                let rel = entry
                    .path()
                    .strip_prefix(&root)
                    .unwrap_or(entry.path())
                    .to_string_lossy()
                    .to_string();
                if let Some(m) = &include_matcher {
                    if !m.is_match(&rel) {
                        continue;
                    }
                }
                let Ok(text) = std::fs::read_to_string(entry.path()) else {
                    continue;
                };
                if text.len() > 2_000_000 {
                    continue;
                }
                for (idx, line) in text.lines().enumerate() {
                    if re.is_match(line) {
                        out.push(format!("{rel}:{}: {}", idx + 1, line.trim_end()));
                        if out.len() >= max {
                            break;
                        }
                    }
                }
            }
            Ok(out)
        })
        .await
        .map_err(|e| Error::internal(format!("grep 失败: {e}")))??;
        if matches.is_empty() {
            return Ok(ToolOutput::ok(format!("没有匹配 `{pattern}` 的内容")));
        }
        Ok(ToolOutput::ok(matches.join("\n")).with_display(json!({ "count": matches.len() })))
    }
}
