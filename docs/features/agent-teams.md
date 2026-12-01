# Lumen 里程碑 B：多智能体与任务编排

状态：待确认。对应迭代总纲 M3（`docs/features/README.md:25`）；以下的新类型、端点与行为均为设计，未上线。

## 1. 背景与目标

`AgentService::run_turn` 接收一个 `TurnRequest` 和一个 `mpsc::Sender<ChatEvent>`，返回 `Result<TurnOutcome>`（`crates/lumen-agent/src/lib.rs:36`、`crates/lumen-agent/src/lib.rs:72`、`crates/lumen-agent/src/lib.rs:119`）。`TurnRequest` 携带单会话 ID、模型/人设覆盖、审批模式与取消标志；`TurnOutcome` 提供消息 ID、回合用量、步数、取消状态和新增折叠块。它没有任务依赖、跨会话归属或跨进程续跑语义。现有待办按 `session_id` 存储（`crates/lumen-store/src/schema.rs:138`），保留为对话草稿清单，不拿它充当团队任务板。

验收判据：

1. Mock 并行处理 20 个文件夹具；同一时刻至多 4 个子代理执行回合，汇总结果恰好覆盖 20 个输入。
2. 32 个请求用同一任务版本并发认领，只有一个成功，且只新增一条认领审计记录。
3. 在目标第一轮完成后重启，第二轮使用不同 `sessionId`，从工作区检查点续跑；达到轮次上限后不再发模型请求。
4. 模拟停机跨过 3 个定时点，启动后只入队最近一次；同一 UTC 定时点反复恢复只产生一个运行。
5. 预算不足时不发出下一次付费模型请求；取消传至全部后代，审批队列清空；断开运行 SSE 后任务继续。

## 2. 用户故事

1. 维护者要求并行审阅 20 个 Markdown 文件的断链、标题与术语，最后收到按文件排序的清单以及失败项。
2. 一人登记「迁移测试」和「新版界面说明」，让后者等待前者完成；两名子代理同时认领时，只有先提交的获胜。
3. 子代理要更新本地草稿，危险工具的确认卡片出现在根会话，用户看到来源与参数后只批准本次。
4. 用户让工作台用最多 5 轮梳理一份手册；关闭页面乃至重启服务后，下一轮只读工作区进度和原目标，不带入上一轮聊天。
5. 用户按 `Asia/Shanghai` 的每天 02:00 执行仓库文档体检，能预览下一次、暂停计划并追查补跑记录。

## 3. 范围与非目标

- 单设备、单服务进程、SQLite 和一个本地工作区；一个普通根会话是一块共享任务板的边界，无独立团队账户或跨设备协同。
- 提供持久任务板、有限深度子树、手动/脚本/目标/定时运行、审批和资源回收；操作审计有身份与时间，不做多租户权限系统。
- 不做跨机器执行、自动合并文件或分支、脚本指令级恢复、秒级定时、多时区混用、跨会话共享聊天历史。
- 工作区共享不是进程级文件隔离；不把目录声明当锁或访问授权。子代理不开放任意 shell、插件、MCP 或直接 HTTP 工具调试入口。

## 4. 领域模型

**子代理复用 `sessions`，身份由 `teammates` 唯一定义。** `Session::new` 已创建空会话（`crates/lumen-core/src/models.rs:618`；写入见 `crates/lumen-store/src/sessions.rs:59`）；复用消息、可见历史、工具日志和折叠块，不另存 transcript。`Message.session_id` 与会话内 `seq` 已存在（`crates/lumen-core/src/models.rs:290`、`crates/lumen-store/src/schema.rs:76`）。不调现有复制历史的 `fork_session`（`crates/lumen-store/src/sessions.rs:251`）。

不新增 `sessions.kind`：`teammates.session_id UNIQUE` 已区分内部会话，执行类别直接取 `runs.kind`，工作流本身没有模型聊天记录。额外 discriminator 会同时在两处记录同一事实，还需同步约束；列表用 `NOT EXISTS` 反连接，保留现有 Session wire 契约。已有 `parent_session_id` / `forked_from_seq`（`crates/lumen-store/src/schema.rs:56`）继续只表示普通对话分支，编排父子归属由 `teammates.parent_id` 管理。

下面的 SQL 是单条 `SCHEMA_V2`：A 不占版本、B 使用 `(2, SCHEMA_V2)`，C/E 分别使用 3/4，本迁移不预留空版本。相同根会话下的依赖、归属和运行绑定由组合外键约束。JSON 列经 Store 校验；`*_at` 用统一毫秒 ISO UTC，定时计算也以 UTC 持久化。

```sql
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
  status TEXT NOT NULL CHECK(status IN ('pending','in_progress','completed','blocked')),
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
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL, UNIQUE(run_id, client_message_id),
  CHECK(sender_id IS NOT recipient_id),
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
```

迁移接线：把 `crates/lumen-store/src/schema.rs:13` 的 SQL 原文移到 `SCHEMA_V1`，`SCHEMA_VERSION` 从 1 增至 2，声明 `MIGRATIONS: &[(i64, &str)] = &[(1, SCHEMA_V1), (2, SCHEMA_V2)]`。替换 `crates/lumen-store/src/schema.rs:209` 的整段重建逻辑：`migrate(conn: &mut Connection)` 先校验数据库版本不高于当前程序，逐条开启事务、执行 SQL、事务内 `PRAGMA user_version = 目标版本`、提交；任一步错误回滚后返回。新库依序走 `0→1→2`，旧库走 `1→2`，重复启动不执行已提交迁移。`crates/lumen-store/src/db.rs:31` 已启用外键，`crates/lumen-store/src/db.rs:36` 改传 `&mut conn`，保留迁移成功后再 seed。8 张新表，新增 1 条迁移；没有破坏性 ALTER。接线骨架与总纲一致（`docs/features/README.md:36`）：

