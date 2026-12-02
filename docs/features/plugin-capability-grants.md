# 插件能力的持久化授权闸门

> 对应 DSH 的 permission approval 模型：**能力由清单声明，是否生效由用户的授权决定**。

## 1. 要解决的缺口

0.32.0 之前，能力的确认只发生在**安装期**：

- 市场安装时，条目里带 `http` 会弹一次确认；
- 本地目录安装（`POST /api/plugins/install`、`lumen plugin install <目录>`）不弹；
- 装完直接改磁盘上的 `plugin.toml`（加一行 `permissions = ["http"]`）再重载，也不弹；
- 而运行时只认清单：`plugin.toml` 写了什么，`abi::check_permission` 就放行什么。

也就是说，**安装期的确认可以被任何一次「改清单 + 重载」绕过**。缺的不是提示语，而是一个
用户改不动的权威点——本特性把它移到**加载/启用期**：

> 宿主加载插件时，把清单声明的能力与「已授权集合」比对；未授权的能力**不生效**。

安装期的确认横幅保留（仍是好提示），但不再是安全边界。
## 2. 分级：风险能力与常规能力

能力表来自 `crates/lumen-plugins/src/abi.rs`（`CAP_LOG` / `CAP_KV` / `CAP_TIME` / `CAP_HTTP`）。
本特性按「能不能让数据离开本机」把它们分成两级：

| 能力 | 分级 | 默认 | 理由 |
| --- | --- | --- | --- |
| `http` | **风险** | **不授予** | 能请求任意 http(s) 地址（含 `127.0.0.1` 与内网），数据可能离开本机 |
| `kv` | 常规 | 授予 | 只能读写插件自己的键值空间（键有前缀隔离），不出本机 |
| `log` | 常规 | 授予 | 只往宿主日志写一行字 |
| `time` | 常规 | 授予 | 只读当前时间与时区 |

分级写在代码里（`lumen_plugins::grants::is_risky` / `default_granted`），不写在清单里：
让插件自己声明「我不是风险插件」等于没有闸门。

**为什么常规能力默认授予**：Lumen 里几乎所有插件都用 `kv` 存配置、用 `log` 打调试。
首次加载就要求逐项授权，升级当天所有老插件会一起变 `blocked`——用户看到的是「插件全挂了」
的版本。所以常规能力在**首次加载时自动落一条授权记录**（`action = "auto"`），用户能在审计
里看见「宿主替你授过什么」，也能事后逐项撤销。

风险能力相反：默认不授予，必须有人在界面上（或 CLI 里）点过一次才生效。

## 3. 闸门语义

`PluginHost::sync_one` 的顺序是：

```
解析清单 → min_lumen → 用户禁用(disabled) → 依赖/成环(error) → 能力授权 → 实例化(loaded)
```

授权检查在依赖之后、实例化之前：

1. `declared = 清单 permissions ∩ 宿主已知能力`（未知字符串忽略，只 warn——老清单里写错的
   `network` 不该让插件永久 blocked）；2. `granted = GrantResolver::granted(id, declared)`；
3. `pending = declared - granted`；4. `pending` 非空 → `status = "blocked"`，**不实例化
wasm**；5. `pending` 为空 → 用 `granted`（而不是清单）构造 `Permissions` 交给 `HostState`。

### 3.1 `blocked` 的可见后果

| 面 | 行为 |
| --- | --- |
| `GET /api/plugins` | 插件**照常列出来**，`status = "blocked"` |
| `lastError` | `需要授权：http（在「插件」页的能力授权里勾选，或用 `lumen plugin grant netdemo http` 授权）` |
| 工具注册 | **不注册**（`register_into` 只遍历 `loaded`，blocked 不在其中），模型看不到、调不到 |
| 斜杠指令 | 不注册（同上） |
| 钩子 | 不订阅（`hook_subscribers` 只读 `loaded`） |
| `POST /api/plugins/{id}/tools/{name}/call` | 404（工具不存在） |
| `GET /api/plugins/{id}/pages`、`/pages/{name}` | **409**（页面属于插件的一部分，未授权就不给） |
| `GET /api/plugins/{id}` | 200，`status = "blocked"`，详情页能展示缺什么 |

