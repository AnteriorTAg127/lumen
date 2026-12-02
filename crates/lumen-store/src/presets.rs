//! 会话预设（Agent Preset）存储层：一张 `agent_presets` 表 + 名称唯一性检查。
//!
//! 设计取舍：
//! - 预设不是「运行期对象」，只是配置快照。套用由 API 层把它物化成一条人格记录，
//!   存储层只负责增删改查，不认识 `persona_id` / 会话；
//! - 名称比较一律先 `trim()`，大小写**不**折叠：用户以中文命名居多，折叠反而制造
//!   「深研」和「深研」看起来一样、写进去却撞唯一键的怪问题；
//! - `update_preset` 在一个事务里「读 → 改 → 写」，把并发改名收敛到同一把写锁上；
//!   但唯一键仍可能被另一进程抢先，所以插入/更新失败时把 SQLite 的
//!   `ConstraintViolation` 翻译成 `Error::Conflict`（API 层映射 409），而不是 500；
//! - `allowed_tools` 存 JSON 文本，空数组表示不限制工具——与人设语义完全一致，
//!   套用时直接照抄，不需要二次解释。

use lumen_core::models::{AgentPreset, ApprovalMode, MemoryScope};
use lumen_core::{time, Error, Result};
use rusqlite::{params, OptionalExtension, Row};

use crate::db::{bool_to_i64, from_json, i64_to_bool, json, Store};

/// 预设名的字符数上限（按字符，不按字节）。
pub const PRESET_NAME_MAX_CHARS: usize = 40;
/// `allowed_tools` 去重后的条目上限。
pub const PRESET_ALLOWED_TOOLS_MAX: usize = 64;
/// 技能白名单去重后的条目上限。
pub const PRESET_SKILLS_MAX: usize = 32;

fn row_to_preset(row: &Row<'_>) -> rusqlite::Result<AgentPreset> {
    let approval: String = row.get("approval")?;
    let memory_scope: String = row.get("memory_scope")?;
    let allowed: String = row.get("allowed_tools")?;
    let skills: String = row.get("skills")?;
    Ok(AgentPreset {
        id: row.get("id")?,
        name: row.get("name")?,
        description: row.get("description")?,
        system_prompt: row.get("system_prompt")?,
        provider_id: row.get("provider_id")?,
        model_id: row.get("model_id")?,
        temperature: row.get("temperature")?,
        top_p: row.get("top_p")?,
        max_tokens: row.get("max_tokens")?,
        approval: ApprovalMode::parse(&approval),
        allowed_tools: from_json(&allowed),
        skills: from_json(&skills),
        memory_scope: MemoryScope::parse(&memory_scope),
        time_awareness: i64_to_bool(row.get("time_awareness")?),
        auto_compact: i64_to_bool(row.get("auto_compact")?),
        prompt_template: row.get("prompt_template")?,
        workspace_dir: row.get("workspace_dir")?,
        // 计数是 `INTEGER NOT NULL DEFAULT 0`，只可能非负；老库迁移后读回就是 0。
        use_count: row.get::<_, i64>("use_count")?.max(0) as u32,
        last_used_at: row.get("last_used_at")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

/// 名称归一化：去首尾空白，空串直接 400（长度上限由路由层按字符数校验）。
pub fn normalize_preset_name(raw: &str) -> Result<String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(Error::bad_request("预设名不能为空"));
    }
    Ok(name.to_string())
}

/// 把 SQLite 的唯一键冲突翻译成 409；其它错误仍是内部错误。
fn write_err(e: rusqlite::Error) -> Error {
    if let rusqlite::Error::SqliteFailure(err, _) = &e {
        if err.code == rusqlite::ErrorCode::ConstraintViolation {
            return Error::conflict("预设名已存在");
        }
    }
    crate::db::db_err(e)
}

/// 局部更新：`None` = 不改字段；`Some(None)` = 显式清空可空字段。
#[derive(Debug, Clone, Default)]
pub struct PresetPatch {
    pub name: Option<String>,
    pub description: Option<Option<String>>,
    pub system_prompt: Option<String>,
    pub provider_id: Option<Option<String>>,
    pub model_id: Option<Option<String>>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub max_tokens: Option<u32>,
    pub approval: Option<ApprovalMode>,
    pub allowed_tools: Option<Vec<String>>,
    pub skills: Option<Vec<String>>,
    pub memory_scope: Option<MemoryScope>,
    pub time_awareness: Option<bool>,
    pub auto_compact: Option<bool>,
    pub prompt_template: Option<Option<String>>,
    pub workspace_dir: Option<Option<String>>,
}

impl PresetPatch {
    fn apply(self, preset: &mut AgentPreset) {
        if let Some(value) = self.name {
            preset.name = value;
        }
        if let Some(value) = self.description {
            preset.description = value;
        }
        if let Some(value) = self.system_prompt {
            preset.system_prompt = value;
        }
        if let Some(value) = self.provider_id {
            preset.provider_id = value;
        }
        if let Some(value) = self.model_id {
            preset.model_id = value;
        }
        if let Some(value) = self.temperature {
            preset.temperature = value;
        }
        if let Some(value) = self.top_p {
            preset.top_p = value;
        }
        if let Some(value) = self.max_tokens {
            preset.max_tokens = value;
        }
        if let Some(value) = self.approval {
            preset.approval = value;
        }
        if let Some(value) = self.allowed_tools {
            preset.allowed_tools = value;
        }
        if let Some(value) = self.skills {
            preset.skills = value;
        }
        if let Some(value) = self.memory_scope {
            preset.memory_scope = value;
        }
        if let Some(value) = self.time_awareness {
            preset.time_awareness = value;
        }
        if let Some(value) = self.auto_compact {
            preset.auto_compact = value;
        }
        if let Some(value) = self.prompt_template {
            preset.prompt_template = value;
        }
        if let Some(value) = self.workspace_dir {
            preset.workspace_dir = value;
        }
    }
}

const INSERT_PRESET: &str = r#"
INSERT INTO agent_presets(id, name, description, system_prompt, provider_id, model_id,
    temperature, top_p, max_tokens, approval, allowed_tools, skills, memory_scope,
    time_awareness, auto_compact, prompt_template, workspace_dir, created_at, updated_at)
VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)
"#;

