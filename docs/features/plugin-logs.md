# 插件日志：落库、归一、上限与查询

> 0.40.0 之前，插件调 `host_call("log", …)` 只是往宿主的 `tracing` 里写一行——服务一重启、日志一滚动，
> 插件自己说过什么就没了。本特性把这份输出**落进 SQLite**，让进程重启后仍然查得到。

## 1. 要解决的缺口

`crates/lumen-plugins/src/abi.rs` 的 `log_op` 原本只做两件事：按等级调 `tracing::info!/warn!/error!`，
给插件回 `{"ok":true}`。这带来三个具体问题：

- **重启即失忆**：排查「刚才那次工具调用为什么失败」时，插件打的上下文已经不在 `server.log` 里了；
- **混在宿主日志里**：`tracing` 的目标是 `lumen_plugin`，但和宿主自己的日志共用出口，
  `LUMEN_LOG` 一调噪就淹掉；
- **用户看不见**：终端用户没有 `server.log` 的阅读习惯，插件页上只有状态和 `lastError`。

所以落一张**只追加、按插件裁剪**的表，把「插件自己说的话」变成可查询的一等数据。

## 2. 表结构（迁移 v10）

`crates/lumen-store/src/migrate_v10.rs`（`SCHEMA_VERSION = 10`）：

```sql
CREATE TABLE IF NOT EXISTS plugin_logs (
  id         TEXT PRIMARY KEY,
  plugin_id  TEXT NOT NULL,
  level      TEXT NOT NULL,
  message    TEXT NOT NULL,
  at         TEXT NOT NULL,
  session_id TEXT
);
CREATE INDEX IF NOT EXISTS idx_plugin_logs_plugin ON plugin_logs(plugin_id, at DESC);
CREATE INDEX IF NOT EXISTS idx_plugin_logs_at ON plugin_logs(at DESC);
```

设计取舍：

- **`at` 是 ISO 文本**（UTC，带毫秒），与仓库里其它时间列一致：SQLite 的 `TEXT` 排序就是时间排序，
  `ORDER BY at DESC` 不需要额外函数；
- **`id` 是主键**，同一毫秒内的两条靠 `id DESC` 兜底排序，翻页不会抖；
- **没有外键**：插件卸载后日志仍然在，`lumen plugin logs <id>` 还能读到最后一次运行说过什么。
  代价是卸载不自动清日志——需要的人用 `DELETE /api/plugins/{id}/logs` 或 `prune_plugin_logs` 收；
- **`session_id` 可空**：触发调用的回合由 `ToolContext.session_id` 经
  `PluginHost::call_tool_in` 透到 wasm 宿主的 `HostState.session`，`record_plugin_log` 落库时写入；
  加载期（还没进回合）或宿主自己发起的调用（hook、命令）没有会话，仍然写 `NULL`。
  插件在 `log` 参数里自己带的 `session_id` 不采信——以宿主为准。

## 3. 写入路径

`abi::log_op` 在写完 `tracing` 之后调 `record_plugin_log(state, level, &message)`：

1. **等级归一**（`lumen_store::plugin_logs::normalize_level`）：只认 `debug` / `info` / `warn` / `error`。
   `warning`、`fatal`、`trace`、空串、未知值**一律记成 `info`**。
   各家插件 SDK 的等级语义不统一（Python 的 `warning`、Go 的 `fatal`），入库前先收成四档，
   前端的「警告 / 错误」筛选才可靠。
2. **消息截断**：按**字符**（不是字节）截到 `PLUGIN_LOG_MESSAGE_MAX = 2000`。
   中文不会被截成半个字；截断不额外加「…」，因为原文长度对排查没意义。
3. **同事务裁剪**：`insert_plugin_log` 在 `call_mut` 里开 `IMMEDIATE` 事务，
   `INSERT` 完立刻跑 `trim_plugin(&tx, plugin_id, PLUGIN_LOG_RETAIN)`（`PLUGIN_LOG_RETAIN = 2000`），
   把该插件第 2001 条之后的行删掉，再 `commit`。
   裁剪和写入在同一个事务里，所以读到的永远是「≤2000 条」的一致快照，不会出现两个并发写各留 2000 条。