页面用 **409** 而不是 403：插件资源存在，只是当前状态与请求冲突（要先授权），409 能把
「去授权」与 404「没有这个页面」区分开。`blocked` 与 `disabled` 也不同：`disabled` 是用户
主动关掉（`enabled = false`），`blocked` 是用户没拒绝、但缺一枚授权，所以 `enabled` 仍为
`true`，列表里两者的文案与颜色都不同。

### 3.2 撤销的语义边界

撤销**不打断正在跑的调用**：一次工具调用已经进了 wasm 就让它跑完（中途中断会把插件停在
半路）。撤销在下一个边界生效：重载后 `status` 回到 `blocked`、工具从注册表消失；而已经
持有的 `Arc<LoadedPlugin>` 里 `Permissions` 是加载时的快照，`check_permission` 仍按旧集合
拒绝——两个方向一致。

## 4. 授权 = 生效

`POST /api/plugins/{id}/grants` 收到 `{capability, grant: bool}` 后：

1. 校验能力：必须在清单里声明过，且是宿主已知能力，否则 **400**（见第 8 节）；
2. 写授权表 + 落一条事件（`grant` / `revoke`）；
3. **立刻重载这一个插件**（`PluginHost::reload_one`：清掉内存实例 → `sync_one`）；
4. 返回最新的 `PluginInfo` + 该插件的最新授权视图。

不需要重启进程，也不需要点「重载插件」全量扫描。撤销同理。

CLI 是同一个流程的另一个入口：`lumen plugin grant <id> <cap>` 直接写库、重载、打印状态。
服务在跑时也能用（SQLite 走 IMMEDIATE 事务），但**服务进程内存里的实例不会**因为 CLI 写库
而重载——CLI 会打印一句提醒，让它去页面上点一次重载或调 `POST /plugins/reload`。

## 5. 存储：迁移 v8

`crates/lumen-store/src/migrate_v8.rs`（`SCHEMA_VERSION = 8`）：

```sql
CREATE TABLE IF NOT EXISTS plugin_grants (
    plugin_id  TEXT NOT NULL,
    capability TEXT NOT NULL,
    granted_at TEXT NOT NULL,
    PRIMARY KEY (plugin_id, capability)
);

CREATE TABLE IF NOT EXISTS plugin_grant_events (
    id         INTEGER PRIMARY KEY,
    plugin_id  TEXT NOT NULL,
    capability TEXT NOT NULL,
    action     TEXT NOT NULL CHECK (action IN ('grant', 'revoke', 'auto')),
    at         TEXT NOT NULL,
    note       TEXT
);

];
```

- 主键 `(plugin_id, capability)` 让「重复授予」天然幂等（`INSERT OR IGNORE` + 事件只记一条
  真正的变化，见 `Store::grant`）；`plugin_grant_events` 只追加不更新，`(plugin_id, id DESC)`
  索引给「最近 50 条」用；
- 不写外键：插件记录会被 `delete_plugin` 删掉，但事件仍有考古价值（删插件后还能查「谁在
  什么时候给过它网络权限」）。卸载时显式清 `plugin_grants`，事件保留。

`crates/lumen-store/src/plugin_grants.rs` 提供（全部 async，走 `Store::call`）：
`list_grants`（已授权，按字典序）、`grant` / `revoke`（返回「是否真的变了」，幂等）、
`record_event`（`grant` / `revoke` / `auto`）、`recent_events(plugin_id, limit)`（按 id 倒序）、
`clear_grants`（卸载时调用）、`has_revoke_event`（`auto` 补授前先看有没有被撤销过）。

## 6. 接线：`GrantResolver` 注入

`PluginHost` 需要「现在被授予了哪些能力」，但它**不该直接读存储**：策略（默认授予哪些、
哪些算风险）要能被服务侧替换与缓存，宿主只负责「按给定的集合放行」。所以：

