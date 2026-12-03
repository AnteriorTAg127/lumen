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

`GET /api/audit?kind=&subject=&sessionId=&since=&limit=`

- `kind`：`tool` / `plugin`，其它值 400；
- `subject`：精确匹配工具名或 `<pluginId>:<capability>`；
- `sessionId`：工具审批的会话过滤；
- `since`：时间下界，RFC3339 或 `YYYY-MM-DD`；SQL 里是 `at >= ?`；
- `limit`：默认 100，上限 500，按 `id DESC` 倒序。

返回 `ApprovalEvent` 数组，字段与库一致（camelCase）。
`openapi.rs` 已登记，`crates/lumen-api/tests/openapi.rs` 的 op / path 计数同步 +1。

## 一行记录怎么读

数组里的每一项仍是 `ApprovalEvent`，但直接读 `meta` 只是一串 JSON。0.36.0 起每项多两个
**只读派生字段**，原始 `meta` 一个字节都不改：

- `sessionTitle`：`LEFT JOIN sessions` 得到的会话标题。会话还在时是标题，会话被删或本来
  就没有会话时是 `null`；`sessionId` 本身不受影响，历史仍在。
- `metaView`：`AuditMetaView`，把 `meta` 里认识的键翻成字段：

| 字段 | 来源键 | 规则 |
| --- | --- | --- |
| `tool` / `callId` / `mode` / `approvalId` | 同名键 | 只接受字符串；类型不对进 `rawKeys` |
| `capability` / `pluginId` | 同名键 | 插件授权的对象与能力 |
| `grantedAtNote` | `source` | `api` → 页面授权，`cli` → CLI 授权，`auto` → 默认授予，其它原样 |
| `argumentsPreview` | `arguments` 或 `argumentsBytes` | 有 `arguments` 就压成一行 JSON、超过 120 字符截断加 `…`；只有字节数时显示 `{…} N 字节`，被截断再补 `（已截断）` |
| `rawKeys` | 其余键 | 不认识的键、以及类型不对的已知键，排序后保留，**不丢弃** |
| `rawInvalid` | — | `meta` 不是 JSON 对象（含解析失败）时为 `true`，此时其它字段为空，原始串仍可读 |

前端只在展开一行时才显示原始 JSON：`kind=tool` 读成「工具 `shell` · 参数 `{…}`」，
`kind=plugin` 读成「能力 `http` · `netdemo`」；会话列优先显示标题（截断 24 字符，
`title` 给全名），没有标题才回落 `sessionId` 前 12 位。

派生放在 store 的 `AuditMetaView::from_meta`，而不是 `row_to_event` 里：列表、单条、
导出可以各自决定要不要 `metaView`，解析规则也只有一处。

## 游标分页

`GET /api/audit` 为了兼容 0.36.0 的老客户端**保持数组形状**（只是每项多了上面两个字段）。
真分页走新接口：

`GET /api/audit/page?kind=&action=&subject=&sessionId=&since=&limit=&cursor=`

- 过滤参数与 `/api/audit` 同一套，另加 `action`（`allow` / `deny` / …，用于「只看被拒绝」）；
- `cursor` 是上一页最后一条的 `id`，不传表示第一页；
- `limit` 默认 100、上限 500；
- 返回 `{ items, nextCursor, total }`：`total` 是**过滤后**的总条数，`nextCursor` 为 `null`
  表示到底。

SQL 就是「同一组 AND 再加一条严格小于」：

```sql
SELECT a.id, a.kind, a.subject, a.action, a.actor, a.at, a.session_id, s.title, a.note, a.meta
FROM approval_events a
LEFT JOIN sessions s ON s.id = a.session_id
WHERE 1 = 1
  /* AND a.kind = ? AND a.action = ? AND a.subject = ? AND a.session_id = ? AND a.at >= ? */
  AND a.id < ?                    -- 只有带 cursor 时才有这一条
ORDER BY a.id DESC
LIMIT ?;                          -- 传 limit + 1，多取一条只用来判断还有没有下一页

SELECT COUNT(*) FROM approval_events a WHERE 1 = 1 /* 同一组 AND，不含 cursor */;
```

`nextCursor` 取本页最后一条的 id（多取的第 `limit + 1` 条不返回）。证明「不重不漏」：