4. **会话归属**：`ToolContext.session_id` → `PluginTool::call` → `PluginHost::call_tool_in(..., Some(session))`
   → `LoadedPlugin::invoke_with_session` → `HostState.session`；`record_plugin_log` 把它写进 `session_id`。
   guest ABI 没变（`log` 仍是 `{level, message}`），插件也无法伪造归属。

### 3.1 为什么写库失败不能影响插件

`record_plugin_log` 把错误吞掉，只留一条 warn：

```rust
if let Err(err) = state.runtime.block_on(state.store.insert_plugin_log(entry)) {
    tracing::warn!(target: "lumen_plugin", plugin = %state.plugin_id, error = %err,
        "插件日志落库失败（不影响插件调用）");
}
```

理由是**依赖方向**：插件调 `log` 是为了告诉宿主一件事，不是为了让宿主写磁盘。数据库忙、磁盘满、
迁移没跑完——这些都不该让一次工具调用失败，更不该让插件因为「日志写不进去」而报错给模型看。
日志是诊断手段，诊断手段坏掉时，正确行为是继续工作并留下「诊断坏了」的痕迹（那条 `tracing::warn!`）。

## 4. 存储层接口

`crates/lumen-store/src/plugin_logs.rs`：

```rust
pub struct PluginLogEntry {
    pub id: String,
    pub plugin_id: String,
    pub level: String,
    pub message: String,
    pub at: String,
    pub session_id: Option<String>,
}

/// 该插件日志里出现过的会话（`title` 已 join，最多 20 条）。
pub struct PluginLogSession {
    pub id: String,
    pub title: String,
    pub count: i64,
}

/// 一个会话的汇总：总数 + warn/error 条数 + 首末时间。`session_id` 一定非空。
pub struct PluginLogSessionSummary {
    pub session_id: String,
    pub title: String,
    pub total: i64,
    pub warn: i64,
    pub error: i64,
    pub first_at: String,
    pub last_at: String,
}

/// 未归属回合（`session_id` 为 `NULL`/空串）的一组：条数与 warn/error 计数。
pub struct PluginLogOrphan {
    pub total: i64,
    pub warn: i64,
    pub error: i64,
}

/// `plugin_log_sessions` 的返回值：会话汇总（受 `limit` 限制）+ 未归属回合（不受限制）。
pub struct PluginLogSessions {
    pub sessions: Vec<PluginLogSessionSummary>,
    pub orphan: PluginLogOrphan,
}

/// 把 `since` 归一成 `2026-11-30T02:52:32.880Z` 这种定长 UTC 毫秒串；非法/空白 → `None`。
pub fn normalize_log_since(value: &str) -> Option<String>;

impl Store {
    pub async fn insert_plugin_log(&self, entry: PluginLogEntry) -> Result<PluginLogEntry>;
    pub async fn list_plugin_logs(
        &self,
        plugin_id: &str,
        limit: i64,
        since: Option<&str>,
    ) -> Result<Vec<PluginLogEntry>>;
    /// `session_id` 为 `None`/空白时不筛；`since` 为 `None`/空白时不限时间。
    pub async fn list_plugin_logs_by_session(
        &self,
        plugin_id: &str,
        session_id: Option<&str>,
        limit: i64,
        since: Option<&str>,
    ) -> Result<Vec<PluginLogEntry>>;
    pub async fn count_plugin_logs(&self, plugin_id: &str, since: Option<&str>) -> Result<i64>;
    pub async fn count_plugin_logs_by_session(
        &self,
        plugin_id: &str,
        session_id: Option<&str>,
        since: Option<&str>,
    ) -> Result<i64>;
    /// 会话汇总 + 未归属回合：会话组按 `MAX(at) DESC` 排，最多 `limit` 条（默认 20、夹到 1–50）；
    /// orphan 组单独 `COUNT`/`SUM`，不占 `limit` 名额，计数始终是全量。
    pub async fn plugin_log_sessions(
        &self,
        plugin_id: &str,
        limit: i64,
        since: Option<&str>,
    ) -> Result<PluginLogSessions>;
    pub async fn prune_plugin_logs(&self, keep_per_plugin: i64) -> Result<usize>;
    pub async fn clear_plugin_logs(&self, plugin_id: &str) -> Result<usize>;
    pub async fn plugin_log_counts(&self, since: Option<&str>) -> Result<BTreeMap<String, usize>>;
    pub async fn plugin_log_counts_by_session(
        &self,
        session_id: Option<&str>,
        since: Option<&str>,
    ) -> Result<BTreeMap<String, usize>>;
}
```