const UPDATE_PRESET: &str = r#"
UPDATE agent_presets SET name = ?2, description = ?3, system_prompt = ?4, provider_id = ?5,
    model_id = ?6, temperature = ?7, top_p = ?8, max_tokens = ?9, approval = ?10,
    allowed_tools = ?11, skills = ?12, memory_scope = ?13, time_awareness = ?14,
    auto_compact = ?15, prompt_template = ?16, workspace_dir = ?17, updated_at = ?18
WHERE id = ?1
"#;

impl Store {
    /// 全部预设，按 `name` 升序（同名理论上不可能；`id` 只作稳定兜底）。
    ///
    /// **顺序刻意不随用量变**：这是管理界面里的一张表，套用一次就重排会让正在点的行
    /// 从光标下面跳走（e2e 真的抓到过一次「第二次点同一行，结果点到邻居」）。
    /// 「最近用过」是挑选场景的诉求，由「新建对话」的下拉在前面按 `useCount` 排一次；
    /// 表里靠 `useCount` / `lastUsedAt` 两列文字表达，不动顺序。
    pub async fn list_presets(&self) -> Result<Vec<AgentPreset>> {
        self.call(|conn| {
            let mut stmt = conn
                .prepare("SELECT * FROM agent_presets ORDER BY name ASC, id ASC")
                .map_err(crate::db::db_err)?;
            let rows = stmt
                .query_map([], row_to_preset)
                .map_err(crate::db::db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(crate::db::db_err)?);
            }
            Ok(out)
        })
        .await
    }

    pub async fn get_preset(&self, id: &str) -> Result<AgentPreset> {
        let id = id.to_string();
        self.call(move |conn| {
            conn.query_row(
                "SELECT * FROM agent_presets WHERE id = ?1",
                params![id],
                row_to_preset,
            )
            .optional()
            .map_err(crate::db::db_err)?
            .ok_or_else(|| Error::not_found(format!("预设 {id}")))
        })
        .await
    }

    /// 新建。名称已在存储层 `trim()`；空名 400，撞名 409。
    pub async fn create_preset(&self, preset: AgentPreset) -> Result<AgentPreset> {
        let mut preset = preset;
        preset.name = normalize_preset_name(&preset.name)?;
        let now = time::now_iso();
        if preset.id.trim().is_empty() {
            preset.id = AgentPreset::new_id();
        }
        preset.updated_at = now.clone();
        if preset.created_at.trim().is_empty() {
            preset.created_at = now;
        }
        // 使用计数是**服务端历史**，不是配方内容：复制（duplicate）、导入（import）
        // 都是新行，一律从 0 / NULL 起算。`INSERT_PRESET` 不写这两列，走表默认值；
        // 这里同步清空内存副本，保证返回值和库里一模一样。
        preset.use_count = 0;
        preset.last_used_at = None;
        self.call(move |conn| {
            conn.execute(
                INSERT_PRESET,
                params![
                    preset.id,
                    preset.name,
                    preset.description,
                    preset.system_prompt,
                    preset.provider_id,
                    preset.model_id,
                    preset.temperature,
                    preset.top_p,
                    preset.max_tokens,
                    preset.approval.as_str(),
                    json(&preset.allowed_tools),
                    json(&preset.skills),
                    preset.memory_scope.as_str(),
                    bool_to_i64(preset.time_awareness),
                    bool_to_i64(preset.auto_compact),
                    preset.prompt_template,
                    preset.workspace_dir,
                    preset.created_at,
                    preset.updated_at
                ],
            )
            .map_err(write_err)?;
            Ok(preset)
        })
        .await
    }

    /// 局部更新：一个事务里读 → 改 → 查重 → 写，`updated_at` 必然刷新。
    pub async fn update_preset(&self, id: &str, patch: PresetPatch) -> Result<AgentPreset> {
        let id = id.to_string();
        self.call_mut(move |conn| {
            let tx = conn.transaction().map_err(crate::db::db_err)?;
            let mut preset = tx
                .query_row(
                    "SELECT * FROM agent_presets WHERE id = ?1",
                    params![id],
                    row_to_preset,
                )
                .optional()
                .map_err(crate::db::db_err)?
                .ok_or_else(|| Error::not_found(format!("预设 {id}")))?;
            patch.apply(&mut preset);
            preset.name = normalize_preset_name(&preset.name)?;
            preset.updated_at = time::now_iso();

            let taken: Option<String> = tx
                .query_row(
                    "SELECT id FROM agent_presets WHERE trim(name) = ?1 AND id <> ?2",
                    params![preset.name, preset.id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(crate::db::db_err)?;
            if taken.is_some() {
                return Err(Error::conflict(format!(
                    "预设名「{}」已被占用",
                    preset.name
                )));
            }

            tx.execute(
                UPDATE_PRESET,
                params![
                    preset.id,
                    preset.name,
                    preset.description,
                    preset.system_prompt,
                    preset.provider_id,
                    preset.model_id,
                    preset.temperature,
                    preset.top_p,
                    preset.max_tokens,
                    preset.approval.as_str(),
                    json(&preset.allowed_tools),
                    json(&preset.skills),
                    preset.memory_scope.as_str(),
                    bool_to_i64(preset.time_awareness),
                    bool_to_i64(preset.auto_compact),
                    preset.prompt_template,
                    preset.workspace_dir,
                    preset.updated_at
                ],
            )
            .map_err(write_err)?;
            tx.commit().map_err(crate::db::db_err)?;
            Ok(preset)
        })
        .await
    }

    /// 记一次**真正落库**的套用：`use_count += 1`、`last_used_at = now`。
    ///
    /// 只在套用真的写进会话之后调用（`POST /api/sessions/{id}/preset`、以及带
    /// `presetId` 建会话）。预览只算不写，撤销回退的是会话状态——两者都不动计数，
    /// 因为计数记的是「这个配方被用过几次」的历史事实。
    ///
    /// 不刷新 `updated_at`：那是「配方内容改过」的时间，套用没有改内容。
    /// 预设不存在（比如刚被删）返回 `Ok(None)`，让调用方决定要不要报错。
    pub async fn mark_preset_used(&self, id: &str) -> Result<Option<AgentPreset>> {
        let id = id.to_string();
        self.call_mut(move |conn| {
            let tx = conn.transaction().map_err(crate::db::db_err)?;
            let changed = tx
                .execute(
                    "UPDATE agent_presets SET use_count = use_count + 1, last_used_at = ?2 \
                     WHERE id = ?1",
                    params![id, time::now_iso()],
                )
                .map_err(crate::db::db_err)?;
            if changed == 0 {
                return Ok(None);
            }
            let updated = tx
                .query_row(
                    "SELECT * FROM agent_presets WHERE id = ?1",
                    params![id],
                    row_to_preset,
                )
                .map_err(crate::db::db_err)?;
            tx.commit().map_err(crate::db::db_err)?;
            Ok(Some(updated))
        })
        .await
    }

    pub async fn delete_preset(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.call(move |conn| {
            let deleted = conn
                .execute("DELETE FROM agent_presets WHERE id = ?1", params![id])
                .map_err(crate::db::db_err)?;
            if deleted == 0 {
                return Err(Error::not_found(format!("预设 {id}")));
            }
            Ok(())
        })
        .await
    }

    /// 名称是否已被占用（`except_id` 用于改名时排除自己）。比较前 trim，大小写不折叠。
    pub async fn preset_name_taken(&self, name: &str, except_id: Option<&str>) -> Result<bool> {
        let name = normalize_preset_name(name)?;
        let except_id = except_id.map(str::to_string);
        self.call(move |conn| {
            let found: i64 = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM agent_presets WHERE trim(name) = ?1 AND id IS NOT ?2)",
                    params![name, except_id],
                    |row| row.get(0),
                )
                .map_err(crate::db::db_err)?;
            Ok(found != 0)
        })
        .await
    }
}
