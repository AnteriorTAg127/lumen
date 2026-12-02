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
- 两个 filter 结构（`PluginLogFilter` / `AggregateLogFilter`）都有一个 `search: Option<String>`，
  归一在存储层入口做，HTTP 与 CLI 只负责把原始串递进来：

  ```rust
  /// 搜索词上限（字符数，不是字节数）：超过就截断，不报错。
  pub const PLUGIN_LOG_SEARCH_MAX: usize = 200;

  /// 归一后的搜索词 + 「原词被截过」标记，直接决定响应里的 `search` / `searchTruncated`。
  pub struct LogSearch {
      pub search: Option<String>,
      pub truncated: bool,
  }

  /// trim → 空白等于不筛 → 按 `char` 截到 200；记下是否截过。
  pub fn normalize_log_search(raw: Option<&str>) -> LogSearch;

  /// `raw` → `%raw%`，并把 `\`、`%`、`_` 转义（单遍扫描，不会二次转义）。
  pub fn like_pattern(raw: &str) -> String;
  ```

  SQL 侧就是 `AND (?N IS NULL OR message LIKE ?N ESCAPE '\\')`，绑的是 `like_pattern()` 的产物——
  占位符仍然静态，没有拼字符串。

## 5. HTTP / CLI / 前端

| 面 | 入口 | 说明 |
| --- | --- | --- |
| 查询 | `GET /api/plugins/{id}/logs?sessionId=&level=&since=&until=&limit=&beforeId=&search=` | `{id, items, entries, total, levels, since, until, hasMore, search, searchTruncated, sessions}`；`items` 与 `entries` 是同一份（旧键保留给老客户端）；`limit` 默认 200、夹到 1–500；`total` 是**当前筛选**下的总量；`sessionId` 空串等于不筛；`level` 是阈值（`debug`/`info`/`warn`/`error`，只收这四个，其余 400）；`since`/`until` 是 RFC3339 闭区间，`since > until` 是 400；`beforeId` 取「更早一页」；`search` 按消息内容子串匹配（大小写不敏感、`%`/`_` 按字面、空白等于不筛、trim 后超 200 字符只截断并在 `searchTruncated` 里标明），与其它筛选是 AND；`levels` 是**全量**四级计数（不受任何筛选影响）；`sessions` 是该插件在 `since` 范围内出现过的会话（最多 20 条），不受 `sessionId` 影响 |
| 清空 | `DELETE /api/plugins/{id}/logs` | `{id, removed}`；删了不补写（没有按会话删的入口） |
| 会话汇总 | `GET /api/plugins/{id}/logs/sessions?since=` | `{id, sessions:[...], orphan:{total, warn, error}}`；`sessions` 按最近活跃倒序、最多 20 个；未归属回合（`session_id` 为 `NULL`/空串）**单独聚合**进 `orphan`，不占会话位、不被 `LIMIT` 截断；`since` 同时收窄两组 |
| 汇总 | `GET /api/plugins/log-counts?sessionId=&since=` | `{counts:{pluginId:n}}`，没有日志的插件不出现；带 `sessionId` 时只数该会话，带 `since` 时只数该时间之后 |
| 终端 | `lumen plugin logs <id> [--limit N] [--json] [--clear] [--session ID] [--level LEVEL] [--since RFC3339] [--until RFC3339] [--before-id ID] [--grep TEXT]` | 与接口同一份数据；`--session` 只读那一轮，`--level` 是阈值（≥ 该级别），`--since`/`--until` 夹时间窗，`--before-id` 往前翻页；`--grep` 与 HTTP 的 `search` 是同一条路径（同一份归一 + 转义，`--json` 里同样回显 `search`/`searchTruncated`）；参数校验与接口同文案（`--clear` 不被非法时间串挡住）；`--clear` 清空并打印条数 |
| 页面 | 插件详情 →「日志」卡（`web/src/pages/plugins/PluginLogs.tsx`） | **级别下拉**（全部级别 / ≥ debug / ≥ info / ≥ warn / error，括号里是全量计数，点选走服务端）+ 会话下拉（值来自 `/logs/sessions`）+「全部会话 / 只看异常」范围 chip + **时间范围 chip**（全部时间 / 近 1 小时 / 近 24 小时 / 近 7 天）+「加载更早」（`beforeId` 游标，**追加**而不是替换）；级别与时间窗写进地址栏 `?logLevel=&logRange=`（刷新/分享还原同一视图）；选中会话后卡头出现「打开会话 / 看这轮的轨迹 / 复制会话 id」；每行末尾显示会话标题（截到 18 字符，`title` 挂 `标题 · 完整 id`；无标题回落 id 前 12 位，加载期显示 `-`） |

字段形状见 [`docs/API.md`](../API.md) 的「插件运行日志」表。CLI 输出形如：