- 带 `_by_session` 的查询共用同一份 SQL 片段（`AND (?2 IS NULL OR session_id = ?2)`），
  没有复制两份语句；空白会话 id 在入口处归一成 `None`，等于不筛；
- `since` 在存储层入口统一用 `normalize_log_since` 归一（严格 RFC3339 → UTC 毫秒），SQL 里
  直接 `AND (?N IS NULL OR at >= ?N)` 做字符串比较——`at` 是定长 UTC 串，字典序就是时间序；
- `list_plugin_logs` 把 `limit` 夹到 `1..=500`（`PLUGIN_LOG_PAGE_MAX`），排序 `ORDER BY at DESC, id DESC`；
- `plugin_log_sessions` 是两条聚合：会话组 `GROUP BY l.session_id`（排除 `NULL`/空串）+ orphan 组
  单独 `COUNT`/`SUM`（`session_id IS NULL OR session_id = ''`）。两条语句用同一个 `since`，
  所以「会话多于 `limit` 时 orphan 被截掉」不会发生；
- `prune_plugin_logs(keep)` 是给运维/测试用的**全局**裁剪：按插件逐个删到最近 `keep` 条，返回删掉的行数；
  `keep <= 0` 表示清空全部。日常写入不需要它——单插件的 2000 上限由写入事务自己维持；
- `plugin_log_counts` 一次 `GROUP BY plugin_id` 给出每个插件的条数，列表页不用逐个插件再查。

## 5. HTTP / CLI / 前端

| 面 | 入口 | 说明 |
| --- | --- | --- |
| 查询 | `GET /api/plugins/{id}/logs?limit=&sessionId=&since=` | `{id, entries, total, sessions}`；`limit` 默认 200、夹到 1–500；`total` 是当前筛选下的总量；`sessionId` 空串等于不筛；`since`（RFC3339）只取该时间之后的行；`sessions` 是该插件在 `since` 范围内出现过的会话（最多 20 条），不受 `sessionId` 影响 |
| 清空 | `DELETE /api/plugins/{id}/logs` | `{id, removed}`；删了不补写（没有按会话删的入口） |
| 会话汇总 | `GET /api/plugins/{id}/logs/sessions?since=` | `{id, sessions:[...], orphan:{total, warn, error}}`；`sessions` 按最近活跃倒序、最多 20 个；未归属回合（`session_id` 为 `NULL`/空串）**单独聚合**进 `orphan`，不占会话位、不被 `LIMIT` 截断；`since` 同时收窄两组 |
| 汇总 | `GET /api/plugins/log-counts?sessionId=&since=` | `{counts:{pluginId:n}}`，没有日志的插件不出现；带 `sessionId` 时只数该会话，带 `since` 时只数该时间之后 |
| 终端 | `lumen plugin logs <id> [--limit N] [--json] [--clear] [--session ID] [--since RFC3339]` | 与接口同一份数据；`--session` 只读那一轮，`--since` 只读该时间之后；`--clear` 清空并打印条数 |
| 页面 | 插件详情 →「日志」卡（`web/src/pages/plugins/PluginLogs.tsx`） | 全部 / 警告 / 错误 三档筛选 + 会话下拉（值来自 `/logs/sessions`）+「全部会话 / 只看异常」范围 chip +「全部时间 / 近 1 小时 / 近 24 小时」时间 chip；选中会话后卡头出现「打开会话 / 看这轮的轨迹 / 复制会话 id」；每行末尾显示会话标题（截到 18 字符，`title` 挂 `标题 · 完整 id`；无标题回落 id 前 12 位，加载期显示 `-`） |