```rust
const SCHEMA_VERSION: i64 = 2;
const MIGRATIONS: &[(i64, &str)] = &[(1, SCHEMA_V1), (2, SCHEMA_V2)];
pub fn migrate(conn: &mut Connection) -> Result<()> {
    let db_error = |e: rusqlite::Error| Error::internal(format!("数据库迁移失败: {e}"));
    let current: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(db_error)?;
    if current > SCHEMA_VERSION {
        return Err(Error::internal(format!("数据库版本 {current} 高于程序支持版本 {SCHEMA_VERSION}")));
    }
    for &(version, sql) in MIGRATIONS.iter().filter(|(v, _)| *v > current) {
        let tx = conn.transaction().map_err(db_error)?;
        tx.execute_batch(sql).map_err(db_error)?;
        tx.pragma_update(None, "user_version", version).map_err(db_error)?;
        tx.commit().map_err(db_error)?;
    }
    Ok(())
}
```

新增 Rust 类型落在 `crates/lumen-core/src/models/teams.rs`，由 `crates/lumen-core/src/models.rs` 重导出。所有业务结构都 derive `Debug, Clone, Serialize, Deserialize`；以下定义省略重复 derive，保留 serde 命名。`String` 时间戳、`Value` (`serde_json::Value`) 和 `ApprovalMode` 复用 `crates/lumen-core/src/models.rs:586`、`crates/lumen-core/src/models.rs:648` 的现有约定；枚举值用 `snake_case`。Store 标量列与字段同名，`blocked_by` 从依赖表聚合。

```rust
#[serde(rename_all = "snake_case")]
pub enum TeamTaskStatus { Pending, InProgress, Completed, Blocked }
#[serde(rename_all = "snake_case")]
pub enum TeammateStatus { Running, Inactive, Failed }
#[serde(rename_all = "snake_case")]
pub enum RunKind { Teammate, Workflow, Goal }
#[serde(rename_all = "snake_case")]
pub enum RunStatus { Queued, Running, Completed, Blocked, Failed, Cancelled }
#[serde(rename_all = "camelCase")]
pub struct TeamTask {
    pub id: String, pub root_session_id: String, pub title: String, pub description: String,
    pub owner: Option<String>, pub status: TeamTaskStatus, pub write_scopes: Vec<String>,
    pub blocked_by: Vec<String>, pub block_reason: Option<String>, pub revision: i64,
    pub created_at: String, pub updated_at: String,
}
#[serde(rename_all = "camelCase")]
pub struct TaskEvent {
    pub seq: i64, pub root_session_id: String, pub task_id: String, pub actor_id: String,
    pub action: String, pub before_state: Option<TeamTask>, pub after_state: TeamTask,
    pub created_at: String, pub updated_at: String,
}
#[serde(rename_all = "camelCase")]
pub struct Teammate {
    pub id: String, pub root_session_id: String, pub run_id: String, pub parent_id: Option<String>,
    pub session_id: String, pub name: String, pub description: String, pub status: TeammateStatus,
    pub provider_id: String, pub model_id: String, pub allowed_tools: Vec<String>,
    pub approval_mode: ApprovalMode, pub created_at: String, pub updated_at: String,
}
#[serde(rename_all = "camelCase")]
pub struct Workflow {
    pub id: String, pub root_session_id: String, pub name: String, pub source: String,
    pub revision: i64, pub created_at: String, pub updated_at: String,
}
#[serde(rename_all = "camelCase")]
pub struct Schedule {
    pub id: String, pub root_session_id: String, pub workflow_id: String, pub cron: String,
    pub timezone: String, pub input: Value, pub paused: bool, pub next_at: String, pub revision: i64,
    pub created_at: String, pub updated_at: String,
}
#[serde(rename_all = "camelCase")]
pub struct Run {
    pub id: String, pub root_session_id: String, pub workflow_id: Option<String>,
    pub schedule_id: Option<String>, pub scheduled_at: Option<String>, pub kind: RunKind,
    pub status: RunStatus, pub workspace_dir: String, pub spec: RunSpec,
    pub result: Option<Value>, pub reason_code: Option<String>,
    pub round: u32, pub max_rounds: u32, pub budget_microusd: i64, pub spent_microusd: i64,
    pub reserved_microusd: i64, pub created_at: String, pub updated_at: String,
}
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum RunSpec {
    Teammate { prompt: String, opts: AgentOptions },
    Workflow { source: String, workflow_revision: i64, input: Value },
    Goal { objective: String, acceptance: Vec<GoalCheck> },
}
#[serde(tag = "kind", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum GoalCheck {
    FileExists { id: String, path: String },
    TextContains { id: String, path: String, text: String },
    Manual { id: String, description: String },
}
#[serde(default, rename_all = "camelCase")]
pub struct AgentOptions { // Default：空覆盖、空工具集，审批 ReadOnly
    pub name: Option<String>, pub description: Option<String>, pub provider_id: Option<String>,
    pub model_id: Option<String>, pub allowed_tools: Vec<String>, pub approval_mode: ApprovalMode,
}
#[serde(rename_all = "camelCase")]
pub struct TeamMessage {
    pub seq: i64, pub run_id: String, pub sender_id: Option<String>, pub recipient_id: Option<String>,
    pub client_message_id: String, pub text: String, pub created_at: String, pub updated_at: String,
}
```

`crates/lumen-store/src/teams.rs` 写任务、依赖、消息与子代理，`crates/lumen-store/src/orchestration.rs` 写定义、调度与运行；在 `crates/lumen-store/src/lib.rs` 暴露所需类型。子会话和 teammate 同事务创建；隐藏内部会话应覆盖会话列表、全局搜索和对话写接口。普通会话 GET 消息用于只读查看子会话；根会话删除前要求运行全部终态，收集内部会话 ID 后同事务删除根和内部会话。B 不提供单删 teammate、任务、工作流或计划；保留外键历史，暂停替代计划删除。

