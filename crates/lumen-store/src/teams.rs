//! 多智能体编排的存储层（B 线实现）。设计见 `docs/features/agent-teams.md`。

use std::path::{Component, Path, PathBuf};

use lumen_core::models::{teams::*, ApprovalMode, Session, SessionStatus};
use lumen_core::{ids, time, Error, Result};
use rusqlite::{params, Connection, OptionalExtension, Params, Row, TransactionBehavior};
use serde::{de::DeserializeOwned, Serialize};

use crate::db::{db_err, json, Store};

pub(crate) const RUN_EVENT_PREFIX: &str = "@run-event:";

pub(crate) fn decode<T: DeserializeOwned>(text: String) -> rusqlite::Result<T> {
    serde_json::from_str(&text).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}

pub(crate) fn read_json<T: DeserializeOwned>(row: &Row<'_>, key: &str) -> rusqlite::Result<T> {
    decode(row.get(key)?)
}

pub(crate) fn read_optional_json<T: DeserializeOwned>(
    row: &Row<'_>,
    key: &str,
) -> rusqlite::Result<Option<T>> {
    row.get::<_, Option<String>>(key)?.map(decode).transpose()
}

pub(crate) fn read_enum<T: DeserializeOwned>(row: &Row<'_>, key: &str) -> rusqlite::Result<T> {
    decode(json(&row.get::<_, String>(key)?))
}

pub(crate) fn encode<T: Serialize>(value: &T) -> Result<String> {
    Ok(serde_json::to_string(value)?)
}