```rust
// crates/lumen-plugins/src/grants.rs
#[async_trait]
pub trait GrantResolver: Send + Sync {
    /// 这个插件现在真正被授予的能力（只返回 `declared` 里的，宿主不再二次过滤）。
    async fn granted(&self, plugin_id: &str, declared: &[String]) -> Result<Vec<String>>;
    /// 授予/撤销一项能力，返回是否真的发生了变化。默认实现是只读的（400）。
    async fn set_grant(&self, plugin_id: &str, capability: &str, grant: bool, note: &str) -> Result<bool> {
        Err(Error::bad_request("宿主不支持写入能力授权（只读 GrantResolver）"))
    }
}
```

写也走 resolver，而不是让 API 直接写 `plugin_grants`：授权与重载必须绑在一起
（`POST` 之后立刻 `reload_one`），把写入放在宿主背后的同一个 trait 上，API/handler
与 CLI 就都只认识 `PluginHost::set_grant(id, capability, grant, note)`
（校验 → 写 → 重载 → 返回最新 `PluginInfo`），也不用给 `AppState` 多加一个字段。

- `PluginHost::new(store, config)` 用内置的 `DefaultGrants`（只按 `default_granted` 过滤、
  不落库）：测试与「只读清单」的旧调用点行为不变——常规能力照旧生效，风险能力 fail-closed。
- `PluginHost::with_grants(store, config, grants)` 接受真正的实现。
- `declared` 传进 resolver 而不是让 resolver 自己读清单：默认授予需要知道「声明了什么」
  才能落 `auto` 事件，同时也让缓存键只依赖插件 id。
- resolver 返回 `Err` 时插件记 `status = "error"`（`读取能力授权失败: …`），
  不静默放行——闸门坏掉时宁可少加载一个插件。

**实现在 `crates/lumen-api/src/plugin_grants.rs`（`StoreGrants`）**，理由：

- `lumen-plugins` 已经依赖 `lumen-store`（读写插件表），如果让 `lumen-store` 反过来
  实现这个 trait，就得让 `lumen-store` 依赖 `lumen-plugins`，形成环；
- `lumen-api` 同时依赖两侧，且 `plugins_bridge` 本来就是「把 store 与宿主接起来」的地方；
- `lumen-server` 依赖 `lumen-api`，CLI 与 `main` 复用同一份实现，不会出现两套判定。

`StoreGrants` 读库 + **200ms 缓存**（`HashMap<plugin_id, (Instant, Vec<String>)>`）：一次
用户动作里会重复问同一个插件：`POST /grants` 先算授权视图再重载（重载里还要再算
  一次），详情刷新也会连着来。200ms 是「同一次交互内合并、跨交互不陈旧」的折中：写操作
  **主动失效**该插件的缓存，所以撤销后立刻重载看到的一定是新集合。

`auto` 落库发生在 `StoreGrants::granted` 里：声明里属于 `default_granted` 且库里既没有
授权行、也没有 `revoke` 事件的能力，补一条 `plugin_grants` + 一条 `auto` 事件。
「既没有授权行也没有 revoke 事件」这个条件是关键——用户明确撤销过的常规能力不会
在下次加载时被自动授回来。

## 7. API

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/plugins/grants` | 全部插件 → `{id, declared, granted, pending}` |
| GET | `/api/plugins/{id}/grants` | 单个插件的授权视图 |
| POST | `/api/plugins/{id}/grants` | body `{capability, grant}`，成功即重载 |
| GET | `/api/plugins/{id}/grants/events` | 最近 50 条授权事件 |

```console
$ curl -s localhost:7787/api/plugins/netdemo/grants
{"id":"netdemo","declared":["http","kv"],"granted":["kv"],"pending":["http"]}
$ curl -s -X POST localhost:7787/api/plugins/netdemo/grants \
    -H 'content-type: application/json' -d '{"capability":"http","grant":true}'
{"id":"netdemo","plugin":{"status":"loaded",…},"grants":{"declared":["http","kv"],"granted":["http","kv"],"pending":[]}}
$ curl -s localhost:7787/api/plugins/netdemo/grants/events
{"id":"netdemo","events":[{"id":2,"capability":"http","action":"grant","note":"api"},
                          {"id":1,"capability":"kv","action":"auto","note":"默认授予"}]}
