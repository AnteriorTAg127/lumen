# 会话定时任务（Schedules）

> 0.95.0。让某个会话按固定间隔自动跑一段提示词：「每 10 分钟看一眼构建队列，失败就摘成三行」。
> 存储层 `crates/lumen-store/src/session_schedules.rs`、HTTP `crates/lumen-api/src/routes/schedules.rs`、
> CLI `crates/lumen-server/src/schedule_cli.rs`；三者共用同一套校验与时间表算法。

## 一句话

一张表 `session_schedules`，七个动词：建、列、读、改、删、挑到期的、记账。执行本身不在这一层
——`due_session_schedules` 只负责「现在谁该跑了」，跑完由调度器写回 `last_run_at` /
`next_run_at` / `last_error` / `runs`。

## 三个设计取舍

### 为什么 `next_run_at` 在创建时是 `now + every_secs`，而不是 `now`

「创建即到期」看起来更「积极」，实际是最容易被当成 bug 的选择：用户点保存的那一瞬间，库里
凭空多出一轮已经该跑的任务，调度器下一个 tick 立刻领走，于是「每 60 分钟」的配方在保存后几秒
内就打了一发。用户对着消息列表只会得出一个结论——这功能坏了，或者重复了。

真正的语义也是 `now + every_secs`：用户承诺的是「从现在起，每隔 N 分钟」，不是「现在立刻，
然后每隔 N」。要立刻跑一次是显式动作，走 `POST /api/session-schedules/{id}/run` 或
`lumen schedule run <id>`。

同一条时间表还有两个推论，都在 store 里实现并有测试盯着：

- **只改 `name` / `prompt` 不动时间表**。改个错字就把下一次触发推后一整个周期，是另一种
  形式的「功能坏了」；
- **禁用保留 `next_run_at` 原值，重新启用才从 `now` 重算**。禁用期间欠下的轮次不补跑（补跑
  一串只会把队列灌满），启用等于「从现在开始，隔 `every_secs` 再来」。

### 为什么 `/run` 只把 `next_run_at` 设成 `now`，而不是当场执行

两条理由，第一条是工程上的，第二条是要紧的那条。

工程上：一轮对话几十秒到几分钟。放进 HTTP 请求里必然撞超时，客户端重试还会把同一件事做两遍；
CLI 里同步跑一轮则会把一条命令挂成几分钟，且绕开 tick 的并发上限。

更要紧的是**代码路径**。如果「手动触发」自己跑一遍执行逻辑，它就和「定时触发」成了两条路：
`runs` 什么时候加、`last_error` 谁写、失败了要不要 `enabled=false`、并发上限怎么算——每条
都得对两遍，早晚分叉。所以 `/run` 只做一件事：把这条任务挪进「现在就到期」的集合，剩下的
和定时触发完全同路。返回 `{due: true}` 是确认信号（「已排到下一轮 tick」），不是「已经跑完了」；
`runs` 因此还是旧值。

代价是「点了之后最多等一个 tick（默认 30 秒）」。这是可接受的：定时任务的使用场景是
「过一会儿看一眼」，不是交互式问答。

### 为什么存秒数（`every_secs`）而不存 cron

cron 适合「每周一 9:00」这种**日历对齐**的需求，代价是一整套必须解释清楚的东西：时区
（用户在哪？服务器在哪？夏令时那天怎么办）、`*/N` 的边界、错过的那几轮补不补、`0 0 1 * *`
到底是本地时间零点还是 UTC 零点。

这批任务的语义是**相对间隔**：「每隔 10 分钟看一眼」。间隔是刻意的「多久一次」，不是
「在几点几分发生」。秒数一列就能答完：一个整数、一个下界、一个上界，`next_run_at =
last + every_secs`，跨时区/夏令时/机器迁移都不产生歧义。真要做日历对齐，那是另一种资源
（`cron` + `timezone` 两列），不该把两种语义塞进同一张表。

区间取 **60..=2_592_000**（1 分钟 .. 30 天）：下界低于一分钟会把会话打爆（每一轮都是一次
完整对话），上界超过 30 天用户基本会改用「手动跑一次」。

## HTTP 形状