pub(crate) fn all<T>(
    conn: &Connection,
    sql: &str,
    args: impl Params,
    mapper: fn(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    let mut stmt = conn.prepare(sql).map_err(db_err)?;
    let rows = stmt.query_map(args, mapper).map_err(db_err)?;
    rows.collect::<rusqlite::Result<_>>().map_err(db_err)
}

pub(crate) fn require_root(conn: &Connection, id: &str) -> Result<()> {
    conn.query_row(
        "SELECT 1 FROM sessions s WHERE s.id=?1 AND NOT EXISTS
         (SELECT 1 FROM teammates t WHERE t.session_id=s.id)",
        [id],
        |_| Ok(()),
    )
    .optional()
    .map_err(db_err)?
    .ok_or_else(|| Error::not_found(format!("根会话 {id}")))
}

pub(crate) fn write_error(e: rusqlite::Error) -> Error {
    match e.sqlite_error().map(|e| e.extended_code) {
        Some(
            rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE | rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY,
        ) => Error::conflict("编排记录已存在"),
        Some(rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY) => Error::not_found("编排记录的关联对象"),
        _ => db_err(e),
    }
}

#[derive(Debug, Clone, Default)]
pub struct NewTask {
    pub title: String,
    pub description: String,
    pub blocked_by: Vec<String>,
    pub write_scopes: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct TaskFilter {
    pub status: Option<TeamTaskStatus>,
    pub owner: Option<String>,
}

#[derive(Debug, Clone)]
pub enum TaskChange {
    Claim {
        owner: String,
    },
    Release,
    Complete,
    Block {
        reason: String,
    },
    Unblock,
    Fail,
    Cancel,
    Edit {
        title: Option<String>,
        description: Option<String>,
        blocked_by: Option<Vec<String>>,
        write_scopes: Option<Vec<String>>,
    },
}

const TASK_SELECT: &str = "SELECT t.*, (
    SELECT json_group_array(blocked_by) FROM (
        SELECT d.blocked_by FROM task_dependencies d
        WHERE d.root_session_id=t.root_session_id AND d.task_id=t.id ORDER BY d.blocked_by
    )) AS blocked_by FROM team_tasks t";

fn row_to_task(row: &Row<'_>) -> rusqlite::Result<TeamTask> {
    Ok(TeamTask {
        id: row.get("id")?,
        root_session_id: row.get("root_session_id")?,
        title: row.get("title")?,
        description: row.get("description")?,
        owner: row.get("owner")?,
        status: read_enum(row, "status")?,
        write_scopes: read_json(row, "write_scopes")?,
        blocked_by: read_json(row, "blocked_by")?,
        block_reason: row.get("block_reason")?,
        revision: row.get("revision")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn row_to_task_event(row: &Row<'_>) -> rusqlite::Result<TaskEvent> {
    Ok(TaskEvent {
        seq: row.get("seq")?,
        root_session_id: row.get("root_session_id")?,
        task_id: row.get("task_id")?,
        actor_id: row.get("actor_id")?,
        action: row.get("action")?,
        before_state: read_optional_json(row, "before_state")?,
        after_state: read_json(row, "after_state")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn row_to_dependency(row: &Row<'_>) -> rusqlite::Result<TaskDependency> {
    Ok(TaskDependency {
        root_session_id: row.get("root_session_id")?,
        task_id: row.get("task_id")?,
        blocked_by: row.get("blocked_by")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn task(conn: &Connection, root: &str, id: &str) -> Result<TeamTask> {
    conn.query_row(
        &format!("{TASK_SELECT} WHERE t.root_session_id=?1 AND t.id=?2"),
        [root, id],
        row_to_task,
    )
    .optional()
    .map_err(db_err)?
    .ok_or_else(|| Error::not_found(format!("团队任务 {id}")))
}

fn audit(
    conn: &Connection,
    before: Option<&TeamTask>,
    after: &TeamTask,
    actor: &str,
    action: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO task_events(root_session_id,task_id,actor_id,action,before_state,after_state,created_at,updated_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?7)",
        params![after.root_session_id, after.id, actor, action, before.map(encode).transpose()?, encode(after)?, after.updated_at],
    ).map_err(db_err)?;
    Ok(())
}

fn save_task(
    conn: &Connection,
    before: &TeamTask,
    after: &mut TeamTask,
    actor: &str,
    action: &str,
) -> Result<()> {
    after.revision = before
        .revision
        .checked_add(1)
        .ok_or_else(|| Error::conflict("任务版本已达上限"))?;
    after.updated_at = time::now_iso();
    let count = conn.execute(
        "UPDATE team_tasks SET title=?3, description=?4, owner=?5, status=?6, write_scopes=?7,
         block_reason=?8, revision=?9, updated_at=?10 WHERE root_session_id=?1 AND id=?2 AND revision=?11",
        params![after.root_session_id, after.id, after.title, after.description, after.owner,
            after.status.as_str(), encode(&after.write_scopes)?, after.block_reason, after.revision,
            after.updated_at, before.revision],
    ).map_err(write_error)?;
    if count != 1 {
        return Err(Error::conflict("任务版本不匹配"));
    }
    audit(conn, Some(before), after, actor, action)
}

fn board_actor(conn: &Connection, root: &str, actor: &str) -> Result<()> {
    if matches!(actor, "user" | "system") {
        return Ok(());
    }
    conn.query_row(
        "SELECT 1 FROM teammates WHERE root_session_id=?1 AND id=?2",
        [root, actor],
        |_| Ok(()),
    )
    .optional()
    .map_err(db_err)?
    .ok_or_else(|| Error::not_found(format!("队友 {actor}")))
}

fn insert_dependency(conn: &Connection, root: &str, id: &str, dep: &str, now: &str) -> Result<()> {
    if id == dep {
        return Err(Error::bad_request("任务不能依赖自身"));
    }
    task(conn, root, dep)?;
    let cycle: bool = conn
        .query_row(
            "WITH RECURSIVE ancestors(id) AS (
            SELECT ?1 UNION SELECT d.blocked_by FROM task_dependencies d
            JOIN ancestors a ON d.task_id=a.id WHERE d.root_session_id=?2
         ) SELECT EXISTS(SELECT 1 FROM ancestors WHERE id=?3)",
            [dep, root, id],
            |r| r.get(0),
        )
        .map_err(db_err)?;
    if cycle {
        return Err(Error::bad_request("任务依赖成环"));
    }
    conn.execute(
        "INSERT INTO task_dependencies(root_session_id,task_id,blocked_by,created_at,updated_at)
         VALUES (?1,?2,?3,?4,?4)",
        [root, id, dep, now],
    )
    .map_err(write_error)?;
    Ok(())
}

fn task_readiness(conn: &Connection, task: &TeamTask) -> Result<TeamTaskStatus> {
    let waiting: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM task_dependencies d JOIN team_tasks p ON p.id=d.blocked_by
          WHERE d.root_session_id=?1 AND d.task_id=?2 AND p.status <> 'completed')",
            [&task.root_session_id, &task.id],
            |r| r.get(0),
        )
        .map_err(db_err)?;
    Ok(if waiting || task.block_reason.is_some() {
        TeamTaskStatus::Blocked
    } else {
        TeamTaskStatus::Pending
    })
}

fn canonical_scope(root: Option<&Path>, input: &str) -> Result<String> {
    let mut relative = PathBuf::new();
    for part in Path::new(input).components() {
        match part {
            Component::Normal(part) => relative.push(part),
            Component::CurDir => {}
            _ => return Err(Error::bad_request("写入范围必须为工作区相对路径，不含 ..")),
        }
    }
    if input.trim().is_empty() {
        return Err(Error::bad_request("写入范围不能为空"));
    }
    if let Some(root) = root {
        let canonical_root = root.canonicalize()?;
        let mut candidate = canonical_root.clone();
        for component in relative.components() {
            candidate.push(component);
            match candidate.symlink_metadata() {
                Ok(_) => {
                    candidate = candidate.canonicalize()?;
                    if !candidate.starts_with(&canonical_root) {
                        return Err(Error::bad_request("写入范围越过工作区"));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        relative = candidate
            .strip_prefix(&canonical_root)
            .map_err(|_| Error::bad_request("写入范围越过工作区"))?
            .to_path_buf();
    }
    if relative.as_os_str().is_empty() {
        Ok(".".into())
    } else {
        relative
            .to_str()
            .map(str::to_owned)
            .ok_or_else(|| Error::bad_request("写入范围不是 UTF-8"))
    }
}

fn same_workspace(first: &Path, second: &Path) -> bool {
    if first == second {
        return true;
    }
    // Windows 上没有 inode 可比，走路径规范化那条路就够了；分开写是为了让
    // 两个平台各自的分支都只有一条 return（clippy 1.100 会盯「bool 字面量分支」）。
    same_file(first, second)
}

#[cfg(unix)]
fn same_file(first: &Path, second: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (first.metadata(), second.metadata()) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_file(_first: &Path, _second: &Path) -> bool {
    false
}

fn scopes_overlap(first: &str, second: &str) -> bool {
    first == "."
        || second == "."
        || Path::new(first).starts_with(second)
        || Path::new(second).starts_with(first)
}

fn normalize_scopes(conn: &Connection, root: &str, scopes: Vec<String>) -> Result<Vec<String>> {
    let workspace: Option<String> = conn
        .query_row(
            "SELECT workspace_dir FROM sessions WHERE id=?1",
            [root],
            |r| r.get(0),
        )
        .map_err(db_err)?;
    let mut normalized = scopes
        .into_iter()
        .map(|s| canonical_scope(workspace.as_deref().map(Path::new), &s))
        .collect::<Result<Vec<_>>>()?;
    normalized.sort_unstable();
    normalized.dedup();
    Ok(normalized)
}

impl Store {
    pub async fn create_task(&self, root: &str, actor: &str, input: NewTask) -> Result<TeamTask> {
        let (root, actor) = (root.to_owned(), actor.to_owned());
        self.call_mut(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            require_root(&tx, &root)?;
            board_actor(&tx, &root, &actor)?;
            if input.title.trim().is_empty() { return Err(Error::bad_request("任务标题不能为空")); }
            let id = ids::new_id();
            let now = time::now_iso();
            let scopes = normalize_scopes(&tx, &root, input.write_scopes)?;
            tx.execute(
                "INSERT INTO team_tasks(id,root_session_id,title,description,status,write_scopes,created_at,updated_at)
                 VALUES (?1,?2,?3,?4,'pending',?5,?6,?6)",
                params![id, root, input.title, input.description, encode(&scopes)?, now],
            ).map_err(write_error)?;
            for dep in input.blocked_by { insert_dependency(&tx, &root, &id, &dep, &now)?; }
            let mut after = task(&tx, &root, &id)?;
            after.status = task_readiness(&tx, &after)?;
            tx.execute("UPDATE team_tasks SET status=?2 WHERE id=?1", params![id, after.status.as_str()]).map_err(db_err)?;
            audit(&tx, None, &after, &actor, "create")?;
            tx.commit().map_err(db_err)?;
            Ok(after)
        }).await
    }

    pub async fn update_task_status(
        &self,
        root: &str,
        id: &str,
        expected_revision: i64,
        actor: &str,
        change: TaskChange,
    ) -> Result<TeamTask> {
        let (root, id, actor) = (root.to_owned(), id.to_owned(), actor.to_owned());
        self.call_mut(move |conn| {
            use TeamTaskStatus::*;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            let before = task(&tx, &root, &id)?;
            board_actor(&tx, &root, &actor)?;
            if before.revision != expected_revision { return Err(Error::conflict("任务版本不匹配")); }
            if before.status == Completed { return Err(Error::conflict("已完成任务为只读")); }
            let privileged = matches!(actor.as_str(), "user" | "system");
            let can_control = privileged || before.owner.as_deref() == Some(&actor);
            let mut after = before.clone();
            let action = match change {
                TaskChange::Claim { owner } if before.status == Pending && (privileged || actor == owner) => {
                    board_actor(&tx, &root, &owner)?;
                    if matches!(owner.as_str(), "user" | "system") { return Err(Error::bad_request("任务 owner 必须为队友")); }
                    if task_readiness(&tx, &before)? != Pending { return Err(Error::conflict("任务尚有依赖")); }
                    after.owner = Some(owner);
                    after.status = InProgress;
                    "claim"
                }
                TaskChange::Complete if can_control && matches!(before.status, Pending | InProgress) => {
                    if task_readiness(&tx, &before)? != Pending { return Err(Error::conflict("任务尚有依赖")); }
                    after.status = Completed;
                    "complete"
                }
                TaskChange::Release if can_control && matches!(before.status, InProgress | Failed | Cancelled) => {
                    after.owner = None;
                    after.status = task_readiness(&tx, &after)?;
                    "release"
                }
                TaskChange::Block { reason } if can_control && matches!(before.status, Pending | Blocked | InProgress) => {
                    if reason.trim().is_empty() { return Err(Error::bad_request("阻塞原因不能为空")); }
                    after.owner = None;
                    after.block_reason = Some(reason);
                    after.status = Blocked;
                    "block"
                }
                TaskChange::Unblock if can_control && before.status == Blocked => {
                    after.block_reason = None;
                    after.status = task_readiness(&tx, &after)?;
                    "unblock"
                }
                TaskChange::Fail if can_control && before.status == InProgress => {
                    after.owner = None;
                    after.status = Failed;
                    "fail"
                }
                TaskChange::Cancel if can_control && matches!(before.status, Pending | InProgress | Blocked | Failed) => {
                    after.owner = None;
                    after.status = Cancelled;
                    "cancel"
                }
                TaskChange::Edit { title, description, blocked_by, write_scopes } if can_control => {
                    if let Some(title) = title {
                        if title.trim().is_empty() { return Err(Error::bad_request("任务标题不能为空")); }
                        after.title = title;
                    }
                    if let Some(description) = description { after.description = description; }
                    if let Some(scopes) = write_scopes { after.write_scopes = normalize_scopes(&tx, &root, scopes)?; }
                    if let Some(deps) = blocked_by {
                        if !matches!(before.status, Pending | Blocked) { return Err(Error::conflict("只允许编辑尚未认领任务的依赖")); }
                        let mut deps = deps;
                        deps.sort_unstable();
                        deps.dedup();
                        let now = time::now_iso();
                        for dep in &before.blocked_by {
                            if !deps.contains(dep) {
                                tx.execute("DELETE FROM task_dependencies WHERE root_session_id=?1 AND task_id=?2 AND blocked_by=?3",
                                    params![root, id, dep]).map_err(db_err)?;
                            }
                        }
                        for dep in &deps {
                            if !before.blocked_by.contains(dep) { insert_dependency(&tx, &root, &id, dep, &now)?; }
                        }
                        after.blocked_by = deps;
                        after.status = task_readiness(&tx, &after)?;
                    }
                    "edit"
                }
                _ => return Err(Error::conflict("任务状态或操作者不允许此变更")),
            };
            save_task(&tx, &before, &mut after, &actor, action)?;
            if after.status == Completed {
                let dependents = all(&tx, &format!("{TASK_SELECT} WHERE t.root_session_id=?1 AND t.status='blocked' AND t.id IN (
                        SELECT task_id FROM task_dependencies WHERE root_session_id=?1 AND blocked_by=?2
                    ) ORDER BY t.id"), params![root, id], row_to_task)?;
                for dependent in dependents {
                    let mut next = dependent.clone();
                    next.status = task_readiness(&tx, &next)?;
                    if next.status != dependent.status { save_task(&tx, &dependent, &mut next, "system", "dependency_completed")?; }
                }
            }
            tx.commit().map_err(db_err)?;
            Ok(after)
        }).await
    }

    pub async fn get_task(&self, root: &str, id: &str) -> Result<TeamTask> {
        let (root, id) = (root.to_owned(), id.to_owned());
        self.call(move |conn| task(conn, &root, &id)).await
    }

    pub async fn list_tasks(&self, root: &str, filter: TaskFilter) -> Result<Vec<TeamTask>> {
        let root = root.to_owned();
        self.call(move |conn| {
            require_root(conn, &root)?;
            all(
                conn,
                &format!(
                    "{TASK_SELECT} WHERE t.root_session_id=?1 AND (?2 IS NULL OR t.status=?2)
                AND (?3 IS NULL OR t.owner=?3) ORDER BY t.updated_at DESC,t.id"
                ),
                params![
                    root,
                    filter.status.map(TeamTaskStatus::as_str),
                    filter.owner
                ],
                row_to_task,
            )
        })
        .await
    }

    /// Advisory only. Cross-board matches intentionally expose no other board data.
    pub async fn task_scope_conflicts(&self, root: &str) -> Result<Vec<ScopeConflict>> {
        let root = root.to_owned();
        self.call(move |conn| {
            require_root(conn, &root)?;
            let rows = all(
                conn,
                "SELECT t.id,t.root_session_id,t.write_scopes,s.workspace_dir
                FROM team_tasks t JOIN sessions s ON s.id=t.root_session_id
                WHERE t.status='in_progress' AND s.workspace_dir IS NOT NULL ORDER BY t.id",
                [],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        read_json::<Vec<String>>(r, "write_scopes")?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )?;
            let rows: Vec<_> = rows
                .into_iter()
                .filter_map(|(id, owner, scopes, workspace)| {
                    Path::new(&workspace)
                        .canonicalize()
                        .ok()
                        .map(|path| (id, owner, scopes, path))
                })
                .collect();
            let mut result = Vec::new();
            for (id, board, scopes, path) in rows.iter().filter(|(_, board, _, _)| board == &root) {
                for (other, other_board, other_scopes, other_path) in &rows {
                    if id == other || !same_workspace(path, other_path) {
                        continue;
                    }
                    for scope in scopes {
                        for other_scope in other_scopes.iter().filter(|s| scopes_overlap(scope, s))
                        {
                            let same_board = board == other_board;
                            let conflict = ScopeConflict {
                                task_id: id.clone(),
                                scope: scope.clone(),
                                other_task_id: same_board.then(|| other.clone()),
                                other_scope: same_board.then(|| other_scope.clone()),
                            };
                            if !result.contains(&conflict) {
                                result.push(conflict);
                            }
                        }
                    }
                }
            }
            Ok(result)
        })
        .await
    }

    pub async fn add_task_dependency(
        &self,
        root: &str,
        id: &str,
        blocked_by: &str,
        expected_revision: i64,
        actor: &str,
    ) -> Result<TeamTask> {
        let (root, id, dep, actor) = (
            root.to_owned(),
            id.to_owned(),
            blocked_by.to_owned(),
            actor.to_owned(),
        );
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            let before = task(&tx, &root, &id)?;
            board_actor(&tx, &root, &actor)?;
            if before.revision != expected_revision {
                return Err(Error::conflict("任务版本不匹配"));
            }
            if !matches!(actor.as_str(), "user" | "system")
                || !matches!(
                    before.status,
                    TeamTaskStatus::Pending | TeamTaskStatus::Blocked
                )
            {
                return Err(Error::conflict("只允许根用户或系统编辑尚未认领任务的依赖"));
            }
            insert_dependency(&tx, &root, &id, &dep, &time::now_iso())?;
            let mut after = task(&tx, &root, &id)?;
            after.status = task_readiness(&tx, &after)?;
            save_task(&tx, &before, &mut after, &actor, "add_dependency")?;
            tx.commit().map_err(db_err)?;
            Ok(after)
        })
        .await
    }

    pub async fn list_task_deps(&self, root: &str, id: &str) -> Result<Vec<TaskDependency>> {
        let (root, id) = (root.to_owned(), id.to_owned());
        self.call(move |conn| {
            task(conn, &root, &id)?;
            all(conn,"SELECT * FROM task_dependencies WHERE root_session_id=?1 AND task_id=?2 ORDER BY blocked_by", params![root,id], row_to_dependency)
        }).await
    }

    pub async fn task_events_after(
        &self,
        root: &str,
        seq: i64,
        limit: i64,
    ) -> Result<Vec<TaskEvent>> {
        let root = root.to_owned();
        self.call(move |conn| {
            require_root(conn, &root)?;
            if seq < 0 || !(1..=500).contains(&limit) { return Err(Error::bad_request("事件游标或页大小无效")); }
            all(conn, "SELECT * FROM task_events WHERE root_session_id=?1 AND seq>?2 ORDER BY seq LIMIT ?3", params![root,seq,limit], row_to_task_event)
        }).await
    }
}

fn row_to_teammate(row: &Row<'_>) -> rusqlite::Result<Teammate> {
    Ok(Teammate {
        id: row.get("id")?,
        root_session_id: row.get("root_session_id")?,
        run_id: row.get("run_id")?,
        parent_id: row.get("parent_id")?,
        session_id: row.get("session_id")?,
        name: row.get("name")?,
        description: row.get("description")?,
        status: read_enum(row, "status")?,
        provider_id: row.get("provider_id")?,
        model_id: row.get("model_id")?,
        allowed_tools: read_json(row, "allowed_tools")?,
        approval_mode: read_enum(row, "approval_mode")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn row_to_session(row: &Row<'_>) -> rusqlite::Result<Session> {
    Ok(Session {
        id: row.get("id")?,
        title: row.get("title")?,
        persona_id: row.get("persona_id")?,
        provider_id: row.get("provider_id")?,
        model_id: row.get("model_id")?,
        system_prompt_override: row.get("system_prompt_override")?,
        workspace_dir: row.get("workspace_dir")?,
        status: SessionStatus::parse(&row.get::<_, String>("status")?),
        pinned: row.get("pinned")?,
        parent_session_id: row.get("parent_session_id")?,
        forked_from_seq: row.get("forked_from_seq")?,
        message_count: row.get("message_count")?,
        last_message_preview: row.get("last_message_preview")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        last_message_at: row.get("last_message_at")?,
        meta: read_json(row, "meta")?,
    })
}

fn row_to_message(row: &Row<'_>) -> rusqlite::Result<TeamMessage> {
    Ok(TeamMessage {
        seq: row.get("seq")?,
        run_id: row.get("run_id")?,
        sender_id: row.get("sender_id")?,
        recipient_id: row.get("recipient_id")?,
        client_message_id: row.get("client_message_id")?,
        text: row.get("text")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        delivered_at: row.get("delivered_at")?,
    })
}

fn teammate(conn: &Connection, id: &str, run: Option<&str>) -> Result<Teammate> {
    conn.query_row(
        "SELECT * FROM teammates WHERE id=?1 AND (?2 IS NULL OR run_id=?2)",
        params![id, run],
        row_to_teammate,
    )
    .optional()
    .map_err(db_err)?
    .ok_or_else(|| Error::not_found(format!("队友 {id}")))
}

#[derive(Debug, Clone)]
pub struct NewTeammate {
    pub run_id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub description: String,
    pub task_excerpt: String,
    pub provider_id: String,
    pub model_id: String,
    pub allowed_tools: Vec<String>,
    pub approval_mode: ApprovalMode,
}

#[derive(Debug, Clone)]
pub struct NewTeamMessage {
    pub sender_id: Option<String>,
    pub recipient_id: Option<String>,
    pub client_message_id: String,
    pub text: String,
}

impl Store {
    pub async fn create_teammate_with_session(
        &self,
        input: NewTeammate,
    ) -> Result<(Teammate, Session)> {
        self.call_mut(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            let run = crate::orchestration::load_run(&tx, &input.run_id)?;
            if run.status.is_terminal() { return Err(Error::conflict("运行已终止")); }
            if input.name.trim().is_empty() || matches!(input.approval_mode, ApprovalMode::Auto) {
                return Err(Error::bad_request("队友名称或审批模式无效"));
            }
            if let Some(id) = &input.parent_id {
                let parent = teammate(&tx, id, Some(&run.id))?;
                if (parent.approval_mode == ApprovalMode::ReadOnly && input.approval_mode != ApprovalMode::ReadOnly)
                    || input.allowed_tools.iter().any(|tool| !parent.allowed_tools.contains(tool)) {
                    return Err(Error::bad_request("队友的工具和审批模式不得扩大父级权限"));
                }
            } else if let RunSpec::Teammate { opts, .. } = &run.spec {
                if (opts.approval_mode == ApprovalMode::ReadOnly && input.approval_mode != ApprovalMode::ReadOnly)
                    || input.allowed_tools.iter().any(|tool| !opts.allowed_tools.contains(tool)) {
                    return Err(Error::bad_request("队友的工具和审批模式不得超出运行限制"));
                }
            } else if input.approval_mode != ApprovalMode::ReadOnly {
                return Err(Error::bad_request("工作流和目标只允许只读审批模式"));
            }
            let count: i64 = tx.query_row("SELECT COUNT(*) FROM teammates WHERE run_id=?1", [&run.id], |r| r.get(0)).map_err(db_err)?;
            if count >= 128 { return Err(Error::conflict("运行队友数已达上限")); }
            let snippet: String = input.task_excerpt.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect();
            let mut session = Session::new(format!("{} · {snippet}", input.name));
            session.provider_id = Some(input.provider_id.clone());
            session.model_id = Some(input.model_id.clone());
            session.workspace_dir = Some(run.workspace_dir);
            let t = Teammate {
                id: ids::new_id(), root_session_id: run.root_session_id, run_id: run.id, parent_id: input.parent_id,
                session_id: session.id.clone(), name: input.name, description: input.description, status: TeammateStatus::Running,
                provider_id: input.provider_id, model_id: input.model_id, allowed_tools: input.allowed_tools,
                approval_mode: input.approval_mode, created_at: session.created_at.clone(), updated_at: session.updated_at.clone(),
            };
            tx.execute("INSERT INTO sessions(id,title,provider_id,model_id,workspace_dir,created_at,updated_at)
                VALUES (?1,?2,?3,?4,?5,?6,?7)", params![session.id,session.title,session.provider_id,session.model_id,
                session.workspace_dir,session.created_at,session.updated_at]).map_err(write_error)?;
            tx.execute("INSERT INTO teammates(id,root_session_id,run_id,parent_id,session_id,name,description,status,
                provider_id,model_id,allowed_tools,approval_mode,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
                params![t.id,t.root_session_id,t.run_id,t.parent_id,t.session_id,t.name,t.description,t.status.as_str(),t.provider_id,
                    t.model_id,encode(&t.allowed_tools)?,t.approval_mode.as_str(),t.created_at,t.updated_at]).map_err(write_error)?;
            tx.commit().map_err(db_err)?;
            Ok((t,session))
        }).await
    }

    pub async fn get_teammate(&self, id: &str) -> Result<Teammate> {
        let id = id.to_owned();
        self.call(move |conn| teammate(conn, &id, None)).await
    }

    pub async fn list_teammates(&self, root: &str) -> Result<Vec<Teammate>> {
        let root = root.to_owned();
        self.call(move |conn| {
            require_root(conn, &root)?;
            all(
                conn,
                "SELECT * FROM teammates WHERE root_session_id=?1 ORDER BY created_at,id",
                [root],
                row_to_teammate,
            )
        })
        .await
    }

    pub async fn update_teammate_status(
        &self,
        id: &str,
        status: TeammateStatus,
    ) -> Result<Teammate> {
        let id = id.to_owned();
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            tx.execute(
                "UPDATE teammates SET status=?2,updated_at=?3 WHERE id=?1",
                params![id, status.as_str(), time::now_iso()],
            )
            .map_err(db_err)?;
            let result = teammate(&tx, &id, None)?;
            tx.commit().map_err(db_err)?;
            Ok(result)
        })
        .await
    }

    pub async fn is_internal_session(&self, id: &str) -> Result<bool> {
        let id = id.to_owned();
        self.call(move |conn| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM teammates WHERE session_id=?1)",
                [id],
                |r| r.get(0),
            )
            .map_err(db_err)
        })
        .await
    }

    pub async fn visible_root_sessions(&self) -> Result<Vec<Session>> {
        self.list_sessions_with_visibility(crate::SessionFilter::default(), true)
            .await
    }

    pub async fn list_sessions_with_visibility(
        &self,
        filter: crate::SessionFilter,
        exclude_internal: bool,
    ) -> Result<Vec<Session>> {
        if !exclude_internal {
            let mut filter = filter;
            filter.include_internal = true;
            return self.list_sessions(filter).await;
        }
        self.call(move |conn| {
            let q = filter.query.unwrap_or_default();
            let like = format!("%{q}%");
            let limit = if filter.limit <= 0 { 100 } else { filter.limit.min(500) };
            all(conn, "SELECT s.*,
                    (SELECT COUNT(*) FROM messages m WHERE m.session_id=s.id AND m.folded_block_id IS NULL) AS message_count,
                    (SELECT substr(json_extract(m.parts,'$[0].text'),1,180) FROM messages m WHERE m.session_id=s.id
                     AND m.role IN ('user','assistant') AND m.parts <> '[]' ORDER BY m.seq DESC LIMIT 1) AS last_message_preview
                FROM sessions s WHERE NOT EXISTS (SELECT 1 FROM teammates t WHERE t.session_id=s.id)
                AND (?1 OR s.status <> 'archived') AND (?2='' OR s.title LIKE ?3 OR s.last_message_at IS NOT NULL AND EXISTS (
                    SELECT 1 FROM messages m WHERE m.session_id=s.id AND m.parts LIKE ?3
                )) ORDER BY s.pinned DESC,COALESCE(s.last_message_at,s.updated_at) DESC LIMIT ?4 OFFSET ?5",
                params![filter.include_archived,q,like,limit,filter.offset], row_to_session)
        }).await
    }

    pub async fn post_mailbox(&self, run_id: &str, input: NewTeamMessage) -> Result<TeamMessage> {
        let run_id = run_id.to_owned();
        self.call_mut(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            if input.client_message_id.trim().is_empty() || input.client_message_id.starts_with(RUN_EVENT_PREFIX)
                || input.text.trim().is_empty() || input.text.len() > 8192 {
                return Err(Error::bad_request("信箱内容或客户端消息 ID 无效"));
            }
            if let Some(existing) = tx.query_row("SELECT * FROM team_messages WHERE run_id=?1 AND client_message_id=?2",
                params![run_id,input.client_message_id], row_to_message).optional().map_err(db_err)? {
                if existing.sender_id == input.sender_id && existing.recipient_id == input.recipient_id && existing.text == input.text {
                    return Ok(existing);
                }
                return Err(Error::conflict("客户端消息 ID 已被不同内容使用"));
            }
            let run = crate::orchestration::load_run(&tx,&run_id)?;
            if run.status.is_terminal() { return Err(Error::conflict("运行信箱只读")); }
            let sender = input.sender_id.as_deref().map(|id| teammate(&tx,id,Some(&run_id))).transpose()?;
            let recipient = input.recipient_id.as_deref().map(|id| teammate(&tx,id,Some(&run_id))).transpose()?;
            if input.sender_id == input.recipient_id || !(sender.as_ref().is_some_and(|s| s.parent_id == input.recipient_id)
                || recipient.as_ref().is_some_and(|r| r.parent_id == input.sender_id)) {
                return Err(Error::bad_request("信箱仅允许同一运行内直接父子通信"));
            }
            let now = time::now_iso();
            let result = tx.query_row("INSERT INTO team_messages(run_id,sender_id,recipient_id,client_message_id,text,created_at,updated_at)
                VALUES (?1,?2,?3,?4,?5,?6,?6) RETURNING *", params![run_id,input.sender_id,input.recipient_id,input.client_message_id,input.text,now], row_to_message)
                .map_err(write_error)?;
            tx.commit().map_err(db_err)?;
            Ok(result)
        }).await
    }

    pub async fn mailbox_after(
        &self,
        run_id: &str,
        seq: i64,
        limit: i64,
    ) -> Result<Vec<TeamMessage>> {
        let run_id = run_id.to_owned();
        self.call(move |conn| {
            crate::orchestration::load_run(conn,&run_id)?;
            if seq < 0 || !(1..=500).contains(&limit) { return Err(Error::bad_request("消息游标或页大小无效")); }
            all(conn,"SELECT * FROM team_messages WHERE run_id=?1 AND seq>?2 AND (sender_id IS NOT NULL OR recipient_id IS NOT NULL) ORDER BY seq LIMIT ?3",
                params![run_id,seq,limit], row_to_message)
        }).await
    }

    pub async fn pending_mailbox(&self, run_id: &str) -> Result<Vec<TeamMessage>> {
        let run_id = run_id.to_owned();
        self.call(move |conn| {
            crate::orchestration::load_run(conn, &run_id)?;
            all(
                conn,
                "SELECT * FROM team_messages WHERE run_id=?1 AND delivered_at IS NULL AND
                (sender_id IS NOT NULL OR recipient_id IS NOT NULL) ORDER BY seq",
                [run_id],
                row_to_message,
            )
        })
        .await
    }

    pub async fn mark_mailbox_delivered(&self, run_id: &str, seq: i64) -> Result<TeamMessage> {
        let run_id = run_id.to_owned();
        self.call(move |conn| conn.query_row(
            "UPDATE team_messages SET updated_at=COALESCE(delivered_at,?3),delivered_at=COALESCE(delivered_at,?3)
             WHERE run_id=?1 AND seq=?2 AND (sender_id IS NOT NULL OR recipient_id IS NOT NULL) RETURNING *",
            params![run_id,seq,time::now_iso()], row_to_message,
        ).optional().map_err(db_err)?.ok_or_else(|| Error::not_found(format!("信箱消息 {seq}")))).await
    }
}
