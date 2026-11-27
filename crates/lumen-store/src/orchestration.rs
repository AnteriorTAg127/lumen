//! 编排定义、调度与运行状态（B 线实现）。设计见 `docs/features/agent-teams.md`。

use lumen_core::models::{teams::*, ApprovalMode};
use lumen_core::{ids, time, Error, Result};
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::db::{db_err, Store};
use crate::teams::{
    all, encode, read_enum, read_json, read_optional_json, require_root, write_error,
    RUN_EVENT_PREFIX,
};

#[derive(Debug, Clone)]
pub struct NewSchedule {
    pub workflow_id: String,
    pub cron: String,
    pub timezone: String,
    pub input: Value,
    pub next_at: String,
}

#[derive(Debug, Clone)]
pub struct NewRun {
    pub root_session_id: String,
    pub workflow_id: Option<String>,
    pub schedule_id: Option<String>,
    pub scheduled_at: Option<String>,
    pub workspace_dir: String,
    pub spec: RunSpec,
    pub max_rounds: u32,
    pub budget_microusd: i64,
}

#[derive(Debug, Clone)]
pub struct RunUpdate {
    pub expected_status: RunStatus,
    pub expected_round: u32,
    pub status: RunStatus,
    pub round: u32,
    pub result: Option<Value>,
    pub reason_code: Option<String>,
}

