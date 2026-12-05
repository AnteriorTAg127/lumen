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

`list --failing` 只列「最近一轮失败、且仍然启用」的任务：它查的是体检用的**同一个**
store 方法（`Store::failing_session_schedules`），不是另一套过滤逻辑。`--session` 可以
叠加（在内存里再按会话过一遍）。人读输出在末尾补一行：

```console
$ lumen schedule list --failing
sched_1f0c…  早上总结  每 10 分钟  enabled  下次 2026-12-05T01:00:00.000Z
1 条一直在失败（修好后 lumen schedule run <id> 先手动排一次）
```

`--json` 的形状不变：还是那个数组（过滤之后的那一批），字段与 HTTP 一致。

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

### 调度器如何记录结果

存储契约（两列 + `record_session_schedule_result`）见「最近一次结果」一节；这里只说调度器
怎么把「这一轮说了什么」从事件流里捞出来、以及两条收尾路径的分工。

**抽干事件流的那个循环顺手就记了**。`run_one` 用 `tokio::join!` 同时等 `run_turn` 与
`drain_turn(rx)`；后者必须把 `ChatEvent` 读干净（通道容量 256，长回答的 `TextDelta`
很快填满，没人收就会把回合卡在中途）。它在抽干的同时填一个 `TurnCapture`：

| 变体 | 用了什么 | 为什么 |
| --- | --- | --- |
| `TurnStarted { user_message, assistant_message_id }` | 用户消息 id、本轮助手消息的初始 id | 用户 id 用来补 `meta.scheduleId`；助手消息在跑第一步之前就已落库（占位为空） |
| `TextDelta { message_id, delta }` | 按顺序拼文本 | 唯一的增量来源。`message_id` 一变就说明进了下一步，前面的文本丢掉——要的是**最后一条**助手消息，不是整轮所有步骤的拼接 |
| `MessageUpdated { message }`（`role == Assistant`） | `message.id` + `message.text()` | 定稿是权威全文，覆盖增量拼出来的副本 |
| `TurnFinished { message_id }` | 最终消息 id（空串 = 这一轮失败） | 最后兜底：与增量见过的 id 不一致时清掉文本，宁可没有摘要，也不拿上一步的文本冒充这一轮的产出 |

注意**没有 `MessageCompleted` 这种变体**：`ChatEvent` 的实际定义在
`crates/lumen-core/src/events.rs`，完成态是 `MessageUpdated`，终态是 `TurnFinished`。

**摘要规则**。`summary = assistant_text.split_whitespace().join(" ")` 取前 **200 个
`char`**（不是字节，中文才不会被切成半个字）；被截断时补 `…`，所以最长 201 字符。折叠
空白是为了让 `last_summary` 在列表里始终只占一行——模型动不动回一段带空行和缩进的小作文，
原样塞进去前端还得自己再做一次截断。工具循环里只有 `tool_call`、没有文本的轮次产出空摘要，
此时 `summary = None`。

**两条收尾路径**：

- 成功 → `record_session_schedule_result(id, started_at, next, None, Some(&message_id),
  Some(&summary))`：把这一轮的产出记到任务行上。拿不到助手消息（上游只回 `tool_call`
  就结束、回合被提前取消）时两个参数都是 `None`。
- 失败 → 仍然 `mark_session_schedule_run(id, started_at, next, Some(&err))`：只写错误，
  **不动**上一次的产出（store 侧 `COALESCE` 保留旧值）。「上次跑出来什么 + 这次为什么
  失败」比「只有错误」有用得多，失败不清上次的结果是设计，不是漏写。

**测试**（`crates/lumen-agent/tests/scheduler.rs`，+3）：

| 测试 | 钉的是什么 |
| --- | --- |
| `successful_run_stores_message_id_and_summary` | 成功一轮：`last_summary` 非空且是最后一条 assistant 文本的前缀（无换行）、`last_message_id` 就是会话里最后那条 assistant、`runs == 1`、`last_error` 清回 `NULL` |
| `failed_run_keeps_previous_summary` | 先成功（Mock）→ 把会话指到一个必然连不上的提供商（非 auto 路由没有 fallback，链上只有主候选）→ 失败轮：`last_error` 非空，`last_summary` / `last_message_id` 仍是上一次的，`runs == 2` |
| `long_reply_is_truncated_to_200_chars` | Mock 的普通回复本来就超过 200 字符：断言原文确实 > 200，而摘要正好 201 字符（200 + `…`）、以 `…` 结尾、前 200 字符与原文逐字相同 |

**冒烟**（`scripts/smoke.sh`，定时任务调度器那一段之后 +2）：tick 跑完一轮后
`GET /api/session-schedules?session=…` 里该行的 `lastSummary` 非空、`lastMessageId` 能在
会话消息列表里查到；再用 sqlite 把 `last_error` 改脏后重排一轮，`lastError` 非空但
`lastSummary` 不变（`COALESCE` 生效的端到端证据）。

### 三种结局

0.99.0 起，每跑一轮都会往 `session_schedule_runs` 写一行，结局只有三种（`ScheduleRunOutcome`）：

- **`ok`**：回合成功，并且 `TurnCapture` 拿到了 assistant 文本——这一轮真的说了点什么，
  行上带 `message_id`，点开历史能直接跳到那条回答；
- **`empty`**：回合成功，但助手只回了 `tool_call` 就结束（或文本全空白）——没报错，也没产出，
  `message_id` 是 `NULL`；
- **`failed`**：回合失败——行上带 `error`，进库前截到 **500 个字符**（上游错误体常常是整段
  HTML，原样入库会撑爆列表），`message_id` 是 `NULL`。

**为什么 `empty` 不并进 `ok`**：`ok` 是「任务正常、有东西可看」，`empty` 是「任务没坏，但当前
提示词产不出话」。并成一种，用户就分不清「一切正常」和「该改写提示词了」；反过来把 `empty`
当失败又会把提示词问题渲染成故障（体检只看 `failed`）。两者的处置完全不同，所以是两个值。

**为什么历史写失败只 `warn`**：历史是旁证，回合本身的结果才是这一轮的成败。`record_schedule_run`
无论因为什么失败都只打一条 `warn!` 日志，绝不把「记录失败」上升成「任务失败」——否则一次库
抖动就会让用户以为提示词挂了。顺序上也是先写历史、再写聚合结果（`record_session_schedule_result`
/ `mark_session_schedule_run`）：聚合只保留「最近一次」，它失败时这一轮就从任务行上消失了，
而先落库的历史仍然能证明「这一轮确实跑过、结局是什么」。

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

## 失败可见性

0.96.0 的主题只有一句话：**「定时任务一直在失败」必须一眼看见**，而不是等人自己去
`GET /api/session-schedules` 逐条读 `lastError`。现在有三个地方能看见，数据源只有一个：
`session_schedules.last_error`。

**唯一的事实来源，还是那张表。** 没有新表、没有迁移、没有「失败次数」计数器：
`last_error` 非空 = 最近一轮失败（成功一轮就清回 `NULL`），`runs` 只增不减。想数
「连续失败了几轮」得再加一列，而现在的问题不是精度、是**看不见**——先解决看得见。
只读查询是 `Store::failing_session_schedules(limit)`：

```sql
SELECT … FROM session_schedules
 WHERE last_error IS NOT NULL AND last_error <> '' AND enabled = 1
 ORDER BY updated_at DESC, id ASC
 LIMIT ?
```

`limit` 夹在 `1..=200`，与 `due_session_schedules` 的 `clamp(1, 32)` 同一套写法。

**为什么禁用的不算。** 禁用是用户**已经做过**的动作：他知道这条坏了，先停了它。
把禁用中的任务继续算进「一直在失败」，体检就会一直红着，而用户除了「再删一次」没有
别的动作可做——一条永远红着的检查项，唯一的效果是教人忽略体检。`enabled = 1` 这条
条件是这一项的定义的一部分，不是优化。

**为什么 ≥3 条升 `fail`。** 1~2 条是「有坑」（`warn`），≥3 条是**在漏**：每条任务
每个 tick 都会重试——tick 15 秒、单体并发 2，三条任务就是每轮 tick 都在撞同一个
401，token 与配额照烧，而用户以为它在干活。这一档不是为了吓人，是因为这时候「什么都不
做」的代价是持续的，与「数据目录写在网络盘上」那种潜在风险不同。**不是按比例**：任务
总数 100 条里坏 3 条也照样 `fail`——烧的是同一批 token。

**`schedules.failing`（第 3 项固定检查）** 与 `lumen schedule list --failing` 共用上面
那条 SQL，所以「哪几条算在报错」只有一份定义。两者都是只读：`fixable: false`，
`--fix` 不碰用户的表（要不要继续跑、要不要先停用，只有用户知道）。`remedy` 给两条路：
修好提供商/网络后 `lumen schedule run <id>` 先手动排一次（比等 tick 更快知道修好没有），
或者「不想再跑就先停用」。

**一条都没有时这一项不出现**，与 `skills.thin-description` / `skills.idle` 同策略：
「0 条任务失败」不是缺陷，写成一行 `ok` 只会稀释真正红的那几行。`summary` 三项相加
仍恒等于 `checks.len()`，缺项时总数跟着少一。

**`/schedules` 页面**那一列红色小字（`data-schedule-error`）读的是同一个 `lastError`，
所以这三处不会互相矛盾：页面说红、命令行 `--failing` 列得出、体检点得出名字。

**冒烟**：`scripts/smoke.sh` 的「定时任务失败可见性（体检 + CLI）」段不真造一次失败
（provider 在那一轮是 mock，造不出 401），而是直接改库写 `last_error`——这正是「上一轮
失败、用户还没修」的状态。三条断言：`GET /api/doctor` 的 `schedules.failing` 是 `warn`
且 `facts.failing == 1`、`fixable == false`；`list --failing` 只列出那一条、末尾那行汇总
对得上；清空 `last_error` 之后整项消失（不是变 `ok`）。

## 失败筛选与重排

**同一口径，两个入口。** 页面上的「一直在失败 M」与体检的 `schedules.failing`、
`lumen schedule list --failing` 数的是同一批行：`lastError` 非空 **并且** `enabled`
（`web/src/pages/schedules/SchedulesPage.tsx:72` 的 `isFailing`）。禁用的不算——用户
已经关了它，前端不该替他重新报警。M 直接从当前列表算（`items.filter(isFailing).length`），
不另发请求、不缓存：停用、删除、重试成功后数字立刻跟着变，不用刷新。

**筛选条在新建表单与表格之间**（`SchedulesPage.tsx:298`）。两个按钮
`button[data-schedules-filter="all"]`「全部 N」与 `button[data-schedules-filter="failing"]`
「一直在失败 M」，选中档位靠 `aria-pressed` 表达，不是靠样式类。切档只**过滤**、不清空
数据：列表本身还是那一份 `items`，`visible = filter === 'failing' ? items.filter(isFailing) : items`
（`SchedulesPage.tsx:227`）。

**档位进地址栏**。`chooseFilter` 用 `history.replaceState` 把 `?filter=failing` 写进去、
切回「全部」时删掉这个参数，其余参数（`?demo=1` 等）原样保留；不进历史栈，所以「后退」
不会在档位之间来回跳，而 `popstate` 监听只在浏览器真前进/后退时把档位同步回来
（`SchedulesPage.tsx:75`、`107`、`154`）。刷新后仍在：首屏 `useState(filterFromLocation)`
直接读地址栏，不依赖任何内存状态。

**两种空态分清楚**。一条任务都没有时是 `[data-schedules-empty="none"]`，保留原来的新建
引导（「还没有定时任务。新建一条……」）；有任务但没有一条一直在失败时是
`[data-schedules-empty="failing"]`，文案「都在正常跑」。把两者写成一个「空列表」会让
用户以为任务被删了——它们要说的完全是两件事（`SchedulesPage.tsx:316`、`321`）。

**失败行的「重试」**。`lastError` 非空的行，操作区里的「立即执行」改叫「重试」——同一个
按钮、**同一个接口** `POST /api/session-schedules/{id}/run`（前端 `api.runSessionSchedule`），
不新增「再跑一次」的语义，后端照旧只把 `nextRunAt` 拉到当下，真正执行在下一轮 tick。
`lastError` 为空的行仍显示「立即执行」，成功后错误已由服务端清掉，那里不该再叫重试。
toast 对应地写「「名字」已排入下一轮 · 15 秒内重试」（`SchedulesPage.tsx:193`）。

**重试不清 `lastError`**。这是刻意的：错误是**下一次执行的结论**，不是「用户点过按钮」
的记录。前端在重试成功时只做两件事——给该行打 `data-schedule-retried="1"`（亮 8 秒，
`retried` 状态在 8 秒后的重拉里一起清掉），并 toast 一句「已排入下一轮」。红字继续留在
原地、`title` 里的全文也继续留着，等下一轮真的成功，由服务端的 `last_error = NULL` 让
它自己消失。理由很直白：如果前端替服务端把证据擦掉，一次仍然失败的重试就会在页面上
「看起来好了」，而 `lastError` 恰恰是体检、`--failing`、这一列红字共用的唯一事实来源。

**红字两行封顶**。行内红字原样显示文本，但 `-webkit-line-clamp: 2` + `overflow-wrap:
anywhere` 截到两行，全文放 `title`，并带 `[data-schedule-error]` 供断言
（`SchedulesPage.tsx:346`、`schedules.css:113`）。长错误（比如带 URL 的 401）不该把
一行表格撑成三段，但也不该被悄悄截断到看不见原因。

**窄屏**。筛选条 `flex-wrap: wrap` + `white-space: nowrap`，390 宽下两个按钮同一行、
不溢出（`scrollWidth <= clientWidth`）；卡片里的红字同样两行封顶。

**e2e**。`scripts/e2e-web.mjs` 的 `schedules` 组新增 25 条：筛选条位置与默认档位、
「全部 3 / 一直在失败 1」、失败行「重试」而正常行「立即执行」、点失败档后只剩一行且
URL 出现 `filter=failing`、`Page.navigate` 重进同一 URL 后筛选仍在、点「重试」后
`data-schedule-retried="1"` 且 toast 含「15 秒内重试」、红字与 `title` 仍在（不清
`lastError`）、切回「全部」行数复原且 URL 去掉档位、停用后计数实时变 0、失败档专属空态
（`none` 不出现）、重新启用后回到 1、删空后两个计数归零且只给 `none` 空态；每次切档/重试/
删除都带一条「真鼠标点得到」的命中自检，不做程序化 `element.click()` 的假通过。
`schedules-narrow` 组新增 3 条：两个筛选按钮不溢出视口、筛选条自身无横向溢出且同一行、
卡片内红字可见且 `-webkit-line-clamp: 2`。两组共 79 条断言全绿。

**可测性钩子（新增）**：`[data-schedules-filter="all"|"failing"]`（选中态看
`aria-pressed`，计数在子元素 `<b>` 里）、`[data-schedule-retried="1"]`、
`[data-schedules-empty="none"|"failing"]`。

## 最近一次结果

0.97.0（迁移 v20）给 `session_schedules` 加了两列，回答的是「上一次到底跑出了什么」。
v19 只记了「跑过没有」（`last_run_at` / `runs` / `last_error`），用户点开一条任务想知道
结果，只能顺着会话往回翻。现在产出落成两列：`last_message_id`（产出消息的 id，可以直链
过去）与 `last_summary`（一句话摘要，列表里不必再拉整条消息）。

**两列都可空，且没有默认值**。可空是语义上的「还没有」——新建任务是 `NULL`，不在建表时
编一个空串冒充「跑过了但没内容」，两者在页面上是不同的话。无默认值让 `ALTER TABLE ADD
COLUMN` 保持 O(1)：SQLite 只改 schema 头，历史行读出来就是 `NULL`，升级不重写整张表。
两列不参与任何 `WHERE` / `ORDER BY`，所以不建索引；tick 的到期查询仍然只走 v19 的
`(enabled, next_run_at)`。

**写入侧用 `COALESCE`，不是「没值就写 NULL」**。执行记账收敛到一个方法
（`crates/lumen-store/src/session_schedules.rs::record_session_schedule_result`）：

```rust
pub async fn record_session_schedule_result(
    &self, id: &str, ran_at: &str, next: &str,
    error: Option<&str>, message_id: Option<&str>, summary: Option<&str>,
) -> Result<()>
```

一条 UPDATE 写 `last_run_at` / `next_run_at` / `last_error` / `runs = runs + 1` /
`updated_at`，产出两列则是：

```sql
last_message_id = COALESCE(?6, last_message_id),
last_summary   = COALESCE(?7, last_summary)
```

失败那一轮没有产出，传进来的是 `None`；直接赋值会把它擦成 `NULL`，用户点开只剩一句报错，
反而丢了「这任务产出过什么」这条唯一有用的信息。`COALESCE` 取第一个非 `NULL` 参数，所以：

- **成功轮传 `Some` → 覆盖**，两列永远指向最近一次**成功**；
- **失败轮传 `None` → 保留旧值**，页面上能同时显示「上次跑出来的东西」+「这次为什么失败」；
- 失败**不会**清空 `last_summary` / `last_message_id`，而 `last_error` 反过来由成功轮清回
  `NULL`——两套语义各管一件事，别合并。

`mark_session_schedule_run(id, ran_at, next, error)` 保留，内部委托
`record_session_schedule_result(id, ran_at, next, error, None, None)`：失败路径（调度器
报错、CLI 记账）本来就没有消息可记，多传两个 `None` 只是噪音。调度器**成功**一轮应调用
新方法把 `message_id` / `summary` 一起带上；`runs` 的语义不变（成功失败都 +1）。

**序列化**。`SessionSchedule` 的两个新字段没有 `skip_serializing_if`，所以 HTTP `/api/session-schedules`、
`--json`、SSE 里这两个键**永远在**，值是 `null` 而不是缺键：

```json
{
  "id": "sched_0123456789abcdef0123456789abcdef",
  "lastRunAt": "2026-12-05T01:00:00.000Z",
  "lastError": "provider 502：upstream timeout",
  "lastMessageId": "msg_0123456789abcdef0123456789abcdef",
  "lastSummary": "昨天的构建结论：3 个队列全绿",
  "runs": 42
}
```