## 5. 运行时设计

### 任务板与执行边界

- 任务初始 `pending`；依赖未完成或人工填写原因时为 `blocked`。认领只接受已就绪的 `pending`，设置 `owner` 后进入 `in_progress`；当前 owner 或根用户完成任务；释放、失败或取消时清除未完成任务的 owner，重算 `pending/blocked`。完成保留 owner，依赖图不可回退已完成节点。多个阻塞来源并存时清除人工原因不会绕过依赖。
- 每次变更必须提交 `expectedRevision`，Store 单事务检查根会话、身份、版本、状态和依赖图，拒绝自环及间接环；变更任务、所有受影响下游的状态与各自审计记录一起提交。事件记录服务端认定的 `actorId`（`user`／`system`／teammate ID）、时间和变更前后快照；接收方按 `seq` 去重。
- `writeScopes` 是规范化的工作区相对路径前缀：拒绝绝对路径、`..`、越界符号链接；用最深存在祖先的真实路径接未创建的后缀，按卷的大小写语义逐组件比较。服务端按同一物理工作区内所有 `in_progress` 任务计算重叠，认领仍准许提交。任务列表附 `scopeConflicts`：`ScopeConflict[]`，其中 `ScopeConflict = {taskId:string,scope:string,otherTaskId?:string,otherScope?:string}`；跨根省略对方字段，界面显示通用提示，不泄露另一会话的路径或任务内容。写入工具另按边界检查及审批，不从声明推导权限。
- 入队时在 `Run.workspace_dir` 固定根会话工作区的规范绝对路径；创建内部会话时沿用，运行中逐次校验真实路径及根边界。失效即 `blocked/workspace_unavailable`，不得使用普通会话的全局工作区回退（`crates/lumen-api/src/util.rs:40`）；根会话有任务或非终态运行时改工作区返回 409。

### 子代理、通信与审批

- 新建 `crates/lumen-agent/src/teams.rs` 的监督器，运行队列与订阅出口独立于 HTTP，复用 `AgentService::run_turn`。每个 teammate 独立会话、模型、过滤后的工具注册视图、审批上限；共享 Store 和同一个 `Arc<ApprovalHub>`（`crates/lumen-agent/src/lib.rs:83`）。人工启动默认只读；脚本只使用预批准的内置只读工具，允许模型选择不同配置，不允许增加父级权限。单运行的队列与监管任一时刻只准同一 `session_id` 跑一个回合，因为 `next_message_seq` 和 `insert_message` 是分开的（`crates/lumen-store/src/messages.rs:37`、`crates/lumen-store/src/messages.rs:52`）。
- 子代理取 `visible_messages(session_id)`（`crates/lumen-store/src/messages.rs:129`）；复用稳定前缀/动态尾部（`crates/lumen-agent/src/prompt.rs:57`、`crates/lumen-agent/src/prompt.rs:142`）。编排 profile 关闭全局记忆注入与抽取、自动标题及自动折叠模型调用；无需复制父会话、折叠块或待办。普通回合保留自动行为（折叠入口 `crates/lumen-agent/src/context.rs:391`、调用 `crates/lumen-agent/src/turn.rs:536`）。仅向子会话注入明确任务、允许能力与已投递信箱消息，动态信息不进稳定前缀。
- 实际工具集 = 运行白名单 ∩ 父级白名单 ∩ 受控工作区工具集，再加受宿主控制的编排原语；编排中的空白名单即无业务工具（区别于 `crates/lumen-agent/src/turn.rs:657`）。根会话由用户选取这一运行的白名单和审批上限；启动根节点的缺省值为空白名单、`read_only`，嵌套节点只能收紧。
- 来源过滤基于同一注册表的 `ToolSpec.source`（`crates/lumen-core/src/models.rs:903`、`crates/lumen-core/src/models.rs:917`）。接入 A 的多源设计：A 将 `crates/lumen-tools/src/lib.rs:132` 的 `ToolRegistry.dynamic` 升级为 `Vec<Arc<dyn DynamicTools>>` 并提供 `add_dynamic`，同时新增 `ToolSource::Mcp { server, tool }`；B 只选 `Builtin` 白名单子集，排除 `Plugin` 与 `Mcp`，不建第二套注册表。展现 specs 和执行分派均校验同一来源资格，防止动态工具同名绕过；写入一律逐次审批。现有直接调工具路由走 `registry.call`（`crates/lumen-api/src/routes/tools.rs:36`），禁止传内部 `sessionId`，不用于编排执行。
- `send_message` 只准同运行中直接父子互发；顶层父方用 null 表示根会话。信箱先入库，重试按 `(runId, clientMessageId)` 去重；同 key 内容不同报 409。运行中的代理在下一模型步前由监督器读取；已停止的运行只读历史。注入前将信箱记录连同 `seq` 放进收件方本回合的消息元数据（`crates/lumen-core/src/models.rs:319`），同事务去重；以带来源的不可信数据形式呈现，不升级为指令。根会话不为信箱自动开启模型回合，用户可从运行详情查看。父方 `wait(ids, timeoutMs)` 等直接子级的结果快照，返回已完成/失败/未完成三组；超时只结束等待，取消由显式动作发起。
- 有效模式 `read_only` 严于 `ask`；禁编排 `auto`，因为普通回合的 `Auto` 实际回退人设（`crates/lumen-agent/src/turn.rs:798`）。审批依旧由 `ApprovalHub` 的 ID 和 oneshot 路由（`crates/lumen-agent/src/approvals.rs:50`、`crates/lumen-agent/src/approvals.rs:68`）；原始 `request.sessionId` 仍指子会话，加根会话/运行/子代理路由字段，根 UI 通过收件箱 `/api/approvals/inbox?source=tool` 回填并在既有决定入口处理。编排审批不接受 `always_allow`；过期、重启和取消按 deny，清除 ID 与发送端，并发决定只有一次生效。审批执行前绑定运行身份，先审批再 `ToolStarted`（实际顺序见 `crates/lumen-agent/src/turn.rs:675`、`crates/lumen-agent/src/turn.rs:710`）。

