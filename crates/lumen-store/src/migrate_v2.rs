//! 迁移 v2：多智能体编排（团队 / 队友 / 任务板）。
//!
//! 由 `lumen-store::schema::migrate` 按顺序执行；SQL 必须幂等（全部 `IF NOT EXISTS`），
//! 因为早前版本升级时可能一次性跳过多级。设计见 `docs/features/agent-teams.md`。

/// v2 迁移 SQL（B 线实现：团队、队友、任务、事件等表）。
pub const SQL: &str = r#"
CREATE TABLE IF NOT EXISTS workflows (
  id TEXT PRIMARY KEY, root_session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
  name TEXT NOT NULL, source TEXT NOT NULL, revision INTEGER NOT NULL DEFAULT 1 CHECK(revision > 0),
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL, UNIQUE(root_session_id, id)
);
CREATE TABLE IF NOT EXISTS schedules (
  id TEXT PRIMARY KEY, root_session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
  workflow_id TEXT NOT NULL, cron TEXT NOT NULL, timezone TEXT NOT NULL, input TEXT NOT NULL,
  paused INTEGER NOT NULL DEFAULT 0 CHECK(paused IN (0,1)), next_at TEXT NOT NULL,
  revision INTEGER NOT NULL DEFAULT 1 CHECK(revision > 0), created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  UNIQUE(root_session_id, id), FOREIGN KEY(root_session_id, workflow_id)
    REFERENCES workflows(root_session_id, id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS runs (
  id TEXT PRIMARY KEY, root_session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
  workflow_id TEXT, schedule_id TEXT, scheduled_at TEXT,
  kind TEXT NOT NULL CHECK(kind IN ('teammate','workflow','goal')),
  status TEXT NOT NULL CHECK(status IN ('queued','running','completed','blocked','failed','cancelled')),
  workspace_dir TEXT NOT NULL, spec TEXT NOT NULL, result TEXT, reason_code TEXT,
  round INTEGER NOT NULL DEFAULT 0 CHECK(round >= 0),
  max_rounds INTEGER NOT NULL DEFAULT 1 CHECK(max_rounds > 0 AND round <= max_rounds),
  budget_microusd INTEGER NOT NULL CHECK(budget_microusd >= 0),
  spent_microusd INTEGER NOT NULL DEFAULT 0 CHECK(spent_microusd >= 0),
  reserved_microusd INTEGER NOT NULL DEFAULT 0 CHECK(reserved_microusd >= 0),
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL, UNIQUE(root_session_id, id),
  UNIQUE(schedule_id, scheduled_at), CHECK((schedule_id IS NULL) = (scheduled_at IS NULL)),
  CHECK((kind = 'workflow') = (workflow_id IS NOT NULL)), CHECK(schedule_id IS NULL OR kind = 'workflow'),
  FOREIGN KEY(root_session_id, workflow_id) REFERENCES workflows(root_session_id, id) ON DELETE CASCADE,
  FOREIGN KEY(root_session_id, schedule_id) REFERENCES schedules(root_session_id, id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS teammates (
  id TEXT PRIMARY KEY, root_session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
  run_id TEXT NOT NULL, parent_id TEXT, session_id TEXT NOT NULL UNIQUE REFERENCES sessions(id) ON DELETE CASCADE,
  name TEXT NOT NULL, description TEXT NOT NULL, status TEXT NOT NULL CHECK(status IN ('running','inactive','failed')),
  provider_id TEXT NOT NULL, model_id TEXT NOT NULL, allowed_tools TEXT NOT NULL,
  approval_mode TEXT NOT NULL CHECK(approval_mode IN ('ask','read_only')),
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL, UNIQUE(root_session_id, id), UNIQUE(run_id, id), UNIQUE(run_id, name),
  CHECK(parent_id IS NULL OR parent_id <> id), CHECK(session_id <> root_session_id),
  FOREIGN KEY(root_session_id, run_id) REFERENCES runs(root_session_id, id) ON DELETE CASCADE,
  FOREIGN KEY(run_id, parent_id) REFERENCES teammates(run_id, id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS team_tasks (
  id TEXT PRIMARY KEY, root_session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
  title TEXT NOT NULL, description TEXT NOT NULL, owner TEXT, write_scopes TEXT NOT NULL DEFAULT '[]',
  status TEXT NOT NULL CHECK(status IN ('pending','in_progress','completed','blocked','failed','cancelled')),
  block_reason TEXT, revision INTEGER NOT NULL DEFAULT 1 CHECK(revision > 0),
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL, UNIQUE(root_session_id, id),
  CHECK(status <> 'in_progress' OR owner IS NOT NULL),
  FOREIGN KEY(root_session_id, owner) REFERENCES teammates(root_session_id, id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS task_dependencies (
  root_session_id TEXT NOT NULL, task_id TEXT NOT NULL, blocked_by TEXT NOT NULL,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL, PRIMARY KEY(root_session_id, task_id, blocked_by),
  CHECK(task_id <> blocked_by),
  FOREIGN KEY(root_session_id, task_id) REFERENCES team_tasks(root_session_id, id) ON DELETE CASCADE,
  FOREIGN KEY(root_session_id, blocked_by) REFERENCES team_tasks(root_session_id, id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS task_events (
  seq INTEGER PRIMARY KEY AUTOINCREMENT, root_session_id TEXT NOT NULL, task_id TEXT NOT NULL,
  actor_id TEXT NOT NULL, action TEXT NOT NULL, before_state TEXT, after_state TEXT NOT NULL,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  FOREIGN KEY(root_session_id, task_id) REFERENCES team_tasks(root_session_id, id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS team_messages (
  seq INTEGER PRIMARY KEY AUTOINCREMENT, run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
  sender_id TEXT, recipient_id TEXT, client_message_id TEXT NOT NULL, text TEXT NOT NULL,
  delivered_at TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, UNIQUE(run_id, client_message_id),
  CHECK(sender_id IS NOT recipient_id OR
    (sender_id IS NULL AND recipient_id IS NULL AND substr(client_message_id, 1, 11) = '@run-event:')),
  FOREIGN KEY(run_id, sender_id) REFERENCES teammates(run_id, id) ON DELETE CASCADE,
  FOREIGN KEY(run_id, recipient_id) REFERENCES teammates(run_id, id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_b_tasks_board ON team_tasks(root_session_id, status, updated_at);
CREATE INDEX IF NOT EXISTS idx_b_tasks_owner ON team_tasks(root_session_id, owner);
CREATE INDEX IF NOT EXISTS idx_b_dep_reverse ON task_dependencies(root_session_id, blocked_by);
CREATE INDEX IF NOT EXISTS idx_b_events_board ON task_events(root_session_id, seq);
CREATE INDEX IF NOT EXISTS idx_b_events_task ON task_events(root_session_id, task_id, seq);
CREATE INDEX IF NOT EXISTS idx_b_teammates_tree ON teammates(run_id, parent_id);
CREATE INDEX IF NOT EXISTS idx_b_teammates_root_run ON teammates(root_session_id, run_id);
CREATE INDEX IF NOT EXISTS idx_b_mail_inbox ON team_messages(run_id, recipient_id, seq);
CREATE INDEX IF NOT EXISTS idx_b_mail_sender ON team_messages(run_id, sender_id);
CREATE INDEX IF NOT EXISTS idx_b_schedules_due ON schedules(paused, next_at);
CREATE INDEX IF NOT EXISTS idx_b_schedules_workflow ON schedules(root_session_id, workflow_id);
CREATE INDEX IF NOT EXISTS idx_b_runs_root ON runs(root_session_id, status, created_at);
CREATE INDEX IF NOT EXISTS idx_b_runs_queue ON runs(status, created_at, id);
CREATE INDEX IF NOT EXISTS idx_b_runs_workflow ON runs(root_session_id, workflow_id);
CREATE INDEX IF NOT EXISTS idx_b_runs_schedule ON runs(root_session_id, schedule_id);
CREATE INDEX IF NOT EXISTS idx_b_mail_pending ON team_messages(run_id, seq) WHERE delivered_at IS NULL;
"#;