字段形状见 [`docs/API.md`](../API.md) 的「插件运行日志」表。CLI 输出形如：

```
hello 的日志（显示 1 / 共 1 条，新 → 旧）
会话筛选：s_demo123456（完整 id：s_demo1234567890）
时间                       会话          等级   插件：消息
2026-11-30T08:01:02.123Z  探索 Lumen    warn   hello：kv 写入被拒：value 超过 64 KB 上限
```

## 按会话看日志

`session_id` 只回答「这条日志属于哪一轮」，不回答「哪一轮出过事」。下面的聚合把会话变成
可直接行动的信息：每个会话多少条、其中多少 `warn`/`error`、从什么时候开始、最后一条在什么时候。

### 接口

`GET /api/plugins/{id}/logs/sessions?since=`（存储层 `Store::plugin_log_sessions`）：

```json
{
  "id": "hello",
  "sessions": [
    {
      "sessionId": "s_demo1234567890",
      "title": "探索 Lumen",
      "total": 4,
      "warn": 1,
      "error": 1,
      "firstAt": "2026-11-30T08:00:00.000Z",
      "lastAt": "2026-11-30T08:40:00.000Z"
    }
  ],
  "orphan": { "total": 2, "warn": 0, "error": 1 }
}
```

口径：

- 两条聚合：会话组 `GROUP BY l.session_id`（排除 `NULL`/空串）+ `LEFT JOIN sessions` 取标题，
  `warn`/`error` 用 `SUM(CASE WHEN level = … THEN 1 ELSE 0 END)`，`MIN(at)`/`MAX(at)` 给首末时间；
- 会话组按 `MAX(at) DESC` 排，最多 20 个（`limit` 允许 1–50）；`title` 缺失时回落 id 前 12 个字符；
- orphan 组由第二条语句单独 `COUNT`/`SUM`（`session_id IS NULL OR session_id = ''`），
  **不参与会话组的排序和 `LIMIT`**：25 个会话 + 3 条未归属、`limit=20` 时仍是
  `sessions.len() == 20`、`orphan.total == 3`，计数全量；
- 插件不存在时 404，和 `/logs` 一致——空汇总会被误读成「它从来没打过日志」。

### 页面

「日志」卡顶部一行是会话下拉 + 范围 chip：

- 下拉的每一项来自上面的 `sessions`，显示 `标题（总数 · 异常 n）`；`全部会话` 是空值（不筛）；
- `只看异常` 把下拉收窄到 `warn + error > 0` 的会话（当前选中的会话若没有异常会被清掉）；
- 选中某个会话后，卡头出现三个出口：`打开会话` → `/?session=<id>`、`看这轮的轨迹` →
  `/traces?session=<id>`、`复制会话 id`（Clipboard API 不可用时退回临时 `textarea`）。
  跳转沿用 `history.pushState` + `PopStateEvent('popstate')`，由 App 的 `getPage()` 接管；
- 行尾会话列显示标题（超过 18 字符截断），`title` 属性是 `标题 · 完整 id`；未归属的行显示 `-`；
- 顶部提示会补一句「另有 N 条未归属回合的日志（M 条异常）」，这些行只在「全部会话」下出现；
- 会话下拉右侧是「全部时间 / 近 1 小时 / 近 24 小时」三个 chip（`.plugin-logs-time-chips`，
  复用 `.plugin-logs-chip`）：选中后前端按 `Date.now() - 1h/24h` 算出 `since`，**同时**传给
  `/logs` 与 `/logs/sessions`；切换时间范围会清空会话筛选，避免下拉值落在范围外；
- 带时间范围时空态是「这个时间范围内没有日志」，不带时仍是原来的两行提示；
- 加载态 / 空态沿用原来的两行提示，没有新增 spinner 或骨架屏。

涉及文件：`crates/lumen-store/src/plugin_logs.rs`、`crates/lumen-api/src/routes/plugins.rs`、
`web/src/pages/plugins/PluginLogs.tsx`、`web/src/pages/plugins/plugins.css`、
`web/src/lib/{types,api,mock}.ts`。

## 6. 测试与冒烟

