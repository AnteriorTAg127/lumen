//! 写文件的两阶段暂存：先落"待审批"副本，审批通过后再落到真实路径。
//!
//! 为什么要暂存：审批弹窗需要先看到 diff 才能做决定。如果等审批回来再执行，
//! 弹窗里就只有参数；如果先写再审批，拒绝时就得回滚，风险更大。两阶段介于两者之间：
//! 暂存只写 `<data>/staging/`，磁盘上没有副作用，审批通过后用 `fs_commit_stage` 提交。
//!
//! 提交时校验 `base_hash`：暂存期间文件被别人改过就报冲突，不覆盖用户的新改动。

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use lumen_core::models::{ToolSource, ToolSpec};
use lumen_core::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use similar::TextDiff;

use crate::fs_tools::display_path;
use crate::{object_schema, require_str, string_prop, Tool, ToolContext, ToolOutput, ToolRegistry};

/// 暂存条目 30 分钟后自动作废，避免 `<data>/staging/` 无限增长。
const STAGE_TTL_SECS: i64 = 30 * 60;
/// 单个文件暂存上限，防止把大文件灌进 staging。
const MAX_STAGED_BYTES: usize = 8 * 1024 * 1024;
/// diff 文本上限（字符），超出后截断并标注。
const MAX_DIFF_CHARS: usize = 200_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagedWrite {
    pub stage_id: String,
    /// 绝对路径；展示时再转成相对工作区。
    pub path: String,
    pub base_hash: String,
    pub content: String,
    pub created_at: i64,
    pub replace_all: bool,
    pub matches: usize,
}

pub fn register(reg: &mut ToolRegistry) {
    reg.register(std::sync::Arc::new(FsCommitStage));
    reg.register(std::sync::Arc::new(FsDiscardStage));
}

fn staging_dir(ctx: &ToolContext) -> PathBuf {
    ctx.config.data_dir.join("staging")
}