```
hello 的日志（显示 1 / 共 1 条，新 → 旧）
会话筛选：s_demo123456（完整 id：s_demo1234567890）
时间                       会话          等级   插件：消息
2026-11-30T08:01:02.123Z  探索 Lumen    warn   hello：kv 写入被拒：value 超过 64 KB 上限
```

## 按等级与时间过滤

`limit` 之后在客户端筛只能筛掉已经取回的那 200 行——「这个插件最近一次 error 是什么」在
日志多于 200 条时根本答不出来。0.58 把三个筛选都挪进 SQL：一条语句同时管会话、等级阈值、
时间窗与游标，翻页也不再靠 `offset`。

### 接口

`GET /api/plugins/{id}/logs?level=warn&since=2026-11-30T00:00:00.000Z&until=2026-12-01T00:00:00.000Z&limit=50&beforeId=<上一页最后一条的 id>`：

```json
{
  "id": "hello",
  "items": [ { "id": "9f2c…", "pluginId": "hello", "level": "warn", "message": "kv 写入被拒", "at": "2026-11-30T08:01:02.123Z", "sessionId": "s_demo1234567890" } ],
  "total": 3,
  "levels": { "debug": 0, "info": 12, "warn": 2, "error": 1 },
  "since": "2026-11-30T00:00:00.000Z",
  "until": "2026-12-01T00:00:00.000Z",
  "hasMore": false,
  "sessions": [ { "id": "s_demo1234567890", "title": "探索 Lumen", "count": 4 } ]
}
```

口径：

- **`level` 是阈值，不是等值**：`min_level` 语义是「≥ 该级别」，`warn` 同时回 `warn` 与 `error`；
  想要「只看 error」就传 `error`（阈值退化成等值）。所以只有它一个参数，没有 `maxLevel`；
- **`levels` 统计全量**：它是「该插件此刻四级各有多少条」，`GROUP BY level` 单独跑一条、
  不带任何筛选。理由：页面要用它标「≥ warn（3）」，若跟着筛选变，筛完 `warn` 之后
  「≥ info」的数字会倒挂（变小），下拉里的数字就不再是「这条筛选能筛出多少」；
  而 `total` 才是当前筛选下的条数。两者一起给，界面既知道「能筛出多少」也知道「现在显示多少」；
- **`at` 是 RFC3339 文本，直接字符串比较**：前提是它由 `time::now_iso()` 写入——定长 24 字符、
  带 `Z`、三位毫秒（`2026-11-30T08:01:02.123Z`），而 `since`/`until` 经 `normalize_log_since`
  归一成同一形状，于是字典序就是时间序。**若将来 `at` 改成带 `+08:00` 偏移或不带毫秒的写法，
  这条比较立刻失真**——所以这条前提写在 `FILTER_WHERE` 的注释里，改写入格式必须同时改这里；
- **`beforeId` 是游标**：`at < cursor.at OR (at = cursor.at AND id < cursor.id)`，配合
  `ORDER BY at DESC, id DESC`。同一毫秒的多条（插件一轮里连打几条日志很常见）靠 `id` 决胜：
  `id` 是 `new_id()` 的随机 UUIDv4（**不是**自增，也**不**代表写入顺序），但它唯一，所以
  `(at, id)` 是全序——翻页只需一个稳定全序，游标沿着它走就**不重不漏**。代价是同一毫秒内
  「谁先显示」由随机 id 决定：顺序任意但稳定，刷新不会变。游标 id 不存在时
  子查询给 `NULL`，整页为空（不回退到第一页，免得「翻到底又从头开始」）；
  翻页期间新写入、且 `at` 恰好等于游标那一毫秒的行会落在游标「后面」而看不到——
  这是快照语义，刷新一页就回来了；
- **`hasMore` 靠多取一条**：SQL 的 `LIMIT` 是 `limit + 1`，多出来的那条被 `truncate` 掉并
  只用来置 `hasMore`；`total` 另跑一条 `COUNT(*)`（同一个 WHERE，忽略 `before_id`），
  所以「显示 n 条 / 共 m 条」两个数字都准；
- 非法输入沿用既有风格：`level` 非四级 → 400 `未知的日志级别：x（可选 debug / info / warn / error）`；
  `since`/`until` 非 RFC3339 → 400 `since 需要 RFC3339 时间` / `until 需要 RFC3339 时间`；
  `since > until` → 400 `since 不能晚于 until`。

### 页面

级别下拉 + 时间范围 chip 都走服务端，`?logLevel=warn&logRange=24h` 写进地址栏；
「加载更早」拿当前列表最后一条的 `id` 当 `beforeId` 追加下一页，追加时按 `id` 去重
（刷新与翻页并发时同一行可能两边都拿到，显示两遍比丢一行更糟）；换筛选任何一项都清空
已追加的页，否则上一组的行会混进新列表。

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