fn row_to_workflow(row: &Row<'_>) -> rusqlite::Result<Workflow> {
    Ok(Workflow {
        id: row.get("id")?,
        root_session_id: row.get("root_session_id")?,
        name: row.get("name")?,
        source: row.get("source")?,
        revision: row.get("revision")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn row_to_schedule(row: &Row<'_>) -> rusqlite::Result<Schedule> {
    Ok(Schedule {
        id: row.get("id")?,
        root_session_id: row.get("root_session_id")?,
        workflow_id: row.get("workflow_id")?,
        cron: row.get("cron")?,
        timezone: row.get("timezone")?,
        input: read_json(row, "input")?,
        paused: row.get("paused")?,
        next_at: row.get("next_at")?,
        revision: row.get("revision")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn row_to_run(row: &Row<'_>) -> rusqlite::Result<Run> {
    Ok(Run {
        id: row.get("id")?,
        root_session_id: row.get("root_session_id")?,
        workflow_id: row.get("workflow_id")?,
        schedule_id: row.get("schedule_id")?,
        scheduled_at: row.get("scheduled_at")?,
        kind: read_enum(row, "kind")?,
        status: read_enum(row, "status")?,
        workspace_dir: row.get("workspace_dir")?,
        spec: read_json(row, "spec")?,
        result: read_optional_json(row, "result")?,
        reason_code: row.get("reason_code")?,
        round: row.get("round")?,
        max_rounds: row.get("max_rounds")?,
        budget_microusd: row.get("budget_microusd")?,
        spent_microusd: row.get("spent_microusd")?,
        reserved_microusd: row.get("reserved_microusd")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

pub(crate) fn load_run(conn: &Connection, id: &str) -> Result<Run> {
    conn.query_row("SELECT * FROM runs WHERE id=?1", [id], row_to_run)
        .optional()
        .map_err(db_err)?
        .ok_or_else(|| Error::not_found(format!("运行 {id}")))
}

fn workflow(conn: &Connection, root: &str, id: &str) -> Result<Workflow> {
    conn.query_row(
        "SELECT * FROM workflows WHERE root_session_id=?1 AND id=?2",
        [root, id],
        row_to_workflow,
    )
    .optional()
    .map_err(db_err)?
    .ok_or_else(|| Error::not_found(format!("工作流 {id}")))
}

fn schedule(conn: &Connection, root: &str, id: &str) -> Result<Schedule> {
    conn.query_row(
        "SELECT * FROM schedules WHERE root_session_id=?1 AND id=?2",
        [root, id],
        row_to_schedule,
    )
    .optional()
    .map_err(db_err)?
    .ok_or_else(|| Error::not_found(format!("计划 {id}")))
}

fn normalized_utc(text: &str) -> Result<String> {
    let instant = chrono::DateTime::parse_from_rfc3339(text)
        .map_err(|_| Error::bad_request("无效的 ISO 8601 时间"))?;
    Ok(instant
        .to_utc()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

fn validate_workflow(name: &str, source: &str) -> Result<()> {
    if name.trim().is_empty() || source.trim().is_empty() || source.len() > 32 * 1024 {
        return Err(Error::bad_request("工作流名称或源码无效"));
    }
    Ok(())
}

fn validate_schedule(cron: &str, timezone: &str) -> Result<()> {
    if cron.split_whitespace().count() != 5 || timezone.trim().is_empty() {
        return Err(Error::bad_request("需要五段 cron 与显式时区"));
    }
    Ok(())
}

fn apply_run_update(conn: &Connection, current: &Run, update: RunUpdate) -> Result<Run> {
    use RunStatus::*;
    if current.status != update.expected_status || current.round != update.expected_round {
        return Err(Error::conflict("运行状态或轮次已变更"));
    }
    let legal = match current.status {
        Queued => matches!(update.status, Running | Blocked | Failed | Cancelled),
        Running => update.status != Queued,
        _ => false,
    };
    if !legal
        || update.round < current.round
        || update.round > current.max_rounds
        || update.round - current.round > 1
        || (current.status == Queued && update.round != current.round)
    {
        return Err(Error::bad_request("非法的运行状态或轮次迁移"));
    }
    conn.query_row("UPDATE runs SET status=?2,round=?3,result=?4,reason_code=?5,updated_at=?6 WHERE id=?1 RETURNING *",
        params![current.id,update.status.as_str(),update.round,update.result.as_ref().map(encode).transpose()?,update.reason_code,time::now_iso()],
        row_to_run).map_err(db_err)
}

impl Store {
    pub async fn create_workflow(&self, root: &str, name: &str, source: &str) -> Result<Workflow> {
        let (root, name, source) = (root.to_owned(), name.to_owned(), source.to_owned());
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            require_root(&tx, &root)?;
            validate_workflow(&name, &source)?;
            let row = tx
                .query_row(
                    "INSERT INTO workflows(id,root_session_id,name,source,created_at,updated_at)
                VALUES (?1,?2,?3,?4,?5,?5) RETURNING *",
                    params![ids::new_id(), root, name, source, time::now_iso()],
                    row_to_workflow,
                )
                .map_err(write_error)?;
            tx.commit().map_err(db_err)?;
            Ok(row)
        })
        .await
    }

    pub async fn get_workflow(&self, root: &str, id: &str) -> Result<Workflow> {
        let (root, id) = (root.to_owned(), id.to_owned());
        self.call(move |conn| workflow(conn, &root, &id)).await
    }

    pub async fn list_workflows(&self, root: &str) -> Result<Vec<Workflow>> {
        let root = root.to_owned();
        self.call(move |conn| {
            require_root(conn, &root)?;
            all(
                conn,
                "SELECT * FROM workflows WHERE root_session_id=?1 ORDER BY updated_at DESC,id",
                [root],
                row_to_workflow,
            )
        })
        .await
    }

    pub async fn update_workflow(
        &self,
        root: &str,
        id: &str,
        expected_revision: i64,
        name: Option<String>,
        source: Option<String>,
    ) -> Result<Workflow> {
        let (root, id) = (root.to_owned(), id.to_owned());
        self.call_mut(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            let row = workflow(&tx,&root,&id)?;
            if row.revision != expected_revision { return Err(Error::conflict("工作流版本不匹配")); }
            let name = name.unwrap_or(row.name);
            let source = source.unwrap_or(row.source);
            validate_workflow(&name,&source)?;
            let revision = expected_revision.checked_add(1).ok_or_else(|| Error::conflict("工作流版本已达上限"))?;
            let result = tx.query_row("UPDATE workflows SET name=?3,source=?4,revision=?5,updated_at=?6 WHERE root_session_id=?1 AND id=?2 RETURNING *",
                params![root,id,name,source,revision,time::now_iso()], row_to_workflow).map_err(db_err)?;
            tx.commit().map_err(db_err)?;
            Ok(result)
        }).await
    }

    pub async fn create_schedule(&self, root: &str, input: NewSchedule) -> Result<Schedule> {
        let root = root.to_owned();
        self.call_mut(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            workflow(&tx,&root,&input.workflow_id)?;
            validate_schedule(&input.cron,&input.timezone)?;
            let next_at = normalized_utc(&input.next_at)?;
            let row = tx.query_row("INSERT INTO schedules(id,root_session_id,workflow_id,cron,timezone,input,next_at,created_at,updated_at)
                VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?8) RETURNING *", params![ids::new_id(),root,input.workflow_id,input.cron,input.timezone,
                    encode(&input.input)?,next_at,time::now_iso()], row_to_schedule).map_err(write_error)?;
            tx.commit().map_err(db_err)?;
            Ok(row)
        }).await
    }

    /// 全局计划清单（调度器用）：按 `next_at` 升序。
    pub async fn all_schedules(&self) -> Result<Vec<Schedule>> {
        self.call(|conn| {
            all(
                conn,
                "SELECT * FROM schedules ORDER BY next_at,id",
                [],
                row_to_schedule,
            )
        })
        .await
    }

    /// 已到期且未暂停的计划。
    pub async fn due_schedules(&self, now: &str) -> Result<Vec<Schedule>> {
        let now = normalized_utc(now)?;
        self.call(move |conn| {
            all(
                conn,
                "SELECT * FROM schedules WHERE paused=0 AND next_at<=?1 ORDER BY next_at,id",
                [now],
                row_to_schedule,
            )
        })
        .await
    }

    pub async fn get_schedule(&self, root: &str, id: &str) -> Result<Schedule> {
        let (root, id) = (root.to_owned(), id.to_owned());
        self.call(move |conn| schedule(conn, &root, &id)).await
    }

    pub async fn list_schedules(&self, root: &str) -> Result<Vec<Schedule>> {
        let root = root.to_owned();
        self.call(move |conn| {
            require_root(conn, &root)?;
            all(
                conn,
                "SELECT * FROM schedules WHERE root_session_id=?1 ORDER BY next_at,id",
                [root],
                row_to_schedule,
            )
        })
        .await
    }

    /// Replace the editable snapshot, using `revision` as the expected revision.
    pub async fn update_schedule(&self, edit: Schedule) -> Result<Schedule> {
        self.call_mut(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            let old = schedule(&tx,&edit.root_session_id,&edit.id)?;
            if old.revision != edit.revision { return Err(Error::conflict("计划版本不匹配")); }
            if old.workflow_id != edit.workflow_id { return Err(Error::bad_request("计划关联的工作流不可更改")); }
            validate_schedule(&edit.cron,&edit.timezone)?;
            let revision = edit.revision.checked_add(1).ok_or_else(|| Error::conflict("计划版本已达上限"))?;
            let row = tx.query_row("UPDATE schedules SET cron=?3,timezone=?4,input=?5,paused=?6,next_at=?7,revision=?8,updated_at=?9
                WHERE root_session_id=?1 AND id=?2 RETURNING *", params![edit.root_session_id,edit.id,edit.cron,edit.timezone,
                    encode(&edit.input)?,edit.paused,normalized_utc(&edit.next_at)?,revision,time::now_iso()], row_to_schedule).map_err(db_err)?;
            tx.commit().map_err(db_err)?;
            Ok(row)
        }).await
    }

    pub async fn create_run(&self, input: NewRun) -> Result<Run> {
        self.call_mut(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            require_root(&tx,&input.root_session_id)?;
            let kind = input.spec.kind();
            if input.budget_microusd < 0 || input.max_rounds == 0 || (kind == RunKind::Workflow) != input.workflow_id.is_some()
                || input.schedule_id.is_some() != input.scheduled_at.is_some() || (kind != RunKind::Workflow && input.schedule_id.is_some()) {
                return Err(Error::bad_request("运行类别、调度绑定、轮次或预算不合法"));
            }
            if let RunSpec::Teammate { opts, .. } = &input.spec {
                if opts.approval_mode == ApprovalMode::Auto { return Err(Error::bad_request("编排运行不支持 auto 审批")); }
            }
            let scheduled_at = input.scheduled_at.as_deref().map(normalized_utc).transpose()?;
            if let Some(workflow_id) = &input.workflow_id { workflow(&tx,&input.root_session_id,workflow_id)?; }
            if let Some(schedule_id) = &input.schedule_id {
                let scheduled = schedule(&tx,&input.root_session_id,schedule_id)?;
                if Some(&scheduled.workflow_id) != input.workflow_id.as_ref() { return Err(Error::bad_request("运行与计划的工作流不一致")); }
                if scheduled.paused { return Err(Error::conflict("计划已暂停")); }
                let active: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM runs WHERE schedule_id=?1 AND status IN ('queued','running'))", [schedule_id], |r| r.get(0)).map_err(db_err)?;
                if active { return Err(Error::conflict("计划已有进行中的运行")); }
            }
            let queued: i64 = tx.query_row("SELECT COUNT(*) FROM runs WHERE status='queued'", [], |r| r.get(0)).map_err(db_err)?;
            if queued >= 128 { return Err(Error::conflict("运行队列已满")); }
            let workspace = std::path::Path::new(&input.workspace_dir).canonicalize().map_err(|_| Error::bad_request("运行工作区不可用"))?;
            let workspace = workspace.to_str().ok_or_else(|| Error::bad_request("运行工作区不是 UTF-8"))?;
            let row = tx.query_row("INSERT INTO runs(id,root_session_id,workflow_id,schedule_id,scheduled_at,kind,status,workspace_dir,spec,
                max_rounds,budget_microusd,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?6,'queued',?7,?8,?9,?10,?11,?11) RETURNING *",
                params![ids::new_id(),input.root_session_id,input.workflow_id,input.schedule_id,scheduled_at,kind.as_str(),workspace,
                    encode(&input.spec)?,input.max_rounds,input.budget_microusd,time::now_iso()], row_to_run).map_err(write_error)?;
            tx.commit().map_err(db_err)?;
            Ok(row)
        }).await
    }

    pub async fn get_run(&self, id: &str) -> Result<Run> {
        let id = id.to_owned();
        self.call(move |conn| load_run(conn, &id)).await
    }

    pub async fn list_runs(&self, root: &str, status: Option<RunStatus>) -> Result<Vec<Run>> {
        let root = root.to_owned();
        self.call(move |conn| {
            require_root(conn,&root)?;
            all(conn,"SELECT * FROM runs WHERE root_session_id=?1 AND (?2 IS NULL OR status=?2) ORDER BY created_at DESC,id",
                params![root,status.map(RunStatus::as_str)], row_to_run)
        }).await
    }

    pub async fn update_run(&self, id: &str, update: RunUpdate) -> Result<Run> {
        let id = id.to_owned();
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            let current = load_run(&tx, &id)?;
            let row = apply_run_update(&tx, &current, update)?;
            tx.commit().map_err(db_err)?;
            Ok(row)
        })
        .await
    }

    pub async fn finish_run(
        &self,
        id: &str,
        status: RunStatus,
        result: Option<Value>,
        reason_code: Option<String>,
    ) -> Result<Run> {
        if !status.is_terminal() {
            return Err(Error::bad_request("finish_run 需要运行终态"));
        }
        let id = id.to_owned();
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_err)?;
            let current = load_run(&tx, &id)?;
            if current.status == status
                && current.result == result
                && current.reason_code == reason_code
            {
                return Ok(current);
            }
            let row = apply_run_update(
                &tx,
                &current,
                RunUpdate {
                    expected_status: current.status,
                    expected_round: current.round,
                    status,
                    round: current.round,
                    result,
                    reason_code,
                },
            )?;
            tx.commit().map_err(db_err)?;
            Ok(row)
        })
        .await
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventData {
    kind: String,
    payload: Value,
}