六个端点，挂 `/api/session-schedules`。**不是 `/api/schedules`**：那是 0.94.0 的编排计划
（`teams.rs` 的 GET/POST/PATCH，要 `rootSessionId` + `workflowId` + `cron`），axum 的 matchit
不允许同一路径同一方法挂两个 handler（会 panic），两条资源必须分开。完整表格与字段说明见
[docs/API.md · 会话定时任务](../API.md#会话定时任务session-schedules)。

## 存储细节

```sql
CREATE TABLE IF NOT EXISTS session_schedules (
  id TEXT PRIMARY KEY, session_id TEXT NOT NULL, name TEXT NOT NULL, prompt TEXT NOT NULL,
  every_secs INTEGER NOT NULL, enabled INTEGER NOT NULL DEFAULT 1,
  last_run_at TEXT, next_run_at TEXT NOT NULL, last_error TEXT, runs INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_session_schedules_due ON session_schedules(enabled, next_run_at);
CREATE INDEX IF NOT EXISTS idx_session_schedules_session ON session_schedules(session_id);
```

迁移是 v19（`crates/lumen-store/src/migrate_v19.rs`，`SCHEMA_VERSION = 19`）。

- 到期挑选：`WHERE enabled = 1 AND next_run_at <= ?1 ORDER BY next_run_at ASC, id ASC LIMIT ?2`，
  `limit` 夹在 1..=32——一个 tick 最多领 32 条，防止「一次性欠了 500 条」时把服务打满。
  索引 `(enabled, next_run_at)` 就是为这条查询建的；
- 所有时间都是 `to_rfc3339_opts(SecondsFormat::Millis, true)`（UTC、毫秒、`Z` 后缀），
  字典序即时间序，所以 `next_run_at <= ?` 可以直接比字符串；
- `mark_session_schedule_run` 对不存在的 id 返回 `Ok(())` 而不是 404：调度器拿到的是它自己
  刚查到的一行，中途被删说明「这一轮确实跑完了、只是主人不要了」，把已完成的执行报成失败会
  制造假告警。

## CLI

```console
$ lumen schedule list --session ses_abc
sched_1f0c…  早上总结  每 10 分钟  enabled  下次 2026-12-05T01:00:00.000Z
$ lumen schedule add --session ses_abc --name 早上总结 --prompt '整理昨天的构建结论' --every 600
sched_1f0c…  早上总结  每 10 分钟  enabled  下次 2026-12-05T01:00:00.000Z
$ lumen schedule run sched_1f0c…
已排到下一轮 tick：早上总结
$ lumen schedule rm sched_1f0c…
已删除：早上总结
```

退出码：0 成功、1 运行期失败（读库/写库）、2 参数错（`--every` 越界或非整数、必填缺失）。
`--json` 打与 HTTP 同名字段，方便 `jq`。`--data-dir` 是全局参数，沿用其它子命令。

## 测试与冒烟

- `crates/lumen-store/tests/schedules_store.rs`（9 条）：创建偏移、改名不动时间表、改秒数重算、
  禁用/重新启用、到期挑选与排序、`limit` 夹取、记账、`mark_due` 不动 `runs`、四类校验文案；
- `crates/lumen-api/tests/schedules.rs`（5 条）：CRUD 往返与 201/204、`?session=` 过滤、校验
  文案逐字、`/run` 把 `next_run_at` 拉到 now 且 `runs` 不变、PATCH 只在被要求时重算；
- `scripts/smoke.sh`：真二进制 + 真 curl + 真 CLI 走一遍同一条任务。
## 调度器

存储层只回答「哪条任务到期了」，真正把它跑成一轮对话的是
`crates/lumen-agent/src/scheduler.rs`。`lumen` 启动时由 `crates/lumen-server/src/main.rs`
把 `AppState` 包成 `ScheduleHost`（只有读库、跑回合、回合登记三件事），再调一次
`scheduler::spawn(state)`；此后没有任何 HTTP 请求参与。

**节奏**：15 秒一轮 tick（`scheduler::TICK`）。到期判定是
`due_session_schedules(now, 4)`——**单 tick 最多领 4 条**（`DUE_LIMIT`），排队中的任务
会在后续 tick 依次被领走，不会在一轮里堆成一串。

**并发**：同一时刻最多 2 个回合在跑（`MAX_CONCURRENT`，用 `Semaphore` 实现）。名额拿不到
就**直接跳过这一轮 tick**，不排队——排队只会让到期任务越积越多，最后在同一秒里一拥而上
把提供商打到限流。另外两条跳过规则：同一条任务上一轮还没跑完时不会再被领（进程内
`Claim` 占位），同一个会话已有回合在跑时让路到下一 tick（不写库，不是失败）。

**先跑后记**。回合结束才写 `last_run_at` / `next_run_at` / `runs` / `last_error`。
代价说清楚：进程若在回合中途被杀，这条任务仍然是到期状态，下一 tick（15 秒后）会立刻重跑
一次，用户会看到同一段提示词进了两次对话。反过来「先标记再跑」在回合失败时会把 `runs`
加两次，而且 `next_run_at` 已经前移、这一轮再也不会被重试。两害相权选前者：多跑一轮
看得见、可解释，少跑一轮或计数翻倍则要查库才发现。

**失败不自动停用**。`last_error` 只记原因，任务保持 `enabled`，下一跳照常前移
（网络抖动、模型抽风不该让用户的任务悄无声息地死掉）。唯一例外是会话被删除：这是一种
不可恢复的状态，调度器会写 `last_error = "会话已删除"` 并 `enabled = false`，避免每 15 秒撞
同一堵墙。

**`/run` 与 tick 的关系**。`POST /api/session-schedules/{id}/run` 只做一件事：把
`next_run_at` 拉到 `now`（`mark_session_schedule_due`），不改 `runs`、不立刻执行。真正的
执行永远发生在下一个 tick，所以「手动触发」与「自然到期」走的是同一条路径、同一份计数
口径——不存在两套逻辑各自涨 `runs`。`lumen schedule run` 打的那句「已排到下一轮 tick」
就是这个意思，最坏等 15 秒。

**用户看到的样子**。定时回合写入的用户消息第一行是 `[定时] {name}`，下面是任务里保存的
`prompt`；消息 `meta.scheduleId` 记下是哪条任务触发的。定时回合同样占用会话的
「正在对话」登记，因此 HTTP 的 `POST /api/sessions/{id}/messages` 看得见它（返回 409），
`/cancel` 也能停掉一轮正在跑的定时任务。

## 页面

`/schedules`（侧栏「定时任务」，与「技能」「插件」同级）是这套接口唯一的图形入口：
一页表格 + 一条内联新建表单，没有弹窗。文件在 `web/src/pages/schedules/`。

**新建**。顶部一条表单：会话下拉（`GET /api/sessions`，显示标题；没有任何会话时下拉与
提交按钮一起禁用，并提示先去开一个对话）、名称、提示词 textarea、间隔 select
（60 / 300 / 600 / 1800 / 3600 / 21600 / 86400 秒，文案「每 N 分钟 / 小时 / 天」）、
「先禁用」复选框。提交走 `POST /api/session-schedules`，成功后清空输入、把新行插到列表
顶部并按 `nextRunAt` 升序重排——与后端 `ORDER BY next_run_at ASC, id ASC` 同一口径。
前端只在提交前做「非空」检查，长度/范围校验仍归后端（400 的 `detail` 原样显示在表单下方）。

**列表列**：名称（第二行小字是会话标题）、节奏、下次、上次 / 次数、状态 chip、操作。
「下次」用页面内的 `formatTime`：今天只显示 `HH:mm`，跨天补成 `MM-DD HH:mm`——列表里最
常看的就是「今天几点」，每条都带日期反而看不到重点。`lastError` 非空时在名称下方显示
一行红字，`-webkit-line-clamp: 2` 截两行、`title` 里保留全文。操作是「立即执行」「停用 /
启用」「删除」，删除用 `window.confirm`，不为一个确认框再养一套弹窗组件。

**「立即执行」只是排期**。按钮调 `POST /api/session-schedules/{id}/run`，服务端只把
`nextRunAt` 拉到当下，真正执行在下一轮 tick。所以这一页的文案刻意不说「已执行」：
成功后该行「下次」变成「已排入下一轮 · 15 秒内」并亮 8 秒，8 秒后重新拉一次列表，让
真实的 `nextRunAt` 接管；toast 同样是「已排入下一轮 · 15 秒内执行」，按钮 `title` 写着
「只置到期」。说成「已执行」会让用户盯着 `runs` 不动、以为坏了——这一处文案就是接口语义
的一部分，别改回去。

**演示模式**。`?demo=1` 由 `web/src/lib/mock.ts` 的三条种子任务支撑（启用每 10 分钟、
禁用每小时、一条带 `lastError`），增删改与 `/run` 都在内存里实现，排序与「`nextRunAt`
前移」的语义与后端逐条对齐，因此演示模式不需要任何后端也能点完整个流程。

**窄屏**。`max-width: 1080px` 时隐藏表头，`data-schedule-card` 的行变成卡片：名称/节奏/
下次/上次/状态纵向排列，标签由 `::before { content: attr(data-label) }` 提供，操作按钮
整行铺开；390×844 下无横向溢出（`scrollWidth <= innerWidth + 2`）。

**可测性钩子**：`section[data-schedules-page]`、`[data-schedule-create]`、
`[data-schedule-row=<id>]`、`[data-schedule-run]`、`[data-schedule-toggle]`、
`[data-schedule-delete]`、`[data-schedule-error]`、`[data-schedules-empty]`、
`[data-schedule-next]`（值 `scheduled` / `pending`）。回归在 `scripts/e2e-web.mjs` 的
`schedules` 与 `schedules-narrow` 两组。