1. `id` 是自增主键、唯一且只增，排序键与游标键是同一个，翻页不会因为时间相同而抖动；
2. 下一页条件是 `a.id < cursor`（严格小于），上一页已返回的 id 不可能再出现，**不重**；
3. 页与页之间没有其它条件，所有 `id < 第一页首条` 的记录会按 `limit` 逐段取完，
   直到 `nextCursor = null`，**不漏**；
4. 翻页期间新写入的事件 id 更大，只会落在下次刷新的第一页之前，不会插进已翻过的页；
5. 保留策略只裁最老的记录（`id` 最小的一端）。如果翻页过程中发生了裁剪，被裁掉的是
   尚未读到的尾部，此时 `total` 会变小——这是「只保留最近 5000 条」的预期语义，不是重复。

store 测试 `cursor_pages_are_disjoint_and_complete` 用 7 条记录、`limit=3` 跑完整条链，
断言页大小为 `[3, 3, 1]`、并集正好是全部 7 个 id、且 `BTreeSet` 去重后长度不变。

## 聚合视图

列表只能一条条看，回答不了「哪个插件申请过最多授权」「哪个工具最常被拒绝」
「最近 7 天批了多少次」。聚合接口把这三个问题一次算完：

`GET /api/audit/summary?kind=&subject=&sessionId=&since=&days=`

- 过滤条件与 `GET /api/audit` 同一套（`kind` / `subject` / `sessionId` / `since` 都是可选 AND）；
- `days` 只缩**按天**窗口，默认 14、范围 1–90，不影响按对象与合计；
- `since` 也缩按天窗口，从 `since` 当天补到今天（最多 90 天）；**同时给 `since` 与 `days` 时以 `since` 为准**，`days` 被忽略；
- 返回 `{ bySubject, byDay, totals }`，字段 camelCase，与 CLI 的 `--summary --json` 同形。

三条 SQL 共用同一个 `WHERE` 片段（`audit_where` 生成，参数顺序固定）：

```sql
-- 按对象：六类动作各一列，总动作数倒序、同数按 subject 升序
SELECT subject, MAX(kind),
       SUM(CASE WHEN action = 'allow'  THEN 1 ELSE 0 END) AS allow,
       SUM(CASE WHEN action = 'deny'   THEN 1 ELSE 0 END) AS deny,
       SUM(CASE WHEN action = 'always' THEN 1 ELSE 0 END) AS always,
       SUM(CASE WHEN action = 'grant'  THEN 1 ELSE 0 END) AS grant,
       SUM(CASE WHEN action = 'revoke' THEN 1 ELSE 0 END) AS revoke,
       SUM(CASE WHEN action = 'auto'   THEN 1 ELSE 0 END) AS auto,
       MAX(at) AS last_at
FROM approval_events a
WHERE 1 = 1 /* AND a.kind = ? AND a.action = ? AND a.subject = ? AND a.session_id = ? AND a.at >= ? */
GROUP BY subject
ORDER BY COUNT(*) DESC, subject ASC
LIMIT 100;

-- 按天：先套同一组过滤，再按 UTC 日期分组
SELECT substr(at, 1, 10) AS day, COUNT(*),
       SUM(CASE WHEN action = 'deny' THEN 1 ELSE 0 END) AS deny
FROM approval_events a
WHERE 1 = 1 /* 同一组 AND 条件 */
  AND substr(a.at, 1, 10) >= ?          -- 窗口第一天
GROUP BY day
ORDER BY day ASC;

-- 合计：空集合也返回一行 0
SELECT COUNT(*),
       SUM(CASE WHEN action = 'allow' THEN 1 ELSE 0 END),
       /* deny / always / grant / revoke / auto 同理 */
       MIN(at), MAX(at)
FROM approval_events a
WHERE 1 = 1 /* 同一组 AND 条件 */;
```

`by_day` 的补 0 在 Rust 侧只做「按日期取数」：先用和 `usage::date_range` 一样的
`(0..days).rev()` 生成日期序列，再逐日 `BTreeMap::remove`，缺的填
`AuditDay { count: 0, deny: 0 }`。因此窗口内没人动作的日期也一定有一根 0 柱。

为什么在库里聚，而不是前端拉全量自己算：5000 条上限内前端确实能算，但列表接口
一次最多 500 条，算全量要翻 10 页；而「按天补 0」和「按对象排序」在 SQL/Rust
里一次成型更省事，也保证 API、CLI、页面三个入口看到的是同一套口径。