客户端按 `=== null` 判断「从没成功过」，不必先查键存不存在。`crates/lumen-api/src/openapi.rs`
的 `schedule_schema()` 把两个字段写进 `properties`（`["string","null"]`）与 `required`（12 → 14
条），和 `lastError` 同一个风格。

**测试**（`crates/lumen-store/tests/schedules_store.rs`，+4）：

| 测试 | 钉的是什么 |
| --- | --- |
| `record_result_writes_message_and_summary` | 成功一轮写入 `last_message_id` / `last_summary`，`runs` 加一，`last_error` 仍为 `NULL` |
| `failed_round_keeps_last_result_and_notes_error` | `Some("boom")` 的一轮：`last_error` 有值、`runs` 加一，但两列仍是上次成功的值 |
| `coalesce_swaps_summary_on_next_success` | 成功 → 失败 → 成功：两列换成第二次成功的，最后一轮的 `last_error` 清回 `NULL` |
| `new_schedule_serializes_result_fields_as_null` | 新建任务两列是 `None`，序列化里 `lastMessageId` / `lastSummary` 是 `null` 而非缺键 |

升级路径：老库（≤v19）打开后自动跑 v20，`user_version` 变 20，历史行两列为 `NULL`——
`crates/lumen-store/tests/presets_store.rs::migration_v14_gives_old_rows_zero_and_null` 里那条
断言 schema head 的测试跟着从 19 改成 20。

## 页面上的最近结果

0.97.0 的前端切片。列表行原本只回答「跑过几次 / 下次什么时候」，要判断「上一轮到底跑出了什么」
还得点进会话翻记录；现在 `lastSummary` 直接落在行内。它和 `lastError` 同列：失败行红字在上、
结果在下，两块都只占两行，展开才给全文。

**只读字段**。`SessionSchedule` 新增两个可选字段（`web/src/lib/types.ts`）：
`lastMessageId?: string | null`、`lastSummary?: string | null`。服务端已把摘要截到 200 字，
末尾可能带 `…`；前端**不再截字符串**，只负责版式。`null` 与空串都按「没有结果」处理。

**空值不渲染**。`(item.lastSummary ?? '').trim()` 为空时整块 `div[data-schedule-result]`
不出现——列表里不放「暂无结果」占位。一行「暂无」会让人以为每次都得点进去看，
反而制造了它想省掉的那次点击。

**两行 + 展开**。收起态是浅色小字，前缀固定为「最近结果：」，`-webkit-line-clamp: 2`；
`title` 始终是全文，悬停就能看，不必先展开。点击正文或聚焦后按 Enter / Space 展开，
`data-schedule-result` 从 `preview` 变成 `open`，line-clamp 放开、整段自然换行；再点一次收起。
展开态是纯本页状态（`openResults`），不写地址栏，也不跨行记忆。

**上一轮的标记**。该行正在重试，或刚点过「重试」而 `data-schedule-retried="1"` 还在亮时，
`div[data-schedule-result]` 带 `aria-busy="true"` 并把 `opacity` 降到 0.5：这块是上一轮的结论，
不是这一轮的新结果。`lastError` 同样不会被重试清掉（证据留给下一轮）。

**到对话里看这条**。仅当 `lastMessageId` 存在且结果块已展开时出现
`a[data-schedule-result-link]`，文案「到对话里看这条」，`title="跳到该会话"`，点击跳到
`/?session=<sessionId>`（`stopPropagation`，不会顺手把结果收起）。
这里**没有** `&message=<id>`：`ChatPage` 的消息定位只有 `focusSeq`（数字 seq）这条内部通道，
没有从地址栏读 `message` 的逻辑；`/chat` 路径虽能落到聊天页，但带 message 参数只会被忽略。
所以按钮只承诺「跳到该会话」，真正做到「按消息 id 定位」要等 ChatPage 支持 `?message=`，
届时把 href 补上即可，`data-schedule-result-link` 不用改。

**三种演示种子**（`web/src/lib/mock.ts`，`?demo=1` 直接可看）：

| 行 | `lastSummary` | `lastMessageId` | 覆盖的分支 |
| --- | --- | --- | --- |
| `sched_demo_weekly` 周报骨架 | `null` | `null` | 没有结果 → 整块不渲染 |
| `sched_demo_digest` 工作台晨间摘要 | 39 字短结果 | `null` | 有结果、无跳转入口 |
| `sched_demo_interview` 访谈摘要回灌（带 `lastError`） | 200 字满（末尾 `…`） | `msg_demo_interview_summary` | 失败行同时有红字与结果、展开有入口、重试时 `aria-busy` |

**窄屏**。390×844 下结果块仍是最多两行，`overflow-wrap: anywhere` 保证长中文不把卡片顶宽；
展开后块在卡片内自然变高，整页 `scrollWidth` 仍等于 `innerWidth`（e2e 两组都量了收起与展开两态）。

**e2e**（`scripts/e2e-web.mjs`，`--only schedules,schedules-narrow`）：

- `schedules` 组新增 10 条：有结果/无结果行的渲染差异、前缀、两行截断与 `title` 全文、
  失败行红字在上结果在下、真鼠标点开（高度 35px → 86px）、`lastMessageId` 行的入口 href/title、
  无 id 行没有入口、再点收起、重试时 `aria-busy="true"` + `opacity=0.5`。
- `schedules-narrow` 组新增 5 条：失败卡有结果/无结果卡没有、结果块可见且最多两行不越界、
  点开能展开、展开后 `h=35→86` 且整页无横向溢出、展开态有入口。
- 本次实跑：`schedules` + `schedules-narrow` 共 **94 条断言，0 失败**；截图
  `/tmp/lumen-e2e/schedules.png`、`/tmp/lumen-e2e/schedules-narrow.png`。

## 每轮留一条记录

0.99.0（迁移 v21）加了一张 `session_schedule_runs`：**一行一轮**，不再是任务行上的一个数。
500 行的 `session_schedules` 仍然是一条任务一行——汇总列（`runs` / `lastRunAt` /
`lastError` / `lastMessageId` / `lastSummary`）都还在，只是它们答不了「过程」类的问题。

**为什么留历史而不是只留一个计数。** `runs` 只会涨，`lastError` 只保最后一轮，`lastSummary`
只保最近一次成功。于是「最近 30 轮里几次空产出」「昨天连着的三次失败是什么错误」这类问题
在这五列上根本无从回答——中间发生过的抖动被下一次覆盖掉了。一行一轮之后，同样的问题变成
一次 `ORDER BY ran_at DESC LIMIT 30` 加一个 `COUNT(outcome='empty')`。代价是一张表，收益是
「这个过程到底稳不稳」从不可知变成可查——排障时这是唯一真正缺的那块证据。

**50 条上限（`SCHEDULE_RUNS_PER_TASK`）。** 一天一轮能回看一个多月，每分钟一轮能回看最近
一小时——后者恰恰是最需要「刚才连续失败了几次」的场景。剪枝**跟着写入走**、在同一个事务里
一条 SQL 完成，不另起后台清理任务：

```sql
DELETE FROM session_schedule_runs WHERE schedule_id = ?1 AND id NOT IN
  (SELECT id FROM session_schedule_runs WHERE schedule_id = ?1
   ORDER BY ran_at DESC, id DESC LIMIT 50);
```

一次索引扫描（`idx_session_schedule_runs_by_schedule` 正好是 `(schedule_id, ran_at DESC)`），
代价只跟单个任务的行数有关。写成循环删就是在替 SQLite 手写它已经会的事，还多一个「删到一半
崩了」的中间态。

**没有外键。** 任务删掉之后历史多留一会儿对排障更有用（「昨天那个每小时的活到底跑没跑成」
往往在删除之后才被问起，所以反而不要 `ON DELETE CASCADE` 在库里悄悄清）。清理交给
`delete_session_schedule` 同一个事务里顺手做——它是唯一会删任务的入口，把「连带清历史」写在
同一处比藏在 schema 里更好解释。

**`outcome` 是封闭集合**：`ok` / `empty` / `failed`，库里有
`CHECK (outcome IN ('ok','empty','failed'))` 兜着。`empty` 与 `failed` 分开不是洁癖：前者是
「没坏，但提示词产不出话」，后者是「这一轮坏了」；处置完全不同，并成一个值就分不清「该改
提示词」和「该修 provider」了。

**读接口**：`GET /api/session-schedules/{id}/runs?limit=20`，最新在前，`{count, items}`，
`count` 是本次返回条数（历史被 50 条剪过，没有「总数」可报）。`limit` 必须是 1–200 的整数，
越界 400、不 clamp；任务不存在 404（删掉的任务再查历史回空数组会被误读成「还在，只是没跑过」）。
每种结果的响应样例见 `docs/API.md` 的「## 运行历史」。

**测试**（`cargo test -p lumen-store -p lumen-api`）：

- `record_run_is_readable_back`：写一条能原样读回（`srun_` + 32 hex、四个业务字段、两个可空列）。
- `list_runs_returns_newest_first`：插入顺序打乱也按 `ran_at DESC` 读，`limit` 从最新一侧切。
- `record_run_keeps_only_latest_fifty`：写 55 条，读满 200 只有 50 条，且直接数库里也只剩 50 行。
- `delete_schedule_removes_run_history`：删任务连带清历史，不误伤别的任务，重复删仍是 404。
- `run_outcome_serializes_lowercase`：`ok` / `empty` / `failed` 三个小写字面量 + camelCase 键。
- `runs_returns_count_and_items_shape`：200 形状、最新在前、缺省 20、`limit=2` 截断。
- `runs_unknown_schedule_is_404`：不存在与删掉之后都是 404，文案 `定时任务 {id} 不存在`。
- `runs_rejects_bad_limit`：`0` / `201` / `-1` / `abc` / `1.5` / 空串 → 400 且文案固定。

**冒烟**（`scripts/smoke.sh`，真起 server）：跑一轮调度后 `GET …/runs` 至少一条 `outcome=ok`，
且它的 `messageId` 就是任务行上的 `lastMessageId`；再排一轮 → `count` 涨到 2（追加而不是覆盖）；
`limit=0` → 400；删任务后再查 → 404。

## 页面上的运行历史

0.99.0 起，`/schedules` 的每一行都能展开看「最近几轮都怎么样了」。数据来自
`GET /api/session-schedules/{id}/runs?limit=…`（页面固定 `limit=10`），前端函数是
`api.scheduleRuns(id, limit?)`；`?demo=1` 时由 `mock.scheduleRunsMock(id, limit)` 供数。
接口返回 `{ count, items }`：`count` 是一共跑过多少轮，`items` 只是最近 `limit` 条。

**懒加载。** 收起态只有一个按钮 `button[data-schedule-runs-toggle]`，文案「运行历史」；
这时 DOM 里**没有** `[data-schedule-runs]`，也没发过请求。点开那一刻才去取 `limit=10`，
请求在路上时按钮文字变「正在取…」，落地后按钮末尾补上总数（`<b data-schedule-runs-count>`，
如「运行历史 12」）。取失败则是 `div[data-schedule-runs-error]` + 「重试」，重试只重拉这一行。

**收起就是卸载。** 展开态只是 `{ [id]: true }`；收起时把这个 id 摘掉、整块 DOM 卸载，
列表数据也从 `runHistory` 里丢掉（只留 `count` 给按钮显示）——不留隐藏数据，下次展开重新取。
状态按 id 存，所以 A 行展开不影响 B 行。

**一行一条 `li[data-schedule-run="<outcome>"]`**，从左到右：

| 位置 | 内容 |
| --- | --- |
| `.schedules-run-time` | 时间，恒为 `MM-DD HH:mm`（历史只看最近几轮，年份不是信息） |
| `.schedules-run-chip[data-run-outcome]` | `成功` / `空产出` / `失败`，三态各有配色（绿 / 中性灰 / 红），`title` 各补一句说明 |
| `a.schedules-run-link` | 仅 `ok` 且有 `messageId` 时出现：文案「看这条」，`title="跳到那条消息"`，href 是 `/?session=<sessionId>&message=<messageId>`（0.98.0 的 `?message=` 定位正是为它准备的） |
| `p.schedules-run-error` | 仅 `failed` 且有 `error` 时出现：`-webkit-line-clamp: 2` + `overflow-wrap: anywhere`，`title` 是整段全文 |

**`count` 与 `items.length` 不一致时不撒谎。** 两者相等时什么都不加；`count > items.length`
时列表尾补一行 `li[data-schedule-runs-more]`：`另有 N 轮更早的记录（最多显示 10 条）`
（N = `count − items.length`）。少了这行，界面就把「只显示了 10 条」说成「一共就 10 条」。

**空历史**：`count === 0` 给 `div[data-schedule-runs-empty]`「还没有跑过」，不渲染空列表。

**演示数据**（`?demo=1`）：`sched_demo_digest` 固定 6 轮——4 成功 / 1 空产出 / 1 失败
（最新那条 `ok` 带 `messageId: msg_demo_digest_run`，指向 welcome 会话里被钉住 id 的那条
assistant 消息；失败那条的 `error` 特意写长，用来演示两行截断）。`sched_demo_weekly` 与
`sched_demo_interview` 给空数组，展开就是「还没有跑过」。

**窄屏**（≤720px）：`.schedules-runs` 从「跨表格列」退回块级，靠 `min-width: 0` +
`overflow-wrap: anywhere` 收住，时间与 chip 允许换行；390×844 下整页 `scrollWidth` 仍等于
`innerWidth`，展开区右边界也不越视口。

**e2e**（`scripts/e2e-web.mjs`，`--only schedules,schedules-narrow`）：

- `schedules` 组 +15 条：展开前无 `[data-schedule-runs]` 且按钮不带数字、真鼠标点命中自己、
  `li` 数 = `min(count, 10)`、按钮补出 count 且 `aria-expanded`/`data-state` 正确、三种 chip
  文案与顺序（ok,ok,empty,ok,failed,ok）、时间格式、`messageId` 行的 href/title、失败行 clamp
  与 title 全文、`count === items.length` 时不补 more、再点收起整块卸载、另一行的空历史、
  两行同时展开互不影响、全部收起后 DOM 干净。
- `schedules-narrow` 组 +3 条：窄屏点得到、6 条记录的时间与三种 chip 都在、整页与运行历史块
  都不横向溢出（`scrollWidth <= innerWidth + 2`、面板右边界同）。
- `count > items.length` 的补白用一次性夹具验过：把演示历史临时撑到 12 轮，按钮显示
  「运行历史 12」、列表只画 10 条、尾行是 `另有 2 轮更早的记录（最多显示 10 条）`
  （截图 `/tmp/lumen-e2e/sched-runs-more.png`，夹具随后已撤掉）。

### 步数与停因

0.100.0 起，每一轮历史除了「结局」（`ok` / `empty` / `failed`），还记两列：`steps`（这一轮
跑了几步）与 `stopReason`（停在哪）。结局回答「成没成」，这两列回答「为什么只到这儿」——
同样一条 `empty`，撞步数上限和一步就跑完（什么都没干）要改的东西完全不同：前者该调
`max_turn_steps` 或收紧提示词，后者该看这条任务到底还有没有意义。

**`steps` 是 `TurnOutcome.steps`，一次模型往返算一步。** 失败的一轮记 `0`（一步都没走完），
不用「工具调用次数 + 1」去猜：一步里可以并行好几个工具，也可以一个都不调，两者不是一回事。

**`stopReason` 六种取值**（判据是 `stop_reason()`，按这个顺序短路，先命中的赢）：

- `error`：回合失败（`run_turn` 返回错误）。错误串另存 `error` 一列，`steps` 恒为 0。
- `canceled`：被 `/cancel` 停掉。可能已经吐出半段话，但这一轮不算说完。
- `text`：有非空白的 assistant 文本——最常见的一种，正常的「说完了」。
- `max_steps`：`steps >= max_turn_steps`（读设置失败时按 8 兜底，clamp 到 1–32）。
  撞上限、这一轮没有文本：模型一直在调工具把预算烧完了。
- `tools`：调过工具但没留下文本——只调工具就停了（模型以为还有下一步，其实没了）。
- `empty`：一步跑完、没调工具、也没文本——什么都没发生。

**工具次数数的是 `ToolStarted`，不是 `ToolCallDelta`。** `ToolCallDelta` 是流式参数碎片，
**一次**调用会来几十条（一个分片一条），累加出来的是 token 数而不是调用次数；
`ToolStarted` 是「参数收齐、开始执行」那一刻，一次调用一条，与 `ToolFinished` 一一对应。
`tools` 这一档正是靠它判定的，数错了就会把「一步、没调工具」误报成「调了一堆工具」。

读取方式：`GET /api/session-schedules/{id}/runs` 的每一项带 `steps`（整数）与 `stopReason`
（字符串，老记录可能为 `null`——0.99.0 写下的行没有这两列的值）。

## 页面上怎么读步数与停因

运行历史的每一行在结局 chip 后面多一段 `.schedule-run-shape`：`N 步 · <停因>`。
位置是「先看结局，再看形状」——`成功` 只说明这轮没失败，`3 步 · 正常回答` 才说明它是怎么成的。

**六种停因的界面文案写在一张表里**：`web/src/pages/schedules/SchedulesPage.tsx` 的
`STOP_REASON_TEXT`（`Record<ScheduleStopReason, string>`）。JSX 只查表，不在行里写三元表达式；
以后后端加一种停因，改类型和这张表就够。

| `stopReason` | 行上显示 |
| --- | --- |
| `text` | `N 步 · 正常回答` |
| `tools` | `N 步 · 只调了工具` |
| `max_steps` | `N 步 · 撞到步数上限` |
| `empty` | `N 步 · 没产出` |
| `canceled` | `N 步 · 被取消` |
| `error` | `N 步 · 出错` |

**`null` / 未知停因只显示 `N 步`。** 老记录（0.99.0 写下的行）没有 `stopReason`，也没有
`steps` 的语义保证；界面不补「未知」占位。`0 步` 本身是信息（失败的一轮一步都没走完），
拿「未知」盖掉等于把能用的信息换成噪音。

**`max_steps` 多一句 `title`**：悬停提示「步数用完前没给出回答：把 max_turn_steps 调高，
或让提示词更明确地要求先总结」。它是唯一一个「不是失败、但需要人动手改配置」的停因。