```

`POST` 的返回是 `{plugin: PluginInfo, grants: {…}}`：授权成功后前端不必再取一次详情。

前端有两个落点，别把它们当成同一张表：`web/src/pages/plugins/CapabilityGrants.tsx` 是写库的那张卡
（调上面四个端点），`web/src/pages/plugins/PermissionAudit.tsx` 是只读矩阵——它画的是清单里的
`permissions`（声明）并按 `http` 汇总「谁能出网」，所以 `blocked` 的插件也会出现在矩阵里
（据该文件只读 `plugin.permissions` 推断：要看「授没授」得看 `granted` / `pending` 视图，不是这张矩阵）。

闸门也不是装一次就完：`scan` / `reload` / 每次 `POST /grants` 后的 `reload_one` 都会重新问一遍
`GrantResolver::granted`（`StoreGrants` 有 200ms 缓存，写操作主动失效），所以「先装后改清单再重载」
这条绕过路径是可用的同一条判定，而不是第二套逻辑。

## 8. 不越权

- 授权表只对「清单里声明过的能力」有意义：`grant` 一个没声明的能力 → **400**
  （`插件 netdemo 没有声明能力 `fs`，先改 plugin.toml 再重载`）；
- 未知能力（不在四个 `CAP_*` 里）同样 400，且不参与 `pending` 判定——授权一个宿主根本
  不认识的字符串没有任何效果；撤销是幂等的：本来就没有授权时不写事件；
- API 不提供「一次性授予所有插件 http」的批量口子：批量授权等于把确认成本降到 0。

## 9. 审计

每次授权/撤销/自动授予落一条 `plugin_grant_events`：

| 字段 | 含义 |
| --- | --- |
| `plugin_id` / `capability` | 谁、哪项能力 |
| `action` | `grant`（用户在界面/CLI 授予）、`revoke`（撤销）、`auto`（首次加载自动授予常规能力） |
| `at` / `note` | ISO-8601 UTC 时间；来源是 `api` / `cli` / `默认授予` |

`GET /api/plugins/{id}/grants/events` 默认最近 50 条（倒序），够回答「上周是谁给它开了网」。

## 10. 兼容性：老插件升级后仍然可用

这是最容易被写坏的地方，单独说清：

- 老插件清单里的 `kv` / `log` / `time` → 首次加载自动授予（`auto` 事件），`status` 仍是
  `loaded`，工具照旧注册；
- 老插件清单里的 `http` → 变成 `blocked`。这是**唯一**的行为变化，且是有意的：
  升级前它其实也没被真正确认过；
- 没有任何 `permissions` 的插件 → `declared` 为空、`pending` 为空，照旧 `loaded`；
  未知能力字符串 → 忽略（warn），不影响加载；
- `plugin_grants` 为空（刚升级完）与「全部撤销」在语义上不同：前者会触发 `auto`，
  后者因为存在 `revoke` 事件而不会。

实测（本特性的验证记录）：升级到 v8 后 `hello`（`permissions = ["kv", "log"]`）
`status == "loaded"`，`hello_greet` 仍在工具表里，审计里多出两条 `auto`。

## 11. 测试覆盖

| 层 | 文件 | 断言 |
| --- | --- | --- |
| 存储 | `crates/lumen-store/tests/plugin_grants.rs` | 授予/撤销/重复授予幂等/事件顺序 |
| 宿主 | `crates/lumen-plugins/tests/permission_gate.rs` | `http` 未授权 → blocked 且工具不注册；授权后 loaded；撤销后再次 blocked |
| API | `crates/lumen-api/tests/plugin_grants.rs` | `POST` 授权返回最新 `PluginInfo` 与空 `pending` |
| 冒烟 | `scripts/smoke.sh` | 播种 `netdemo`（`http`+`kv`）→ blocked → `pending` 含 `http` → grant → loaded → revoke → blocked |

## 12. 不做的事

- 不做「一次授予、永久记住 URL 白名单」：能力是粗粒度的，`http` 就代表任意地址；也不按
  插件版本重问——升级不改变 `plugin_id`，授权跟着 id 走；
- 不让插件在 wasm 里自己申请授权：没有交互式弹窗通道，只有加载期判定。