## CLI

```bash
lumen audit                          # 最近 50 条（带会话、摘要两列）
lumen audit --kind tool              # 只看工具审批
lumen audit --limit 2                # 一页 2 条，末尾打印下一页命令
lumen audit --cursor 5 --limit 2     # 接着上一页（直接抄末尾那行）
lumen audit --all                    # 按 100 条一页自动翻到底
lumen audit --total --kind plugin    # 只数条数
lumen audit --subject hello:kv --since 2026-11-30
lumen audit --limit 200 --json       # 脚本消费：完整对象 + metaView
lumen audit --summary                # 聚合：三行合计 + 前 10 个对象
lumen audit --summary --days 7 --json
```

人读格式一行一条：`时间 · 类型 · 对象 · 动作 · 会话 · 摘要 · 备注`：

```
2026-11-29T23:05:29.805Z · 工具 · shell · 拒绝 · 会话 审批日志联调会话（shell 审批 + 能力授权… · 摘要 工具 shell · {"command":"echo audit-demo"} · 备注 拒绝（含审批超时或主动停止）
2026-11-29T23:05:28.710Z · 插件 · hello:kv · 授权 · 会话 - · 摘要 能力 kv · hello · 页面授权 · 备注 页面授权
本页 2 条 · 共 6 条
下一页：lumen audit --cursor 3 --limit 2
```

会话列有标题就显示标题（截断 24 字符），没有标题回落 `sessionId` 前 12 位，都没有是 `-`。
摘要列读 `metaView`：工具是 `工具 shell · {"command":"…"}`，插件是
`能力 kv · hello · 页面授权`——来源说明取自事件的 `source`（api→页面授权、cli→CLI 授权、
auto→默认授予），与服务端 `AuditMetaView::granted_at_note` 同一套文案。

分页与计数三个开关：

| 开关 | 作用 | 互斥 |
| --- | --- | --- |
| `--cursor <id>` | 从上一页最后一条之后继续（服务端语义是 `id < cursor`） | `--total` / `--summary` |
| `--all` | 按 100 条一页翻到底，末尾打印 `共 N 条（M 页）` | `--limit` / `--total` / `--summary` |
| `--total` | 只打印 `共 N 条`，不打明细（`--json` 时是 `{"total":N}`） | `--all` / `--cursor` / `--summary` |

同时给出互斥的开关是用法错误，退出码 2（与 clap 自己的参数错误一致）：

```console
$ lumen audit --all --limit 2
✗ --all 与 --limit 不能同时用
$ echo $?
2
```

`--cursor` 只收正整数（`0` 或负数直接报错），`--limit` 0 被当成「没给」、超过 500 夹到 500。
`--json` 每项是完整 `ApprovalEvent` 平铺 + 只读的 `metaView`（与 `GET /api/audit` 的
`AuditItem` 同形，含 `sessionTitle`），提示行改走 stderr，`lumen audit --json | jq` 不会被
「下一页：…」打坏；`--all --json` 一次输出整本数组。

CLI 不自己拼 SQL：过滤条件、游标、`total` 全部经 `AuditFilter` 交给
`Store::list_audit_page`（与 `GET /api/audit/page` 同一个函数）。两套分页语义一旦分叉
（例如 `total` 该不该跟着游标缩小、超出 `limit` 时 `nextCursor` 指向谁），页面和 CLI
就会对同一本账给出不同的数——这种偏差在排障时最难查，也最容易把「账本可信」这件事弄丢。
时间按库里的 ISO-8601 UTC 原样打印，脚本按字符串前缀筛日期即可。

## 前端

`/audit` 页（`web/src/pages/audit/AuditPage.tsx`）：

- 顶部概览：总数 / 允许 / 拒绝 / 授权 / 撤销五张 KPI 卡，14 天柱状图（拒绝用红色叠一层），
  以及按对象表格；点表格行会把下面的列表过滤到该 `subject`，再点一次取消；