样式：小号、次要色（`--muted`）、`white-space: nowrap`；窄屏（≤760px）允许换行，
宁可行内折一行也不把展开区顶宽。`max_steps` 走琥珀色 `var(--warn, #d08a3a)`
（`data-run-shape="max_steps"`），和 `failed` 的红分开——红色是「坏了」，琥珀是「该调参数了」。

**演示数据**（`?demo=1`）：`sched_demo_digest` 的 6 轮带上步数与停因——最新两条 `ok` 是
`2 步 / 3 步 · 正常回答`，`empty` 是 `1 步 · 只调了工具`，`failed` 是 `0 步 · 出错`；
`sched_demo_interview` 额外给 1 轮 `8 步 · 撞到步数上限`（`empty` 结局 + 完整 `title`），
让六种取值里最需要解释的那个在演示里也看得到。`sched_demo_weekly` 仍是空历史。

**e2e**（`--only schedules,schedules-narrow`）：`schedules` 组新增 4 条——第一条 `ok` 带
「步 · 」与「正常回答」、`empty` 行写「只调了工具」、`failed` 行写「出错」、访谈任务展开后
含「撞到步数上限」且 `title` 非空；`schedules-narrow` 组新增 1 条——390 宽下每条元信息都在
视口内（`scrollWidth <= innerWidth + 2`）。

## 步数与停因（0.100.0）

迁移 v22 给 `session_schedule_runs` 补了两列：`steps INTEGER NOT NULL DEFAULT 0` 与
`stop_reason TEXT`（可空）。前者是这一轮执行了多少步（`i64`，和 SQLite `INTEGER` 同宽；
agent 侧的 `TurnOutcome.steps` 是 `usize`，由调用方在写库前转换），后者是「为什么停下」的
标签：`text` / `tools` / `max_steps` / `empty` / `canceled` / `error`。

### 为什么记步数与停因

`empty` 只有结局，说不清成因。同样是一条 `empty`：

- 模型只调了工具就停（`stopReason: "tools"`）→ 提示词该要求它说人话；
- 撞上步数上限（`stopReason: "max_steps"`）→ 该调大上限或把任务拆小；
- 被取消（`stopReason: "canceled"`）→ 什么都不用修。

三者的修法完全不同，而 `outcome` 一个字都一样。没有 `stop_reason` 时，用户看到「空产出」
只能猜；有了它，`runs` 列表里一眼就能分出「该改提示词」和「不是任务的问题」。`steps`
是同一类证据：它把「跑了两步就停」和「跑了四十步才停」分开——前者像提示词没说完，后者
像上限卡住了。

**为什么不给 `stop_reason` 加 CHECK。** 它是诊断标签，不是状态机。在库里写死枚举有两个
代价：将来多一个取值就要一次迁移（而读取语义一点没变，纯粹是标签变多）；CHECK 还会逼着
store 认识 agent 的语义——「`tools` 算不算异常」是调度器的判断，不是数据库的判断。写入侧
保证取值集合，store 只负责存，旧行与老调用方留 `NULL`（读成「没记录」）。

### 在终端里看运行历史

0.101.0 起运行历史不必开页面：`lumen schedule runs <id>` 打最近 10 轮，
`--limit N` 往回多看几轮（1–200，越界按参数错误退 2，文案与 `lumen skill usage --limit`
同一句），`--json` 打机器可读的一份（`{count, items:[{id, scheduleId, ranAt, outcome,
steps, stopReason, messageId, error}]}`，与 `GET /api/session-schedules/{id}/runs` 同名字段，
三个可空键在 `null` 时保留）。

人读表格五列，固定列宽（中文按两格算，否则 `空产出` 那行会把整张表顶歪）：

```
时间        结局   步数 停因         摘要/错误
12-05 06:25 失败      0 出错         provider 401：invalid api key 请检查设置页里的密钥是…
12-05 06:20 空产出    3 只调了工具
12-05 06:10 成功      4 正常回答
共 3 条（最多显示 10 条；更早的用 --limit 调大）
```

- **时间**：RFC3339 转成本地时区 `MM-DD HH:mm`（与页面一致，走 `lumen_core::time`，
  不为这一列给 CLI 新引 chrono）；
- **结局**：`ok → 成功`、`empty → 空产出`、`failed → 失败`；
- **停因**：`text → 正常回答`、`tools → 只调了工具`、`max_steps → 撞到步数上限`、
  `empty → 没产出`、`canceled → 被取消`、`error → 出错`；旧行没有这一列时显示 `—`；
- **摘要/错误**：只认这一行自己的 `error`（**历史行没有 summary 字段**，不去消息表
  拼摘要），按 `char` 截 40 补 `…`；没有错误时留空——空白本身就是「这轮没报错」。

`N = 0` 时只打一行 `这个任务还没有跑过`（退 0）；任务 id 不存在时 stderr 打
`定时任务 <id> 不存在` 并退 1。`store.list_schedule_runs` 对不存在的任务回空数组，
所以 CLI 先单独查一次任务，免得把「id 打错了」说成「没跑过」。

### 连续空产出会被体检抓出来

0.101.0 起，`lumen doctor` 的第 15 项 `schedules.empty-streak` 专门盯「连续几轮都没产出」
的任务。它和 `schedules.failing` 是两件事：后者看 `last_error`（最近一轮**挂了**），
前者看运行历史里的 `outcome`（最近几轮**有没有真产出**）。一个任务可以每轮都「成功结束」
却什么都没写出来——模型把步数全花在调工具上、或者一直在重试同一个动作——这时
`last_error` 是空的，只有成排的 `empty` 能说明问题。

判据写死在 `lumen_store::session_schedules` 的一条 SQL 里（`Store::empty_streaks`）：

- 只看 `enabled = 1` 的任务（停用的不该刷屏，同 `schedules.failing`）；
- 每个任务取最近 `EMPTY_STREAK_WINDOW = 5` 轮（`ROW_NUMBER() OVER (PARTITION BY schedule_id
  ORDER BY ran_at DESC, id DESC)`，与 `runs` 列表同序）；
- 这 5 条里 `outcome = 'ok'` 的条数为 0，且总条数 ≥ `EMPTY_STREAK_MIN_RUNS = 3`；
- 按 `runs DESC, name ASC` 排序——轮数多的先报，同轮数按名字稳定。

**为什么是 `outcome` 而不是 `stop_reason`。** `outcome` 是「这一轮有没有产出」的持久事实，
每一行都有值（写侧有 CHECK）；`stop_reason` 只是解释成因的诊断标签，0.99.0 写下的老行是
`NULL`，`text` / `tools` / `max_steps` 各自语义又完全不同。拿标签当判据，会把「老记录」
误判成「没产出」，也会把 `error`（失败，不是空产出）和 `tools`（空产出的一种成因）混成
一件事。`stop_reason` 在这一项里只负责措辞：`detail` 写成
`名字（连续 N 轮无产出 · 停在 调完工具没总结）`，让人一眼知道下一步该改什么。

1~2 个任务 → `warn`，≥3 个 → `fail`（每个都在烧 token，而且不会自己好）；一个都没有时
整行不出现（同 `schedules.failing`，没问题就别占屏幕）。`fixable: false`——`--fix` 不改
用户的任务；`remedy` 指向 `lumen schedule runs <id>`：先看最近几轮停在哪儿，改完提示词再
`lumen schedule run <id>` 手动排一次。

`hint` 按停因给三条路：

- `max_steps` → 调大设置的 `max_turn_steps`，或者把任务拆小；
- `tools` → 在提示词里要求先给结论、再调工具；
- `error` → 不算空产出，那是失败，先按 `schedules.failing` 修。

### 自动暂停与恢复

体检报告「连续空产出」之后，调度器**替用户把任务停下来**：迁移 v23（0.102.0）给
`session_schedules` 加了 `paused_reason TEXT`，`Store::pause_session_schedule(id, reason)`
一条 `UPDATE` 同时写 `enabled = 0` 与原因，`Store::consecutive_non_ok_runs(id)` 回答
「从最新一条往前连续多少轮不是 `ok`」（遇到 `ok` 就停，最多 20 条，没有历史是 0）。

四件事值得写清楚：

- **原因写库，只用于展示。** `paused_reason` 不进任何 `WHERE`：到期挑选仍然只看
  `enabled = 1 AND next_run_at <= now`。如果把措辞塞进判定，换个说法就会悄悄改变行为，
  而它本来只是给用户的一句解释（「连续 5 轮没有产出」）。
- **「系统停的」和「我停的」必须能区分。** 任何一次人工写 `enabled`（PATCH 的
  `enabled: true` 或 `false`）都会把 `paused_reason` 清成 `NULL`；`resume_session_schedule`
  也一样。用户主动关掉的任务不该在页面上挂着一条「系统替你关的」旧原因。
- **恢复是同一条路径。** `POST /api/session-schedules/{id}/resume`、页面上的「开始」按钮、
  以及自动暂停之后的人工恢复，走的都是 `resume_session_schedule`：`enabled = 1` +
  `paused_reason = NULL`。没有第二套逻辑，也就没有「某一条忘了清原因」的可能。恢复**不改
  `next_run_at`**：自动暂停多发生在一串失败之后，那个时刻通常已经过去，恢复后的下一个
  tick 就会领走它（点「开始」马上跑一轮）；还没到点则保持原节奏，点一下按钮不重置周期。
- **没有 `POST …/pause` 路由。** 暂停是调度器的判断（它看过运行历史，知道「连续几轮」），
  不是客户端的动作。人想停就是「停用」，走已有的 `PATCH enabled=false`——把暂停也做成公共
  端点，会让「手滑点了暂停」和「系统保护性暂停」在库里长得一模一样，恢复时无从解释。

调度器侧的触发阈值与冷却由 `lumen-agent` 决定（它消费 `empty_streaks` /
`consecutive_non_ok_runs`，再调 `pause_session_schedule`）；store 不猜阈值，只提供这三个
动词与一条 `paused_reason` 列。

### 连续 5 轮没产出就自己停

上一节讲的是库里的三个动词；这一节讲调度器什么时候扣扳机。`lumen-agent` 的
`AUTO_PAUSE_AFTER = 5`：一轮跑完、历史与聚合都写完之后，如果这一轮的 `outcome` 不是
`ok`，就数一次 `consecutive_non_ok_runs`，到 5 就
`pause_session_schedule(id, reason)`，原因写成一句人话：

```
连续 5 轮没有产出（最近一次停在只调了工具），已自动暂停；改好提示词或调高步数上限后在页面上点「恢复」
```

括号里的停因来自一个小函数，把历史行里的英文标签翻成中文：`text` → 正常回答、
`tools` → 只调了工具、`max_steps` → 撞到步数上限、`empty` → 没有产出、`canceled` →
被取消、`error` → 出错。标签本身（库里的 `stop_reason` 列）保持英文不动：它是给 SQL、
`--json` 和页面判断用的稳定标识，本地化的只是这句话。

**为什么是 5。** 数值与体检的 `EMPTY_STREAK_WINDOW` 一致，读者不用记两个数。一轮空转
可能只是这次模型抽风、或者任务恰好赶上没有新进展的一天；连着一整个工作周（5 天，或 5 个
周期）都是空的，提示词就该改了。更小会把偶然当趋势，停了用户的活；更大则是在明知不会好
的情况下继续烧 token。

**为什么与体检各自定义。** 体检那 5 是**提醒**：报一行 `schedules.empty-streak`，等人来
看，不动任务。这里的 5 是**止损**：直接把任务关掉，不再花钱。两者的误判代价完全不对称
（多报一行 vs. 少跑一天），松紧本来就该分开调——把体检窗口放宽到 7 轮和把止损线收紧到
3 轮是两件独立的事。共用一个常量意味着改一个必然顺带改另一个，所以
`AUTO_PAUSE_AFTER` 在 `lumen-agent` 里单独定义，注释里写明了「别合并」。

**为什么这一轮仍然返回成功。** `run_one` 返回的是**这一轮**的结局，不是「任务还开着吗」。
跑完了、没产出，是 `Empty`（成功的一种）；被自动暂停是止损的副作用，发生在回合之后。
把它改成 `Err` 会让 `run_due` 记一条「执行失败」、`ran` 不计数，用户在页面上看到「模型
挂了」，而真相是系统按设计停了一个不改就不会好的任务。同理，暂停失败（写库抖动）只
`warn!`：一轮真跑完的回合不该因为一次 `UPDATE` 失败变成失败；任务还开着，下一轮到了线
会再试一次暂停——暂停是幂等的。

**位置在写历史之后、写聚合之后。** 写历史之后：`consecutive_non_ok_runs` 数的是库里的行，
这一轮自己那条必须先落库，否则永远差一轮（4 条之后再跑一轮仍数出 4，止损线悄悄变成 6 轮）。
写聚合之后：这一轮的结果先记完，再顺手做个决定。数不出来（`consecutive_non_ok_runs`
返回 `Err`）按 0 处理——读一次库抖了就停任务，等于「因为读不到证据所以判它有罪」。

**恢复路径。** 停用的任务不会被 `due_session_schedules` 领走（到期挑选只看
`enabled = 1 AND next_run_at <= now`），所以不需要额外判断「已暂停就别跑」。恢复就是
`POST /api/session-schedules/{id}/resume`，或页面任务行上的「开始」：`enabled = 1`、
`paused_reason = NULL`，并且**不改 `next_run_at`**——点一下按钮不重置周期，那个时刻通常
已经过去，恢复后的下一个 tick 就会领走它。

**怎么自己验一遍。** `lumen schedule runs <id>` 看最近几轮停在哪儿；`lumen doctor` 看
`schedules.empty-streak` 有没有把它列出来；想再试一次就改完提示词（或调大
`max_turn_steps`）点恢复。两个入口看的是同一份历史，只是一个报、一个停。

## 页面上的自动暂停

调度器把任务按停之后（见上一节），列表里那一行必须一眼能看出「不是人按的」，并且给出一条
恢复的路。三处改动，都在 `web/src/pages/schedules/SchedulesPage.tsx`：

**1. 状态列是第三态，不复用「禁用」。** `禁用` 是灰的：人按的，没人管也行。被系统按停的行
写 `已自动暂停`，颜色走琥珀 `var(--warn, #d08a3a)`（`.schedules-chip.is-paused`），并且带
`data-schedule-state="paused"`，测试直接按这个属性选，不靠中文文案。判定只有一行：
`!!item.pausedReason?.trim()`——`undefined` 和空串都是「不是系统按的」，旧数据和手按的停用
天然落在这个分支里。

**2. 行下补一条原因块**（`div.schedules-paused[data-schedule-paused]`）：图标
（`CirclePause`）+ 原因全文，`-webkit-line-clamp: 2` 两行截断，`title` 始终是全文——和行内
红字、运行历史里的错误同一套口径。它跨满整行（`grid-column: 1 / -1`），读的顺序是
「状态 → 为什么」。**原因块与红字可以同时存在**：红字说「最近那次执行出错了」，原因块说
「连续几轮没产出，止损了」，两件事都得看得见。

**3. 操作列把「启用」换成「恢复运行」**（`button[data-schedule-resume]`）。系统按停的行
没有「启用/停用」这对按钮：它已经停了，「启用」这个动作在语义上是给手按的停用准备的。恢复
走 `api.resumeSchedule(id)` → `POST /api/session-schedules/{id}/resume`，一次调用把
`enabled: true` 与 `pausedReason: null` 一起写下（两个字段由同一个端点保证一致，前端不自己
拼 `PATCH`）。成功后 toast 是 `已恢复「<name>」：下一轮 tick 就会跑，先确认提示词已改`——
恢复只是把任务放回队列，提示词没改的话下一轮还是空产出，这句话必须由按钮说出来。失败时
**不动这一行**（原因块留着，人能再点一次），错误就地显示在行下（`[data-schedule-resume-error]`），
不靠会飘走的 toast。

**为什么恢复不改 `next_run_at`。** 与后端同一口径：自动暂停多发生在一串失败之后，那个时刻
通常已经过去，恢复后的下一轮 tick 就会领走它；还没到点则保持原节奏，点一下按钮不重置周期。

**窄屏（≤720px）。** 原因块靠 `min-width: 0` + `overflow-wrap: anywhere` 断行（一长句中文靠
flex 收缩是收不住的）；「恢复运行」给 `min-height: 44px; min-width: 44px`——行内按钮平时是
30px，那是鼠标尺寸，手指要 44。

**演示数据**（`?demo=1`，`web/src/lib/mock.ts` 的 `scheduleSeeds()`）：`sched_demo_interview`
就是被系统按停的那条——`enabled: false` + `pausedReason = "连续 5 轮没有产出（最近一次停在
撞到步数上限），已自动暂停；改好提示词或调高步数上限后在页面上点「恢复」"`，`nextRunAt`
保持原节奏（暂停不动排期，和后端一致），运行历史里唯一那轮 `8 步 · 撞到步数上限` 正是原因
括号里指的那次。另外两条
种子不动：`sched_demo_digest` 人开着，`sched_demo_weekly` 人按停（没有 `pausedReason`），
三条刚好覆盖三种形态。演示库的写路径都只在内存里——**刷新即回种子**，所以页面刷新后那一行
又变回「已自动暂停」，这不是 bug，是 `?demo=1` 的既定行为。

**e2e**（`--only schedules,schedules-narrow`）：`schedules` 组 +5——状态是「已自动暂停」且
原因块含「连续 5 轮」（`title` 等于全文）、有 `[data-schedule-resume]` 而没有「启用」按钮、
真鼠标点恢复后 chip 回「启用」且原因块消失、「停用」按钮回来且 toast 含「已恢复」、刷新回到
种子（`resume` 不跨刷新，断言的是「重新显示种子的已自动暂停」，不断言持久化）；
`schedules-narrow` 组 +2——390 宽下原因块在视口内且两行截断、整页无横向溢出；恢复按钮在
视口内、宽高 ≥ 44px，真鼠标点完变「启用」。`「一直在失败」` 的计数口径没动（`lastError`
非空 **且** `enabled`），所以自动暂停的行不计入失败档——它有自己的一行提示。

## 抢救建议（0.103.0）