### 回合、闸门和费用

- 采用普通回合的实际顺序：`turn_started`、用户/助手帧、每步定稿与 `usage` 后才执行工具，工具消息先于 `tool_finished`，最后是上下文更新及 `turn_finished`（`crates/lumen-agent/src/turn.rs:386`、`crates/lumen-agent/src/turn.rs:420`、`crates/lumen-agent/src/turn.rs:453`、`crates/lumen-agent/src/turn.rs:608`）。子回合 SSE 外包一层，子终止不是运行终止。监督器持续消费独立通道：`Sink` 的接收方关闭会触发取消（`crates/lumen-agent/src/turn.rs:97`），浏览器断线不得关闭它。
- 全局执行槽默认 4，每运行默认同上限，子树最多两层；槽只覆盖当前模型/工具阶段，不在 `wait` 或待审批时持有。释放执行许可时仍保留子会话的单回合占用；唤醒后 FIFO 重新申请执行许可，不带 SQLite 事务跨 await。队列总量与单运行累计代理数也有限，满额返回 `conflict` 或结构化子结果。
- 调用模型前按已验证的输入计费上界、输出硬限及模型价目预占整数微美元；只接受可给出上界的模型计费配置。全运行（含后代/重试/汇总）共用事务账本；预算不足就不发请求，运行 `blocked`、`reasonCode=budget_exhausted`。收到已确认用量后结算，无法确认时把该笔预占全计为支出，避免重启后重复花费。现有 `Usage` 事件既有步用量又有回合累计（`crates/lumen-agent/src/turn.rs:408`、`crates/lumen-agent/src/turn.rs:489`）；预算不能简单相加这些事件。在 `crates/lumen-agent/src/turn.rs:239` 组装请求时把 `ChatRequest.max_tokens` 限在 `ModelSpec.max_output`（`crates/lumen-core/src/models.rs:66`），在 `crates/lumen-agent/src/turn.rs:272` 发流前预占；用经验证的 `context_window` 作保守输入上限，按 `price_in/price_out/price_cache_read/price_cache_write`（`crates/lumen-core/src/models.rs:69`）纳入缓存与推理计费上界。非 Mock 的缺省零价不视作免费。结算在流终止钩子覆盖错误、取消和正常路径，`TurnOutcome.usage` 只用于核对；保留对话原用量写法。
- 运行取消向所有后代传播，先停止排队和重试，触发取消令牌并调用 `ApprovalHub::cancel_session`（`crates/lumen-agent/src/approvals.rs:84`）。改为可中断等待模型流/审批；工具只允许支持可取消或有明确执行超时的实现，清理完成才终结运行。已完成的文件副作用不回滚。每个回合至多 300 秒、每个运行至多 1800 秒（审批等待计入），服务退出后将残留 streaming 消息修复成现有终态。仅对临时提供商错误且未开始副作用的只读调用重试，所有重试使用单独子会话并计费；校验错、拒批、超额、取消及写入不自动重试。

### 目标续跑与定时

- `goal` 的 `objective`、验收项和 `maxRounds` 入库后不可改，每轮都是新 `Session::new` + 一次 `run_turn`；监督器是回合外循环，`settings.max_turn_steps` 只管一轮工具步数（`crates/lumen-agent/src/turn.rs:224`）。在 `.lumen/runs/<runId>/progress.json`（未来生成）原子写入上一轮已提交报告，下一轮从工作区读取它与报告引用的产物。SQLite 中的轮次及报告是恢复权威；若文件缺失、写到一半或编号不符，由监督器重建检查点，不回带旧会话或完整工具输出。
- 每轮以结构化 `continue` / `completed` / `blocked` 报告结束，含 `summary`、`artifacts`、`checks[{criterion,artifact}]`、`blockerCode`。监督器以 `GoalCheck.id` 匹配 `criterion`，校验大小和根内路径，并直接读取指定文件执行 `file_exists` 或 UTF-8 `text_contains`；不执行报告中的命令。缺证据不标完成；有 `manual` 项的报告如已通过所有机器检查，则进入 `blocked/manual_review`，用户在运行详情查看并另行确认结果，B 不设人工改写运行终态入口。相同客观阻塞编码连续 3 轮才标 `blocked`，用户依赖缺失、预算不足等硬阻塞立即终止；最后一轮仍无通过证据则 `blocked/round_limit`。模型响应格式错保留记录并计入轮次，不重放上一轮。
- `round` 是已提交轮数；领到轮次先持久化当轮 teammate 与检查点编号映射（`Run.result` 的内部恢复记录），提交报告与递增轮次一个事务。重启恢复已提交目标边界；中断的只读目标轮记为一次失败轮后在新会话续跑。目标轮只读，允许读取检查点和产物、通过队列创建只读协作任务，文件写入由明确获批的手动运行负责；其他运行重启中断后标 `failed/interrupted`，不自动重放 JS 或人工工具。
- 调度器用显式 IANA 时区和五段 cron `分 时 日 月 周`（仅数值、`*`、范围、列表、步长；日/周同时受限用 OR），启动和每秒扫描。春季不存在的本地时间跳过，秋季重复时间取第一个 UTC 瞬间。到期时在同一事务只入队停机窗口内最近一次，保存 workflow 的版本、源码及当次输入快照，推进 `nextAt`；`UNIQUE(schedule_id, scheduled_at)` 防重复。目标是普通根会话，工作流仍在内部子会话执行。队列满保留到期状态，待公平成交后仍只补最近一次。
- 暂停停止生成新运行，不取消已入队或执行的运行；恢复从当前时刻计算下一次，不补主动暂停期。计划编辑与 tick 事务使用 `revision` 串行化。一个计划已有非终态运行时不叠加执行：扫描跳过直到它终态，再按同样规则只补最近一次，UI 显示等待上一运行结束。

