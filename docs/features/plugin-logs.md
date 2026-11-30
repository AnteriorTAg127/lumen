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
- **`session_id` 可空**：目前宿主在 `dispatch` 里拿不到触发它的回合，写 `NULL`。列先留着，
  以后把 `ToolContext.session_id` 透到 `HostState` 就能填上，不用再迁移一次。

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

impl Store {
    pub async fn insert_plugin_log(&self, entry: PluginLogEntry) -> Result<PluginLogEntry>;
    pub async fn list_plugin_logs(&self, plugin_id: &str, limit: i64) -> Result<Vec<PluginLogEntry>>;
    pub async fn count_plugin_logs(&self, plugin_id: &str) -> Result<i64>;
    pub async fn prune_plugin_logs(&self, keep_per_plugin: i64) -> Result<usize>;
    pub async fn clear_plugin_logs(&self, plugin_id: &str) -> Result<usize>;
    pub async fn plugin_log_counts(&self) -> Result<BTreeMap<String, usize>>;
}
```

- `list_plugin_logs` 把 `limit` 夹到 `1..=500`（`PLUGIN_LOG_PAGE_MAX`），排序 `ORDER BY at DESC, id DESC`；
- `prune_plugin_logs(keep)` 是给运维/测试用的**全局**裁剪：按插件逐个删到最近 `keep` 条，返回删掉的行数；
  `keep <= 0` 表示清空全部。日常写入不需要它——单插件的 2000 上限由写入事务自己维持；
- `plugin_log_counts` 一次 `GROUP BY plugin_id` 给出每个插件的条数，列表页不用逐个插件再查。

## 5. HTTP / CLI / 前端

| 面 | 入口 | 说明 |
| --- | --- | --- |
| 查询 | `GET /api/plugins/{id}/logs?limit=` | `{id, entries, total}`；`limit` 默认 200、夹到 1–500，`total` 不受 `limit` 影响 |
| 清空 | `DELETE /api/plugins/{id}/logs` | `{id, removed}`；删了不补写 |
| 汇总 | `GET /api/plugins/log-counts` | `{counts:{pluginId:n}}`，没有日志的插件不出现 |
| 终端 | `lumen plugin logs <id> [--limit N] [--json] [--clear]` | 与接口同一份数据；`--clear` 清空并打印条数 |
| 页面 | 插件详情 →「日志」卡（`web/src/pages/plugins/PluginLogs.tsx`） | 全部 / 警告 / 错误 三档筛选，最多 200 行，`at` 只显示时分秒，`data-level` 上色 |

字段形状见 [`docs/API.md`](../API.md) 的「插件运行日志」表。CLI 输出形如：

```
hello 的日志（显示 3 / 共 12 条，新 → 旧）
2026-11-30T08:01:02.123Z  warn   hello：kv 写入被拒：value 超过 64 KB 上限
```

## 6. 测试与冒烟

- `crates/lumen-store/tests/plugin_logs.rs`：写入与读取顺序、`limit` 夹取、每插件 2000 上限裁剪、
  `clear` 只清自己、`prune` + `counts`；
- `crates/lumen-plugins/tests/host.rs::log_host_call_persists_a_row`：跑一个转发参数的 WAT 插件，
  验证等级归一（`WARN` → `warn`、`fatal` → `info`）与 2500 字中文消息截到 2000 字符；
- `crates/lumen-api/tests/plugin_logs.rs`：列表 / 清空 / 汇总的形状，未知插件 404；
- `scripts/smoke.sh` 的「插件日志」段：`logdemo` 插件调一次 `log` → `/logs` 有记录 → `log-counts` 含该 id
  → CLI 读得到 → `DELETE /logs` 后为空。

## 7. 已知边界

- **只收 `host_call("log")`**：插件进程的 stdout / stderr 不进这张表（wasm 里本来也没有 stdout），
  宿主自己的 `tracing` 也是另一条线；
- **没有按等级过滤的服务端参数**：`limit` 之后在客户端筛（一页 200 行足够），
  真需要「只看 error」的游标分页再给查询串加 `level`；
- **`session_id` 目前恒为 `NULL`**：等 `HostState` 能拿到当前回合再填；
- **清空不可撤销**：日志不是账本，删掉不补写——所以界面走二次确认，接口本身不做软删。