自动暂停把任务按停，只回答了「它停了」。用户接下来要问三件事：**为什么、下一步改什么、
改成什么样**。第一件靠 `pausedReason`（一句话），第三件靠草稿提示词，中间那件——「到底改
哪一处」——谁都没答。`GET /api/session-schedules/{id}/rescue` 就是这三件事合起来的一个
只读视图。

### 为什么不叫 `resume`、也不是 `POST`

解决「任务不动了」的直觉动作是「恢复」，但自动暂停的语义恰恰是：**不改就不会好**。恢复
按钮、`POST …/resume`、页面上的「开始」都已经存在（见上一节），它们把任务放回队列；如果
提示词还是原样，下一轮 tick 又会空转一整轮、再攒到 5 轮又停一次。所以要补的不是第二个
恢复入口，而是「先看清楚再决定恢复」的那一步。

于是它只读：不改 `enabled`、不动 `nextRunAt`、不写库、不调模型。它也不对「没被暂停」的
任务回 409——409 会把「我想看看这任务该怎么改」变成一次失败的请求，而看一眼建议本来就是
允许的；那种情况回 200、`headline` 明说 `这个任务没有被自动暂停`、建议只留恒定那条。

### 诊断怎么拼出来

数据全部来自已有两张表，没有新字段、没有迁移：

- `SessionSchedule.paused_reason` → `pausedReason`，同时决定 `headline` 走哪一句；
- `list_schedule_runs(id, 5)` → `runs`，固定**最近 5 条**：5 是自动暂停的阈值
  （`AUTO_PAUSE_AFTER`），抢救视图看的就是「刚把这条任务按停的那 5 轮」，更多轮次会把
  用户的注意力引向已经无关的旧毛病；
- 那 5 条的 `outcome` + `stopReason` → `diagnosis.stopReasons` 的分组、`headline`、
  `suggestions`。

分组有两个容易写错的点，都钉在测试里：

1. **`outcome = failed` 优先归「出错」，不看 `stopReason`。** 失败轮的 `stop_reason`
   可能是 `null`（provider 直接挂了，根本没走到收尾），把它算成「没记录停因」会让用户去
   翻一条根本不存在的旧记录；失败就是失败，修报错优先级在改提示词之前。
2. **`null` 与空串同样归 `unknown`（`没记录停因`）。** 0.100.0 之前的旧行没有这一列。

排序是 `count` 降序、同 count 按中文 label 升序——`max_steps`（撞到步数上限）总排在
`tools`（只调了工具）前面，因为「步数不够」和「不知道什么时候该停」是两种病，前者一眼能
治。`headline` 只在**最近一次**上有话说（`最近 5 轮都没有产出，最近一次停在撞到步数上限`）；
只要这 5 条里有一条 `ok`，就不能说「连续」，改说 `最近 5 轮里有 2 轮正常`——把一条时好时坏
的任务描述成「一直不行」，用户会去改一个没坏的东西。

### 草稿：只追加，不覆盖

`draftPrompt` 是**原文 + 末尾一行**：

```
收敛条件：如果这次没有新内容可总结，只回复一句「这次没有新内容」，不要重复执行工具。
```

三条约束：

- **不覆盖原文**。用户的提示词是他写的，系统没有资格改写；能做的只是末尾补一句
  「没内容就收尾」。覆盖式「优化」会让用户没法判断自己原来那句还在不在；
- **只追加一次**。原文任一位置已含 `收敛条件` → `alreadyHasClause: true`，`draftPrompt`
  原样返回。判定用的是「包含」而不是「以什么结尾」：用户可能把这类句子写在中间，也可能
  自己写过别的措辞但用了同一个词；
- **写回是用户的动作**。草稿不是自动生效的，`PATCH prompt` 把草稿写回去之后再取，同一份
  草稿的 `alreadyHasClause` 变成 `true`、正文长度不再变长——冒烟里有一段专门验这个往返。

`max_steps` 那条建议里的数字来自 `settings.max_turn_steps`（`从 8 调到 12`，即 +4）。读
不到设置时退化成「把 `max_turn_steps` 调高」，整个端点仍 200：编一个数字比不给更糟，而建议
少一个数字不值得 500。

恒定最后一条永远是「把触发间隔调大（现在是 N 秒）」。它跟停因无关，因为连续跑空最常见的
系统性原因其实是**跑得太勤**：每个 tick 都去找新内容，而新内容一天才有一次；只改提示词不动
间隔，等于让人每十分钟确认一次「今天没有新东西」。

### 停因文案的两份表

「撞到步数上限」这类中文说法在 `lumen-agent/src/scheduler.rs` 的 `stop_reason_zh`（调度器
写 `paused_reason` 用），api 侧又写了一份同样 6 行的映射。为什么不抽公共 crate：调度器那侧
是常量函数、api 侧只用于展示，抽出去会让 agent 反过来依赖 api 的展示层；两份 `match` 的
共同点只有文案，把「文案」提升成依赖，代价比「改动时两处一起改」大。两处注释里都写明了
这一点。

### 测试

- 单测（`crates/lumen-api/src/routes/schedule_rescue.rs`）：分组排序、`failed` 归 error
  不管 `stopReason`、`headline` 带最近一条的停因、`max_steps` 用设置里的数；
- 接口测试（`crates/lumen-api/tests/schedule_rescue.rs`）六条：连续空产出的 headline +
  `runs` 恰好 5 条、分组排序、失败归出错、草稿只追加一次（写回后再取 `alreadyHasClause`
  为 true 且正文不变长）、没被暂停也 200、未知 id 404；
- 冒烟（`scripts/smoke.sh` 的 0.103.0 段）：直接往 `lumen.db` 种 5 条 `empty/max_steps`
  + `enabled=0` + 原因，验 headline 含「5 轮」、`runs` 长度 5、建议 ≥2 条；草稿末尾含
  「收敛条件」且 `alreadyHasClause=false`；`PATCH prompt` 写回后再取 `alreadyHasClause=true`
  且正文不再变长；另一条没被暂停的任务回 200 且 headline 是「这个任务没有被自动暂停」。

## 恢复后第一轮的对比（0.104.0）

「恢复」按钮在此之前只做两件事：把 `enabled` 打回 1、清掉 `paused_reason`。用户点了恢复、
改了提示词，然后呢？他能看到的只有「任务又跑起来了」，看不到**这次改动到底有没有用**——
而改提示词的唯一目的就是让它重新产出。0.104.0 把这件事交给调度器判一次，并且落库。

### 三个取值，规则写死在调度器里

恢复的那一刻记进 `session_schedules.recovered_at`（`resume_session_schedule` 写 `now`）。
之后的第一轮，`run_one` 在**写历史之前**读一遍该任务最近 20 条历史，只留 `ran_at` 早于
`recovered_at` 的、取最新 5 条当基线，然后：

| 这一轮 | 基线里有 `ok` | verdict |
| --- | --- | --- |
| `ok` | 无所谓 | `better` |
| `empty` / `failed` | 0 条 | `same` |
| `empty` / `failed` | ≥1 条 | `worse` |

**`ok` 一律算 `better`，不看基线。** 恢复一个任务是因为它停了；改完提示词之后终于有了产出，
这就是「变好」的全部含义。反过来，把一次成功判成 `same`（因为基线里也有 `ok`）会直接骗人：
用户会以为自己的修改白做了。`same` 与 `worse` 的分界才是基线真正要回答的问题——「之前就
产不出，现在还是产不出」说明改偏了；**「之前能产，改了之后不能了」才是最要紧的一条**，
它把矛头直接指向这次改动。

判定写成纯函数 `judge_verdict(outcome, baseline_ok)`：三条分支与真实回合无关，只与「这一轮
的结局」和「基线里几条 `ok`」有关，所以能用单测钉住，不必为三种基线各造几轮真实对话。

### 为什么必须在写历史之前算

这一轮自己的行一旦落库，就会被算进基线：「比恢复之前」变成「比自己」。所以顺序是

1. 跑完回合，得出 `outcome`；
2. `recovery_verdict` 读历史、算基线、出结论（**库里还没有这一轮**）；
3. 写历史行，带上 `verdict` / `baseline_runs` / `baseline_ok`；
4. 写任务行上的聚合（`last_*` / `runs` / `next_run_at`）。

第 3、4 步是两张表：`session_schedule_runs` 一行一轮，`session_schedules` 一行一任务。历史
的入口是 `record_session_schedule_run`（唯一带 `verdict` 的地方），聚合仍走
`record_session_schedule_result` / `mark_session_schedule_run`。结论只写历史，不在任务行上
再存一份——同一个判断有两个来源，早晚会不一致。

### 开关只用一次

store 侧在**同一个事务**里插历史行、并把 `recovered_at` 清回 `NULL`。所以：

- 「恢复后第一轮」只可能被标一次，第二轮起 `recovered_at` 已经是 `NULL`，三列都为 `NULL`；
- 「没比过」（`NULL`）与「比出来是 `same`」分得开。后者是结论，前者是没结论，把两者混成
  一个值，页面上就再也说不清「它到底比没比」。

**失败轮也照样标。** `worse` / `same` 对 `failed` 一样成立：恢复后第一轮就失败，正是用户
最需要立刻看见的情形。为此这一轮的历史走的是同一个 `record_session_schedule_run`（老的
`record_schedule_run` 没有 `verdict` 的位置），失败原因也一并带进 `error` 列。

### 读不到基线怎么办

`list_schedule_runs` 报错时 `verdict = NULL` 并 `warn!`，**整轮不失败**。对比是附加值，
不是这一轮的结论：读不到基线只能说「这次比不了」，不能让一轮已经跑完的回合跟着报错——那会
让用户在页面上看到「模型挂了」，而真相只是一次读库抖动。下一条恢复会重新打开这个开关。

### 测试

- 单测（`crates/lumen-agent/src/scheduler.rs` 的 `judge_verdict`）：`ok` → `better` 不看基线、
  `baseline_ok == 0` → `same`、`baseline_ok > 0` → `worse`；
- 行为测试（`crates/lumen-agent/tests/scheduler.rs`）四条：基线 5 条 `empty` + 恢复后真产出
  → `better`（并验 `recovered_at` 被清空）；假端点续空 + 基线全 `empty` → `same`；基线里 1 条
  `ok` + 恢复后 `failed` → `worse`；没有 `recovered_at` 的寻常一轮 → 三列全 `null`；
- 冒烟（`scripts/smoke.sh` 的 0.104.0 段）：`/runs` 读得到三列、`POST …/resume` 留下
  `recoveredAt`、恢复后第一轮 `verdict=better` 且 `baseline=1/0` 同一条行、再跑一轮三列全
  `null`。

## 恢复后的对比（0.104.0）

「改完提示词、点了恢复，到底有没有变好？」——这一版之前，这个问题答不出来。不是数据不
够：历史里有每轮的 `outcome` / `steps` / `stopReason`，任务行上有 `pausedReason`。缺的是
**分界点**：库里没有「恢复」这个时刻，所以分不清哪几轮是改动之前的、哪一轮是改动之后的，
一整条曲线混在一起，用户只能凭感觉。

迁移 v24 加四列（都可空、都不回填）：

```sql
ALTER TABLE session_schedules ADD COLUMN recovered_at TEXT;
ALTER TABLE session_schedule_runs ADD COLUMN verdict TEXT;
ALTER TABLE session_schedule_runs ADD COLUMN baseline_runs INTEGER;
ALTER TABLE session_schedule_runs ADD COLUMN baseline_ok INTEGER;
```

### 开关：`recoveredAt`

`POST …/resume` 把 `recoveredAt` 写成 now，恢复后的**第一轮运行被记下来时**清回 `null`。
所以它是开关，不是审计字段——`null` 或非 `null` 只回答一件事：「下一轮要不要对比」。

它和 `nextRunAt` 的分工必须分清，否则很容易做成「一恢复就重置节奏」：

| 字段 | 回答的问题 | 恢复时 |
| --- | --- | --- |
| `nextRunAt` | 下次什么时候跑 | **不动**（恢复不是重置周期） |
| `recoveredAt` | 改动发生在什么时候 | 写成 now |

清空和历史写入在**同一个 `Immediate` 事务**里。为什么要这么较真：拆成两次写，中间崩一次
就会让同一个恢复时刻标出两条「恢复后第一次」，第二次的基线里还含着第一次——对比错位比
没有对比更糟。失败路径（`mark_session_schedule_run`）同样清，因为它走的是「这一轮没产
出」的收尾；不清的话，一次失败之后的第一次成功会被误标成「恢复后第一轮」。

### 结论：`verdict` + 它的基线

对比只做一次，尺子是 **`ok` 占比**：基线是 `baselineOk / baselineRuns`，这一轮是 `1/1`
（`ok`）或 `0/1`（`empty` / `failed`），交叉相乘比较，不引入浮点：

```text
this_ok × baseline_runs  >  baseline_ok  →  better
this_ok × baseline_runs ==  baseline_ok  →  same
this_ok × baseline_runs  <  baseline_ok  →  worse
```

基线是**插入这一轮之前**数出来的（`COUNT(*)` 与 `COUNT(outcome = 'ok')`）。顺序不能反：
先插入再数，这一轮就成了自己基线的一部分，`same` 会永远成立。

`baseline_runs` 为 0（恢复前一轮都没跑过）按 1 算：`ok` → `better`（从无到有），否则
`same`。`empty` 与 `failed` 在这一把尺子上同权——「变好」问的是产不产出，不是报没报错，
这和「连续空产出」体检的口径一致。于是「改完之后不再报错但依然没产出」是 `same`。

为什么 `baselineRuns` / `baselineOk` 要跟着存下来而不是回算：`better` 单独出现没法复核。
三轮回两轮 `ok` 和三轮回零轮，同一个 `better` 的分量完全不同；用户看到「变好了」之后想
知道「凭的是什么」，答案必须就在同一行里。

### 两条边界

1. **`verdict` 只在「有 `recoveredAt` 的那一轮」写**，之后所有轮次都是 `null`——**不做
   长期对比**。长期对比得在某处记住基线，还会让「值不值得跑」随历史漂移；这里只回答一次
   「改动生效后的第一轮，比改动之前好还是差」。前端读法因此很简单：`GET …/runs` 里
   **最新一条带 `verdict` 的历史**就是那次对比，不用自己找分界点。
2. **恢复后第一轮就是 `failed`，`verdict` 照样写**（`worse` 或 `same`）。缺了它，用户会
   把「没有对比」读成「没改好也没改坏」——而那一刻恰好最需要一句结论。

`null` 与 `same` 是两件事，前端不能合并：`null` = 「不在对比范围内」（旧行、任务没恢复
过、或者对比已经用掉了），`same` = 「比过了，平手」。

### 写侧与读侧的形状

- 写侧只有一个映射：`RunVerdict::as_str()` → `better` / `same` / `worse`。库列**没有
  CHECK**，和 `stop_reason` 同一个理由：它是结论标签而不是状态机，将来多一个取值不该要
  一次迁移；
- 读侧 `SessionScheduleRun.verdict` 是 `Option<String>`，**不收成枚举**：历史是只读证据，
  遇到不认识的标签原样带出来，比让整次历史查询失败有用。

写入口有一个历史包袱：`record_schedule_run(NewScheduleRun)` 是 0.99.0 的形状，而
`crates/lumen-agent/src/scheduler.rs` 用**结构体字面量**构造它——给它加字段就得同时改
agent。所以这一版加的是**另一个方法** `record_session_schedule_run(…, verdict, baseline_runs,
baseline_ok)`；`record_schedule_run` 原地转调它（三列传 `None` / 0 / 0），签名不变、agent
不用动。调度器不传 `verdict` 也不影响语义：有 `recoveredAt` 的那一轮，store 自己按上面的
尺子算出来——手动触发、CLI、调度器走的都是同一条路。

### 测试与冒烟

- 存储层六条（`crates/lumen-store/tests/schedules_store.rs`）：
  `resume_stamps_recovered_at`（恢复写时刻、不动 `nextRunAt`）、
  `record_clears_recovered_at`（第一轮带 verdict，第二轮三列全 null）、
  `mark_run_also_clears_recovered_at`（失败路径也清，之后成功不再被标）、
  `verdict_round_trips`（三个字面量原样往返）、
  `old_runs_have_null_verdict`（旧行 / 无对比行三列 null，且序列化里是显式 null）、
  `verdict_persists_baseline`（基线 3/2 + 恢复后第一轮 failed → `worse`，基线一并落库）；
- 接口两条（`crates/lumen-api/tests/session_schedules.rs`）：
  `runs_expose_verdict_fields`（三列到得了客户端、基线轮的为 null）、
  `schedule_exposes_recovered_at`（详情与列表都带，恢复后是那个时刻）；
- 文档形状两条（`crates/lumen-api/tests/openapi.rs`，扩充原有断言）：
  `ScheduleRun` 三列「可空但键恒在」、`Schedule.recoveredAt` 同形状且 resume 的说明里提到它；
- 冒烟三条（`scripts/smoke.sh` 的 0.104.0 段）：写库种一条 `verdict=better` /
  `baseline_runs=5` / `baseline_ok=0` 的历史 → `GET …/runs` 三项都读得到；`POST …/resume`
  → `recoveredAt` 非空；拨 `next_run_at` 到过去让真 tick 跑一轮 → `recoveredAt` 回到
  `null` 且最新历史 `verdict=better`、`baselineRuns=1`、`baselineOk=0`（基线只算插入前的行）。

## 0.105.0 · 恢复过几次、每次结果如何

0.104.0 只回答了「恢复后第一轮怎么样」。一个任务被反复救回来、每救一次都更差，这个事实
散在运行历史里，得自己一行行读。这一版把它压成行内一条时间线，并在「在变差」时给出
一个动作：**回退上一版提示词**。

### 接口

- `GET /api/session-schedules/{id}/attempts?limit=10` →
  `{ items: [{ ranAt, verdict, baselineRuns, baselineOk, stopReason, steps, outcome }], trend }`。
  与 `…/runs` **分两个端点**：`runs` 回答「跑成什么样」（全量历史），`attempts` 只挑恢复后的
  那几轮、并且带服务端算好的基线。基线在前端算不出来——它要看恢复**之前**的几轮，界面手上
  没有那份数据。
- `trend = { attempts, improving, regressing, stuck, latest, advice }`：四个计数是**全量**，
  `limit` 只截 `items`。`advice` 是后端给的一句话结论，界面**原样显示**，前端不再拼一句
  （两处口径迟早会漂）。