- kind chip（全部 / 工具 / 插件）+ 会话输入框；
- 时间预设：最近 1 小时 / 24 小时 / 7 天 / 全部，写进 `?since=`，可直接分享 `/audit?since=…`；
- 导出：JSON / CSV 两个菜单项，沿用当前类型、对象、会话与时间过滤；
- 列表六列：时间、类型、动作徽标、对象、会话、备注，行尾箭头展开详情；会话列显示标题
  （截断 24 字符，`title` 给全名），没有标题回落 `sessionId` 前 12 位；
  插件对象链到 `/plugins?plugin=<pluginId>`，工具有会话时链到 `/?session=<sessionId>`；
- 展开一行：工具读成「工具 `shell` · 参数 `{…}`」，插件读成「能力 `http` · `netdemo`」，
  需要核对时再显示原始 `meta` JSON；
- 动作颜色：`allow` 绿、`deny` 红、`always` 蓝，`grant` / `revoke` / `auto` 灰；
- 空态：「还没有记录：工具审批与插件授权会出现在这里」；
- 「只看被拒绝」快捷 chip：服务端按 `action=deny` 过滤，写进 `?action=deny`，只影响下面的列表；
- 游标分页：「加载更多」按 `nextCursor` 追加（默认每页 50，可用 `?limit=` 调），
  列表头显示「已加载 N / 共 M 条」。

侧栏入口在「回合轨迹」之后，图标 `ScrollText`。

「待确认」是另一条读路径，别和账本混着查：0.52 起 `/audit` 顶部那张卡读
`GET /api/approvals/inbox`（`counts.tool` / `counts.page` 分开数、每项带 `expiresAt` / `remainingMs`），
允许与拒绝都打 `POST /api/approvals/resolve`；0.56 删掉旧 `GET /api/approvals` 之后，
旧的读路径由 `routes::api_not_found` 回 404（不是 405），所以「接口还在、只是没数据」这种误判不会发生。

两者口径不同也是有意为之：收件箱只列**还能裁决**的，过期项不进 `items`、也不进 `counts`；
账本按 `approval_events` 记全量历史。工具审批过期后仍有 5 分钟墓碑（`TOMBSTONE_TTL = 300s`，
上限 512 条），所以「刚过期就点确认」得到的是 410 `code="gone"`，不是 404。

页面动作不一样：它的令牌与裁决事实都在 `page_action_tokens` 表里（schema v15），没有墓碑——
「已裁决」是行上的 `resolved_at`，重启后仍然成立，旧 confirm 端点因此回 410 而不是 400；
统一入口沿用既有口径（已裁决回 404 `not_found`）。收件箱里页面条目同样只列未过期未裁决的行。

## 时间范围、导出与跳转

### 时间范围

`since` 同时接受两种写法：`YYYY-MM-DD`（按 UTC 当天零点）与 RFC3339
（`2026-11-30T03:00:00Z`，带 `+08:00` 偏移也可以）。RFC3339 会归一成
UTC 毫秒精度再拼进 `at >= ?`；日期保留 `YYYY-MM-DD`，靠 `at` 的 ISO 前缀
等价于当天零点。非法值返回 400，不会静默忽略。

`since` 与 `days` 同时出现时**以 `since` 为准**：列表接口本来就不用 `days`；
聚合接口改为从 `since` 的日期补到今天（最多 90 天），`days` 不再参与。
这样直接分享 `/audit?since=2026-11-30T03:00:00Z` 时，KPI、按对象表格与按天柱状
用的是同一个时间下界，不会出现「总数按 `days`、柱子按 `since`」的错位。按天柱状
最多 90 天；`since` 比 90 天更早时，合计与按对象仍覆盖 `since` 之后的全部记录，
柱子只画最近 90 天。

前端四个预设只是 `since` 的快捷方式：`最近 1 小时` / `24 小时` / `7 天` 用
`new Date(Date.now() - ms).toISOString()`，`全部` 删除参数。页面加载时从 URL
读 `?since=`，并用 10 分钟容差反推当前预设；从 URL 直接打开
`/audit?since=2026-11-30T03:00:00Z` 会落在对应预设；超出 10 分钟容差时显示「自定义」。
切换预设用 `history.replaceState` 同步 URL，不新增历史记录。

### 导出

`GET /api/audit/export?format=json|csv` 沿用列表的全部过滤条件
（`kind` / `action` / `subject` / `sessionId` / `since`），上限是 `AUDIT_RETAIN`
（5000 条）：

- `format=json`：`{ generatedAt, filter, items }`，`filter` 回显实际使用的过滤条件，
  便于把导出文件与页面状态对上；