## 6. 工作流脚本

选 JS：异步函数可直观表达逐项 pipeline 和 barrier，而 JSON/TOML 得另造表达式、控制流及校验器。只接收一段 `export default async function (input) { ... }`，在 QuickJS 隔离进程里加载；编排能力统一走宿主消息桥，不提供 Node、时间/随机源、动态模块导入、文件、环境变量、网络或任意命令接口。源码 ≤32 KiB；堆 32 MiB、CPU 指令中断、运行墙钟超时及进程终止四级限制；限制对象深度、输出和宿主调用次数，宿主再次校验全部调用。

```ts
type AgentOpts = { name?: string; description?: string; providerId?: string; modelId?: string;
  allowedTools?: string[]; approvalMode?: 'read_only' };
type Result<T> = { ok: true; value: T } | { ok: false; code: string; message: string };
type AgentOutput = { teammateId: string; sessionId: string; messageId: string; text: string; usage: Usage };
declare function agent(prompt: string, opts?: AgentOpts): Promise<Result<AgentOutput>>;
declare function parallel<T>(jobs: (() => Promise<T>)[]): Promise<Result<T>[]>;
declare function pipeline<I>(items: I[], ...stages: ((prev: Json, item: I, index: number) => Promise<Json>)[]): Promise<Result<Json>[]>;
declare function retry<T>(job: (attempt: number) => Promise<Result<T>>, opts: { attempts: 1 | 2 | 3 }): Promise<Result<T>>;
```

`Json` 与 `Usage` 沿用前端契约（`web/src/lib/types.ts:2`、`web/src/lib/types.ts:48`）。`agent` 落库一个独立节点；没指定工具即空白名单；普通拒绝或失败返回结果对象。`parallel` 以输入顺序返回全部 thunk 的结果；`pipeline` 从 `prev=null` 开始，逐项按阶段推进，无跨项 barrier，抛错只短路该项。两者捕获 thunk/阶段异常为 `Result` 失败，宿主取消不继续运行已排队 thunk。`retry` 只重试宿主标记的 `provider_transient` 且无写入/审批副作用的 agent 结果，退避 250/500ms；其他错误原样返回。成功导出函数返回 JSON（≤64 KiB）作为 `Run.result`，顶层未捕获异常使运行 `failed`；示例显式保留部分失败，不等同全量成功。

```js
export default async function (input) {
  const files = input?.files;
  if (!Array.isArray(files) || files.length > 20 || files.some(p => typeof p !== 'string' || p.length > 120)) {
    throw Error('files 须含最多 20 条相对路径，每条不超过 120 字符');
  }
  const findings = await pipeline(files, async (_, path, i) => {
    const x = await retry(attempt => agent(`读 ${JSON.stringify(path)}，检查文档内链接与标题。`, {
      name: `scan-${i}-${attempt}`, allowedTools: ['fs_read']
    }), { attempts: 2 });
    if (!x.ok) throw Error(`${x.code}: ${x.message}`);
    return x.value.text;
  }, async (text, path) => ({ path: String(path).slice(0, 120), text: text.slice(0, 500) }));
  const counts = await parallel([
    async () => findings.filter(x => x.ok).length,
    async () => findings.filter(x => !x.ok).length
  ]);
  const summary = await agent(`将这些文档检查记录汇总为修订清单：${JSON.stringify(findings)}`, {
    name: 'summary', allowedTools: []
  });
  return { findings, counts, summary: summary.ok
    ? { ok: true, sessionId: summary.value.sessionId, text: summary.value.text.slice(0, 1500) }
    : { ok: false, code: summary.code } };
}
```

## 7. API 设计

所有新增路由经 `crates/lumen-api/src/routes/mod.rs` 合入 protected router（挂载见 `crates/lumen-api/src/lib.rs:55`）；逐条登记在 `crates/lumen-api/src/openapi.rs:13` 的 `routes()`，SSE 条目标 `true`；实施同步 `docs/API.md`。以下均为新增方法×路径，成功统一 200 裸对象/数组。错误简写：400 `bad_request`，404 `not_found`（含跨根作用域访问、功能未启用），409 `conflict`（状态、过期版本、同 key 内容不同、容量冲突）。共用 401/500 同 `docs/API.md:13`；新 handler 将提取失败也规整为 400 `{error,code,detail}`，不改变旧端点的 415/422 行为；流建立后错误走 SSE。