- `GET /api/session-schedules/{id}/rescue` 多一个 `previousPrompts: [{ prompt, replacedAt }]`，
  最多 5 条、按换掉的时间倒序、**不含当前提示词**（回退到和现在一样的版本是空操作）。
  `PATCH /api/session-schedules/{id}` 改提示词时会把旧的那一版记进这份历史。

### 界面

- **只在 `trend.attempts >= 2` 时**行长出 `div[data-schedule-attempts]`：标题「恢复后的结果」
  + 由旧到新的一排圆点（`i[data-attempt-verdict]`，最多 8 个，更多在末尾压成一个 `…`），
  `title` 写「12-05 09:12 · 更好了 · 和恢复前 5 轮比（0 轮正常）」。一次恢复不画：一个点
  谈不上趋势，建议也只是复述那一次。
- `trend.regressing > 0` 或 `advice` 里出现「回退」时，时间线右侧给
  `button[data-schedule-rollback]`「回退上一版提示词」：点击取 `rescue.previousPrompts[0]`，
  没有就走 toast「没有更早的提示词可回退」并停下——不弹一个空浮层。确认浮层
  `div[role=dialog][data-schedule-rollback-dialog]` 用 `pre` 摆出旧提示词**全文**
  （最多 240px 高，超出滚动）。
- 确认后是**两次既有调用**：`PATCH { prompt: 旧 }` → `POST …/resume`。分开、失败就停：
  提示词没改成时说「这一行没有动」；改成了但恢复失败时说清
  「提示词已回退，但恢复失败：…。再点一次「恢复运行」即可」——不能让人以为白回退了一次。
  成功 toast：「已回退到上一版提示词并恢复「X」：下一轮会给出新的对比」。
- 窄屏（≤720px）：圆点一行不换行、不越过卡片右边界；回退按钮撑到 44px 并退到下一行。

### 演示数据与已知边界

- `sched_demo_interview` 有**两次** `worse`（`baselineRuns: 5`，`baselineOk` 分别 0 / 1）+
  两条 `previousPrompts`，所以时间线与回退按钮在演示里可见；`sched_demo_digest` 只有一次
  `better`，不够门槛，整块不出现。
- **演示模式刷新会回种子**（mock 全在页面内存里）：回退后的 `patch` / `resume` 只活到刷新，
  所以 e2e 只断言「浮层关闭 + toast 出现」，不断言刷新后的 `enabled` 持久态。真后端的
  `PATCH + resume` 是写库的，刷新后任务仍是启用状态。

## 提示词历史与尝试时间线（0.105.0）

0.104.0 能把「改完恢复之后有没有变好」算成一句结论。可用户在 `worse` 之后问的是另一句话：

> 那我改之前写的是什么呢？

`session_schedules.prompt` 只有一个格子：`PATCH` 一落地，上一版就永久消失。于是「先回退上一
版提示词再试」这条建议，在库里没有任何东西能支撑——建议本身成了空话。0.105.0 分两件事补齐：
**留下旧文案**（迁移 v25，新表）与**把尝试串成时间线**（读侧，不加列）。

### 旧文案：一张表，而不是几列

```sql
CREATE TABLE IF NOT EXISTS session_schedule_prompts (
  id TEXT PRIMARY KEY,
  schedule_id TEXT NOT NULL,
  prompt TEXT NOT NULL,
  replaced_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_session_schedule_prompts_by_schedule
  ON session_schedule_prompts (schedule_id, replaced_at DESC);
```

- 行里存的是**被替换掉的那一版**；当前文案永远在 `session_schedules.prompt` 上。所以
  「历史里不含当前提示词」是结构性的，`/rescue` 那次过滤只是给 `A → B → A` 兜底。
- `replaced_at` 是它**不再是当前提示词**的时刻，定长 UTC RFC3339（字典序即时间序）。
- 为什么不是 `prev_prompt` / `prev_prompt_2` 两列：回退要的是一**叠**版本，列数一旦写死，
  想多留一版就得再来一次迁移；表天然「有多少留多少」，上限交给写侧剪枝。
- 为什么没外键：和 `session_schedule_runs`（v21）同一个理由——`PRAGMA foreign_keys` 默认
  是关的，忘了打开就等于没有约束却让人以为有。清理放在 `delete_session_schedule` 的同一个
  事务里（先删任务行，再删 runs 与 prompts）。

写侧的两个细节：

1. **只在文案真的变了时写**。`patch.prompt` 若 `trim()` 后与当前文案相同，什么都不记；
   否则前端每点一次保存都塞进一条读起来一模一样的「历史」，「上一版」立刻失去意义。
2. **插入后立刻剪到 20 条**（`SCHEDULE_PROMPTS_PER_TASK`），同一条 SQL：

   ```sql
   DELETE FROM session_schedule_prompts WHERE schedule_id = ?1 AND id NOT IN
     (SELECT id FROM session_schedule_prompts WHERE schedule_id = ?1
      ORDER BY replaced_at DESC, id DESC LIMIT 20);
   ```

   剪枝在写事务里做，不在读时算：读接口要的是「最近 5 条」，让它去扫全表就白留了。

读接口只有一个 `list_schedule_prompts(id, limit)`（`limit` clamp 1–20，`replaced_at` 降序、
`id` 兜底）。对外只露一处：`GET …/rescue` 的 `previousPrompts`，最多 5 条，条目形状
`{prompt, replacedAt}`。**读 20 再截 5**，不是直接读 5：`A → B → A` 会让某条旧版本与当前
文案逐字相同，那些条目要被过滤掉——先按 5 条筛，过滤完可能只剩两条，反而丢掉更早的版本。

0.104.0 的 `advice`（「先回退上一版」）到这里才可执行：客户端拿 `previousPrompts[0].prompt`
回填 `PATCH prompt` 即可。**没有**自动回退端点：回退就是一次正常的 `PATCH`，多一条
`POST …/rollback` 只会让「谁在什么时候改了提示词」多一个写入口。

### 时间线：一条过滤，不是一张新表

`session_schedule_runs` 里 **`verdict IS NOT NULL`** 的行，正好就是「每一次恢复后的第一轮」
（0.104.0 只在这一轮写结论）。所以时间线不需要新表、新列：

```text
recovery_attempts(id, limit) -> Vec<RecoveryAttempt>
  { ran_at, verdict, baseline_runs, baseline_ok, stop_reason, steps, outcome }
  ORDER BY ran_at DESC, id DESC, limit = clamp(1, 50)，缺省 10
```

`baseline_runs` / `baseline_ok` 用 `COALESCE(…, 0)` 读：库里它们是 null 只可能来自「v24 之前
写的行」或「写入方传了 0」，两种情况按 0 解释都是安全的（没有基线）。`steps` 同理。

### 趋势：纯计算，只看最新两条

```text
recovery_trend(id) -> RecoveryTrend
  { attempts, improving, regressing, stuck, latest, advice }
```

它读 `recovery_attempts(id, 20)`（`RECOVERY_TREND_WINDOW`），**不落库、不缓存**：判读是当前
历史的一个纯函数，存下来就要处理「历史变了，判读过期」。

- `attempts` = 窗口内条数；`improving` / `regressing` / `stuck` = 窗口内 `better` / `worse` /
  其余结局的**累计数**（不是连续数）；`latest` = 最新那一条（0 条时 `null`）。
- `advice`：
  - 0 条、1 条 → `""`（一条只说明「改过一次」，谈不上趋势）；
  - 最新两条都 `worse` → `连续两次更差：改的方向可能错了，先回退上一版提示词再试`；
  - 最新一条 `better` → `""`；
  - 其余 → `改了两轮还是没变好：先看看最近那一轮停在哪个原因，别再改提示词了`。

**为什么连读判断只看最新两条，不用「连续几次」**：连续计数会把 `better → worse → better`
说成「中间断过，所以没问题」——可用户手里此刻是那条 `worse`；也会把 `same → same → same`
和 `worse → same` 压成同一个数字，前者是「改不动」，后者是「改坏了又拉平」。这个问题要回答的
不是历史统计，而是**「此刻该不该再改提示词」**：给回退、给「别再改」，或什么都不说。所以计数
照实累（`regressing` 数的是窗口内所有 `worse`），**决定只由最新两条做**。

### 接口

```text
GET /api/session-schedules/{id}/attempts?limit=10
  -> { items: RecoveryAttempt[], trend: RecoveryTrend }
```

- `items` 与 `trend` 同源；`trend.latest` 就是 `items[0]`，`limit` 只决定看得见几条。
- `limit` 缺省 10，显式值必须是 1–50 的整数：`0` / `51` / `-1` / `abc` / `1.5` / 空串 → 400
  `limit 必须是 1–50 的整数`，不静默 clamp；**400 排在 404 之前**（请求写错了先修请求）。
- 没有任何恢复尝试 → 200 + 空 `items`（`trend.latest = null`）；未知 id → 404。空数组说的是
  「这个任务没恢复过」，404 说的是「这个任务没了」。

### 测试与冒烟

- 存储层七条（`crates/lumen-store/tests/schedules_store.rs`）：
  `prompt_change_records_history`（改两次 → 两条、倒序、内容正确、不含当前版）、
  `prompt_same_is_not_recorded`（原样保存与前后带空白都不记）、
  `prompt_history_capped_at_20`（改 25 次只剩最新 20 版，首版被剪）、
  `delete_removes_prompts`（删任务连带删历史，直接数库里的行）、
  `attempts_only_verdict_rows`（三轮历史里只有带 `verdict` 的那轮进时间线，字段逐个对）、
  `trend_regressing_after_two_worse`（两条 `worse` → `advice` 是回退那句、`regressing=2`）、
  `trend_needs_two_attempts`（0 条 → `latest` 为 `None`、`advice` 空；1 条 → 计数照实、
  `advice` 仍空）。
- 接口三条（`crates/lumen-api/tests/session_schedules.rs`）：
  `attempts_exposes_trend`、`attempts_limit_validation_before_404`、
  `rescue_exposes_previous_prompts`。
- 文档形状一条（`crates/lumen-api/tests/openapi.rs`）：`openapi_documents_recovery_attempts`
  （`limit` 上限是 50 而不是 `/runs` 的 200、`previousPrompts` 必填且 `maxItems=5`、
  `RecoveryTrend` 六个字段、`SchedulePrompt` 已登记）。
- 冒烟五条（`scripts/smoke.sh` 的 0.105.0 段）：建任务 → `PATCH prompt` 两次 →
  `GET …/rescue` 的 `previousPrompts` 两条且不含当前版（最新在前、末条是首版原文）→ 写库种两条
  `verdict=worse` → `GET …/attempts` 的 `items` 只有这两条、`trend.advice` 是「先回退上一版」
  那句 → `?limit=0` → 400。

迁移 head 也跟着走到 **v25**：`crates/lumen-store/tests/presets_store.rs` 的断言从 24 改成 25
（并说明 v25 干了什么），是这次唯一的迁移断言改动。

## 提示词版本与「哪一版真的变好过」（0.106.0）

0.105.0 的时间线只说了「恢复过几次、每次结果如何」。它答不了下一步那个问题：
**这几次分别用的是哪一版提示词，其中哪一版真的赢过？** 没有这一层，「回退上一版」就只能
按时间倒着猜——改过四版以后，人已经记不住上一版是哪一版、值不值得回。

0.106.0 把版本摆到时间线里：一行一版，每行写清「第几版、内容是什么、拿它跑过几次、
其中几次变好」，并标出**最新一次恢复用的就是哪一版**。变好过的非当前版给一颗
「回到这一版」，回退不再只有「上一版」一条路。

### 接口

```text
GET /api/session-schedules/{id}/attempts?limit=10
  -> {
       items: RecoveryAttempt[],          // 每行多一个 promptIndex: number | null
       trend: RecoveryTrend,
       versions: PromptVersion[],
     }

PromptVersion = {
  index: number,              // 0 起、由旧到新；最后一版就是当前提示词
  preview: string,            // 一行预览（服务端截断，界面照抄）
  prompt: string,             // 全文：回退浮层直接用它
  since: string | null,       // 这一版从什么时候开始生效
  replacedAt: string | null,  // 被换掉的时间；当前版为 null
  attempts: number, better: number, same: number, worse: number,
}
```

- `versions` **一定覆盖全部版本，不受 `limit` 影响**：`limit` 管的是圆点（看得见几次恢复），
  版本是「这条任务改过几版提示词」，跟翻页无关。翻页翻到第 3 次恢复，版本表也还是那一张。
- `promptIndex` 为 `null` 表示服务端不知道那一轮用的是哪版（老记录、或写库时还没这一列）：
  界面不猜，圆点 title 就不补「第 N 版」。
- 只有一版（从没改过提示词）时 `versions` 长度为 1，界面**整块不渲染**——「第 1 版」没有信息量。

### 页面上的版本块

锚点与文案（`[data-schedule-versions]` 只在 `versions.length >= 2` 时出现）：

- 每版一行 `[data-schedule-version="<index>"]`：
  - 左 `v<index+1>`（界面从 1 数：`index` 是后端口径，用户不该看到 v0）；
  - 中 `preview`，一行截断，全文在 `title` 上；
  - 右战绩「N 次 · 1 好 1 差」；`attempts === 0` 的行灰掉并写「没用它跑过」；
  - `better > 0` 的行带 `data-schedule-version-good="1"`，整行用绿色——这块存在的意义就是让
    「哪一版真的变好过」一眼可见；
  - 最新一次恢复用的那版带 `data-schedule-version-current="1"`，左侧一条竖条 + 淡底。
- 变好过、且不是当前版的行尾给 `button[data-schedule-version-back]`「回到这一版」：
  点它复用**同一个回退浮层**，但旧提示词取这一版的 `prompt`（不是 `rescue().previousPrompts[0]`
  那一版——那永远是「上一版」，不是用户想回的那一版）。当前版不给按钮（回退到自己是空操作），
  没赢过的版也不给（回退到已知的坑里）。
- 圆点 `title` 末尾补一句版本号：`… · 第 3 版提示词`。

### 窄屏

≤720px 时一行放不下「v号 + 预览 + 战绩 + 按钮」，折成三排：预览单独一行（照旧省略号截断，
不横向溢出），战绩一行，按钮垫底并撑到 44px 高。断言两条硬线：每行
`scrollWidth <= clientWidth + 2`、按钮高 ≥44 且命中自己。

### 测试

- e2e `schedules` 组 +7：版本块 3 行且 v1 带 good / 当前版唯一且在 v3 / digest（只恢复过一次）
  没有版本块 / 圆点 title 依次含「第 1·2·3 版提示词」/ 只有 v1 有「回到这一版」/
  点它 → 浮层 `pre` 等于 **v1** 的全文（且不等于 v2 的）→ 取消关闭。
- e2e `schedules-narrow` 组 +2：版本行 `scrollWidth <= clientWidth + 2`、按钮高 ≥44。

### 后端：版本怎么算出来的（不加列、不迁移）

`session_schedules.prompt` 只有一个格子，`session_schedule_prompts` 里每行是**被替换掉的
那一版** + 替换时刻。两样东西合起来就是一条完整时间轴，所以这一版**不动 `schema.rs`**：

```text
(P0, T0) 表示 P0 在 T0 被换成了 P1；(P1, T1) 表示 P1 从 T0 起生效、到 T1 被换掉；
历史最后一版之后，就是任务当前的 prompt。
```

于是一次发生在 `R` 的恢复尝试，它用的版本是：

```text
第一个 replaced_at > R 的那一行的 prompt；没有这样的一行（R 晚于所有替换）→ 当前的 prompt
```

版本号从 0 起、由旧到新：`0` 是历史里最早那一版，最后一版（`index = 历史行数`）是当前
`prompt`。一条历史都没有时只有 `index = 0` 一版，所有尝试都落在它身上。实现是
`fn prompt_index_at(rows, at) -> i64`（`rows` 已按 `replaced_at` 升序，`position` 找第一行
严格大于的，都没有就返回 `rows.len()`）。

`since` / `replacedAt` 就是这条时间轴的两端：第 `i` 版的 `since` 是第 `i-1` 行的
`replaced_at`（**最早那一版是 `null`**——它之前是什么我们不知道），`replacedAt` 是第 `i` 行的
`replaced_at`（**当前那版是 `null`**——它还没被换掉）。`preview` 取 `prompt` 第一行、把空白
压平、按 **char**（不是 byte）截 60，多出的补 `…`；空提示词给 `（空）`。

### 后端：为什么每版的战绩不能用被 `limit` 截断的那一批算

`limit` 是翻页参数，说的是「这次想看几条」，不是「一共发生过几次」。若每个版本的
`attempts/better/same/worse` 只统计 `items` 里剩下那几条，同一条任务在 `limit=1`、
`limit=10`、`limit=50` 下会给出三套战绩——用户越翻页数字越变，等于把分页当成了事实。

所以 `recovery_report` 的读法是**读两次、口径分开**：

```text
rows     = list_schedule_prompts(id, 20) 的升序结果        // 全部版本
attempts = recovery_attempts(id, RECOVERY_ATTEMPTS_LIMIT_MAX)  // 50 条，战绩用它
items    = attempts 的前 limit 条                            // 只给眼睛看
trend    = attempts 的前 20 条（RECOVERY_TREND_WINDOW）       // 0.105.0 的老口径，不变
versions = build_prompt_versions(rows, 当前 prompt, attempts) // 全量版本 + 全量战绩
```

一句话：**明细可以截，战绩不能截**。`versions` 的长度 = 历史行数 + 1，不受 `limit` 影响；
没被任何尝试落到的版本照样出现，四个计数为 0（界面上灰掉写「没用它跑过」）。

### 后端：`advice` 的第四条分支（只改文案，不改计数）

0.105.0 的 `advice` 只看最新两条：都不存在/只有一条 → `""`；两条都 `worse` → 「先回退上一版」；
最新一条 `better` → `""`；其余 → 「别再改提示词了」。0.106.0 在**最后那条**里加一次回头看：

