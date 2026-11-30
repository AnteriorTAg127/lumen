# 插件页面动作：只读工具的一条窄出口

插件页面（`[[pages]]`）默认是**纯展示**的：`sandbox="allow-scripts"` 的 iframe + 五个只读数据键，
页面拿不到宿主的 DOM、Cookie、localStorage 和接口。想做点事——比如「点一下，让插件跑个查询、
把结果渲染成表格」——过去只能让用户切回对话里求模型调用工具。

页面动作补上这一小步：**页面可以调用本插件自己声明的、且 `read_only = true` 的工具**。
边界写死在清单里（作者声明哪个页面能调哪个工具），不是运行期按调用方猜的。

## 一、清单声明

```toml
[[tools]]
name = "hello_greet"
description = "打个招呼"
read_only = true          # 必须是 true，否则不能出现在 actions 里
parameters = { type = "object", properties = { name = { type = "string" } }, required = [] }

[[pages]]
name = "overview"
title = "总览"
entry = "page.html"
actions = ["hello_greet"] # 页面可调用的动作，最多 8 个
```

- `actions` 省略 = 空数组，旧清单行为不变。
- `MAX_PAGE_ACTIONS = 8`（`crates/lumen-plugins/src/manifest.rs`）。
- 校验在 `PluginManifest::validate()` 里，属于**清单硬错误**（和 `pages` 名字重复、entry 越界同级）：
  插件装不上、扫不出来，而不是等到点了按钮才失败。错误文案点名页面与动作：

| 违反 | 错误文案 |
| --- | --- |
| 超过 8 个 | 插件 `x` 的页面 `overview` 声明了 9 个动作，超过上限 8 |
| 工具不存在 / 不是只读 | 插件 `x` 的页面 `overview` 的动作 `hello_write` 不存在或不是只读工具 |
| 重复声明 | 插件 `x` 的页面 `overview` 的动作 `hello_greet` 重复 |
| 空名字 / 首尾空白 | 插件 `x` 的页面 `overview` 有一个空的动作名 / … 的动作 ` a` 首尾不能有空白 |

## 二、桥协议：一次 init + 两条请求

宿主页面（`web/src/components/settings/PluginPage.tsx`，设置页与 `/plugins` 预览浮层共用同一个组件，
不复制第二份桥）在 iframe `load` 时先发一条单向通知，再等页面主动请求：

```
parent → iframe: {type:'lumen:init', plugin:{id,name,version}, page, actions}
iframe → parent: {type:'lumen:request', requestId, key:'self'|'tools'|'config'|'sessions'|'stats'}
parent → iframe: {type:'lumen:data', requestId, ok, data, error?}
iframe → parent: {type:'lumen:action', requestId, tool, args}
parent → iframe: {type:'lumen:action-result', requestId, ok, content, isError}
```

- **`requestId` 是配对键**，两条响应都必须原样带回。页面里的按钮通常要「等结果再渲染」，
  没有 id 就只能靠到达顺序猜——并发两个动作时猜错。
- `lumen:init` 带 `actions`，页面可以据此把未声明的按钮置灰（示例页就是这么做的）。
- 宿主只认 `event.source === iframe.contentWindow`，其它窗口发来的消息一律丢弃。
- 数据键的字段白名单见 [插件管理 · 插件页面](plugin-management.md#四之三插件页面给界面不给权限)；
  动作只多一条出口，没有放宽任何数据键。

## 三、HTTP 接口

```
GET  /api/plugins/{id}/pages                    → {id, pages:[{name, title, entry, actions}]}
GET  /api/plugins/{id}                          → PluginInfo，manifest.pages 带 actions
POST /api/plugins/{id}/pages/{name}/actions/{tool}
     body: {args?: object, sessionId?: string}
     200:  {plugin, page, tool, ok, content, display?, isError}
```

- `content` 是 `ToolOutput.content` 文本（插件工具返回值的 pretty JSON），`display` 是结构化返回值，
  与对话里调用同一工具时看到的东西一致。
- `args` 缺省或 `null` → `{}`；给了非对象 → 400 `args 必须是 JSON 对象`。
- `sessionId` 只用于审计与插件日志归属，不改变能调什么。
- **不做审批**：只读工具在对话里本来就不弹审批，这里沿用同一条判断；可写工具连声明的机会都没有。
- 被禁用的插件页面本来就 409（`ensure_pages_available`），动作接口一样。

## 四、两层拒绝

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
| 工具变成可写了（清单漂移） | 400「动作 `hello_write` 会改动机器，请在对话里让模型调用」 |
| 工具执行失败 | 200，`ok:false`、`isError:true`，`content` 是失败文本 |

执行本身走现有的 `HostInner::call_tool_in`：同一套 wasm 线程、同一套超时、同一套 kv/log 权限检查。
页面动作**没有**新增任何宿主能力。

## 五、审计

每次**成功**的动作写一条 `approval_events`（`crates/lumen-store/src/audit.rs` 的 `record_audit`）：

| 字段 | 值 |
| --- | --- |
| `kind` | `tool` |
| `action` | `allow` |
| `subject` | `<plugin>:<tool>`，例如 `hello:hello_greet` |
| `actor` | `user`（默认） |
| `session_id` | 请求里的 `sessionId`，没给就是 `NULL` |
| `note` | `插件页面动作：<page>` |
| `meta` | `{"source":"page","pluginId":"…","page":"…"}` |

被拒绝的调用（未声明、非只读）**不写**审计——它们没执行任何东西。写库失败只 `tracing::warn!`，
不影响动作本身返回：页面不该因为审计写不进去就看不到结果。

用 API 自查：

```bash
curl -H "Authorization: Bearer $TOKEN" "http://127.0.0.1:7843/api/audit?kind=tool&subject=hello:hello_greet"
```

## 六、示例

`plugins/hello/plugin.toml` 的 `[[pages]]` 声明了 `actions = ["hello_greet"]`，
`plugins/hello/page.html` 里有个「打个招呼」按钮：点下去用 `requestId` 配对等结果，
把返回文本写进 `<pre>`，并在上方显示「动作：ok / 失败」。

## 七、测试

| 位置 | 钉住什么 |
| --- | --- |
| `crates/lumen-plugins/tests/page_actions.rs` | 未声明的动作被拒（含不存在的页面）；非只读/未知/重复动作是清单错误；合法动作返回 `content` + `display` |
| `crates/lumen-api/tests/plugin_page_actions.rs` | `GET /pages` 带 `actions`；合法动作 200 形状；未声明动作 400；`approval_events` 恰一行且 note/meta/session 全对 |
| `scripts/smoke.sh` | 真进程同上三条（端口 7843） |