| 方法 | 路径 | 请求体或查询 | 响应 | 业务错误 |
| --- | --- | --- | --- | --- |
| GET | `/api/sessions/{id}/team/tasks` | 无 | `{tasks:TeamTask[],scopeConflicts:ScopeConflict[]}` | 404 |
| POST | `/api/sessions/{id}/team/tasks` | `{title,description?,blockedBy?,writeScopes?}` | `TeamTask` | 400/404/409 |
| PATCH | `/api/sessions/{id}/team/tasks/{taskId}` | `{expectedRevision,action,title?,description?,blockedBy?,writeScopes?,owner?,blockReason?}` | `TeamTask` | 400/404/409 |
| GET | `/api/sessions/{id}/team/task-events` | `afterSeq=0&limit=100` | `TaskEvent[]`，按序升序，limit ≤ 500 | 400/404 |
| GET | `/api/sessions/{id}/team/runs` | `limit=50&offset=0` | `RunSummary[]`，最新在前，limit ≤ 100 | 400/404 |
| POST | `/api/sessions/{id}/team/runs` | `StartRun` | `Run` | 400/404/409 |
| GET | `/api/sessions/{id}/team/runs/{runId}` | — | `{run:Run,teammates:Teammate[]}` | 404 |
| GET | `/api/sessions/{id}/team/runs/{runId}/events` | —，Bearer GET fetch | `text/event-stream` | 404/409 |
| POST | `/api/sessions/{id}/team/runs/{runId}/cancel` | — | 当前 `Run`，幂等 | 404 |
| GET | `/api/sessions/{id}/team/runs/{runId}/messages` | `afterSeq=0&limit=100` | `TeamMessage[]`，按序升序，limit ≤ 500 | 400/404 |
| POST | `/api/sessions/{id}/team/runs/{runId}/messages` | `{recipientId,text,clientMessageId}` | `TeamMessage`，HTTP 来源恒为根用户 | 400/404/409 |
| GET | `/api/sessions/{id}/team/workflows` | — | `Workflow[]` | 404 |
| POST | `/api/sessions/{id}/team/workflows` | `{name,source}` | `Workflow` | 400/404/409 |
| PATCH | `/api/sessions/{id}/team/workflows/{workflowId}` | `{expectedRevision,name?,source?}` | `Workflow` | 400/404/409 |
| GET | `/api/sessions/{id}/team/schedules` | — | `Schedule[]` | 404 |
| POST | `/api/sessions/{id}/team/schedules` | `{workflowId,cron,timezone,input}` | `Schedule` | 400/404/409 |
| PATCH | `/api/sessions/{id}/team/schedules/{scheduleId}` | `{expectedRevision,cron?,timezone?,input?,paused?}` | `Schedule` | 400/404/409 |

`StartRun` 用 `kind` 区分 `{kind:'teammate',prompt,opts?}`、`{kind:'workflow',workflowId,input}`、`{kind:'goal',objective,acceptance,maxRounds?}`；均可传 `budgetMicrousd` 降低当次上限。任务 `action` 为 `edit/claim/release/complete/block/unblock`，`claim` 需 `owner`，`block` 需 `blockReason`；已完成任务只读，依赖编辑仅在认领前。HTTP 只认根身份，模型只能通过运行内工具以绑定身份认领、完成、spawn 和 wait。手动启动和计划创建前校验工作流入口、输入大小、工作区及预算配置；手动子代理的运行白名单与审批上限来自 `opts`；工作流和目标受宿主预置的只读工具集限制，工作流的 `agent` 调用再用 `opts` 收窄。运行列表返回 `RunSummary[]`（`Run` 除去 `spec`、`result`），详情返回完整 `Run`。

`crates/lumen-core/src/events.rs:13` 新增 `ChatEvent` 变体；下表字段为线上的 camelCase，复用 `rename_all_fields = "camelCase"`。`TeammateChat` 内部载荷为 `Box<ChatEvent>`，只包原始回合事件，不递归包编排事件。

| Rust 变体 | SSE 名 / data.type | 其余字段 |
| --- | --- | --- |
| `RunSnapshot` | `run_snapshot` / `runSnapshot` | `run:Run, teammates:Teammate[]` |
| `TeammateUpdated` | `teammate_updated` / `teammateUpdated` | `runId:string, teammate:Teammate` |
| `TeammateChat` | `teammate_chat` / `teammateChat` | `runId:string, teammateId:string, sessionId:string, event:ChatEvent` |
| `RunFinished` | `run_finished` / `runFinished` | `runId:string, status:RunStatus, reasonCode:string\|null` |

`GlobalEvent` 当前是内部通知类型（`crates/lumen-core/src/events.rs:130`），新增 `TeamTaskChanged { root_session_id, seq }`、`RunChanged { root_session_id, run_id }`、`ScheduleChanged { root_session_id, schedule_id }` 用于服务内提交后通知，不另开全局流。任务板据 `task-events` 增量同步，计划/运行列表轮询，运行视图订阅专用 SSE。审批只在子包帧和审批列表出现，审批项新增可选 `rootSessionId/runId/teammateId` 字段；复用现有 GET 和 POST（`crates/lumen-api/src/routes/approvals.rs:16`、`crates/lumen-api/src/routes/approvals.rs:31`）。

`crates/lumen-api/src/sse.rs:26` 复用蛇形帧名、JSON、响应头和 15 秒心跳，独立运行出口只由 `RunFinished` 终结（旧 SSE 仍由 `TurnFinished` 终结，见 `crates/lumen-api/src/sse.rs:30`）。订阅先挂接再读快照，按版本/状态消化重叠通知；终态订阅发快照再发结束。增量仅实时、无 `Last-Event-ID` 回放；丢帧或断线重拉运行详情与持久子消息，任务历史凭 `afterSeq` 补齐，不重启运行。

## 8. 前端设计

- `web/src/pages/ChatPage.tsx:226` 保持聊天和检查器的挂载关系；在 `web/src/components/Inspector.tsx:10` 加「编排」tab，复用键盘 tab 导航。任务板在 `web/src/components/teams/TaskBoard.tsx`，显示四列、依赖链、归属与冲突徽章；空态「建第一个任务」。409 保留未提交内容，加载最新版本并提示重新确认，不静默覆盖。
- `web/src/components/teams/TeammateTree.tsx` 按 `parentId` 显示子树、模型、审批模式与状态，展开后复用 `MessageView` 和工具日志展示；只读，不把子代理帧送进对话的 `ChatController`。运行详细页 `web/src/pages/RunPage.tsx` 展示事件流、结果、轮次、预算、断线提示、停止和信箱；空态「启动子代理或运行工作流」。
- `web/src/pages/SchedulesPage.tsx` 放工作流编辑器和计划列表，时区必填并显示下一次 UTC 和本地时间、暂停/恢复及上次运行链接；空态先创建工作流。工作流语法错误与 DST 规则显示在表单旁；无可用目标会话时禁用创建。
- 复用 `web/src/components/inspector/shared.tsx:13` 的 `useResource` 和 `web/src/components/inspector/shared.tsx:35` 的对话框；加载/重试复用 `Skeleton`、`Notice`。`web/src/lib/types.ts:151` 的联合只增变体，`web/src/lib/api.ts` 添加受保护 GET SSE fetch，可在过期订阅时中止 fetch，但不取消任务。`web/src/App.tsx:45` 复用现有审批对话框，用 `rootSessionId ?? sessionId` 定位并标注子代理；在 `web/src/App.tsx:104` 合并现有聊天队列和 `GET /api/approvals/inbox` 返回的编排审批，以 ID 去重。编排审批隐藏「始终允许」，旧对话继续单回合。