```text
当前那一版（versions.last()）attempts >= 2 && better == 0
  且历史上有某一版 better >= 1
  → 「这一版改了 2 轮都没变好，但第 N 版曾经变好过：先回到那一版，再换个角度重写」
     （N = index + 1，人读的序号；多版赢过时取最近的那个赢家）
  否则 → 原来那句「改了两轮还是没变好：先看看最近那一轮停在哪个原因，别再改提示词了」
```

`improving` / `regressing` / `stuck` 的计数口径**一个字都没动**：仍然数窗口内（20 条）
所有 `better` / `worse` / 其余的条数。这条新分支只改那一句话——它回答的是「回得去吗」，
不是「趋势如何」。

### 后端：存储层与接口

```text
recovery_report(id, limit) -> Option<RecoveryReport>
  limit 先 clamp(1, 50)；未知 id → None（路由层翻成 404）
  RecoveryReport { items: Vec<RecoveryAttempt>, trend: RecoveryTrend, versions: Vec<PromptVersion> }

RecoveryAttempt 多一个 prompt_index: Option<i64>   // 0 起；recovery_report 一定会填
RecoveryTrend 形状不变（recovery_trend 内部改成读 prompt_timeline，latest 也带版本号）
```

`GET /api/session-schedules/{id}/attempts` → `{items, trend, versions}`；`items` / `trend` 的
字段名与含义与 0.105.0 完全一致（`items[]` 只多一个 `promptIndex`），`limit` 校验的 400 仍排在
404 之前。openapi 里 `RecoveryAttempt` 的 `required` 加了 `promptIndex`，并新增
`PromptVersion` 组件（九个字段全 `required`，`since` / `replacedAt` 是 `["string","null"]`
——可空但键恒在），`/attempts` 的 200 增加 `versions`（`minItems: 1`、`maxItems: 21`）。
ops/paths 计数不变（252 / 204）：没有新端点，只有既有响应多了一个字段。

### 测试与冒烟（0.106.0）

- 存储层四条（`crates/lumen-store/tests/schedules_store.rs`）：
  `attempt_maps_to_prompt_version`（改两次 → 三次恢复分别落在 v0 / v1 / v2）、
  `versions_cover_all_versions_with_totals`（`limit=1` 时 `items` 只剩 1 条，`versions` 仍是
  3 版且战绩是**全量**）、`preview_is_first_line_and_truncated`（多行 + 连续空白 → 一行；
  70 个汉字 → 60 个 + `…`（按 char 截，按 byte 截会把汉字劈成半个）；空提示词 → `（空）`）、
  `advice_points_back_to_version_that_worked`（当前版两轮没变好 + 第 1 版 `better=1` →
  advice 指回第 1 版，且 `trend` 的四个计数仍是老口径）。
- 接口两条（`crates/lumen-api/tests/session_schedules.rs`）：
  `attempts_expose_prompt_versions`（`versions` 3 版、`items[0].promptIndex == 2`、
  `trend.latest.promptIndex` 也带出来）、`attempts_unknown_schedule_is_404`（未知 id 404，
  错误文案与 0.105.0 一致）。
- 文档形状一条（`crates/lumen-api/tests/openapi.rs`）：`openapi_documents_prompt_versions`
  （`versions` 在 200 的 `required` 里且 `items.$ref` 指向 `PromptVersion`；
  `PromptVersion` 九字段全必填、两个时间字段可为 `null`；`RecoveryAttempt.promptIndex` 必填）。
- 冒烟四条（`scripts/smoke.sh` 的 0.106.0 段）：真造「改一版 → 落一次恢复」的交错时间轴
  （第一版一次 `better` → 改 → 第二版一次 `worse` → 改 → 当前版两次 `same`）→
  `versions` 长度 3 且索引 `0/1/2`、`items` 4 条的 `promptIndex` 是 `2:2:1:0`、
  `versions[0]` 的九个键与「1 次 1 好」对它、当前版两轮没变好而第 1 版赢过 → `advice`
  指回第 1 版。

## 每版提示词改了哪几句（0.107.0）

0.106.0 的版本表回答了「第几版、赢没赢过」，但没回答**改了什么**。回退浮层里并排放着
两版全文，人得自己一行行扫；改过四版以后，扫一遍才知道哪一版值得回去。0.107.0 让每一版
自带一份「相对上一版」的行级差异，界面就能直接在版本行下面标红删掉的那句、标绿新加的那句。

### 接口

```text
PromptVersion = { …, diff: PromptDiffLine[], diffTruncated: boolean }
PromptDiffLine = { kind: "added" | "removed", text: string }
```

`/attempts` 的 200 形状没有新端点：`versions[]` 的每一项多两个**必填**字段
（`diff`、`diffTruncated`），openapi 组件新增 `PromptDiffLine`（`kind` / `text` 都必填，
`kind` 是 `["added","removed"]` 的枚举），`diff` 声明 `maxItems: 40` 且元素 `$ref` 到它。
ops/paths 计数不变（252 / 204）。

### 差异行的口径（行级 LCS、只给变化、先删后加、40 行截断）

实现是一个纯函数 `prompt_diff(previous, current) -> (Vec<PromptDiffLine>, bool)`，只吃两个
字符串、不碰库，所以能被单测直接钉住：

- **行级**：两版都按 `\n` 切行，**空行保留**（空行也是用户写的：删掉一个空行就是一次改动）。
  比较前每行 `trim_end()`——行尾多几个空格不算改稿，否则编辑器自动格式化一下，整版就全变红。
  但 `prompt` 本身**原样保留**：差异忽略尾随空格，回退不忽略。
- **只给变化**：经典 LCS（最长公共子序列）对齐两版，输出里**只有** `removed` / `added`，
  相同行一条都不出现。差异行回答的是「改了哪几句」，把没动的上下文也抄回来，用户还得自己
  在几十行里找带 `+` / `-` 的那几行。
- **先删后加**：顺序固定——同一段被重写时，`removed` 全部排在 `added` 前面。理由不是审美：
  差异是「这一版相对上一版」的动作记录，先拿走旧的、再放进新的；界面上红色行因此永远在
  绿色行上面，长段重写时读起来是「原来这段没了 → 换成了这段」，而不是两段颜色交错、
  要看 `kind` 才知道哪行是新的。LCS 回溯时也在同分处优先走「删」，保证这个顺序稳定。
- **40 行截断**：变化行超过 `PROMPT_DIFF_LINES_MAX = 40` 就只给前 40 条，并置
  `diffTruncated = true`。截掉的总是**尾部**——即靠后的 `added`（因为先删后加，40 条以内
  通常还停在 `removed` 段）。一整版被重写完是 60 删 + 60 加 = 120 条，全塞进响应既没人读，
  也把「这一版改了很多」这件事说糊了：`diffTruncated` 一个布尔就把剩下的信息交代完。
- **最早那一版恒为 `[]`**：它没有「上一版」。硬编一段「全是你新加的」等于凭空造出一整版
  历史，读的人会以为前面真的删除过一整版文案。所以空 previous 直接返回 `(vec![], false)`，
  与「逐行相同」的返回形状一致，但语义靠 `index == 0`（`since == null`）区分。
- 退化保护：行数乘积超过 `PROMPT_DIFF_CELLS_MAX`（4e6 格）时不建表，退化成「中间整段
  删 + 整段加」并置 `diffTruncated`——这一段代码路径要求两版都接近 8000 字上限才可能触发，
  是给「O(n·m) 别把进程吃掉」兜底的，不是正常路径。

### 后端：差异在哪儿算

`build_prompt_versions` 先照 0.106.0 的老样子把 `since` / `replacedAt` / `preview` 摆好，
再补一趟：`for position in 1..versions.len()` 取 `versions[position-1].prompt` 与
`versions[position].prompt` 算 `prompt_diff`，写进后一版的 `diff` / `diffTruncated`。
第 0 版留空。位置下标就是版本号，所以「上一版」不需要再查一次库——版本表本来就是全量、
连续的，中间不会缺版。

### 测试与冒烟（0.107.0）

- 存储层四条（`crates/lumen-store/tests/schedules_store.rs`）：`diff_reports_added_and_removed_lines`
  （改一句 + 加一行 + 删一行 → 序列化后正好 `[removed 第一行, removed 要删掉的一行,
  added 第一行改过, added 新加的一行]`，没动的「第二行」不出现）、`diff_is_empty_for_first_version`
  （只有一版时 `[]`；改一次后最早那版仍是 `[]`）、`diff_truncates_at_40_lines`（60 行全变 →
  120 条变化行截到 40、`diffTruncated = true`、前 40 条全是 `removed`）、
  `diff_ignores_trailing_spaces`（只有行尾空格不同 → `[]`，而 `prompt` 原样带空格）。
- 接口一条（`crates/lumen-api/tests/session_schedules.rs`）：`attempts_expose_version_diff`
  （改一次后 `versions[0].diff == []`、`versions[1].diff` 首条 `removed` 且等于上一版原文、
  末条 `added`、`diffTruncated` 是 `false`）。
- 文档形状：`openapi_documents_prompt_versions` 补 `diff` / `diffTruncated` 必填、
  `diff.items.$ref` 指向 `PromptDiffLine`、`maxItems: 40`、`kind` 枚举两值。
- 冒烟三条（`scripts/smoke.sh` 的 0.106.0 段尾部）：改一次提示词后 `versions[1].diff` 正好是
  「一条 `removed` + 一条 `added`」（先删后加）、`versions[0].diff` 是空数组且
  `diffTruncated = false`、`diffTruncated` 键在且是布尔。同段里 `len(versions[0])` 的断言从
  9 改成 11（多了这两个字段）。

### 前端：版本行上的「看改了什么」

前端**不自己算差异**：`diff` / `diffTruncated` 是 `/attempts` 给的（见上一节的 40 行截断与
「最早那版恒为 `[]`」），页面只负责画和滚。理由很实际——两边切行口径一旦不一致，用户在页面上
看到的「改了什么」就和接口、和回退浮层里的全文对不上；而且长提示词在浏览器里做 LCS 会把列表卡住。

锚点与文案（都在 `[data-schedule-versions]` 里、每版一行的尾部）：

- `diff.length > 0` 的行尾给 `button[data-version-diff-toggle]`「看改了什么」，`aria-expanded`
  跟着展开态走，`aria-controls` 指向它展开的那块。按钮文字**不切换**（收起也还叫「看改了什么」）：
  状态交给 `aria-expanded` 和按钮底色，文字一变，读屏和 e2e 都得重新认一遍这个按钮。
- `diff.length === 0` 时**不渲染按钮**（点开一片空白比不给按钮更糟），改成一个
  `.schedules-version-same` 小字。这里的「空」有两种，必须分开说：
  - `index === 0` ⇒ `data-version-diff-none="first"`，「没有上一版可对比」；
  - 其余（多半是回退到某一版、写回去和上一版逐字相同）⇒ `data-version-diff-none="same"`，
    「与上一版相同」。
  把前者说成后者是撒谎：最早那一版不是「没改」，是**没有可比的对象**。
- 展开后紧跟一行版本行下面挂 `div[data-version-diff="<index>"]`（整块 `grid-column: 1/-1`）：
  - 每条 `div[data-diff-line="added|removed"]`，左侧 `+` / `−`（`aria-hidden`，颜色区分方向），
    右侧原始行文本，等宽字体（`--mono`）、`line-height: 1.55`；
  - `overflow-wrap: anywhere`：提示词里常有长 URL，不断行就会把卡片顶出横向滚动条；
  - `max-height: 200px` + `overflow: auto`：一版改几十行也别把列表拉长；窄屏收到 160px。
- `diffTruncated` 为真时尾行给 `p[data-version-diff-truncated]`「只显示前 40 行变化」——
  「被截断了」这件事必须说出来，否则读者会以为这一版就改了这 40 行。

展开态按**版本号**记（`Set<number>`），并且钉住它属于哪条任务（`openDiffs.schedule`）：
`第 2 版`只是某一行的下标，换条任务后同号的第 2 版不是同一段文字，不钉主人，下一条任务就会
莫名其妙地展开着一段没点过的差异。另外按 `visible` 的 id 集合做了一把清空（`visibleKey`）：
换筛选、新建/删除任务之后这一批行换了，展开态一起清；只是运行时间变了导致换顺序则不清。

### 窄屏（0.107.0）

≤720px 时「看改了什么」和「回到这一版」一样垫底：`grid-column: 1/-1`、`width: 100%`、
`min-height: 44px`（这块屏上按钮是手指点的）。差异块自身的 `max-height` 收到 160px，
行照旧 `overflow-wrap: anywhere`——390 宽一行只放得下十几个字，靠断行而不是靠横向滚动。

### 测试（0.107.0 前端）

- e2e `schedules` 组 +7：v2/v3 有按钮、v1 没有且带 `data-version-diff-none="first"`（文案是
  「没有上一版可对比」）/ 点 v2 → `[data-version-diff="1"]` 出现、`added` ≥1、前缀 `+`、
  文本含演示里新加的「失败的用例单独列」/ 差异块等宽字体 + `anywhere` + `max-height: 200px` +
  `overflow-y: auto` / 再点一次 → 元素消失且 `aria-expanded=false` / v3 同时有 `added` 与
  `removed`（removed 是 v2 那行、added 是「…并给复现命令。」）/ **条件断言**：有
  `[data-version-diff-truncated]` 就断言文案是「只显示前 40 行变化」，没有也算过（演示三版都
  不到 40 行，硬造一版 40 行以上会把「版本块 3 行」那条顶掉）/ 切档换掉整批行再切回来 →
  展开态清空。
- e2e `schedules-narrow` 组 +2：展开后 diff 块与每一行 `scrollWidth <= clientWidth + 2`、
  页面不溢出 / 按钮高 ≥44 且命中自己。
- 演示数据（`web/src/lib/mock.ts`）：`promptVersionsOf` **现算**行级 diff（`diffLinesOf`，
  行级 LCS、比较前 `trim_end`、同分优先删、只留变化行、40 行截断），最早那版给 `[]`；
  `interviewRuns` 的三版提示词因此是「一句 → 补一行『失败的用例单独列。』→
  那行改成『失败的用例单独列，并给复现命令。』」，即 v2 一条 `added`、v3 一条 `added` +
  一条 `removed`。

## 跨任务透视（0.108.0）

前面每一节都在回答**一条任务**的问题：它跑过什么（`/runs`）、我改提示词到底有没有用
（`/attempts`）、它为什么被暂停（`/rescue`）。人会在这里卡住：手上三条任务都在失败，逐条
看下去，每条都像是「这条任务的提示词没写好」，于是三条各改一遍措辞，改完还是照样失败。

`GET /api/session-schedules/insights?days=30` 换一个问题：**「我另外几条任务是不是也在同一个
地方反复失败」**。它不按时间排，按**停因**归堆——同一个地方反复撞，要改的通常是环境或容量
（步数上限、provider 鉴权、缺收敛条件），不是某一条任务的措辞。

### 它回答什么

```json
{ "days": 30, "since": "2026-11-06T00:00:00Z", "runs": 42, "tasks": 5,
  "byStopReason": [
    { "reason": "max_steps", "label": "撞到步数上限", "runs": 12, "ok": 0, "empty": 0,
      "failed": 12, "better": 1, "same": 3, "worse": 6,
      "advice": "这类停因多半是结构问题：先把 max_turn_steps 调高，再谈提示词" }
  ],
  "targets": [
    { "scheduleId": "ss_7f3a", "name": "每日构建摘要", "runs": 8, "failed": 5, "empty": 3,
      "lastLabel": "撞到步数上限", "enabled": true }
  ],
  "advice": ["近一半的轮次撞在步数上限：这是容量问题，不是措辞问题"] }
```

一句话：**12 轮里 6 轮恢复后更差、1 轮更好**——这时候继续在提示词上改字，是在给一个容量
问题加注释。顶层 `advice` 就是把这个判断直接说出来（0–3 条）。

### 为什么要按停因聚合，而不是按任务

「换个角度重写提示词」这条建议只对**措辞类**的失败成立。停因是这条分界线：

- `max_steps`：这一轮不是被措辞拦住的，是被步数上限拦住的。三条任务都撞在这，说明这个
  会话里的任务普遍比默认步数大——该动的是 `max_turn_steps`；
- `error`：多半是 provider 鉴权、超时、5xx。改提示词改不动 401；
- `empty`：模型活着、也调了工具，但最后没吐出内容——缺的是「没有新内容就只回一句」这种
  **收敛条件**，一句话就能补上；
- `text` / `tools`：这才是措辞问题该出现的地方（`text` 是正常收尾，`tools` 是工具用完了
  却没总结）。

所以桶级 `advice` 按这个顺序给：`max_steps` → NULL 桶 → `worse > better` → `failed ≥ 40%`
→ `empty ≥ 40%` → 空串。**没有就空串**：一条从不停在 `text` 的任务不需要被劝「补收敛条件」，
硬凑一句话会让真正需要看的那几桶失去重量。

### 为什么只反查 `max_steps`（0.109.0）

0.108.0 的桶只说「撞到步数上限占 41%」，读的人下一步还是不知道点哪条任务。0.109.0 加了
`targets`——把百分比落回到具体任务上。但它**只反查 `max_steps` 这一种停因**，理由是：

1. **只有它「改容量就能解决、与措辞无关」**。`max_turn_steps` 是一个配置项，调高就完事；
   名单指过去，用户点开任务、改一个数字，问题就没了。
2. **其它停因指向提示词或环境，列名单会诱导用户改错东西**。`empty` 缺的是收敛条件，
   `error` 多半是 provider 鉴权或 5xx，NULL 是 0.100.0 之前没记停因的历史——这三类都不是
   「这条任务该被点名」，把任务名摆出来只会让人逐条去改措辞。
3. **名单的门槛与桶的建议不同**。同样的 2 次才进名单（一次是偶发），但桶级建议要 3 轮
   才开口：前者是「这条任务值得动手」，后者是「这个停因值得注意」，后者的结论更重。

选择规则写死在 `aggregate_insight_targets` 里：窗口内 `max_steps` 轮数 ≥ 2、只看
`enabled` 的任务、轮数降序 + 名字升序、最多 5 条。`targets: []` 是正常结果——没有集中的
容量问题，不是错误。

### NULL 桶为什么必须出现

`stop_reason IS NULL` 是 0.100.0 之前的行——那时候这张表还没有这一列。它和「未知标签」
（脏数据）不是一回事：它是**数据比行为少**。