- `crates/lumen-store/tests/plugin_logs.rs`：写入与读取顺序、`limit` 夹取、每插件 2000 上限裁剪、
  `clear` 只清自己、`prune` + `counts`；按会话筛（含空白=不筛、未知会话为 0）；
  会话汇总（`sessions` 标题 join、无标题回落 id 前 12 位、按最近活跃倒序）；
  按会话汇总（`summarizes_session_totals_and_recency`：多会话分组合计、warn/error 计数、按最近时间排序、
  `limit` 生效；`summarizes_null_sessions_into_separate_orphan`：`NULL`/空串单独归到 `orphan`）；
  `orphan_is_not_truncated_by_session_limit`（25 会话 + 3 条 `NULL`，`limit=20` → 20 个会话、
  `orphan.total == 3`）；`since_filters_logs_and_counts`（`at >= since` 过滤明细/计数、时区偏移归一、
  空白=不筛）；`session_summaries_respect_since`（`since` 同时收窄会话组与 orphan 组）；
- `crates/lumen-plugins/tests/host.rs::log_host_call_persists_a_row`：跑一个转发参数的 WAT 插件，
  验证等级归一（`WARN` → `warn`、`fatal` → `info`）与 2500 字中文消息截到 2000 字符；
  `call_tool_in_attributes_logs_to_the_session`：`call_tool_in(..., Some("s_demo"))` 落的行
  `session_id == "s_demo"`（插件伪造的 `session_id` 无效），普通 `call_tool` 仍写 `NULL`，
  下一次调用不会串用上一次的会话；
- `crates/lumen-api/tests/plugin_logs.rs`：列表 / 清空 / 汇总的形状，未知插件 404；
  `?sessionId=` 过滤、`sessions` 形状（标题 join + 回落）、`log-counts?sessionId=`；
  `/logs/sessions` 的形状（`sessionId`/`title`/`total`/`warn`/`error`/首末时间、未归属进 `orphan`、
  标题回落、未知插件 404）；`logs_since_param_filters_and_validates`（合法 `since` 收窄列表/计数/汇总、
  未来时间给空、时区偏移等价、非法 `since` 一律 400 `{error, code}`）；
- `scripts/smoke.sh` 的「工具与插件」段：跑一轮带 `hello_greet` 的 mock 回合 →
  `/plugins/hello/logs?sessionId=<会话>` 至少一条且 `sessionId` 对得上 → `log-counts?sessionId=`
  只数该会话、未知会话为空 → `lumen plugin logs hello --session <id>` 输出含会话短 id →
  `/plugins/hello/logs/sessions` 至少有一个会话且 `total > 0`、所有会话与 `orphan` 都满足
  `warn + error <= total`；未来 `since` 让 `/logs` 的 `total == 0`、非法 `since` 返回 400、
  `/logs/sessions?since=2000-01-01T00:00:00.000Z` 的 `orphan.total >= 1`（未被截断）；
  后面的「插件日志」段仍覆盖 `logdemo` 的落库、汇总、CLI 与清空。

## 7. 已知边界

- **只收 `host_call("log")`**：插件进程的 stdout / stderr 不进这张表（wasm 里本来也没有 stdout），
  宿主自己的 `tracing` 也是另一条线；
- **没有按等级过滤的服务端参数**：`limit` 之后在客户端筛（一页 200 行足够），
  真需要「只看 error」的游标分页再给查询串加 `level`；
- **`since` 只收严格 RFC3339**（`2026-11-30T00:00:00.000Z`，带 `Z` 或时区偏移；不认
  `2026-11-30` 这种纯日期，和 audit 的 `since` 不同），非法输入是 400 而不是静默忽略；
- **`session_id` 只在工具调用里可靠**：宿主在 `call_tool_in` 收到 `ToolContext.session_id` 时填入；
  插件加载 / 卸载、hook、`lumen plugin run-command` 这类没有回合的路径仍写 `NULL`，
  这些行只在「全部会话」下出现；
- **清空不可撤销**：日志不是账本，删掉不补写——所以界面走二次确认，接口本身不做软删；
- **清空不按会话收窄**：`DELETE` 删的是整个插件的日志；界面上选中会话时确认框会明确提示这一点。