## 跨插件聚合

前面几节都是**一个插件**的视角。真排查的时候顺序往往相反：先看出「这会儿谁在刷错」，
再点进那只插件。逐页点开 `{id}/logs` 既慢，又把「谁先谁后」这个最有用的信息丢掉了——
两个插件的日志摆在两个面板里，看不出它们是不是同一个回合里前后脚报的。

所以加一个**跨插件**的查询口径：同一张表、同一个时间窗，所有插件的行按 `(at, id)` 排成一条轴。

### 接口

`GET /api/plugins/logs?session=&level=&since=&until=&plugin=a,b&beforeId=&limit=`

- `session`/`level`/`since`/`until`/`beforeId`/`limit` 复用单插件版的**同一个**归一与校验函数
  （`log_level` / `log_bound` / `log_query_plan`），所以非法级别的 400 文案、`since > until`
  的顺序检查、`limit` 夹到 1–500 且 SQL 里取 `limit+1` 判 `hasMore`，三处都与 `{id}/logs` 逐字一致；
- `plugin` 是新增的那一个参数：逗号分隔（`plugin=logdemo,hello`），逐项 trim、丢空串、去重保序、
  最多取 64 个；**空串与「没传」等价**（`plugin=` 不会被当成「筛一个叫空字符串的插件」）；
  未知 id 不报错，只是筛不出行——聚合视图不该因为一个已卸载的插件整页 404；
- 响应是 `{items, levels, plugins:[{id,total,warn,error}], hasMore, session, since, until}`。
  **没有 `total`**：当前筛选下的条数就是 `levels` 里 ≥ 阈值那几级的和，客户端加起来即可；
  多返回一个 `total` 就多一处会和 `levels` 对不上的地方。

### 三条查询，三种口径（这是最容易搞错的地方）

存储层是三个方法，各自吃不同的条件（`crates/lumen-store/src/plugin_logs.rs` 里注释了一张表）：

| 方法 | 产出 | 会话 | 时间窗 | 等级阈值 | `plugins` 集合 | `search` | 游标 / `limit` |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `list_aggregate_logs` | `Vec<AggregateLogEntry>` | 吃 | 吃 | 吃 | 吃 | 吃 | 吃 |
| `aggregate_log_plugins` | `Vec<PluginLogTally>` | 吃 | 吃 | **吃** | 吃 | **吃** | 忽略 |
| `aggregate_log_levels` | `PluginLogLevelCounts` | 吃 | 吃 | **不吃** | 吃 | **不吃** | 忽略 |

两条不显眼但要紧的决定：

- **`levels` 不吃阈值**。页面顶部那四张卡（debug/info/warn/error）来自它。如果它也吃阈值，
  切到「≥ warn」时 debug/info 两张卡就会永远是 0，人立刻会误判「这个窗口里没有 info」；
  不吃阈值，四张卡才一直是「这个时间窗里各有多少条」，同时它们也就成了「再放宽一级能多出几条」的提示。
  这和单插件版 `plugin_log_levels` 的语义是一致的（那边同样忽略 `min_level`）。
- **`plugins` 吃阈值**。它回答的是「**在这个筛选下**谁在刷错」，所以选着 `≥ warn` 时
  `total` 只数 `warn + error`；否则一条 300 条 info 的插件会排在只报 2 条 error 的插件前面，
  正好把要看的东西挤下去。它按 `error` → `warn` → `total` → `id` 倒序，`id` 兜底保证顺序稳定
  （否则同分的插件每次刷新都可能换位置）。
  同理它吃**同一个时间窗**：「近 1 小时谁在刷错」和「全部时间谁刷得最多」是两张完全不同的榜，
  混口径的 tally 会立刻误导人——这是这个切片里我认为最容易写错的一处。
- `levels` 与 `plugins` 都不吃 `beforeId`/`limit`：它们是「整个筛选窗口的汇总」，
  跟着分页翻会变成「前 200 条的汇总」，那不是汇总。
- **`search` 的口径与 `level` 相反：`plugins` 吃、`levels` 不吃。** `plugins` 回答的是「**在这个筛选下**
  谁在刷错」，搜索框打了 `timeout` 之后还按全量列 12 条合计，榜和下面的表就对不上了；
  `levels` 是「这个时间窗里各有多少条」的地基，一旦跟着搜索词走，四张卡会在打字时不停跳成
  `1 / 0 / 0 / 0`，而人恰恰需要「放宽到全部级别还有多少条」这个参照。所以卡片的说明里也写清了：
  卡片不跟着搜索词走。

### 游标在跨插件时的语义

翻页仍是 `beforeId` 游标，语义与单插件版一致：`(at, id)` 是全序，`at` 相同时靠 `id` 决胜。