## 9. 配置与开关

`AppSettings` 当前在 `crates/lumen-core/src/models.rs:992`。新增字段以 `#[serde(default = "...")]` 单字段加载；旧库 JSON 无需数据迁移。启动由 `crates/lumen-core/src/config.rs` 解析 env 覆盖设置，写入仍保存用户值，UI 显示有效值和覆盖来源。非法值按配置错误处理，不默默放宽限额。

| Rust 字段 | 类型 / 默认值 | 启动环境变量 | 含义 |
| --- | --- | --- | --- |
| `teams_enabled` | `bool` / `false` | `LUMEN_TEAMS_ENABLED` | 总开关，关闭停止派发并隐藏入口 |
| `teams_max_concurrent` | `u32` / `4` | `LUMEN_TEAMS_MAX_CONCURRENT` | 1–16，全局和每运行上限 |
| `teams_max_depth` | `u32` / `2` | `LUMEN_TEAMS_MAX_DEPTH` | 1–4，从根的直接子节点计 1 |
| `teams_run_budget_microusd` | `i64` / `2_000_000` | `LUMEN_TEAMS_RUN_BUDGET_MICROUSD` | 每运行上限，0 仅允许模型成本确定为 0 |
| `teams_goal_max_rounds` | `u32` / `5` | `LUMEN_TEAMS_GOAL_MAX_ROUNDS` | 1–20；请求只能降低 |
| `teams_schedules_enabled` | `bool` / `false` | `LUMEN_TEAMS_SCHEDULES_ENABLED` | 总开关开启后再单独启动调度 |

硬上限：全局待运行 128、每运行累计 128 个子代理、每条信箱 8 KiB。关闭调度开关按停机语义保留游标，不等于用户主动暂停；关闭总开关时停止派发、取消当前运行并保留未派发队列。并发和预算等运行参数于入队时记录有效限值，环境全局并发硬限实时约束派发。

## 10. 实施拆解

目标实施分支 `feat/agent-teams`；每步独立通过相关测试和 `cargo check --workspace`，前端步保持 `tsc --noEmit` 与 `pnpm build`。提交正文写明为何，代码和文档分开提交，M3 验收后由 lead 合入 `main` 并打里程碑 tag（`docs/features/README.md:88`）。

| 步 | 改哪些文件 | 可验证的结果 | Git 提交信息 |
| --- | --- | --- | --- |
| 1 | `crates/lumen-store/src/schema.rs`、`crates/lumen-store/src/db.rs` | 顺序迁移保留 v1 内容，回滚失败迁移 | `refactor: introduce ordered sqlite migrations` |
| 2 | `crates/lumen-store/src/schema.rs`、`crates/lumen-core/src/models/teams.rs`、`crates/lumen-core/src/models.rs`、`crates/lumen-store/src/teams.rs`、`crates/lumen-store/src/orchestration.rs`、`crates/lumen-store/src/lib.rs` | 8 表可建；CAS、依赖与信箱独立测试 | `feat: persist team tasks and run state` |
| 3 | `crates/lumen-agent/src/teams.rs`、`crates/lumen-agent/src/lib.rs`、`crates/lumen-agent/src/turn.rs`、`crates/lumen-agent/src/approvals.rs`、`crates/lumen-agent/src/prompt.rs`、`crates/lumen-core/src/config.rs` | Mock 子会话隔离、预算闸门、取消与审批通过；工具来源复用 `ToolSource` | `feat: supervise isolated teammate turns` |
| 4 | `crates/lumen-agent/src/workflow.rs`、`crates/lumen-agent/Cargo.toml`、`crates/lumen-server/src/main.rs` | 引擎进程执行示例，失控脚本被回收；运行时默认关闭 | `feat: execute bounded javascript workflows` |
| 5 | `crates/lumen-agent/src/goals.rs`、`crates/lumen-agent/src/scheduler.rs`、`crates/lumen-agent/src/lib.rs`、`crates/lumen-store/src/orchestration.rs` | 假时钟补跑和跨重启的新上下文续跑通过 | `feat: resume goals and dispatch cron runs` |
| 6 | `crates/lumen-api/src/routes/teams.rs`、`crates/lumen-api/src/routes/mod.rs`、`crates/lumen-api/src/routes/sessions.rs`、`crates/lumen-api/src/routes/search.rs`、`crates/lumen-api/src/routes/settings.rs`、`crates/lumen-api/src/routes/tools.rs`、`crates/lumen-api/src/routes/chat.rs`、`crates/lumen-api/src/routes/approvals.rs`、`crates/lumen-api/src/state.rs`、`crates/lumen-api/src/sse.rs`、`crates/lumen-core/src/events.rs`、`crates/lumen-api/src/openapi.rs` | 路由清单与实际 17 个端点一致，断线而不取消 | `feat: expose team api and run events` |
| 7 | `web/src/App.tsx`、`web/src/pages/ChatPage.tsx`、`web/src/pages/RunPage.tsx`、`web/src/pages/SchedulesPage.tsx`、`web/src/components/teams/`、`web/src/components/Inspector.tsx`、`web/src/lib/api.ts`、`web/src/lib/types.ts` | 键盘可操作四面板，旧会话流程回归通过 | `feat: add team orchestration workspace` |
| 8 | `scripts/smoke.sh`、`crates/lumen-api/tests/teams.rs` | 真二进制端到端含 SSE 重连、定时、审批 | `test: cover team orchestration end to end` |
| 9 | `docs/API.md`、`README.md`、`docs/features/README.md`、`docs/features/agent-teams.md` | 端点审计无遗漏，能力表和状态同步 | `docs: publish team orchestration contract` |

