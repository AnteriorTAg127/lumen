# 插件页面动作：只读直连，会改动机器的两步确认

插件页面（`[[pages]]`）默认是**纯展示**的：`sandbox="allow-scripts"` 的 iframe + 五个只读数据键，
页面拿不到宿主的 DOM、Cookie、localStorage 和接口。想做点事——比如「点一下，让插件跑个查询、
把结果渲染成表格」——过去只能让用户切回对话里求模型调用工具。

页面动作补上这一小步：**页面可以调用本插件自己声明的工具**。边界写死在清单里（作者声明哪个页面
能调哪个工具），不是运行期按调用方猜的。只读工具可以直接执行；会改动机器的工具必须由**宿主界面**
二次确认，iframe 里没有授权权。

## 一、清单声明

```toml
[[tools]]
name = "hello_greet"
description = "打个招呼"
read_only = true
parameters = { type = "object", properties = { name = { type = "string" } }, required = [] }

[[tools]]
name = "hello_counter"
description = "计数 +1（会写 KV）"
read_only = false
parameters = { type = "object", properties = {}, required = [] }

[[pages]]
name = "overview"
title = "总览"
entry = "page.html"
actions = ["hello_greet", "hello_counter"] # 页面可调用的动作，最多 8 个
confirm = ["hello_counter"]                # 其中需要宿主二次确认的子集
```

- `actions` 省略 = 空数组，旧清单行为不变。
- `confirm` 省略 = 空数组；它必须是 `actions` 的子集。
- `MAX_PAGE_ACTIONS = 8`（`crates/lumen-plugins/src/manifest.rs`）。
- 校验在 `PluginManifest::validate()` 里，属于**清单硬错误**（和 `pages` 名字重复、entry 越界同级）：
  插件装不上、扫不出来，而不是等到点了按钮才失败。错误文案点名页面与动作：

| 违反 | 错误文案 |
| --- | --- |
| 超过 8 个 | 插件 `x` 的页面 `overview` 声明了 9 个动作，超过上限 8 |
| 工具不存在 | 插件 `x` 的页面 `overview` 的动作 `hello_nope` 不存在 |
| 非只读工具没写进 confirm | 插件 `x` 的页面 `overview` 的动作 `hello_write` 会改动机器，必须同时写进 confirm |
| confirm 条目不在 actions 里 | 插件 `x` 的页面 `overview` 的 confirm 条目 `hello_write` 不在 actions 里 |
| 重复声明 | 插件 `x` 的页面 `overview` 的动作 `hello_greet` 重复 |
| 空名字 / 首尾空白 | 插件 `x` 的页面 `overview` 有一个空的动作名 / … 的动作 ` a` 首尾不能有空白 |

只读工具不需要确认；把它写进 `confirm` 也不会出错，只是没有意义（宿主不会为它发令牌）。

## 二、桥协议：一次 init + 两条请求

宿主页面（`web/src/components/settings/PluginPage.tsx`，设置页与 `/plugins` 预览浮层共用同一个组件，
不复制第二份桥）在 iframe `load` 时先发一条单向通知，再等页面主动请求：

```
parent → iframe: {type:'lumen:init', plugin:{id,name,version}, page, actions}
iframe → parent: {type:'lumen:request', requestId, key:'self'|'tools'|'config'|'sessions'|'stats'}
parent → iframe: {type:'lumen:data', requestId, ok, data, error?}
iframe → parent: {type:'lumen:action', requestId, tool, args}
parent → iframe（只读）: {type:'lumen:action-result', requestId, ok, content, isError}
parent → iframe（确认后）: {type:'lumen:action-result', requestId, ok, content, isError, approvalId}
parent → iframe（取消）: {type:'lumen:action-result', requestId, ok:false, cancelled:true, content, isError:true, approvalId}
```

- **`requestId` 是配对键**，两条响应都必须原样带回。页面里的按钮通常要「等结果再渲染」，
  没有 id 就只能靠到达顺序猜——并发两个动作时猜错。