丢掉它有两个后果。第一，`runs` 会和各桶之和对不上，读的人会先怀疑统计坏了，而不是怀疑
历史不完整。第二，也是更要紧的：**那批历史会从视野里消失**——而它们恰恰是最需要被看见的
一段，因为「看不到」比「看到不好」更容易被误读成「那段时间什么都没跑」。所以
`reason: null` 的桶固定存在、标签固定「没记录（0.100.0 之前）」，排序垫在所有具体停因
之后（同轮数时 `Some` 排在 `None` 前）。桶级建议是「先升级到 0.100.0 之后再按成因看」——
和别的桶一样要 ≥3 轮才给（2 轮连「这一类很常见」都谈不上），不是随便给一句。

### 数字的口径（三个坑）

1. **`better/same/worse` 只算 `verdict` 非空的行**。绝大多数轮次 `verdict` 是 `NULL`（只在
   「恢复后第一轮」写，见 0.104.0 那节）。把它们当 `same`，「没比过」就被算成「比过而且
   一样」，`worse > better` 这类结论整个偏掉；不认识的 `verdict` 标签同样不计数——读侧不
   认识它，就不能替它宣称任何一种结局（`runs` 照算，总数不能因为读侧不认识就少算）。
2. **`runs` 与 `tasks` 不同口径**：`runs` 是窗口内轮数之和，`tasks` 是
   `COUNT(DISTINCT schedule_id)`。三条任务各跑 14 轮与一条任务跑 42 轮，给的建议不一样
   （前者是「到处都是」，后者是「这一条特别费」，得回去看单条的时间线）。
3. **占比用整数比较**（`part * 100 >= total * 40`），不引入浮点。结论要能被复述成「近一半」，
   小数点在两次复述之间会漂；`part * 100` 的量级（最多几万）也不会溢出。

### 窗口与边界

- `days` 缺省 30，显式值必须是 1–365 的整数，否则 400 `days 必须是 1–365 的整数`，
  **不 clamp**——窗口会改变结论（30 天和 365 天看到的「主要停因」可以完全不同），悄悄改成
  30 天等于替调用方回答了一个他没问的问题；
- 时间窗是 `ran_at >= since`，`since` = 今天往前 `days - 1` 天那天的 `00:00:00Z`，与
  `/api/skills/usage` 同口径；SQL 里比的是 `YYYY-MM-DD` 这个日期**前缀**，理由写在
  `session_schedules.rs` 的注释里（带毫秒的边界串在字典序上比同一刻的另一写法小，会把正好
  落在 `00:00:00.000` 的那一轮漏掉）；
- **没有 404**：这条路径没有 `id`。空窗口（没有任务、或一轮没跑）是 200 + `runs: 0` +
  兜底建议——「这段时间真的没跑」必须和「接口坏了」分得开；
- 路由必须注册在 `/session-schedules/{id}` **之前**：matchit 会先匹配静态段，反过来写也会
  命中静态段，但顺序写对是这条路径能被读懂的默认契约（`insights` 是一个词，不是某个 id）。

### 实现

- 常数条 SQL（0.109.0 起两条，同一窗口）：第一条 `GROUP BY stop_reason, outcome, verdict`
  （外加子查询数 `DISTINCT schedule_id`）给桶；第二条 `JOIN session_schedules` 后
  `GROUP BY schedule_id, stop_reason, outcome` 给 `targets`，SQL 里已筛掉非 `max_steps`
  与 `enabled = 0`。**不是**「先列任务再逐任务查历史」的 N+1；
- 聚合与判断全在纯函数 `aggregate_insights(days, since, tasks, &rows)` 与
  `aggregate_insight_targets(&rows)` 里，存储层测试直接喂行数据，不用起库；
- 停因中文只有一张表：`lumen_store::stop_reason_label`。0.108.0 把它从
  `routes/schedule_rescue.rs` 挪进 store，API 侧的 `stop_reason_zh` 变成一行转发——本版同时
  在 store 与 api 两侧要标签，复制第三份的那天就是两张表开始漂的那天。

### 测试

- store：聚合纯函数 5 例（排序与 NULL 桶垫底、NULL 桶标签与计入总数、verdict 只算非空、
  四条 advice 规则各命中一次、都不命中给兜底句）；0.109.0 再加 `targets` 4 例（只收
  `max_steps`、<2 轮不进、禁用被排除、排序与 5 条截断）；
- api：`days` 非法（`0/366/-1/abc/1.5/空串`）→ 400 且文案固定；正常窗口的形状与计数
  （两条任务、5 轮、三个桶、NULL 桶在、`worse` 只数带 verdict 的两条）；
- openapi：ops/paths 从 252/204 → **253/205**；
- smoke +4（0.109.0 再 +3）：造三条历史（`max_steps` ×2 带 `verdict=worse`、`empty` ×1）→
  `byStopReason[0]` 是 `max_steps:2`、`3:1:30:2`（轮数/任务/天/桶数）、`advice` 非空且含
  「步数上限」、`days=0` → 400；0.109.0 改成两条任务各 2 轮 `max_steps` + 一条任务 3 轮
  `empty`，再断言 `targets` 长度为 2、顺序按轮数降序（同轮数按名字升序）、`empty` 那条不在
  名单里。**时间用「此刻往前几分钟」**：`insights` 按最近 30 天聚合，写死的老日期会被窗口挡在
  外面，测出来只说明「什么都没统计到」。

## 前端：跨任务透视卡（0.108.0）

### 位置

卡片是 `/schedules` 页面里的第一块内容，排在三样东西中间：**页头下面、新建表单上面**（表单不是
筛选，所以「页头与筛选之间」= 页头 → 卡片 → 新建 → 筛选 → 任务列表）。`section.schedules-insights[data-schedules-insights]`
在页内的位置是唯一的，行号不必记，认锚点就行。

### 时间窗：三档，不落任何地方

右上角 `[data-insights-days="7|30|90"]` 三个按钮，默认 30 天。切档就是**重新请求一次**
`api.scheduleInsights(days)`，**不写 URL、不写 localStorage**：窗口是「这一次我想看多长」的临时视角，
不是任务属性；一旦写进地址栏，别人发来的链接就会带着别人的时间窗，读到的东西和截图对不上。
后端会把 `days` 夹在 1–90，前端只管把用户点的那个数递过去，响应里的 `days/since` 才是准的
（所以标题写的是响应窗口，不是按钮上的理想值）。

### 卡片长什么样

- 头行：`近 30 天 · 跨任务透视` + 三档时间窗；
- 数字行：总轮次（`[data-insights-runs]`）、涉及任务数（`[data-insights-tasks]`）、窗口起点；
- 桶行：每个停因一行 `div[data-insights-bucket="<reason|none>"]`，一行里四样东西——label、
  轮次、三段比例条（ok/empty/failed 的 `flexGrow`，纯 CSS，不用 canvas）、结果小字
  「正常 N · 没产出 N · 失败 N · 恢复后 更好 N / 一样 N / 更差 N」；
- 桶自己的建议（`.schedules-insights-advice`）与全局建议列表（`ul[data-insights-advice]`），空则不渲染；
- `runs === 0` 时整卡换成空态「这段时间没有定时任务跑过」，不留一张空表。

结果小字里**前两项常驻、后两项按 0 省略**：`正常 0 · 没产出 0` 也有信息量（「这一类全失败了」），
而 `失败 0` 只是一句废话；「恢复后」那组只有在真的发生过恢复时才出现，否则每行都拖一条尾巴。

### 颜色只给一个信号

桶行不按停因上色——`max_steps` 和 `error` 谁更糟是用户自己的判断。唯一的颜色是**回归**：
`worse > better` 的桶加 `data-insights-regressing="1"` 与左侧 3px 琥珀竖条。理由是这卡要回答
「哪些失败改提示词治不好」，而「恢复后更差的比变好的多」正是这句话唯一的硬证据：
提示词改过了、也恢复了、还是更差。其余一律中性。

### NULL 桶

`reason: null` 是 0.100.0 之前的历史（那时没有停因记录），API 把它放进同一个数组，label 说清
「没记录停因（0.100.0 之前的历史）」。前端不做特殊待遇：一样一行、一样进总数，`data-insights-bucket="none"`。
**不能悄悄丢掉**：丢掉会让「总轮次」和下面各行加起来对不上，用户以为是数据坏了。

### 只读

这卡里除了三档时间窗没有任何按钮。结论归用户，动作在下面每个任务行里（抢救、回退版本、重新跑
都在那边）。卡片上再放一遍按钮，就会出现「同一个动作两个入口、两边状态各自刷新」的老问题。

### 窄屏（≤720px）

桶行折成两排：label + 轮次一行，结果小字一行；三段比例条 `display: none`——5px 的条在这个宽度上
读不出比例，留着只会把小字挤走。卡片整张不出视口，页面不横向溢出。

### mock 是真算的

`mock.scheduleInsightsMock(days)` 在浏览器里遍历 `sessionSchedules` 的两条种子任务、逐条读它们的
历史（`digestRuns()` / `interviewRuns()`），按 `ranAt` 落进窗口、按 `outcome` 与 `verdict` 归堆，
排序、建议都在跑的时候算出来——**不是**手写一份假统计。演示数据因此自带两个必须成立的场面：
`max_steps` 桶 `worse 1 / better 0`（回归 ✓）、`digest` 最老一轮 `stopReason: null`（NULL 桶 ✓）。

### e2e（`schedules` +8、`schedules-narrow` +2）

桌面组认：卡片在页头下、标题含「近 30 天」、轮次 > 0、桶轮次之和等于总数、每个桶一行且小字按 0
省略、有一个 `[data-insights-regressing="1"]`、全局建议非空、`reason: null` 的桶 label 含「没记录」、
卡片里除时间窗外没有按钮。

**空态断言故意不做**：要把 `runs` 变成 0 得临时改 mock 的演示库，而那批运行记录同时是后面
「6 条历史 / 恢复时间线 / 版本块」的前提，改零会连带把那些断言一起弄假——守它的收益小于它破坏的东西。

**切档那条断言有两路**：`performance.getEntriesByType('resource')` 里出现 `insights?days=7`（真接口），
或者 mock 侧留痕 `window.__lumenInsightsDays` 里出现 7。原因是 e2e 走 `/schedules?demo=1`，
`demo=1` 全程走 mock、**一个网络请求都不发**——只认 resource timing 的话这条永远红。两路都算过，
但「到底走了哪一路」会打进断言详情里，不藏着。

窄屏组认：卡片在视口内、桶行两排（结果小字在 label 行下面）、三个比例条 `display: none`、
页面 `scrollWidth <= innerWidth + 2`。

## 命令行：跨任务透视（0.108.0）

页面顶部的透视卡与这条命令是同一份数据，`lumen schedule insights` 把它搬到了终端：

```
近 30 天（2026-11-06T00:00:00Z 起）：41 轮 · 5 条任务
撞到步数上限           12 轮  失败 12  恢复后 更好 1 / 更差 2
    ⇒ 这类停因多半是结构问题：先把 max_turn_steps 调高，再谈提示词
没记录（0.100.0 之前）   3 轮  没产出 2 · 失败 1
    ⇒ 这些轮次没记停因：先升级到 0.100.0 之后再按成因看，否则只能看个大概

结论：
· 近一半的轮次撞在步数上限：这是容量问题，不是措辞问题
```

三个口径与页面完全一致（同一份 `schedule_insights`）：

- **`null` 桶一定存在**。`stop_reason IS NULL` 是 0.100.0 之前的历史行，不是脏数据；丢掉它会让 `runs` 与各桶之和对不上，也会让「看不到」被读成「那段时间什么都没跑」。
- **`--days` 缺省 30、范围 1–365**，越界退 2，文案与 HTTP 的 400 同一句——两个入口说不一样的话，用户会以为规则不同。
- **别把 `insights` 当单条任务的历史**：它按停因聚合，回答「好几条任务都坏在同一个地方」，结论指向环境与容量（步数上限、鉴权、收敛条件），不指向某一条的措辞。单条任务的变化仍看 `lumen schedule runs <id>` 与页面上的版本时间线。

## 该动手的是容量：透视卡上的任务名单与「提高一档」（0.109.0）

0.108.0 的透视卡只回答「好几条任务都坏在同一个地方」，但停在 `max_steps` 的那些轮次，人还得自己
去列表里翻是哪一条。0.109.0 在**桶列表与全局建议之间**加了一块名单（`div[data-insights-targets]`），
把百分比落回到具体任务上，并且只在这一块里给一个写操作。

### 名单按什么口径来（`ScheduleInsights.targets`）

```
InsightTarget { scheduleId, name, runs, failed, empty, lastLabel, enabled }
```

- **只看 `max_steps`**：其他停因不进来——名单是「去调容量」的清单，不是第二个桶列表。
- **窗口内 ≥2 轮**：只撞过一次的任务更像偶发，进名单只会把真正反复撞的那条挤掉。
- **只看启用中的任务**（`enabled`）：停用的任务用户已经关了它，列在这儿等于催人改一条他不想跑的任务。
- **按轮数降序，最多 5 条**：再多就不是清单而是报告了；`ScheduleInsights` 里 `runs` 与桶轮次之和
  仍能对上——名单只是那堆 `max_steps` 轮次的另一种切法，不新增口径。
- **空数组是正常结果**：没有集中的容量问题，就不渲染这块（不是坏了）。

每行写「N 轮 · 失败 X · 没产出 Y」，**为 0 的段不写**：名单上多半是「2 轮 · 没产出 2」这种形状，
跟着一句「失败 0」只会把要看的数字埋掉。`N 轮` 永远写——它既是排序依据，也是这条凭什么进名单。

点整行会滚到下面同一条任务并高亮 1.5 秒（`data-row-flash="1"` + `.schedules-row-flash`，同一个 id
记在 React 状态里，列表重拉也不会丢亮色）。

### 提高一档：一次只动一个数

按钮写的是目标值——「把上限提到 12」（当前 8 + 4，封顶 32），旁边先把「当前上限 8 步」写出来，
人得知道自己站在哪一档。点开浮层只有一句话和两条边界：

```
现在 8 步 → 12 步
所有会话的下一轮都生效；已经在跑的那一轮不变。
```

确认后走 `api.updateSettings({ maxTurnSteps })`，成功 toast「步数上限已改为 12」，并**重新拉 insights
与任务列表**——上限是执行侧参数，改完之后撞上限还剩几轮、每条任务的时间线都可能变，留着旧数字比
空窗更糟。失败**不关浮层**：错误留在原地，人还能重试或取消；静默关掉是最坏的一种「成功错觉」。

两条不变量：

- **读不到 settings 就不画按钮**（`steps === null`）。拿 0 兜底会把人引到「提到 4 步」——一个假现状
  比没有按钮更糟；这时只显示任务名单。
- **`maxTurnSteps >= 32` 时按钮 disabled、文案「上限已是 32」**：封顶值只写在 `STEP_LIMIT_MAX` 一处。

### 演示数据

`?demo=1` 的 settings 被钉在 `maxTurnSteps: 8`（`mock.ts` 的 `DEMO_MAX_TURN_STEPS`；`mock-data.ts` 的
`initialSettings` 是 12，但那个文件不归这一刀改，所以在 mock 模块初始化时覆盖一次）。演示里只有
晨间摘要撞过上限，为了满足「≥2 轮」往前补了两轮 `max_steps` 空产出（`run_demo_digest_cap2` 8 步 /
`run_demo_digest_cap1` 6 步），**都补在同一条任务上**——所以运行历史从 6 条变成 **8 条**
（4 成功 / 3 空产出 / 1 失败），本文上一节里「6 条历史」的说法以此为准。访谈摘要也撞过两次，但它
是系统按停（`enabled: false`），正好用来验「停用的不进名单」。

### e2e

`schedules` 组多认 8 条：名单存在且标题是「该动手的是容量，不是措辞」+ 小字含「反复撞到步数上限」、
夹在桶与建议之间、按规则只列启用中且 ≥2 轮（晨间摘要 2 轮、访谈不在名单里）、每行是可点的整行、
点行后 1.5 秒内目标行 `data-row-flash="1"`、按钮文案「把上限提到 12」、点开浮层含「现在 8 步 → 12 步」
与影响说明、确认后 toast 含「步数上限已改为 12」且按钮变成「把上限提到 16」、重拉后名单还在且上限 12。

**`maxTurnSteps = 32` 那一档不造态**：mock 的 settings 只能靠这颗按钮往上加，为造 32 得连点三次，
中间态会把「提到 12」的断言踩掉；分支由渲染层 `steps >= STEP_LIMIT_MAX` 一个三元统一保证。

`schedules-narrow` 组多认 2 条：名单每行折两行（名字在上、数字在下）、都在视口内且页面不横向溢出；
「把上限提到 12」按钮高 ≥44px、在视口内、撑满整块宽度。

## 命令行：名单与「提高一档」（0.109.0）

`lumen schedule insights` 现在会在桶列表之后打一份**该动手的名单**（只在有 `max_steps` 集中时出现）：

```
该动手的是容量，不是措辞——这几条反复撞到步数上限：
· 每日构建摘要  2 轮 · 失败 2（启用中）
· 依赖升级巡检  2 轮 · 失败 2（启用中）
  提高 max_turn_steps（页面透视卡上可直接提到下一档）

结论：
· 近一半的轮次撞在步数上限：这是容量问题，不是措辞问题
```

两处克制：**名单门槛 ≥2 轮、桶级建议门槛 ≥3 轮**——前者是「这条任务值得动手」，后者是「这个停因值得注意」，两个判断本来就不是一件事；CLI **只报告事实**，不在只读查询里替用户改设置——提高上限是全局设置，动作留给 `lumen settings set` 或页面那颗按钮。

## 改容量之后有没有用（0.110.0）

0.109.0 把「该动手」落到了具体任务上，还给了个「提高一档」的按钮。按钮点完就没有下文了：
上限从 12 调到 20，第二天没人知道这步是不是白做的。0.110.0 补上这句追问，答案在
`ScheduleInsights.capacity`（`CapacityFollowup`）。

### 先得把「改过」这件事记下来

新增一张表（v26）：