- `format=csv`：列为 `at,kind,subject,action,actor,sessionId,note`，行尾 CRLF、
  字段按 RFC 4180 转义；**正文以 UTF-8 BOM（`EF BB BF`）开头**，否则 Excel
  会按系统代码页打开，中文备注变乱码；
- 超过 5000 条时截断到最新 5000 条，并带响应头 `x-lumen-truncated: 1`；
  未截断时该头不出现（不是 `0`），避免调用方把「恰好 5000 条」误判成有更多；
- 其他 `format` 返回 400。

前端「导出」菜单先取 Blob，再用临时 `<a download>` 触发下载，文件名
`lumen-audit-YYYY-MM-DD.json|csv`（日期取 UTC，与响应头里的文件名一致）。截断时
页面提示「已导出 CSV：超过 5000 条，只含最近 5000 条」。

### 跳转

- `kind=plugin` 的 `subject` 形如 `netdemo:http`，取冒号前的插件 id，链到
  `/plugins?plugin=netdemo`；`/plugins` 在插件清单加载完成后按 URL 精确选中，
  插件已被卸载则退回第一个。聚合表格里的对象同样可点。
- `kind=tool` 且 `sessionId` 非空时，链到 `/?session=<id>`。聊天页的
  `useSessions` 初始化时就读 `?session=`，打开即可继续该会话；没有走
  `/traces`，因为审批发生在聊天流程里，跳到轨迹页只能看记录、不能继续对话，
  而且没有对应 trace 的会话会落到空态。页面的对象筛选仍保留
  `/audit?subject=<subject>`，点非插件对象时可回到本页过滤。

## 测试

- `crates/lumen-store/tests/audit.rs`：写入与倒序、按 kind 过滤、按会话过滤、
  裁剪逻辑（用 3 条验证，不真写 5000 条）；
- `crates/lumen-agent/tests/`：拒绝一次工具调用后能查到 `kind=tool, action=deny`；
- `crates/lumen-store/tests/audit.rs` 续：按对象聚合与排序、by_day 补 0、action 过滤同时影响 by_day；
- `crates/lumen-api/tests/`：`GET /api/audit` 的 kind / sessionId / since 过滤；
  `GET /api/audit/summary` 字段齐全且 since 覆盖 days；`/api/audit/export` 的 BOM、
  CRLF、JSON 形状、过滤条件回显与 400；
- `scripts/e2e-web.sh`：真实授权 grant → revoke → grant 播种三条事件，并核对列表与聚合；
  `scripts/e2e-web.mjs` 的 `audit-page` 组验证预设、URL、表格筛选、跳转与下载；
- `scripts/smoke.sh`：初始为空、插件授权后能查到 `grant`、`?kind=plugin` 生效。

## 回滚

迁移只加表，回滚不需要改数据：

1. 删掉 `approval_events` 表与三个索引；
2. `PRAGMA user_version = 8`；
3. 旧版本代码照常读 `plugin_grant_events`，授权状态不受影响。

新表写失败时旧表已经提交，所以「先旧后新」的写入顺序保证降级不丢授权。

## 批量裁决为什么不整体失败

`POST /api/approvals/resolve-batch` 固定回 200，单条结果放在 `results[]`。这不是「错误被吞掉」：
每条裁决各写一笔审计、各消费一张一次性令牌，本来就没有跨条事务；把「第 3 条已过期」升级成整批 410，
会让另外 49 条已经落账的成功对外显示失败，前端重试一次又变 `not_found`——账本与 UI 对不上。
所以整批只在「请求本身不成立」时 400（`ids` 空 / >200 条 / `note` 配 allow / 含 `pa_` 的 `scope=always`）。
单条入口对最后一类是同一条语义：`pa_` 令牌带 `scope=always` 直接 400，且校验发生在取令牌之前，被拒
的请求不留痕迹、令牌随后仍能用 `once` 裁决——页面动作没有回合上下文，`always` 落不成可复用的授权。
单条的失败口径原样保留在 `results[].code`：`not_found`（没了或已被别人裁决）、`gone`（过期，墓碑还在）、
`bad_request`、`internal`，与单条入口逐字一致。审计也是逐条写的：同批里成功的行有 `allow` / `deny` 事件，
失败的行没有事件——账本不撒谎，部分成功不需要额外记账。