跨插件时唯一值得注意的是**边界落在插件之间**：同一毫秒里 `alpha` 与 `beta` 各写了一条，
这两条在同一个 `(at, id)` 序上紧邻，翻页可能把这一对切到两页里——这不是 bug，是游标本来就该有的行为
（单插件版同样会把同毫秒的两条切开）。真正要守的两条：

1. 首页与「加载更早」用**同一个** `since`。`since` 由前端在切筛选时算一次、之后沿用，
   否则翻着翻着下界往前滑，页与页之间会出现缝隙或重复；
2. 拼接时按 `id` 去重。游标本身不会给重复行，但「游标所在行刚被 2000 条裁剪掉」这种边界下，
   子查询给 `NULL` → 空页（不回退第一页），前端保留旧行时仍值得一层去重兜底。

`id` 是全局唯一的（`lumen_core::new_id()`），不按插件分段，所以游标可以跨插件边界使用；
反过来如果哪天把它改成「插件内自增」，这个接口的翻页会立刻出错——这是它最脆的一处依赖。

### 页面

`/logs`（`web/src/pages/plugins/LogsPage.tsx`）就是这张聚合轴的界面：

- 顶部四张计数卡（`.logs-card`）来自 `levels`，点一张卡片把阈值切到那一级（再点一次回到全部级别）；
- 「按插件」（`.logs-plugin-pill`）来自 `plugins`，一行就是一只插件：`名字 + total + warn n + error n`，
  点一行把 `plugin` 过滤加上，右侧出现「取消只看」。用了插件过滤后这一条只剩选中的插件——
  这是刻意的：想看别的插件先取消，而不是在「已过滤的榜」里找；
- 下方是合并表（时间 / 插件 / 级别 / 消息 / 会话），级别阈值与时间范围（1 小时 / 24 小时 / 7 天 / 全部）
  各有 chip，底部「加载更早」按 `beforeId` 追加；
- 状态写在 URL 里（`?level=&range=&plugin=`，默认值不落键），用 `history.replaceState` 写回——
  刷新、收藏、贴给别人都能还原同一个视图，但切筛选不会在浏览器里堆出一串历史；`popstate` 时从 URL 反读；
- 空态分开说话：窗口里有日志但被筛掉 → 「没有符合条件的日志」+ 一句「这些都被当前筛选挡住了」+ 「清掉筛选」；
  窗口里本来就没有 → 「这个时间窗里所有插件都还没写过日志」。只留白会让人以为页面坏了。

### 为什么是 `LIKE` 而不是 FTS5