fn row_to_run_event(row: &Row<'_>) -> rusqlite::Result<RunEvent> {
    let data: EventData = read_json(row, "text")?;
    Ok(RunEvent {
        seq: row.get("seq")?,
        run_id: row.get("run_id")?,
        kind: data.kind,
        payload: data.payload,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn budget_summary(run: &Run) -> RunBudgetSummary {
    RunBudgetSummary {
        run_id: run.id.clone(),
        budget_microusd: run.budget_microusd,
        spent_microusd: run.spent_microusd,
        reserved_microusd: run.reserved_microusd,
        available_microusd: run.budget_microusd - run.spent_microusd - run.reserved_microusd,
    }
}

impl Store {
    pub async fn append_run_event(
        &self,
        run_id: &str,
        kind: &str,
        payload: Value,
    ) -> Result<RunEvent> {
        let (run_id, kind) = (run_id.to_owned(), kind.to_owned());
        self.call(move |conn| {
            if kind.trim().is_empty() {
                return Err(Error::bad_request("运行事件类别不能为空"));
            }
            let text = encode(&EventData { kind, payload })?;
            conn.query_row(
                "INSERT INTO team_messages(run_id,client_message_id,text,created_at,updated_at)
                VALUES (?1,?2,?3,?4,?4) RETURNING *",
                params![
                    run_id,
                    format!("{RUN_EVENT_PREFIX}{}", ids::new_id()),
                    text,
                    time::now_iso()
                ],
                row_to_run_event,
            )
            .map_err(write_error)
        })
        .await
    }

    pub async fn run_events_after(&self, run_id: &str, seq: i64) -> Result<Vec<RunEvent>> {
        let run_id = run_id.to_owned();
        self.call(move |conn| {
            load_run(conn,&run_id)?;
            if seq < 0 { return Err(Error::bad_request("运行事件游标无效")); }
            all(conn,"SELECT * FROM team_messages WHERE run_id=?1 AND seq>?2 AND sender_id IS NULL AND recipient_id IS NULL ORDER BY seq",
                params![run_id,seq], row_to_run_event)
        }).await
    }

    pub async fn latest_run_event_seq(&self, run_id: &str) -> Result<i64> {
        let run_id = run_id.to_owned();
        self.call(move |conn| {
            load_run(conn,&run_id)?;
            conn.query_row("SELECT COALESCE(MAX(seq),0) FROM team_messages WHERE run_id=?1 AND sender_id IS NULL AND recipient_id IS NULL",
                [run_id], |r| r.get(0)).map_err(db_err)
        }).await
    }

    /// Atomically reserve the upper bound of the next charge; no write on insufficient funds.
    pub async fn reserve_budget(&self, run_id: &str, micro_usd: i64) -> Result<bool> {
        if micro_usd < 0 {
            return Err(Error::bad_request("预占金额不能为负数"));
        }
        let run_id = run_id.to_owned();
        self.call_mut(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            let changed = tx.execute("UPDATE runs SET reserved_microusd=reserved_microusd+?2,updated_at=?3
                WHERE id=?1 AND status IN ('queued','running') AND ?2 <= budget_microusd - spent_microusd - reserved_microusd",
                params![run_id,micro_usd,time::now_iso()]).map_err(db_err)?;
            if changed == 0 {
                let run = load_run(&tx,&run_id)?;
                if run.status.is_terminal() { return Err(Error::conflict("运行已终止")); }
            }
            tx.commit().map_err(db_err)?;
            Ok(changed == 1)
        }).await
    }

    /// Settle the entire outstanding batch. Use `settle_budget_reservation` for parallel charges.
    pub async fn settle_budget(
        &self,
        run_id: &str,
        actual_micro_usd: i64,
    ) -> Result<RunBudgetSummary> {
        self.settle_budget_inner(run_id, None, actual_micro_usd)
            .await
    }

    /// Return the unused part of one reservation without releasing other concurrent reservations.
    pub async fn settle_budget_reservation(
        &self,
        run_id: &str,
        reserved_micro_usd: i64,
        actual_micro_usd: i64,
    ) -> Result<RunBudgetSummary> {
        self.settle_budget_inner(run_id, Some(reserved_micro_usd), actual_micro_usd)
            .await
    }

    pub async fn release_budget(
        &self,
        run_id: &str,
        reserved_micro_usd: i64,
    ) -> Result<RunBudgetSummary> {
        self.settle_budget_reservation(run_id, reserved_micro_usd, 0)
            .await
    }

    async fn settle_budget_inner(
        &self,
        run_id: &str,
        reserved_micro_usd: Option<i64>,
        actual_micro_usd: i64,
    ) -> Result<RunBudgetSummary> {
        if actual_micro_usd < 0 || reserved_micro_usd.is_some_and(|x| x < 0) {
            return Err(Error::bad_request("预算金额不能为负数"));
        }
        let run_id = run_id.to_owned();
        self.call_mut(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(db_err)?;
            let run = load_run(&tx,&run_id)?;
            let reserved = reserved_micro_usd.unwrap_or(run.reserved_microusd);
            if reserved > run.reserved_microusd { return Err(Error::conflict("待结算预占不足")); }
            if actual_micro_usd > reserved { return Err(Error::bad_request("实际费用超过预占上界")); }
            let row = tx.query_row("UPDATE runs SET reserved_microusd=reserved_microusd-?2,spent_microusd=spent_microusd+?3,updated_at=?4
                WHERE id=?1 RETURNING *", params![run_id,reserved,actual_micro_usd,time::now_iso()],row_to_run).map_err(db_err)?;
            tx.commit().map_err(db_err)?;
            Ok(budget_summary(&row))
        }).await
    }

    pub async fn run_budget_summary(&self, run_id: &str) -> Result<RunBudgetSummary> {
        let run_id = run_id.to_owned();
        self.call(move |conn| Ok(budget_summary(&load_run(conn, &run_id)?)))
            .await
    }
}