```sql
CREATE TABLE IF NOT EXISTS capacity_changes (
  id TEXT PRIMARY KEY,
  field TEXT NOT NULL,            -- 目前只有 'maxTurnSteps'
  from_value INTEGER,
  to_value INTEGER NOT NULL,
  at TEXT NOT NULL                -- RFC3339 UTC（定长毫秒）
);
```

`PATCH /api/settings` 里 `maxTurnSteps` 的**值真的变了**才写一行；值没变（界面每次保存都会
带着它一起提交）不写。写失败只 `tracing::warn!`，**设置照常保存成功**——记录是旁路，
让它把设置拖失败，用户看到的是「改不了上限」这种假故障。写发生在存盘**之后**：先记后存的
话，存盘失败会留下一条「从 12 改到 20」而库里还是 12 的记录，之后所有判定都错。

**为什么不塞进 settings**：`settings` 存的是「现在是什么」，一次覆盖就把「原来是 12」抹掉了；
而被问的是「什么时候、从几改成几」。历史不能被下一次修改覆盖——否则第二次调高会盖掉第一次
的证据，用户永远只能看到最近一次，看不到「上一次调高白调了」。宽表（`settings_history`）也
不行：每条设置改动都落一行，噪声大到没人看，而真正被当成「改动」来追问的只有容量这一个。

### 只看「变更前撞过线」的那批任务

```
条 1：hit_before = 变更前（ran_at < changedAt）出现过 max_steps 的那些 schedule_id
条 2：runs = 这批任务在变更之后（ran_at > changedAt）的轮次总数
      stillMaxSteps = 其中 stop_reason = 'max_steps' 的条数
```

**为什么不是全部任务**：改的是全局上限，但只有原本撞在 `max_steps` 上的任务能验证这个假设。
把从没撞过线的任务算进来，`worked` 会被稀释成必然——它们本来就不会撞，几轮 `ok` 是白送的，
于是任何一次修改都会「有效」。这也是为什么「只看变更前撞过线的任务」不是优化，而是判定能否
成立的前提。

**为什么不受 `days` 限制**：透视的窗口回答「最近这段时间卡在哪」，而这里的主语是**一次具体
的改动**。夹进 30 天窗口，一次 40 天前的改动会突然变成 `pending`（窗口里正好没有那批任务的
轮次），读的人会以为记录丢了。

### 三态：pending / worked / no-effect

| `verdict` | 条件 | 读法 |
| --- | --- | --- |
| `pending` | `runs == 0` | 变更之后这批任务还没跑过。**是「不知道」，不是「没用」**——刚改完就来看，本来就不该有数据 |
| `worked` | `runs > 0` 且 `stillMaxSteps == 0` | 原本撞线的那批任务一轮都没再撞线 |
| `no-effect` | `runs > 0` 且 `stillMaxSteps > 0` | 仍然撞线。至少一轮 `max_steps` 就足以说明上限还不是瓶颈；有一轮成功不能洗白 |

没有变更记录时 `capacity` 是**显式的 `null`**（键在、值为 null）：那是「还没动手」，与
「动了没管用」是两件事，页面上的下一步完全不同。字段、判定与「为什么这么算」在同目录的
`API.md` 里各有一份表格——这份文档只讲口径，接口形状看那边。

实现与测试：表在 `crates/lumen-store/src/migrate_v26.rs`，读写在
`record_capacity_change` / `last_capacity_change`，判定在 store 内部的 `capacity_followup`
（**唯一一份**，页面不重算）。0.110.0 时 store 侧 5 条单测覆盖「记录与读取 / pending /
worked / no-effect / 忽略从没撞过线的任务」，api 侧 2 条覆盖「没有记录时是 null」与
「PATCH 之后跟着出现并给出 no-effect」，`scripts/smoke.sh` 用真进程把这四种情形各跑一遍。
0.111.0 又给连续计数加了 6 条 store 单测、2 条 api 用例、3 项冒烟（见后面那两节）。

## 页面上的回访（0.110.0）

名单说的是「**该动手**」，但人真正想知道的是「上次动手**到底有没有用**」。0.109.0 之后，透视卡在
名单与全局建议之间多了一块 `div[data-insights-capacity]`，读 `ScheduleInsights.capacity`
（`CapacityFollowup`）：

```
changedAt: string; field: string; fromValue: number | null; toValue: number;
runs: number; stillMaxSteps: number; verdict: 'pending' | 'worked' | 'no-effect'
```

**判定口径只有一份，在后端**：只看「变更前撞过步数上限」的那批任务在变更之后的轮次——
`runs === 0` ⇒ `pending`；`stillMaxSteps === 0` ⇒ `worked`；其余 ⇒ `no-effect`。
界面不重算：多一份实现就多一种吵法，页面只负责把三个数说成人话。

### 三态文案

| `data-capacity-verdict` | 判定句 | 小字（`8 步 → 12 步 · MM-DD HH:mm`） | 追加 |
| --- | --- | --- | --- |
| `pending` | 改完还没跑过：等这几条任务下一轮再说 | 同左 | 无（`p[data-capacity-advice]` 不渲染） |
| `worked` | 提高上限之后没再撞过（N 轮） | 同左 | 一句「这批任务的容量问题解决了」 |
| `no-effect` | 提高上限之后仍然撞了 M 次（共 N 轮） | 同左 | `p[data-capacity-advice]`：问题多半不在步数：看这几条任务最近用掉那么多步在干什么——是不是工具调用没收敛 |

三种形态都带 `title`（块与判定 `span` 都挂）写明口径：「判定口径：只看变更前撞过上限的那批任务，
在变更之后又跑了多少轮」；小字的 `title` 是 `changedAt` 原始 ISO。

### pending 是刚改完的正确状态

真实后端在**保存设置的那一刻**就写一条变更记录（`runs = 0`），所以确认「把上限提到 12」之后卡片
立刻变成 `pending`，这是对的——那一刻一条轮次都还没跑，说「没用」是编的，说「好了」也是编的。
mock 同一套语义：`updateSettings` 里只要 `maxTurnSteps` 变了，就把演示记录改写成
`{ runs: 0, stillMaxSteps: 0, fromValue: 旧值, toValue: 新值, changedAt: now }`；
演示默认落 `no-effect`（8 步提到 12 步之后，变更前撞过上限的那批任务又跑了 3 轮、其中 1 轮仍在撞）。
这条记录**不落 localStorage**：刷新回到默认那条，`db.settings` 的持久化是另一件事。

### 时间与窄屏

小字恒为 `MM-DD HH:mm`（本地时区，手工拼接 `pad(getMonth()+1)`/`getDate()`/`getHours()`/`getMinutes()`，
不吃 `toLocaleString` 的默认格式——那个随浏览器/系统 locale 变，同一份数据在不同机器上截的图都对不上）。

≤720px：块内三段（判定 / 变更 / 建议）竖排、`white-space: normal` + `overflow-wrap: anywhere`，
长句换行、整页不横向溢出。

### e2e（`schedules` +7、`schedules-narrow` +2）

`schedules`：块存在且夹在名单与建议之间、默认 `no-effect`、「仍然撞了 M 次（共 N 轮）」的数字
= `stillMaxSteps`/`runs`（1/3）、`p[data-capacity-advice]` 含「工具调用没收敛」、`title` 含
「只看变更前撞过上限」+ 小字 `8 步 → 12 步 · MM-DD HH:mm` 与 ISO `title`；确认「提到 12」之后
判定变 `pending`、句子里有「还没跑过」、advice 撤掉、小字仍是 `8 步 → 12 步`。

`schedules-narrow`：块在视口内且整页无横向溢出（逐段量 `p` 的 `scrollWidth` / `clientWidth`）、
三段纵向排列且 `white-space: normal`。

## 命令行：回访那一行（0.110.0）

`lumen schedule insights` 在名单之后、结论之前多一行回访：

```
上次把步数上限从 8 步 改成 12 步（12-05 11:42 UTC）之后的回访：仍然撞了 1 次（共 3 轮）：问题多半不在步数，去看这几条任务的工具调用为什么没收敛
```

三种体：`pending` 写「还没跑过，等这几条任务下一轮再说」；`worked` 写「没再撞过上限（N 轮）」；`no-effect` 如上，直接给出下一步该看什么。时间只取 `MM-DD HH:mm`（UTC）——命令行里读这一行的人关心的是「是不是我上次调的那次」，完整时间戳留给 `--json`。

## 连续两次没用之后（0.111.0）

0.110.0 的回访只说「最近这次有没有用」。可人手上还有个「再提一档」的按钮：提一次没用，
再提一次，还是撞。这一步开始承认**步数不是瓶颈**——但只有当它是「连续」白改时才算数。

### streak 怎么数

`CapacityFollowup.noEffectStreak` 从**最近一次**改动往旧数：每条改动在自己的窗口里判一次
三态，结论是 `no-effect` 就 +1，遇到 `worked` 或 `pending` 立刻停。

为什么 `pending` 也断：没跑过既不能证明有用，也不能证明没用。把它续成「又失败了一次」是
无中生有，会把一次刚改完、还没跑的状态直接推成「两次白改」。

回看上限是最近 20 次改动（`CAPACITY_STREAK_SCAN`）。每条改动一次聚合查询，最多 20 次，
**与任务数无关**——不按任务展开，所以 `insights` 里那 N 条任务不会乘进来。`advice` 只在
`noEffectStreak >= 2` 时给值，文案里带那两次改动的 `N → M`：

```
连续两次调高上限都没用（12 → 20，再 20 → 30）：步数不是瓶颈，去看这几条任务的工具调用为什么没收敛
```

带数字是为了能复核：只写「步数不是瓶颈」，读的人不知道该回退哪一次、还是干脆别再动。

### 为什么窗口上界是「下一次改动」而不是 now

历史改动 `c_i` 的回访窗口是 `[c_i.at, c_{i+1}.at)`，只有最新那次以 `now` 收口。

这是这一节最容易写错的地方，值得展开：假设 12 → 20 白改了，一天后又改成 20 → 30 才有用。
如果两次都用 `now` 收口，第一次的窗口会把第二次之后的那些「不再撞线」的轮次也算进去，于是
`c_1` 从 `no-effect` 翻成 `worked`——「连改两次都没用」这件事就永远显示不出来，每次后面的
成功都会倒回去给前一次平反。窗口被下一次改动截断之后，每次改动只为自己那段区间负责，读数
才和「当时那一步是不是白做的」对得上。

顺带的好处：`ran_at` 落在 `now` 之后的行（时钟偏了、脚本写错了）不属于任何窗口，不会被当
成证据。代价是测试与冒烟不能再用「未来时间戳」造数据——真跑的时候只能等过几毫秒再写
「变更之后」的轮次，`scripts/smoke.sh` 里就是这么做的。

### 判定只有一份

三态规则只实现一次：store 的私有 `capacity_verdict(conn, changed_at, until)`。
`capacity_followup`（最近一次）和 streak（每一次）都调它，谁也不许另写一套。两份规则一定
会漂，漂了就会出现「`verdict` 说 `worked`、`noEffectStreak` 却把同一次算成 `no-effect`」这种
自相矛盾的回执——而这一节的全部价值就是让人相信「连续两次没用」这个数。

### `lastMessageId`：从「这条任务」到「那一轮」

光说「步数不是瓶颈」还是句空话，人得看见那一轮到底把步花在哪。`InsightTarget` 因此多一个
`lastMessageId`：该任务在窗口内**最近一条** `stop_reason = 'max_steps'` 的运行的
`message_id`。界面拿它拼 `/?session=…&message=…`，点进去就是会话里最上面那条撞线的助手
消息。

- 取**最近**一条，不是最早一条：要看的是「现在还在撞的那一轮」，不是半年前第一次撞的那轮。
- 只认 `max_steps` 的轮次：成功那轮没有「步花在哪」的问题，拿它当入口会把人带到一条看不出
  毛病的对话。
- 没有就返回 `null`（旧数据没记 `message_id`），不拿别的轮次顶替——这正是「按钮点了没反应
  比没有按钮更糟」那条：null 时界面不渲染链接。

实现与测试：仓库 SQL 在 `schedule_insights` 的 `targets` 那条聚合里加一列相关子查询
（`ORDER BY ran_at DESC, rowid DESC LIMIT 1`）；store 侧 6 条单测覆盖「单次为 1 / 连续两次为
2 且给 advice / 中间夹 worked 断 / 中间夹 pending 断 / 三次为 3 / advice 只在 ≥2 出现」，
api 侧 2 条覆盖「两次 no-effect 之后 advice 不为 null」与「`targets[].lastMessageId` 指向
那一轮」；`scripts/smoke.sh` 用真进程断言 `noEffectStreak >= 2`、`advice` 含「步数不是
瓶颈」、`lastMessageId` 等于那轮的 id，以及只调一次时 `advice` 为 null。

## 连续两次没用之后（0.111.0，页面侧）

0.110.0 的回访只说到「多半不在步数」，可人手上还有个「提高一档」的按钮——再提一次，还是撞。
所以从 0.111.0 起，**连续两次**调高上限都没用之后，透视卡不再劝，直接说「步数不是瓶颈」，
并在名单那一行给一个「看那一轮」的出口：跳到那轮对话，看它把步数花在哪些工具上。

判定仍然只有一份，在后端：`CapacityFollowup` 多了两个字段——

```
noEffectStreak: number;      // 必填：连续几次调高都没用（<2 时界面不出声）
advice: string | null;       // 连续 ≥2 才有值：后端写好的那句结论
```

`InsightTarget` 多一个 `lastMessageId: string | null`（窗口内最近一条「撞到步数上限那轮」的 assistant 消息 id）。

### 结论段：`p[data-capacity-streak]`

`noEffectStreak >= 2` 时，`div[data-insights-capacity]` 里多出**第一个**孩子
`p.schedules-insights-capacity-streak`（`data-capacity-streak="<N>"`），压在三态判定之上，
不挤占 `[data-capacity-verdict]` 那三句：

- 文本 = 后端 `advice` **原样**；只有 `advice` 为 `null` 时前端才兜底拼「连续 N 次调高都没用」。
  为什么不在前端另写一套判断：阈值、连续的定义、窗口都归后端，两边各写一次就迟早各说一套。
- 样子是琥珀底 + `CircleAlert`：底色 `color-mix(in srgb, var(--accent-third) 14%, transparent)`，
  边框 30%、文字 44%——这块不是错误（红色会让人以为任务坏了），是「你调错了方向」。
- 块的 `title`：连续两次调高步数上限都没起作用：这一轮的问题不在步数上。

`pending` 是刚改完、一轮都还没跑：`streak = 0`、`advice = null`，段整条不渲染。
mock 与真后端同一套语义——`updateSettings` 里只要 `maxTurnSteps` 变了，就把演示记录连同
`noEffectStreak: 0`、`advice: null` 一起改写。

### 出口：`a[data-target-open-run]`

名单里那一行右侧（`.schedules-insights-target-side`，数字旁边）多一个「看那一轮」：

```
href="/?session=<sessionId>&message=<lastMessageId>"   target="_blank" rel="noopener"
title="打开那一轮对话，看它把步数花在哪些工具上"
```

- `sessionId` 不在 `InsightTarget` 里：从本页已有的任务列表（`items`）按 `scheduleId` 查。
  查不到、或者 `lastMessageId` 为 `null`，**不渲染**这个链接——按钮点了没反应比没有按钮更糟，
  死链比没有链接更糟。
- 链接形如 `/?session=…&message=…`，跟 0.110.0 运行记录里的跳转同一个形状：`App.tsx` 按
  `pathname` 路由，chat 是兜底路由，chat 页的 `?message=` 锚点已经能定位到那条消息。
- 点击 `stopPropagation`：整行是「跳到任务行并亮一下」（`flashRow`），而点「看那一轮」是要**跳走**，
  不是滚回本页；行上的 `onKeyDown` 也补了 `event.target !== event.currentTarget`，
  键盘在链接上按回车不会顺手把行点亮。
- 演示：`sched_demo_digest` 的 `lastMessageId` 指向 `msg_demo_digest_run`（`mock.ts` 里
  `DIGEST_RUN_MESSAGE`，welcome 会话里那条真的 assistant 消息）；其余任务没有链接。

### 窄屏（≤720px）

`.schedules-insights-target-side` 换行排（`flex-wrap: wrap`），名字一行、数字与链接一行；
链接 `min-height: 44px` + `inline-flex` 居中，是手指能点准的尺寸；streak 段
`white-space: normal` + `overflow-wrap: anywhere`，长句折成两三行也不横向溢出。

### e2e（`schedules` +7、`schedules-narrow` +2）

`schedules`：`[data-capacity-streak]` 是回访块第一个孩子、`data-capacity-streak="2"`、琥珀底 + 图标、
文本含「步数不是瓶颈」「连续 2 次」「把步花在哪些工具上」；链接 `href` 匹配
`^/?session=…&message=…`（本次实测 `/?session=welcome&message=msg_demo_digest_run`）、
`target=_blank`、`rel` 含 `noopener`、`title` 含「把步数花在哪些工具上」、落在行内不撑爆卡片；
真点一次：`scrollY` 变化 <4px、URL 不变、也没有多亮一行；`lastMessageId` 为 null 那侧不渲染链接
（名单只有晨间摘要一条带链接，未撞线的任务行一条都没有）；确认「把上限提到 12」之后
`[data-capacity-streak]` 整条消失、块回到 `pending`。

`schedules-narrow`（390 宽）：streak 段在视口内、`white-space: normal` 折 ≥2 行、段内与整页零横向溢出；
链接高 ≥44px、在视口内、在名字下一行与数字同一行、不越出卡片。

## 命令行：连续两次没用（0.111.0）

```
上次把步数上限从 24 步 改成 32 步（12-05 13:20 UTC）之后的回访：仍然撞了 1 次（共 1 轮）：问题多半不在步数，去看这几条任务的工具调用为什么没收敛
  ↳ 连续两次调高上限都没用（12 → 24，再 24 → 32）：步数不是瓶颈，去看这几条任务的工具调用为什么没收敛
  提高 max_turn_steps（页面透视卡上可直接提到下一档）
```

`advice` 由后端给；后端没给但 `noEffectStreak >= 2` 时自己拼一句同样意思的，避免「有结论却不显示」。一次没用不劝退——那几轮可能恰好都难；两次都不动，才是方向本身错了。