/// FNV-1a 64 位。只用来判断"文件是否被改过"，不需要密码学强度，
/// 也就不引入 sha2 依赖（交叉编译时能少一个 C 依赖坑）。
pub fn content_hash(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn stage_path(ctx: &ToolContext, stage_id: &str) -> PathBuf {
    staging_dir(ctx).join(format!("{stage_id}.json"))
}

fn now_secs() -> i64 {
    lumen_core::time::now_ms() / 1000
}

fn new_stage_id() -> String {
    format!("stg_{}", lumen_core::new_id())
}

/// 把新内容写进暂存区，返回 (暂存条目, diff 文本, 新增行数, 删除行数)。
pub fn stage(
    ctx: &ToolContext,
    path: &Path,
    base: &str,
    content: &str,
    replace_all: bool,
    matches: usize,
) -> Result<(StagedWrite, String, u32, u32)> {
    if content.len() > MAX_STAGED_BYTES {
        return Err(Error::bad_request(format!(
            "内容过大（{} 字节），暂存上限 {MAX_STAGED_BYTES} 字节",
            content.len()
        )));
    }
    let dir = staging_dir(ctx);
    std::fs::create_dir_all(&dir).map_err(|e| Error::internal(format!("创建暂存目录失败: {e}")))?;
    purge_expired(&dir);

    let base_hash = if path.exists() {
        let bytes = std::fs::read(path)
            .map_err(|e| Error::bad_request(format!("读取目标文件失败: {e}")))?;
        content_hash(&bytes)
    } else {
        "absent".to_string()
    };

    let entry = StagedWrite {
        stage_id: new_stage_id(),
        path: path.to_string_lossy().to_string(),
        base_hash,
        content: content.to_string(),
        created_at: now_secs(),
        replace_all,
        matches,
    };
    let encoded =
        serde_json::to_vec(&entry).map_err(|e| Error::internal(format!("序列化暂存失败: {e}")))?;
    std::fs::write(stage_path(ctx, &entry.stage_id), encoded)
        .map_err(|e| Error::internal(format!("写入暂存失败: {e}")))?;

    let (diff, added, removed) = render_diff(&display_path(ctx, path), base, content);
    Ok((entry, diff, added, removed))
}

/// 暂存条目的展示形态，直接塞进 `ToolOutput.display` 和审批弹窗的 preview。
pub fn diff_preview(ctx: &ToolContext, entry: &StagedWrite) -> Value {
    let path = Path::new(&entry.path);
    let base = read_base(path);
    let (diff, added, removed) = render_diff(&display_path(ctx, path), &base, &entry.content);
    json!({
        "kind": "diff",
        "stageId": entry.stage_id,
        "path": display_path(ctx, path),
        "added": added,
        "removed": removed,
        "diff": diff,
        "baseHash": entry.base_hash,
        "expiresAt": (entry.created_at + STAGE_TTL_SECS) * 1000,
        "matches": entry.matches,
        "replaceAll": entry.replace_all,
    })
}

fn read_base(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn render_diff(display: &str, base: &str, next: &str) -> (String, u32, u32) {
    let diff = TextDiff::from_lines(base, next);
    let mut added = 0u32;
    let mut removed = 0u32;
    for change in diff.iter_all_changes() {
        match change.tag() {
            similar::ChangeTag::Insert => added += 1,
            similar::ChangeTag::Delete => removed += 1,
            similar::ChangeTag::Equal => {}
        }
    }
    let old = format!("a/{display}");
    let new = format!("b/{display}");
    let mut text = diff
        .unified_diff()
        .context_radius(3)
        .header(&old, &new)
        .to_string();
    if text.chars().count() > MAX_DIFF_CHARS {
        let truncated: String = text.chars().take(MAX_DIFF_CHARS).collect();
        text = format!("{truncated}\n…（diff 过长，已截断）\n");
    }
    (text, added, removed)
}

fn purge_expired(dir: &Path) {
    let now = now_secs();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = std::fs::read(&path) else {
            continue;
        };
        let Ok(staged) = serde_json::from_slice::<StagedWrite>(&raw) else {
            continue;
        };
        if now - staged.created_at > STAGE_TTL_SECS {
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn load(ctx: &ToolContext, stage_id: &str) -> Result<StagedWrite> {
    let path = stage_path(ctx, stage_id);
    let raw = std::fs::read(&path).map_err(|_| {
        Error::not_found(format!(
            "暂存条目 {stage_id} 不存在或已过期（暂存 30 分钟内有效）"
        ))
    })?;
    serde_json::from_slice(&raw).map_err(|e| Error::internal(format!("解析暂存失败: {e}")))
}

/// 提交暂存：校验 base_hash → 写入真实文件 → 删除暂存。
pub fn commit(ctx: &ToolContext, stage_id: &str) -> Result<(PathBuf, String, u32, u32)> {
    let entry = load(ctx, stage_id)?;
    if now_secs() - entry.created_at > STAGE_TTL_SECS {
        let _ = std::fs::remove_file(stage_path(ctx, stage_id));
        return Err(Error::bad_request(format!(
            "暂存条目 {stage_id} 已过期，请重新提交修改"
        )));
    }
    let path = PathBuf::from(&entry.path);
    if !Path::new(&ctx.workspace).exists() {
        return Err(Error::bad_request("工作区目录不存在"));
    }
    if !lumen_core::config::path_within(&ctx.workspace, &path) {
        return Err(Error::bad_request("路径超出工作区范围"));
    }
    let current = if path.exists() {
        content_hash(
            &std::fs::read(&path)
                .map_err(|e| Error::bad_request(format!("读取目标文件失败: {e}")))?,
        )
    } else {
        "absent".to_string()
    };
    if current != entry.base_hash {
        return Err(Error::conflict(format!(
            "提交冲突：{} 在审批期间被修改过（base {} / 现在 {}）。请重新 fs_read 后再改。",
            display_path(ctx, &path),
            entry.base_hash,
            current
        )));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| Error::internal(format!("创建目录失败: {e}")))?;
    }
    std::fs::write(&path, entry.content.as_bytes())
        .map_err(|e| Error::internal(format!("写入 {} 失败: {e}", display_path(ctx, &path))))?;
    let _ = std::fs::remove_file(stage_path(ctx, stage_id));
    let diff = TextDiff::from_lines("", &entry.content);
    let added = diff
        .iter_all_changes()
        .filter(|c| c.tag() == similar::ChangeTag::Insert)
        .count() as u32;
    Ok((path, entry.content, added, 0))
}

pub fn discard(ctx: &ToolContext, stage_id: &str) -> Result<bool> {
    let path = stage_path(ctx, stage_id);
    let existed = path.exists();
    let _ = std::fs::remove_file(path);
    Ok(existed)
}

struct FsCommitStage;

#[async_trait]
impl Tool for FsCommitStage {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "fs_commit_stage".to_string(),
            description:
                "提交一个已暂存的文件修改（两阶段写入的第二阶段）。暂存期间文件被改过会返回冲突。"
                    .to_string(),
            parameters: object_schema(
                json!({ "stage_id": string_prop("暂存条目 id，形如 stg_xxx") }),
                &["stage_id"],
            ),
            read_only: false,
            dangerous: false,
            source: ToolSource::Builtin,
        }
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let stage_id = require_str(&args, &["stage_id", "stageId"])?;
        let (path, content, added, removed) = commit(ctx, &stage_id)?;
        Ok(ToolOutput::ok(format!(
            "已提交 {}（{} 字节，+{added} −{removed}）",
            display_path(ctx, &path),
            content.len()
        ))
        .with_display(json!({
            "kind": "committed",
            "stageId": stage_id,
            "path": display_path(ctx, &path),
            "added": added,
            "removed": removed,
        })))
    }
}

struct FsDiscardStage;

#[async_trait]
impl Tool for FsDiscardStage {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "fs_discard_stage".to_string(),
            description: "丢弃一个已暂存的文件修改，不做任何写入。".to_string(),
            parameters: object_schema(
                json!({
                    "stage_id": string_prop("暂存条目 id"),
                    "reason": string_prop("丢弃原因，便于审计"),
                }),
                &["stage_id"],
            ),
            read_only: true,
            dangerous: false,
            source: ToolSource::Builtin,
        }
    }

    async fn call(&self, ctx: &ToolContext, args: Value) -> Result<ToolOutput> {
        let stage_id = require_str(&args, &["stage_id", "stageId"])?;
        let existed = discard(ctx, &stage_id)?;
        Ok(ToolOutput::ok(if existed {
            format!("已丢弃暂存 {stage_id}")
        } else {
            format!("暂存 {stage_id} 已不存在")
        }))
    }
}