早期这一节写的是「不做服务端模糊搜索」，理由是「十几万行全表扫 + 中文分词」。真做下去之后
前半句被实测推翻了（见下面「[按内容搜索](#按内容搜索)」里的毫秒数），后半句仍然成立，
所以结论从「不做」改成了「做，但只做 `LIKE`」：搜索词走 `message LIKE '%x%' ESCAPE '\'`，
**不建 FTS5 表**。为什么不建，那一节里有完整的账。

### 存储与测试

```rust
pub struct AggregateLogFilter {
    pub session_id: Option<String>,   // None 或空白 = 全部会话
    pub min_level: Option<LogLevel>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub plugins: Option<Vec<String>>,   // None 或空 = 全部插件
    pub limit: i64,
    pub before_id: Option<String>,
}

impl Store {
    pub async fn list_aggregate_logs(&self, filter: &AggregateLogFilter) -> Result<Vec<AggregateLogEntry>>;
    pub async fn aggregate_log_plugins(&self, filter: &AggregateLogFilter) -> Result<Vec<PluginLogTally>>;
    pub async fn aggregate_log_levels(&self, filter: &AggregateLogFilter) -> Result<PluginLogLevelCounts>;
}
```

`plugins` 用 `plugin_id IN (SELECT value FROM json_each(?))` 绑定（一份 JSON 数组参数，
不用为每个 id 拼一个占位符），`?` 为 `NULL` 时条件整体放空——所以三条 SQL 都是**静态字面量**，
没有字符串拼装。

单测（都在 `#[cfg(test)]` 里，`tests/` 目录不动）：store 侧
`aggregate_merges_plugins_in_one_at_id_order`（跨插件合并、同毫秒两条都在、逐页拼接与一次取完一致）、
`plugins_filter_narrows_the_set_and_empty_means_all`、`tally_counts_warn_and_error_and_levels_ignore_the_threshold`；
api 侧 `aggregate_reuses_the_same_level_and_window_errors`、`aggregate_plugin_csv_is_split_deduped_and_empty_means_all`。
冒烟在 `scripts/smoke.sh` 的「插件日志」段，`logdemo` 被清空**之前**验三项：聚合端点的默认形状、
`plugin=logdemo` 生效、非法级别 400 且文案点名可选值。

## 按内容搜索

结构化筛选回答「谁、哪一级、什么时候」，回答不了「那条把 64KB 上限撞破的日志里到底写了什么」。
所以 `/logs` 与 `{id}/logs` 都多了一个 `search`，CLI 上是 `--grep`：一个**按消息内容**的子串过滤，
和级别、时间窗、会话、插件集合是 AND 关系。

### 口径

- **子串，不是分词**：`search=kv 写入` 命中 `错误：kv 写入被拒`。匹配对象只有 `message` 一列，
  不看插件名、不看会话标题。
- **大小写不敏感**（ASCII）：`KV` 与 `kv` 命中同一批。这不是我们加的 `LOWER()`，而是 SQLite `LIKE`
  自带的 ASCII 折叠——好处是不用为搜索付出索引/函数调用，代价是它只折叠 ASCII，
  中文、日文、土耳其语 `İ` 都不折叠。日志里真正会需要「忽略大小写」的只有英文标识符与
  `ERROR`/`Error` 这种写法，所以够用；真要 Unicode 折叠，得换成 `LOWER(message) LIKE ...`，
  那等于放弃以后给 `message` 建任何索引的可能。
- **`%`、`_`、`\` 按字面**：用户输入永远当「文本」而不是「模式」。`search=%` 找的是「消息里真的
  有个百分号」，不是「任何消息」。实现上是 `like_pattern()` 单遍扫描转义三个字符，再交给
  `... LIKE ?N ESCAPE '\'`——占位符仍是静态的，SQL 里没有一个字节来自用户输入。
  这条不是洁癖：日志里 `50%`、`kv_read_ms`、Windows 路径 `C:\temp` 都是常见文本，
  不转义的话「搜 `50%` 会返回全部日志」这种坑会一路滑到线上。
- **空串 / 纯空白 = 不过滤**：`search=` 与不传 `search` 完全等价（不留一个「匹配空串」的行为，
  否则每条日志都命中，`total` 变成 `levels` 的和，页面看不出区别但语义已经错了）。
  两侧空白先 trim：`search=  kv ` 与 `search=kv` 同义。
- **上限 200 个字符（`PLUGIN_LOG_SEARCH_MAX`），超了截断而不报错**：搜索框里粘一整段
  stack trace 是常态，为此回 400 只会让人以为接口坏了。截断后响应里 `search` 回显**真正生效**的
  那 200 字，`searchTruncated: true` 告诉页面「你看到的不是全部词」。CLI 同样在标题下打一行
  `内容筛选：…（已截断到 200 字符）`。
- **`search` 与其它筛选 AND**，翻页时跟着 `beforeId` 一起走：第 2 页必须用同一个搜索词，
  否则页与页之间会出现重复或缝隙——和 `since` 是同一条理由。

### 谁吃 `search`、谁不吃（和 `level` 一样不对称）

| 方法 | 吃 `search` 吗 | 为什么 |
| --- | --- | --- |
| `list_plugin_logs_filtered` / `list_aggregate_logs` | 吃 | 明细表本身 |
| `count_plugin_logs_filtered`（单插件 `total`） | 吃 | `total` 回答「当前筛选下多少条」，不吃搜索词就会在翻页时突然涨回去 |
| `aggregate_log_plugins`（聚合 `plugins` 榜） | 吃 | 榜要回答「**在这个筛选下**谁在刷错」，不吃的话「命中 2 条」下面会列着 12 条的插件合计 |
| `aggregate_log_levels`（四张等级卡） | **不吃** | 卡片是「这个时间窗里各有多少条」的地基；跟着搜索词走会在打字时跳成 `1/0/0/0`，人需要的是「放宽到全部级别还有多少」这个参照 |
| `plugin_log_levels`（单插件 `levels`） | **不吃** | 同上，它与阈值一起被忽略，页面才能标「≥ warn（3）」 |

页面在搜索框下面写了一行小字说明这件事（「上面四张卡不跟着搜索词走」），
不然「搜完发现 info 卡还是 27」会被当成 bug。

### 为什么不用 FTS5

`LIKE '%x%'` 在 SQLite 上确实是全表扫描，前导通配符用不上索引。但把账算在三件具体的事上，
FTS5 依然不划算：

1. **词表要维护**。FTS5 默认 `unicode61` 分词器对中文是按「连续汉字串」切，`kv写入被拒` 会被切成
   一个词，搜 `写入` 一条都搜不到；要用 `trigram` 才能做子串匹配，那等于把原文再存三份。
   要真做好，得自建词表 + 分词器（`simple`/`icu`），而这份词表要跟着插件的日志文案变化维护——
   日志文案是插件的自由文本，今天加一句中文、明天加一句带下划线的标识符，词表永远追不上。
2. **写放大**。日志是**热写**路径：每插件 2000 条上限，满了就删最旧、写最新（`insert_plugin_log`
   在一个事务里做）。加一张 FTS5 表意味着每次插入多一次索引写、每次裁剪多一次索引删，
   而这张表的写入频率比仓库里任何业务表都高（插件每打一行日志就写一次）。用 2000 条/插件的
   上限去换热写路径上的一次额外 B-tree 更新，方向反了。
3. **实测：单插件亚毫秒，聚合几十毫秒**。在这个仓库的机器上（`cargo test --release`，`like_scan_timing`，
   一只插件塞满 2000 条、62 只陪跑凑出 128000 行的聚合最坏情况，每项跑 10 次取最快）：

   | 查询 | 行数 | 最快一次 |
   | --- | --- | --- |
   | 单插件明细 `list_plugin_logs_filtered`（一只插件塞满上限） | 2000 | **0.93 ms** |
   | 单插件 `total`（`count_plugin_logs_filtered`） | 2000 | 0.84 ms |
   | 聚合明细，全时间窗（最坏情况） | 128000 | **76.6 ms** |
   | 聚合 `plugins` 榜（`aggregate_log_plugins`） | 128000 | 50.4 ms |
   | 聚合明细，近 3 天 | ≈13700 | 31.2 ms |
   | 聚合明细，近 1 天（页面默认窗口） | ≈4570 | **18.1 ms** |

   结论要分开念，别拿第一行去替第二行背书：

   - **单插件**（`/plugins/{id}/logs?search=`、CLI `--grep`）是亚毫秒，扫描面被
     「一只插件最多 2000 条」硬钉死，无论仓库里有多少插件都不会变慢——这是最常走的那条路；
   - **聚合**（`/logs?search=`）是**十几到几十毫秒**，不是几毫秒。128000 行全时间窗 76.6 ms、
     默认的近 1 天窗 18.1 ms；`plugins` 榜是另一次扫描（50.4 ms），聚合端点里三次查询
     （明细 / `levels` / `plugins`）目前是**串行** `await` 的，所以最坏情况是三者相加。
     这条比单插件贵一个数量级，原因是它没有
     `plugin_id` 上的等值前缀，只能顺着 `at` 索引倒着走、边走边 `LIKE`，命中率低时要一直在走。
   - 这笔钱在这个页面上是值得的：聚合页是**人主动打开、主动打字**的界面，250ms 防抖之后
     每次查询预算本来就是「一次网络往返 + 一次渲染」的量级，76ms 落在预算内；
     而真拿 FTS5 换这 76ms，付的是热写路径上的索引写、一张跟着裁剪同步删除的影子表、
     一套中文分不开的词表。**如果哪天聚合搜索真的成了瓶颈**（比如日志不再按插件裁剪、
     或者插件数上到几百），该换的是 FTS5 的 `trigram` 分词器（它是为子串匹配设计的，
     不是 `unicode61`），而不是现在先把复杂度买进来。

### 接口与页面

- `GET /api/plugins/{id}/logs?...&search=` 与 `GET /api/plugins/logs?...&search=`，两者共用
  `normalize_log_search()` 与 `like_pattern()`，响应都回显 `search` / `searchTruncated`；
- CLI：`lumen plugin logs <id> --grep <text>`（追加在 `--before-id` 之后，`--grep` 缺省等于不筛）；
- `GET /api/plugins/logs/export?session=&...&format=csv|json` 把**同一套筛选**的结果导成附件（CSV：UTF-8 BOM + CRLF + RFC4180 转义；JSON：带 `exportedAt`/`filters`/`count`/`hasMore`）；`session=` 与列表页「按会话收窄」打的是同一个 `normalize_session()`、同一条 `session_id = ?`，不是前端先查会话再过滤——导出与前缀筛选同源，导出的行集合就是页面选中该会话时看到的那批；页面上的「导出」按钮还没接，接的时候只调前端纯函数 `aggregateLogsExportUrl(format, options)` 拿 URL，交给 `window.location.assign()` 或 `<a download>`——不在前端 `fetch` 再拼 `Blob`，那是白拷贝一遍；
- 页面：两个搜索框，同一个 `SEARCH_DEBOUNCE`（250ms）与同一套交互：
  - 聚合页 `/logs` 的筛选行最左边（`aria-label="按消息内容搜索"`），输入落进地址栏 `?q=`
    （`history.replaceState`，不堆历史），与 `?level=&range=&plugin=` 共存、`popstate` 时一起还原；
  - 插件详情页的日志卡工具栏（`aria-label="按消息内容搜索插件日志"`），输入落进 `?logSearch=`
    （键名与 `?q=` 分开，两页的链接互不覆盖），与 `?logLevel=&logRange=`、会话下拉共存；
  - 两处都是「回车立刻发请求、清空按钮不走防抖」，右侧清空按钮同时清掉输入框与生效词；
    搜索态下空态文案会点名「`「q」`」，并区分「被筛选挡住」与「这个插件没写过日志」。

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
  后面的「插件日志」段仍覆盖 `logdemo` 的落库、汇总、CLI 与清空，并**在 DELETE 之前**加三项：
  `?level=warn` 只回 `warn`/`error`、非法 `level` 是 400 且文案点名可选值、
  `since=<刚才那条 warn 的时间>` 让 `total >= 1` 而 `until=<同一时间之前>` 让它为 0（时间窗真的生效）；
- 新增的过滤单测在 `crates/lumen-store/src/plugin_logs.rs` 与
  `crates/lumen-api/src/routes/plugins.rs` 的 `#[cfg(test)]` 里（`tests/` 目录是别人的既有文件）：
  store 侧 `level_ordering_and_parsing`、`min_level_is_a_threshold_and_levels_ignore_the_filter`、
  `since_and_until_bound_the_window_inclusively`、`before_id_paging_neither_duplicates_nor_skips`；
  api 侧 `unknown_level_is_400_and_names_the_choices`、`non_rfc3339_bounds_are_400_and_the_window_must_be_ordered`。
- 搜索的测试（同两个 `#[cfg(test)]` 模块）：
  - `like_pattern_escapes_wildcards`：`50%` → `%50\%%`、`a_b` → `%a\_b%`、`c:\temp` → `%c:\\temp%`，
    空串 → `%%`；顺带盯 `normalize_log_search` 的 trim / 空白 / 200 字截断（按 `char` 数，不是字节）；
  - `search_escapes_wildcards_and_ignores_ascii_case`：库里有 `5000 requests` / `50% off` / `axb` /
    `a_b` / `Timeout 连接超时` / `TIMEOUT 再一次`，搜 `50%` 只回 `50% off`、搜 `a_b` 只回 `a_b`、
    搜 `timeout` 回两条、`"  超时  "` 回一条、空白回全部——**转义与大小写不敏感是同一条测试钉住的**；
  - `search_stacks_with_level_and_time_window`：搜索 + `≥ warn` + 时间窗三条 AND，
    `total` 与明细一起变，而 `plugin_log_levels` 的全量计数保持 4 条不变；
  - `aggregate_search_is_the_same_set_as_per_plugin_search`：同一批数据走「聚合一次」与
    「逐插件各查一次再并起来」，两边的 id 集合必须相等（这条是防「聚合少一个 `plugin_id` 前缀
    就多扫/少扫」的回归），并且 `aggregate_log_plugins` 吃 `search`、`aggregate_log_levels` 不吃；
  - api 侧 `search_is_trimmed_truncated_and_never_400`：trim 后两路一致、201 字截到 200 且
    `searchTruncated: true`、正好 200 字不算截断、`search` 与非法 `level` 同时出现仍报那条级别 400；
  - `like_scan_timing`（`#[ignore]`）：就是上面那张表的出数脚本，`cargo test -p lumen-store --release
    like_scan_timing -- --ignored --nocapture` 才会跑，常规测试不受它拖累。
- 冒烟在「插件日志」段、`DELETE` 之前加九项：`?search=KV`（大小写不敏感 + `search` 回显 +
  `searchTruncated: false` + `levels` 仍是全量）、`?search=%25`（`%` 按字面：`total == 0`）、
  聚合 `?search=` 只回匹配行且大小写等价、聚合 `plugins` 榜跟着搜索词收窄而 `levels` 与不带
  `search` 时逐字相同、`--grep 'kv 写入'` 命中 1 行而 `--grep '没有这段文字'` 一行不命中。
  另四项是导出：缺省 CSV 的 `content-type` 含 `text/csv` 且正文以 UTF-8 BOM 开头、CSV 第一行是 `at,plugin,level,session,message`、`?format=json` 有 `exportedAt`/`count`/`hasMore`/`items` 且**没有** `levels`/`plugins` 视图、`?format=xml` 是 400 且 `code == "bad_request"`。
  0.72.0 又加三项，钉住「导出补上会话维度」：`--session` 只导出该会话的两行之一（HTTP CSV 与 CLI stdout 各一次断言），以及不带 `session` 的导出仍含两个会话的行。
- 会话筛选的回归：store 侧 `aggregate_session_filter_keeps_only_that_session`（同一插件两条日志分属两个会话，`session=` 只拿到一条，且 `levels`/`plugins` tally/导出三条路一起收窄）、`aggregate_blank_session_equals_no_session`（空串/空格/制表符等于不筛）；api 侧 `aggregate_session_is_trimmed_capped_and_never_404s`（trim、64 字符上限、未知会话不是 400）；cli 侧 `session_filter_parses_trims_and_is_capped`（`--session` 进 clap、进过滤器、超长退出码 2）。

## 7. 已知边界

- **只收 `host_call("log")`**：插件进程的 stdout / stderr 不进这张表（wasm 里本来也没有 stdout），
  宿主自己的 `tracing` 也是另一条线；
- **等级过滤是阈值**：只有「≥ 级别」，没有「只看 warn（不含 error）」这种区间语义；
  真要区间得同时给 `minLevel`/`maxLevel`，目前没这需求；
- **`at` 的字典序 = 时间序是个前提**：它依赖 `time::now_iso()` 的定长 UTC 毫秒格式，
  与 `since`/`until` 归一后的形状一致；改写入格式（带偏移、不带毫秒）会让时间窗比较失真，
  见 `FILTER_WHERE` 的注释；
- **`since` 只收严格 RFC3339**（`2026-11-30T00:00:00.000Z`，带 `Z` 或时区偏移；不认
  `2026-11-30` 这种纯日期，和 audit 的 `since` 不同），非法输入是 400 而不是静默忽略；
- **`session_id` 只在工具调用里可靠**：宿主在 `call_tool_in` 收到 `ToolContext.session_id` 时填入；
  插件加载 / 卸载、hook、`lumen plugin run-command` 这类没有回合的路径仍写 `NULL`，
  这些行只在「全部会话」下出现；
- **清空不可撤销**：日志不是账本，删掉不补写——所以界面走二次确认，接口本身不做软删；
- **清空不按会话收窄**：`DELETE` 删的是整个插件的日志；界面上选中会话时确认框会明确提示这一点。
- **导出与前缀筛选同源**：导出端、聚合列表端、单插件端与 CLI 的会话条件最终都是存储层 `normalize_session()` + `FILTER_WHERE`/`AGGREGATE_WHERE` 里的 `session_id = ?`；`session` 空白等于不筛，trim 后超过 64 字符是 400 / 退出码 2。**会话不存在不报错**：日志是历史事实，会话删了、归档了，按 id 仍然要能查、能导（0 行不等于错误）。
- **导出上限 5000 行、而且不续传**：`GET /api/plugins/logs/export` 一次最多给 5000 行（`limit` 只能往小里给，超过按 5000），被截断时响应头带 `x-lumen-truncated: 1`；它给的是「当前筛选下最新的一批」快照，**不接 `beforeId`**（传了忽略），所以导不出完整历史、也不和页面的「加载更早」共享游标——要更早的档案得把 `since`/`until` 窗口挪过去再导一次。
- **单卡与聚合页共用同一套搜索口径**：两个搜索框（聚合页 `aria-label="按消息内容搜索"`、
  插件详情页 `aria-label="按消息内容搜索插件日志"`）打的是同一个 `normalize_log_search()`；
  `levels`（聚合页四张卡、单卡级别下拉里的数字）**不吃** `search`，明细与聚合 `plugins` 榜**吃**——
  所以搜不到东西时计数仍在原处，页面据此把「这插件真没写过日志」与「都被筛掉了」分开说。
- **搜索是 ASCII 折叠**：`LIKE` 只折叠 ASCII 的大小写，`Ä`/`ä`、`İ`/`i` 不折叠，中文没有大小写问题；
  要 Unicode 折叠就得换成 `LOWER(message) LIKE LOWER(?)`，代价是再也用不上任何索引。

## 0.72.0：导出补上会话维度

- `GET /api/plugins/logs/export?session=<id>` 与 `GET /api/plugins/logs?session=<id>` 接受会话筛选；参数名在聚合/导出两端统一叫 `session`（单插件端仍是 `sessionId`），CLI 是 `lumen plugin logs-export --session <id>`，`--all` 的每一窗都带着它。
- 存储层只是把 `AggregateLogFilter` 已有的 `session_id` 归一后绑进 `AGGREGATE_WHERE`，不另写 SQL：列表、导出、tally、四张计数卡共用同一个条件，所以「选中会话」时明细与计数不会各说各话。
- **不存在的会话不是错误**：删除/归档的会话仍可按 id 查历史，查不到就是 0 行；接口不为此返回 404。

## 0.62.0：两个页面共用一套筛选器，日志可导出

- `web/src/pages/plugins/LogFilters.tsx` 把「级别 chip / 级别下拉 / 时间窗 chip / 搜索框」抽成零件 + 复合件，
  `/logs` 用复合件（带 `extra` 槽），插件详情页日志卡按原顺序用零件拼。**两页的类名、`aria-label`、URL 键
  （`?q=` 与 `?logSearch=`）、`data-active` 写法都按现状保留**——这是一次「看起来毫无变化」的重构。
- 导出：`GET /api/plugins/logs/export?format=csv|json`（同一套筛选、上限 5000、`x-lumen-truncated`、不接
  `beforeId`），页面按钮在筛选条右侧的 `log-filters-extra` 槽里，走 `aggregateLogsExportUrl()` 直接下载。