- `lumen:init` 只带 `actions`；`confirm` 是宿主侧信息，不下发给页面。
- 宿主只认 `event.source === iframe.contentWindow`，其它窗口发来的消息一律丢弃。
- 数据键的字段白名单见 [插件管理 · 插件页面](plugin-management.md#四之三插件页面给界面不给权限)；
  动作只多一条出口，没有放宽任何数据键。

## 三、两步确认

非只读动作**第一次调用只发令牌，不执行**。令牌与「已裁决」记录都落在 SQLite 的
`page_action_tokens` 表里（schema v15），所以 120 秒窗口内**进程重启不影响确认**：重启后没确认的
令牌照样能确认，已经裁决过的照样回 410。进程内存里不再有令牌表。

```
iframe ──lumen:action──▶ PluginPage.tsx
                           │ POST /actions/{tool}
                           ▼
                     202 {needsApproval, approvalId, args, spec, expiresInSec:120}
                           │ 宿主渲染确认层（覆盖 iframe，role="alertdialog"）
                           │ 用户点「允许执行」/「取消」
                           ▼
                     POST /actions/{tool}/confirm {approvalId, approve}
                           │
              approve=true │ 执行工具，200 {plugin,page,tool,ok,content,isError}
              approve=false│ 200 {ok:false,cancelled:true}
                           ▼
                     lumen:action-result ──▶ iframe
```

- **授权在宿主界面，不在插件页面里**。iframe 是插件自己的代码，它发来的任何「已确认」都不算数；
  确认层由 `PluginPage.tsx` 直接渲染，页面拿不到令牌也点不到按钮。
- 令牌 **TTL 120 秒**，最多 50 条**未过期且未裁决**的；满了先清过期/已裁决的行，仍满就淘汰最旧的一条。
- 令牌**一次性**：裁决就是库里 `resolved_at` 上的一次 CAS（`WHERE resolved_at IS NULL`），
  允许、取消、过期、归属不匹配都不会留下第二次机会；并发两次裁决只有一个赢家。
- **归属校验**：确认请求的插件 / 页面 / 工具必须与令牌一致，否则 400。
- 过期返回 **410**，文案「确认已过期，请重新触发」；已经裁决过（allow / deny / 错配消耗都算，
  事实写在库里的 `resolved_at`）→ **410**「这条待确认已经裁决过，令牌已作废」，重启后依然是 410；
  从未发过（含被容量挤掉的旧令牌）→ 400「确认令牌不存在或已被使用」。
- 只读工具完全不走这条路：第一次调用直接执行并返回，与 0.44.0 相同。

## 四、HTTP 接口

```
GET  /api/plugins/{id}/pages
     → {id, pages:[{name, title, entry, actions, confirm}]}
GET  /api/plugins/{id} → PluginInfo，manifest.pages 带 actions 与 confirm

POST /api/plugins/{id}/pages/{name}/actions/{tool}
     body: {args?: object, sessionId?: string}
     只读  200:  {plugin, page, tool, ok, content, display?, isError}
     非只读 202:  {needsApproval:true, approvalId, plugin, page, tool, args,
                   spec:{name,description}, expiresInSec:120}

POST /api/plugins/{id}/pages/{name}/actions/{tool}/confirm
     body: {approvalId: string, approve: boolean}
     允许  200:  {plugin, page, tool, ok, content, display?, isError}
     取消  200:  {ok:false, cancelled:true}
     过期  410:  {error:"确认已过期，请重新触发", code:"gone"}
     已裁决 410: {error:"这条待确认已经裁决过，令牌已作废", code:"gone"}
     错配  400:  {error:"确认令牌与插件/页面/工具不匹配", …}（错配也消耗令牌，再来一次就是 410）
     没发过 400: {error:"确认令牌不存在或已被使用", …}
```

- `content` 是 `ToolOutput.content` 文本（插件工具返回值的 pretty JSON），`display` 是结构化返回值，
  与对话里调用同一工具时看到的东西一致。
- `args` 缺省或 `null` → `{}`；给了非对象 → 400 `args 必须是 JSON 对象`。
- `sessionId` 只用于审计与插件日志归属，不改变能调什么；确认时沿用令牌里保存的会话。
- 被禁用的插件页面本来就 409（`ensure_pages_available`），动作与确认接口一样。

待确认后来汇进了统一收件箱：`GET /api/approvals/inbox` 把页面动作与工具审批折成同一形状
（`counts.tool` / `counts.page` 分开数，每项带 `expiresAt` / `remainingMs`，过期项不进 `items`），
`POST /api/approvals/resolve` 按 id 前缀分流——`pa_` 开头回本文件这套 `resolve_page_action`，
其它走工具审批。两条路共用一个收件箱，但裁决分支不同，所以别照抄工具审批的 `scope` 语义：
页面动作传 `scope="always"` → **400**，不是警告后照常执行。文案把理由说全：「页面动作的令牌是
一次性的，不能 scope=always；请改用 scope=once（页面动作没有回合上下文，always 落不到任何可
复用的授权上）」。这个校验在**取令牌之前**，所以被拒的请求不会消费用户待确认的动作，随后用
`once` 仍能正常裁决（批量入口是同一语义，含 `pa_` 的批次带 `always` 也整批 400）。收件箱里页面
条目的 `source` 是 `"page"`，前端据此不画「始终允许」按钮，`resolve.allow.body` 里也不带
`scope`（缺省即 `once`）。

窄屏（390×844）的验收也覆盖到这里：`scripts/e2e-web.mjs` 的「插件详情页 · 窄屏」组会真点页面预览、
能力授权与台账清零，而不是只截个图。

## 五、三层拒绝

1. **桥**（前端）：`tool` 不在该页 `actions` 里 → 直接回
   `{ok:false, content:'页面 `overview` 没有声明动作 `x`', isError:true}`，**一个请求都不发**。
   这样页面自己写错按钮也不至于把错误请求打到宿主。
2. **宿主**（`PluginHost::call_page_action`，`crates/lumen-plugins/src/host.rs`）：再查一遍。
   HTTP 是公开入口，前端那层不能当边界：

| 情况 | 结果 |
| --- | --- |
| 插件没加载/已禁用 | 404「插件 `x` 未加载（未安装、已禁用或加载失败）」/ 400 |
| 页面不存在 | 400「插件 `x` 没有页面 `overview`」 |
| 动作没声明 | 400「页面 `overview` 没有声明动作 `hello_write`」 |
| 非只读动作直接走 `call_page_action` | 400「动作 `hello_write` 会改动机器，需要确认：请在宿主界面完成二次确认」 |
| 非只读动作没写进 confirm（清单漂移） | 400「动作 `hello_write` 会改动机器，但没有写进页面 `overview` 的 confirm」 |
| 工具执行失败 | 200，`ok:false`、`isError:true`，`content` 是失败文本 |

3. **确认层**：非只读动作必须再拿到一个未过期、归属匹配、尚未使用的令牌，才会调到
   `PluginHost::call_page_action_confirmed`。宿主层不做确认，只复核清单边界；令牌的生命周期归 API 层
   （令牌与裁决落在 `page_action_tokens`，所以「没用过」是库里的状态，重启后照样成立）。

执行本身走现有的 `HostInner::call_tool_in`：同一套 wasm 线程、同一套超时、同一套 kv/log 权限检查。
页面动作**没有**新增任何宿主能力。

## 六、审计

每个走到终态的动作写一条 `approval_events`（`crates/lumen-store/src/audit.rs` 的 `record_audit`）。
`kind=tool`、`subject=<plugin>:<tool>`、`meta.source=page`；`note` 分两态：

| 场景 | `action` | `note` | `meta` |
| --- | --- | --- | --- |
| 只读动作直接执行 | `allow` | `插件页面动作：<page>` | `{source,pluginId,page}` |
| 确认后执行 | `allow` | `插件页面动作：<page>（已确认）` | `{source,pluginId,page,approvalId}` |
| 用户取消 | `deny` | `插件页面动作：<page>（用户取消）` | `{source,pluginId,page,approvalId}` |

- `session_id` 取请求里的 `sessionId`，没给就是 `NULL`。
- `actor` 默认是 `user`。
- 未走到终态的调用（未声明、非只读但没确认、过期、令牌错配）**不写**审计——它们没执行任何东西。
- 写库失败只 `tracing::warn!`，不影响动作本身返回：页面不该因为审计写不进去就看不到结果。

用 API 自查：

```bash
curl -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:7843/api/audit?kind=tool&subject=hello:hello_counter"
```

## 七、示例

`plugins/hello/plugin.toml` 的 `[[pages]]` 声明了
`actions = ["hello_greet", "hello_counter"]`、`confirm = ["hello_counter"]`。
`plugins/hello/page.html` 里有两个按钮：

- 「打个招呼」走只读的 `hello_greet`，直接返回；
- 「计数 +1（需确认）」走 `hello_counter`。第一次请求只拿到 202（页面看不到），宿主弹出确认层；
  用户点「允许执行」后结果才通过 `lumen:action-result` 回到页面，点「取消」则回
  `ok:false, cancelled:true`。

## 八、测试

| 位置 | 钉住什么 |
| --- | --- |
| `crates/lumen-plugins/tests/page_actions.rs` | 未声明的动作被拒（含不存在的页面）；非只读动作不写 confirm 是清单错误；写了 confirm 后 `call_page_action` 仍拒绝直接执行（文案含「需要确认」）；只读动作返回 `content` + `display` |
| `crates/lumen-api/tests/plugin_page_actions.rs` | `GET /pages` 带 `actions`/`confirm`；只读动作 200；非只读首发 202 且副作用没发生；确认后执行且审计 `allow`；取消写 `deny`；过期 410、错配 400、重放 410 |
| `crates/lumen-api/tests/page_action_persistence.rs` | 令牌落库：同进程确认；**重启**（同一 data-dir 重开 Store 重建 AppState）后仍能确认、`pending` 仍列得出来；`expires_at` 改到过去 → 410 且文案点明过期；没发过的 `pa_…` → 400；同一令牌裁决两次 → 第二次 410（重启后也一样） |
| `crates/lumen-store/tests/page_actions_store.rs` | 存储层：插入/读回（`args` 走 JSON 列、`session` 空为 `NULL`）；`resolve` 是 CAS（第二次 `false`）；账本只列未过期未裁决且 `created_at ASC`；容量先清过期再淘汰最旧；过期复用 `expire_page_action_token_for_test` |
| `crates/lumen-api/tests/page_action_scope.rs` | 统一入口给 `pa_` 令牌带 `scope=always` → 400 且**令牌仍可用一次**（allow / deny / 旧端点 `always_allow` 三种写法都试）；收件箱页面条目 `source:"page"` 且 `resolve.allow.body` 不带 `scope`；批量 `always` 整批 400 后令牌照旧 |
| `scripts/smoke.sh` | 真进程跑同一套：202 未执行、确认后执行、取消、重放 410（端口由 `PORT` 指定）；单条 `always` 被拒后同一令牌 `once` 仍能执行；批量 `always` 照旧 400；**同一 `DATA_DIR` 重启**后 `pending` 仍看得到未确认令牌、能确认，已裁决的仍是 410；改库里的 `expires_at` 造过期 → 410 |