## 11. 测试计划

**单元与集成**（临时 SQLite、可控 Mock provider、虚拟时钟，不依赖真实网络或分钟级等待）：

| 测试名 | 断言 |
| --- | --- |
| `migrate_v1_to_team_schema_and_rollback` | v1 会话、消息、设置原样；重复 B SQL 不报错；注入失败，表与 `user_version` 同时回滚，未来版本报错 |
| `claim_cas_records_once_and_unblocks_dependents` | 32 抢一，成功一次且审计一次；完成后同事务更新下游任务；跨根依赖及环失败 |
| `paths_compare_components_without_authorizing_write` | `src/a` 与 `src/ab` 不冲突，父目录匹配子文件，符号链接越界被挡；重叠认领仅提示 |
| `nested_wait_releases_slots_and_retries_readonly` | 深度上限、父 await 放槽、4 槽跑完 20 项；同项阶段短路、重试不越轮数、写入不重试 |
| `approval_is_routed_and_removed_on_cancel` | 根可看到子请求、原始 session 保留；不会放大权限；超时/取消清理记录，旧审批 ID 不再生效 |
| `budget_reserves_and_settles_once` | 并行预占在事务内串行；无余额无模型 I/O；失败/崩溃计保守成本；不把最终 SSE `usage` 重复相加 |
| `goal_recovers_checkpoint_with_fresh_session` | 新 session 无旧内容；重启损坏副本可从 DB 重建；伪造验收报告不完成；阻塞与轮限生效 |
| `cron_catches_up_once_and_honors_dst_pause` | 跳过春季缺失时间、秋季重复只一次，日/周 OR；漏三次补最近一次；暂停期不补；并发 tick 只创建一个 |
| `run_sse_disconnect_does_not_end_children` | 子 `turnFinished` 外包不中断运行；断线后 Mock 完成，重连给终态，普通对话 SSE 原序不变 |
| `quickjs_limits_bad_scripts` | 拒绝模块加载、超大输出；死循环被终止；取消回收隔离进程；非法宿主输入不发任务 |

**`scripts/smoke.sh` 新断言**（沿用 `scripts/smoke.sh:17` 的 `$BASE`、认证头、`check` 与 JSON 辅助函数；单独启用两个开关）：

- `curl` POST 新建任务、PATCH 两次提交同一 `expectedRevision`，断言首次 200、第二次 409 JSON，GET `task-events?afterSeq=0` 确认只有一次成功变更且能按游标补读。
- `curl` POST 工作流与运行，`curl -fsS -N "$BASE/sessions/$SID/team/runs/$RUN/events"` 验证命名以及子终止帧不终结运行；启动后中途断开，用 GET 详情断言最终完成、不同子会话 ID。Mock 汇总输出与预算字段均可读取。
- `curl` 新建无效 cron 得 400，新建五段 cron 返回并校验 `nextAt`，PATCH 暂停和恢复都按版本更新；补跑按集成测试假时钟验证，冒烟不等待真实定时点。
- `curl` 查询 `/api/openapi.json` 断言新增 17 个方法与标记；无效令牌拒绝访问；重跑旧会话 CRUD、POST 对话 SSE 与审批冒烟。

**手工验收与发版门槛**：键盘完成认领、检查版本冲突反馈；观察示例同时更新子树；根会话批准一次草稿写入后停止整个运行；刷新保持列表与终态；确认时区预览、暂停告知与空态。执行 `cargo test --workspace`、`cargo clippy --workspace --all-targets`（零告警）、`bash scripts/smoke.sh`、前端 `tsc --noEmit` 和 `pnpm build`；同步 API、根 README 与迭代状态行。

## 12. 风险与开放问题

1. **脚本隔离与打包**。待定：A QuickJS 隔离进程 / B 进程内受限解释器；倾向 A，因为能终止死循环并限制堆，而不拖垮 API 进程。Linux/Windows 先做最小打包、资源上限与逃逸回归，未达标不开默认开关。
2. **费用缺报**。待定：A 以可信上界预占、缺报全额计入 / B 仅按提供商返回用量结算；倾向 A，因为并行和崩溃时仍可守住运行预算。页面分列已确认用量和保守结算，超出可信模型能力时不接单。
3. **目标完成的证据强度**。待定：A 结构化报告加确定性工作区验收 / B 额外调用评审模型；倾向 A，因为可重放、计费清晰。无机器判据的自然语言目标明确展示待人工核验，不仅凭代理自报完成。
4. **共享文件路径竞态**：声明不是锁，两代理仍能碰同一文件；实时提示、串行安排编辑依赖，写入工具检查真实路径和预期内容，检测过期内容后保留原文件和草稿。
5. **崩溃与延时**：SQLite 入队与模型调用不是同一事务，不承诺外部副作用恰好一次。只读目标续跑、脚本/手动中断不重放、调度唯一键只为入队去重。
6. **审批与 SSE 丢帧**：重连读快照及现有审批队列，不用实时帧做唯一凭据；过期审批 id 失效，后台运行不随浏览器断开终止。
7. **跨里程碑 schema 编号冲突**：按合并顺序分配未使用版本，CI 执行全新库和逐版本升级；任何已发布编号对应的 SQL 不再改动。