/// fs_write / fs_edit 的公共入口：`staged=true` 时只暂存并返回 diff。
pub fn stage_change(
    ctx: &ToolContext,
    path: &Path,
    base: &str,
    content: &str,
    replace_all: bool,
    matches: usize,
    verb: &str,
) -> Result<ToolOutput> {
    let (entry, diff, added, removed) = stage(ctx, path, base, content, replace_all, matches)?;
    let mut preview = diff_preview(ctx, &entry);
    if let Some(object) = preview.as_object_mut() {
        object.insert("diff".to_string(), json!(diff));
        object.insert("added".to_string(), json!(added));
        object.insert("removed".to_string(), json!(removed));
    }
    Ok(ToolOutput::ok(format!(
        "{verb}已暂存：{}（+{added} −{removed}），等待审批后提交。\n\n{diff}",
        display_path(ctx, path)
    ))
    .with_display(preview))
}

/// 供 agent 判断"是否写文件类工具"。
pub fn is_write_tool(name: &str) -> bool {
    matches!(name, "fs_write" | "fs_edit")
}

/// 从工具输出里取出暂存 id（如果这次调用是暂存写入）。
pub fn stage_id_of(output: &ToolOutput) -> Option<String> {
    let display = output.display.as_ref()?;
    display.get("stageId")?.as_str().map(|s| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_changes_with_content() {
        assert_eq!(content_hash(b"a"), content_hash(b"a"));
        assert_ne!(content_hash(b"a"), content_hash(b"b"));
    }

    #[test]
    fn diff_counts_added_and_removed() {
        let (text, added, removed) = render_diff("a.txt", "one\ntwo\n", "one\ntwo\nthree\n");
        assert!(text.contains("+three"));
        assert_eq!(added, 1);
        assert_eq!(removed, 0);

        let (_, added, removed) = render_diff("a.txt", "one\ntwo\n", "one\n");
        assert_eq!(added, 0);
        assert_eq!(removed, 1);
    }

    fn test_ctx(root: &std::path::Path) -> ToolContext {
        let config = lumen_core::config::AppConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            data_dir: root.join(".data"),
            web_dir: None,
            token: None,
            open_browser: false,
            log_level: "warn".to_string(),
            workspace_root: root.to_path_buf(),
            plugins_dir: root.join(".data/plugins"),
        };
        // staging 逻辑全都走 std::fs，用内存库只为满足 ToolContext 的字段
        let store = lumen_store::Store::open(":memory:").expect("open in-memory store");
        ToolContext::new(store, config, "s_test".to_string())
    }

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lumen-stage-{tag}-{}", lumen_core::new_id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    #[test]
    fn stage_then_commit_writes_file() {
        let root = scratch_dir("commit");
        let ctx = test_ctx(&root);
        let path = root.join("a.txt");
        let (entry, diff, added, _removed) =
            stage(&ctx, &path, "", "hello\nworld\n", false, 1).expect("stage");
        assert!(!path.exists(), "暂存不应写真实文件");
        assert!(diff.contains("+world"));
        assert_eq!(added, 2);
        assert!(stage_path(&ctx, &entry.stage_id).exists());

        let commit_ctx = test_ctx(&root);
        let (written, content, _, _) = commit(&commit_ctx, &entry.stage_id).expect("commit");
        assert_eq!(written, path);
        assert_eq!(content, "hello\nworld\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello\nworld\n");
        assert!(!stage_path(&ctx, &entry.stage_id).exists());
    }

    #[test]
    fn commit_detects_concurrent_change() {
        let root = scratch_dir("conflict");
        let ctx = test_ctx(&root);
        let path = root.join("b.txt");
        std::fs::write(&path, "base\n").unwrap();
        let (entry, ..) = stage(&ctx, &path, "base\n", "next\n", false, 1).expect("stage");
        std::fs::write(&path, "someone else\n").unwrap();
        let err = commit(&ctx, &entry.stage_id).expect_err("应当冲突");
        assert_eq!(err.code(), "conflict");
        // 冲突后暂存保留，便于用户重新决策
        assert!(stage_path(&ctx, &entry.stage_id).exists());
    }

    #[test]
    fn discard_removes_stage_only() {
        let root = scratch_dir("discard");
        let ctx = test_ctx(&root);
        let path = root.join("c.txt");
        let (entry, ..) = stage(&ctx, &path, "", "x\n", false, 1).expect("stage");
        assert!(discard(&ctx, &entry.stage_id).unwrap());
        assert!(!stage_path(&ctx, &entry.stage_id).exists());
        assert!(!path.exists());
    }

    #[test]
    fn empty_base_marks_every_line_added() {
        let (_, added, removed) = render_diff("new.txt", "", "a\nb\n");
        assert_eq!((added, removed), (2, 0));
    }
}
