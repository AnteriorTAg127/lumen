# 统一审批与授权日志（approval ledger）

0.33.0 起，工具调用审批与插件能力授权写进同一本账：`approval_events`。
目标是回答一句以前答不上来的话——**谁在什么时候批准、拒绝、授予或撤销了什么**。

## 为什么要合

在此之前有两套互不相干的东西：

1. **工具审批**：`crates/lumen-agent/src/turn.rs` 的 `needs_approval` 判定后弹窗，
   用户点「允许 / 总是允许 / 拒绝」，决定只存在于 `ApprovalHub` 的内存里。
   回合结束、进程重启，什么都查不到。
2. **插件授权**：`plugin_grant_events` 表只有 `grant` / `revoke` / `auto`，
   回答不了「同一天里那个被拒绝的 shell 调用是谁点的」。

两套日志的字段形状几乎一样（时间、对象、动作、备注），分开存只是历史原因。
合成一张表之后，一个筛选框、一个 CLI、一个页面就能同时看到两类动作。

## 一个表，两类来源

迁移 v9（`crates/lumen-store/src/migrate_v9.rs`）只新增一张表：

```sql
CREATE TABLE approval_events (
    id         INTEGER PRIMARY KEY,
    kind       TEXT NOT NULL CHECK (kind IN ('tool','plugin')),
    subject    TEXT NOT NULL,
    action     TEXT NOT NULL CHECK (action IN ('allow','deny','always','grant','revoke','auto')),
    actor      TEXT NOT NULL DEFAULT 'user',
    at         TEXT NOT NULL,
    session_id TEXT,
    note       TEXT,
    meta       TEXT
);
```

字段语义：

| 字段 | 含义 |
| --- | --- |
| `kind` | `tool`（工具审批）或 `plugin`（插件能力授权） |
| `subject` | 工具名；插件为 `<pluginId>:<capability>` |
| `action` | 工具：`allow` / `deny` / `always`；插件：`grant` / `revoke` / `auto` |
| `actor` | 当前只有 `user` 与 `system`（`auto` 默认授予记 `system`） |
| `at` | ISO-8601 UTC，写入时取 `time::now_iso()` |
| `session_id` | 工具审批所属会话；插件授权为空 |
| `note` | 给人看的一句话：「允许一次」「页面授权」「默认授予」等 |
| `meta` | JSON 字符串：`tool` / `callId` / `approvalId` / `pluginId` / `capability` 等 |

索引：`(kind, id DESC)`、`(session_id, id DESC)`、`(at DESC)`。
不开外键：会话和插件都可能被删，但「当时发生过什么」不该跟着消失。
不写触发器：写入点只有两处，都在 Rust 里显式调用，读代码就能数清。

## 写入点

### 工具审批（`kind='tool'`）

`turn.rs` 在 `ApprovalHub::wait` 拿到决定、发出 `ApprovalResolved` 之后写一条，
**一次审批恰好一条**：

| 决定 | `action` | `note` |
| --- | --- | --- |
| 允许一次 | `allow` | 允许一次 |
| 总是允许 | `always` | 总是允许（本会话后续不再询问） |
| 拒绝 | `deny` | 拒绝（含审批超时或主动停止） |

`ApprovalHub` 把超时和「停止回合」都落成 `Deny`，所以备注里点明这一点，
避免把超时误读成用户明确点了拒绝。

写库用 `.await`，不丢进 `tokio::spawn`：审计要可靠，回合主链路等这一次写入。
但写失败只 `tracing::warn!`，不影响正在进行的工具调用——账本坏了不该让用户的操作失败。

### 插件授权（`kind='plugin'`）

`crates/lumen-api/src/plugin_grants.rs` 的 `StoreGrants`：

- `set_grant` 在状态**真的变化**时写一条 `grant` / `revoke`；
- `granted()` 的自动补授权写一条 `auto`，`actor='system'`。

旧表 `plugin_grant_events` **保留不动**，这里只写一条镜像：
`GET /api/plugins/{id}/grants/events`、前端插件页和 scripts/e2e-web 都在读旧表，
搬历史会同时改三处契约，收益却只是少一张表。代价是同一个动作在两张表里各有一行，
所以文档和代码都明确：**旧表是授权历史的权威来源，新表是统一视图的镜像**。
历史数据不迁移：升级后新表从空开始，旧事件仍可在插件详情里看。

`note` 把旧表的短标记翻成中文：`api` → 页面授权，`cli` → CLI 授权，
`auto` → 默认授予；不认识的来源原样保留。

## 保留策略

只保留最近 **5000** 条。`Store::record_audit` 在同一个事务里 INSERT 后执行：

```sql
DELETE FROM approval_events
WHERE id NOT IN (SELECT id FROM approval_events ORDER BY id DESC LIMIT 5000);
```

理由：

- Lumen 是本地单机工具，账本不是合规归档，不需要无限增长；
- 5000 条足够覆盖「上周谁批准过这个工具」的考古半径；
- 按 id 裁旧比按时间裁稳定（同一毫秒的多条不会因为排序抖动被误删）。

没有 HTTP 接口能触发裁剪，也没有删除或修改端点：**审计不可改**。
需要更长的历史时，自行备份 SQLite 文件，而不是调大这个常量。

## 只读接口

`GET /api/audit?kind=&subject=&sessionId=&limit=`

- `kind`：`tool` / `plugin`，其它值 400；
- `subject`：精确匹配工具名或 `<pluginId>:<capability>`；
- `sessionId`：工具审批的会话过滤；
- `limit`：默认 100，上限 500，按 `id DESC` 倒序。

返回 `ApprovalEvent` 数组，字段与库一致（camelCase）。
`openapi.rs` 已登记，`crates/lumen-api/tests/openapi.rs` 的 op / path 计数同步 +1。

## CLI

```bash
lumen audit                     # 最近 50 条
lumen audit --kind tool         # 只看工具审批
lumen audit --limit 200 --json  # 脚本消费
```

人读格式一行一条：`时间 · 类型 · 对象 · 动作 · 备注`。
时间按库里的 ISO-8601 UTC 原样打印，脚本按字符串前缀筛日期即可。

## 前端

`/audit` 页（`web/src/pages/audit/AuditPage.tsx`）：

- 顶部 kind chip（全部 / 工具 / 插件）+ 会话输入框；
- 列表六列：时间、类型、动作徽标、对象、会话、备注；
- 动作颜色：`allow` 绿、`deny` 红、`always` 蓝，`grant` / `revoke` / `auto` 灰；
- 空态：「还没有记录：工具审批与插件授权会出现在这里」；
- 「加载更多」每次 +100，上限 500。

侧栏入口在「回合轨迹」之后，图标 `ScrollText`。

## 测试

- `crates/lumen-store/tests/audit.rs`：写入与倒序、按 kind 过滤、按会话过滤、
  裁剪逻辑（用 3 条验证，不真写 5000 条）；
- `crates/lumen-agent/tests/`：拒绝一次工具调用后能查到 `kind=tool, action=deny`；
- `crates/lumen-api/tests/`：`GET /api/audit` 的 kind / sessionId 过滤；
- `scripts/smoke.sh`：初始为空、插件授权后能查到 `grant`、`?kind=plugin` 生效。

## 回滚

迁移只加表，回滚不需要改数据：

1. 删掉 `approval_events` 表与三个索引；
2. `PRAGMA user_version = 8`；
3. 旧版本代码照常读 `plugin_grant_events`，授权状态不受影响。

新表写失败时旧表已经提交，所以「先旧后新」的写入顺序保证降级不丢授权。