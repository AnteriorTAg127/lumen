# 插件管理模式：AstrBot 与 DSH 的借鉴

两条参照线：
**AstrBot**（Python 消息机器人框架）代表「插件 = 声明 + 管理面板」这一类做法；
**DSH**（DeepSeek Harness）代表「插件 = bundle + 组合补丁 + Host/Client 分离」这一类做法。
Lumen 的插件是 wasm（`wasmi` 解释执行、能力白名单），形态更接近 DSH 的隔离性，
但管理面该学 AstrBot 的「声明式、可视化、不用改代码」。

## 一、AstrBot 的做法（读到的关键事实）

1. **插件元数据**：目录 + `main.py` 里的 `Star` 子类，`__plugin_meta__` 声明名称、描述、版本、作者、仓库。
2. **配置声明**：插件目录放 `_conf_schema.json`，每个键声明 `description` / `type` / `default` / `options` / `slider`。
   管理面板据此**自动生成表单**，用户不需要读代码；保存的值由框架注入插件实例。
3. **可视化视图**：插件可注册自己的 WebUI 页面（Vue 组件），挂在面板导航里，实现「插件自带管理界面」。
4. **插件市场**：官方索引 + 版本规范（`dev/plugin-market/`），安装、更新、版本约束都在面板里完成。
5. **命令/事件注册**：装饰器声明指令与事件监听，框架负责分发；插件之间靠事件总线解耦。
6. **i18n**：插件自带语言文件，面板按 locale 渲染。

可借鉴的本质：**插件自己描述「我需要什么配置、我能长什么样」，宿主只负责渲染、校验、注入。**

## 二、DSH 的做法（读到的关键事实）

1. **bundle = npm 包 + `cordis.patch.yml`**：插件是可被组合的补丁行（可 `disabled: true`、可覆盖已有行）。
2. **Host / Client 分离**：Host 侧注册服务、工具、Agent 上下文；Client 侧通过 manifest 与 slot 往 Web UI 插组件。
3. **配置与凭据**：configuration 与 credentials 分开处理。
4. **安装入口唯一**：`install_bundle` 写 profile 的 `package.json` 与补丁，不让人手改 profile——保证可回滚、可升级。
5. **展示资源是硬要求**：本地化标题/描述、图标、可选详情图，缺了不算完成。
6. **生命周期明确**：安装 → `application: applied` → 新会话验证；「装上了」不等于「生效了」。

可借鉴的本质：**插件是产物（可组合、可升级、可验证），不是一个能被随手改的目录。**

## 三、Lumen 现状（本轮之前）

- 已有：`plugin.toml` 清单（id/name/version/wasm/permissions/`[[tools]]`）、能力白名单（kv/time/http/log）、
  插件工具进 `ToolRegistry`、`/api/plugins` 的列表/详情/扫描/安装/启停/卸载/重载、设置页插件面板、CLI。
- 缺：**配置声明与表单**、插件自带页面、市场与版本约束、安装来源校验；Host/Client 分离对单体前端暂无必要。

## 四、本轮落地：声明式插件配置（AstrBot `_conf_schema.json` 的对等物）

清单新增 `[[config]]`：

```toml
[[config]]
key = "api_key"
kind = "string"        # 11 种 kind（含 AstrBot 的 dict/list 别名），见下表
label = "API Key"
description = "去服务商控制台创建"
secret = true          # 读接口不回显，只回 hasValue

[[config]]
key = "mode"
kind = "select"
default = "fast"
options = ["fast", "thorough"]

[[config]]
key = "prompt"
kind = "text"
max_chars = 8000       # 可选，缺省 8000，硬顶 20000

[[config]]
key = "retries"
kind = "int"
min = 1
max = 5

[[config]]
key = "ratio"
kind = "float"
min = 0.0
max = 1.0

[[config]]
key = "hosts"
kind = "json"
max_bytes = 16384      # 可选，缺省 16 KiB，硬顶 64 KiB

[[config]]
key = "template"
kind = "file"          # 插件目录内的相对路径
```

九种 kind 一律「声明—校验—默认值」三件事齐全，缺一样就是清单错误或 lint 警告。
另外还认 AstrBot `_conf_schema.json` 的 `dict` / `list` 两个写法——它们是 `json` 的**受限别名**，
多一条顶层形态约束，不是第十、十一种存储类型：

| kind | 值 | 校验 | 默认值 | 界面控件 | 上限 |
| --- | --- | --- | --- | --- | --- |
| `string` | 字符串 | 是字符串 | `""` | 单行输入（secret 用 password） | — |
| `text` | 字符串，换行原样保留 | 字符数 ≤ `max_chars` | `""` | 6 行 textarea，显示「已用 / 上限」 | 缺省 8000，硬顶 20000 |
| `number` | JSON number | 是数字 | `0` | `input[type=number]` | — |
| `int` | `i64`（`1.0` 不算整数） | 整数 + `min`/`max` | `0`，被 `min` 夹住时取 `min` | number，`step=1`、带 min/max | — |
| `float` | `f64`（整数输入按 f64 存） | 数字 + `min`/`max` | `0`（受 `min` 限制） | number，`step=any` | — |
| `boolean` | 布尔 | 是布尔 | `false` | checkbox | — |
| `select` | 字符串 | 必须在 `options` 里 | `options[0]` | 下拉 | — |
| `json` | 对象或数组 | 顶层只能是 object/array，且 `serde_json` 序列化后 ≤ `max_bytes` | `{}`（声明的 `default` 不合格也退回 `{}`） | 等宽 textarea + 实时校验，不合法时红框并禁用保存 | 缺省 16 KiB，硬顶 64 KiB |
| `dict` | **AstrBot 兼容别名** | 同 `json`，但顶层**只能是 object** | `{}`；声明的 `default` 不合格在**声明期**就报错 | 同 `json` 的等宽 textarea，占位符 `{"key":"value"}` | 同 `json`（缺省 16 KiB，硬顶 64 KiB） |
| `list` | **AstrBot 兼容别名** | 同 `json`，但顶层**只能是 array** | `[]`；声明的 `default` 不合格在**声明期**就报错 | 同 `json` 的等宽 textarea，占位符 `["a","b"]` | 同 `json`（缺省 16 KiB，硬顶 64 KiB） |
| `file` | 字符串（相对插件目录的路径） | 存在、是文件、`canonicalize` 后仍在插件目录内、≤ 2 MiB | `""`（表示没选） | 文本输入 + 页面文件候选（`datalist`） | 2 MiB |

`dict` / `list` 与 `json` 的差别只有三条：顶层形态更严（各只收一种）、默认值不合格是硬错误而不是退回 `{}`、
lint 会多一条「新清单建议直接写 `json`」的警告。其余全等：`max_bytes` 同样生效、`kind` 原样保留
（接口回 `"kind":"dict"` 而不是改写成 `"json"`，界面才说得出「dict（AstrBot 兼容写法）」）、
插件侧 `config_get` 拿到的仍是普通 JSON。

`file` 为什么只做「相对路径」而不是文件选择器：宿主只有 `GET /api/plugins/{id}/pages` 这一个枚举口子，
它列出的是插件声明的页面（`[[pages]].entry`）。为配置项新开一个「列任意目录」的接口，等于把
插件目录变成可浏览的文件系统；而 `file` 要的只是「插件自己带的一个资源」。所以候选列表最多给到
页面文件，其余靠用户手写相对路径——写错在保存时就被 `manifest.rs` 的纯函数挡下（见 `save_values_in`）。

| 层 | 文件 | 内容 |
| --- | --- | --- |
| 声明与校验 | `crates/lumen-plugins/src/manifest.rs` | `PluginConfigField`（含 `min`/`max`/`max_chars`/`max_bytes`）、`CONFIG_KINDS`（11 个名字 = 9 种本体 + `json` 的两个别名 `dict`/`list`）、`MAX_CONFIG_FIELDS = 32`；查重、kind 白名单、select 必须有 options、`declaration_error()` 拒绝自相矛盾的声明（`max_chars` 超硬顶、`min > max`、给非数字 kind 写 `min`、给 `dict`/`list` 写不合形态的 `default`）、默认值自检 |
| 取值 | 同上 | `config_dir(data_dir)`、`load_values`、`save_values`（只做形状校验，3 参，签名未变）、`save_values_in`（多一个插件目录，`file` 才有存在性与越界检查）；都补默认值、拒绝未知键、`tmp + rename` 原子写 |
| 接口 | `crates/lumen-api/src/routes/plugins.rs` | `GET /api/plugins/{id}/config`（fields 带 `kind`/`min`/`max`/`maxChars`/`maxBytes`/`options` + values；secret 只给 `hasValue`）、`PUT` 走同一套 `check`、`file` 用 `save_values_in` 传真实插件目录；未知插件 404、非法 id 400 |
| 测试 | `crates/lumen-plugins/tests/config_schema.rs`（15 例）、`crates/lumen-api/tests/plugin_config_api.rs`（2 例）、`crates/lumen-plugins/tests/lint.rs`（16 例） | 默认值与 secret；text 超长、int 拒 `1.5`、float 收整数、json 非对象/数组与超字节、file 越界与不存在；老四种 kind 行为逐字未变；`dict` 收对象拒数组、`list` 收数组拒对象、两者的默认值形态错了在声明期就炸、`max_bytes` 对别名同样生效、`json` 仍两种都收；API 的元数据字段与 400 文案（含 `"kind":"dict"` 原样回传）；lint 的警告 |
| 宿主表单 | `web/src/components/settings/PluginsSettings.tsx` | 每个插件一段「插件配置」抽屉：按 `kind` 渲染 textarea / number（带 min/max/step）/ password / select / checkbox / 等宽 json 编辑框（`json`/`dict`/`list` 共用，实时按顶层形态校验，不合法禁用保存；`dict` 占位 `{"key":"value"}`、`list` 占位 `["a","b"]`）/ file 路径框；secret 用「已保存，留空表示不修改」占位，保存只提交改动过的密钥 |
| 注入插件 | `crates/lumen-plugins/src/{abi,runtime,host}.rs` | ABI op `config_get`（不需要能力）：`HostState.config` 在 `LoadedPlugin::open` 时由 `load_values` 合并默认值后注入；插件 `host_call("config_get", {})` 即得自己那份 JSON |

实测（临时实例端口 7820，fixture 插件 `demo`）：

- `GET` → `fields` 两项，`values` 只有 `mode:"fast"`，`api_key` 为 `hasValue:false`
- `PUT {"api_key":"sk-demo","mode":"thorough"}` → 落盘；再次 `GET` 时 `api_key.hasValue:true` 且**值不回显**
- `PUT {"mode":"slow"}` → **400**（不在 options 内）
- `GET /api/plugins/nope/config` → **404**
- 前端实测（临时实例 7831，fixture 插件 `demo`）：设置页「插件」展开「插件配置」→ 4 个字段渲染为 password / select / number / checkbox；把 `mode` 改成 `thorough`、`api_key` 填 `sk-ui-1234` 后保存 → 页面提示「配置已保存，下次插件调用即生效」，`GET` 回读 `mode:"thorough"`、`api_key.hasValue:true` 且值不回显
- 插件侧实测（`crates/lumen-plugins/tests/host.rs::plugin_reads_saved_config`）：`save_values` 写入 `{"greeting":"你好，世界"}`，WAT 插件调 `config_get` 读到该值，未设置的 `retries` 自动补默认 `3`

九种 kind 的实测（临时实例 7905，fixture 插件 `kitchen`，九种 kind 一样一个）：

- `GET /api/plugins/kitchen/config` 的 `fields`（节选，逐字）：`{"key":"prompt","kind":"text","maxChars":2000,"min":null,"max":null,"maxBytes":null,…}`、`{"key":"retries","kind":"int","min":1,"max":5,"default":1,…}`、`{"key":"ratio","kind":"float","min":0.0,"max":1.0,"default":0.0,…}`、`{"key":"hosts","kind":"json","maxBytes":4096,"default":{},…}`、`{"key":"template","kind":"file","default":"",…}`；用不上的元数据一律 `null`（`number` 没有 `min`/`max` 就是 `null`，不是 `0`）
- `PUT {"values":{"retries":1.5}}` → **400** `{"error":"配置项 `retries` 需要整数，收到浮点数","code":"bad_request","detail":null}`
- `PUT {"values":{"template":"../lumen.db"}}` → **400** `{"error":"配置项 `template` 是相对插件目录的路径，不能包含 `..`：`../lumen.db`","code":"bad_request","detail":null}`
- `PUT {"values":{"hosts":"a,b"}}` → **400** `{"error":"配置项 `hosts` 需要 json（对象或数组），收到字符串","code":"bad_request","detail":null}`
- `PUT {"values":{"template":"templates/nope.tpl"}}` → **400** `{"error":"配置项 `template` 指向的文件 `templates/nope.tpl` 不存在（相对插件目录 `…/plugins/kitchen`）","code":"bad_request","detail":null}`——路径是宿主自己拼的，不信任请求里的任何前缀
- 合法保存（`prompt` 两行、`retries:3`、`ratio:1`、`hosts:{"a":["b"]}`、`template:"templates/prompt.tpl"`）→ 200；回读 `values` 里 `ratio` 已按 `f64` 存成 `1.0`、`prompt` 的换行原样保留、`template` 与 `api_key` 的 `hasValue` 都为 `true`
- 前端（截图 `/tmp/config-kinds.png`）：`prompt` 是 6 行 textarea 并显示「49 / 2000 字符」，`timeout`/`retries`/`ratio` 是 `input[type=number]`（后两者带 min/max），`hosts` 写坏的 JSON 当场红框 +「不是合法 JSON：改好之前不能保存」，「保存配置」按钮同时置灰

`dict` / `list` 别名的实测（临时实例 7907，fixture 插件 `astrbot-demo`，清单里用的是 AstrBot 的
`type = "dict"` / `type = "list"`；`limits` 一个 `max_bytes = 4096`，`tags` 用缺省上限）：

- `GET /api/plugins/astrbot-demo/config` 的 `fields`（逐字）：
  `{"default":{},"description":"对象，键是 min / max","hasValue":true,"key":"limits","kind":"dict","label":"限额","max":null,"maxBytes":4096,"maxChars":null,"min":null,"options":[],"secret":false}`
  与 `{"default":[],"description":"字符串数组","hasValue":true,"key":"tags","kind":"list","label":"标签","max":null,"maxBytes":16384,"maxChars":null,"min":null,"options":[],"secret":false}`——
  `kind` 原样是 `dict` / `list`（没被折叠成 `json`），`maxBytes` 按 `json_limit()` 算好（4096 / 缺省 16384），
  `maxChars` 仍是 `null`
- `PUT {"values":{"limits":[1,2]}}` → **400** `{"error":"配置项 `limits` 需要 dict（JSON 对象），收到数组","code":"bad_request","detail":null}`
- `PUT {"values":{"tags":{"a":1}}}` → **400** `{"error":"配置项 `tags` 需要 list（JSON 数组），收到对象","code":"bad_request","detail":null}`
- `PUT {"values":{"limits":{"min":"m"…×2200,"max":"M"…×2200}}}` → **400** `{"error":"配置项 `limits` 序列化后 4419 字节，超过上限 4096（`max_bytes` 最大 65536）","code":"bad_request","detail":null}`——`max_bytes` 对别名一样生效
- 合法保存 `{"values":{"limits":{"min":1,"max":5},"tags":["a","b"]}}` → 200 `{"id":"astrbot-demo","values":{"limits":{"max":5,"min":1},"tags":["a","b"]}}`；回读 `values` 一致、`kinds` 仍是 `['dict','list']`
- `lumen plugin validate` 对这份清单只给警告不拦装：`⚠ 配置项 `limits` 用的是 `dict`：这是 AstrBot 兼容写法，等价于 `json` 加顶层形态约束（只收 JSON 对象，默认值 {}）；新清单建议直接写 `json``，结尾 `✓ 体检通过（2 项警告）`
- 声明期硬错误（同一份清单把 `dict` 的 `default` 写成 `[]`）：`✗ 插件 `bad` 的配置项 `limits` 的默认值需要 dict（JSON 对象），收到数组`——`json` 遇到坏 `default` 会退回 `{}` 只给 lint 警告，别名不降级

## 四之三、插件页面：给界面，不给权限

插件页面最容易走歪的一步是「让插件注入宿主 UI」——那样插件就有了宿主的全部权限。这里的做法是反的：

```toml
[[pages]]
name = "overview"
title = "总览"
entry = "page.html"
```

宿主把 html 当**外部文档**对待：`sandbox="allow-scripts"`（没有 `allow-same-origin`）+ 响应头
`Content-Security-Policy: sandbox allow-scripts; default-src 'none'`。页面因此是不透明源，
读不到宿主 Cookie / localStorage / DOM，也发不出跨源请求。想显示数据，只能：

```
iframe → parent: {type:'lumen:request', requestId, key:'self'|'tools'|'config'|'sessions'|'stats'}
parent → iframe: {type:'lumen:data', requestId, ok, data}
```

| key | 返回 |
| --- | --- |
| `sessions` | 最近 10 条会话的元数据 `{id, title, messageCount, updatedAt, pinned, archived}`，不含消息内容与 `meta` |
| `stats` | 全局累计 `{requests, promptTokens, cachedTokens, completionTokens, costUsd, cacheHitRate, avgTokensPerSec}`（`api.stats` 的 `lifetime`，缺失则退回顶层同名字段） |

**桥永远只回元数据**：会话没有正文，`config` 不含取值，`stats` 只有聚合数字。白名单外的键回
`{ok:false, error:'不支持的 key: X；可用 self / tools / config / sessions / stats'}`。

宿主只认 `event.source === iframe.contentWindow`，`config` 只回结构（含 `hasValue`，不含取值），
所以密钥类配置永远不会进到插件页面里。入口校验也收紧：entry 必须 `.html` 结尾、相对路径、不含 `..`，
页面最多 8 个、单文件 ≤ 512 KB。

### 页面动作

页面能**读**五个只读键，也能**做**一件小事：调用本插件自己声明的、且 `read_only = true` 的工具。
声明写在清单里，所以「哪个页面能调哪个工具」在装之前就定死了：

```toml
[[pages]]
name = "overview"
title = "总览"
entry = "page.html"
actions = ["hello_greet"]      # 最多 8 个，必须是本插件已声明且 read_only 的工具
```

- 清单硬错误：动作不存在、工具可写、重复、空名字、超过 `MAX_PAGE_ACTIONS = 8`。文案点名页面与动作，
  例如 `插件 `hello` 的页面 `overview` 的动作 `hello_write` 不存在或不是只读工具`。
- 桥新增一条请求：`{type:'lumen:action', requestId, tool, args}` →
  `{type:'lumen:action-result', requestId, ok, content, isError}`；`requestId` 用于配对（按钮要等结果）。
  不在该页 `actions` 里的 `tool` 由桥直接回 `ok:false`，不发请求。
- 宿主侧再挡一次（`PluginHost::call_page_action`）：HTTP 是公开入口，前端不能当边界。
  成功走 `POST /api/plugins/{id}/pages/{name}/actions/{tool}`，返回 `{content, ok, isError, display?}`
  （`content` 就是工具返回值文本），**不弹审批**——只读工具本来就不弹；同时写一条审计
  （`kind=tool`、`action=allow`、`subject=<plugin>:<tool>`、`note=插件页面动作：<page>`、
  `meta={"source":"page",…}`）。
- 边界不变：页面仍然拿不到任何会改动磁盘/网络的工具——除非那个工具**本身**声明为只读。
  也就是说「能改动机器」这件事由工具的作者在清单里签字，页面只能行使已签字的只读部分。

协议细节、错误码与审计字段见 [插件页面动作](plugin-page-actions.md)。

## 四之四、清单体检：装之前就问一次，但只回答不修

AstrBot 那边踩过的坑很固定：插件作者把 `_conf_schema.json` 写漏一个 `description`、把图标/页面文件忘了打进包，
用户装上去只看到「不可用」。它的应对是**发布前的清单校验**与一套打包约定。Lumen 借这一半，不借另一半：
**只做体检，不自动修复**。理由很直接——体检的结论要可复现、可解释（哪条规则、哪个字段、哪句话），
一旦自动改文件，「为什么变成这样」就没人说得清了；真要修，作者改 `plugin.toml` 比宿主猜意图可靠。

分层也是 AstrBot 式的：**清单合法性**归 `PluginManifest::from_dir`（语法 / 必填 / 命名冲突 / `..` 越界，
直接 `Err`，连 `id` 都拿不到就不谈报告），**能不能跑**归体检——后者只有对照真实目录才看得见。

| 规则 | 级别 | 触发 | 为什么值得说 |
| --- | --- | --- | --- |
| wasm 缺失 | 警告 | `wasm` 指的文件不在目录里 | 打包漏了，装上必然 `加载失败` |
| wasm 0 字节 | 警告 | 文件存在但为空 | 常见于 `touch` 出来的占位文件 |
| wasm 超过 32 MiB | 错误 | `> MAX_WASM_BYTES` | 宿主会拒绝实例化，装不上 |
| 页面 entry 不存在 | 警告 | `[[pages]]` 的 `entry` 没文件 | 界面里多一个点开就 404 的入口 |
| 页面 html 超过 512 KiB | 错误 | `> MAX_PAGE_BYTES` | `GET /pages/{name}` 会直接 400 |
| 密钥配置没有 `description` | 警告 | `secret = true` 且描述为空 | 用户不知道该去哪里取，密钥又不敢乱试 |
| `min_lumen` 高于当前宿主 | 警告 | `meets_min_lumen(VERSION, min_lumen)` 为假 | 装了也不会加载（市场安装只是提前拦一次） |
| 工具没有 `description` | 警告 | `[[tools]]` 为空描述 | 模型挑工具全靠它，等于把工具藏起来 |
| 目录里有未声明的 `.wasm`/`.html` | 警告 | 顶层文件不在清单里 | 打包容易漏写，也提醒有残留 |

| 层 | 文件 | 内容 |
| --- | --- | --- |
| 规则 | `crates/lumen-plugins/src/lint.rs` | `LintLevel` / `LintIssue{level,field,message}` / `LintReport{id,version,issues,tool_count,page_count,config_count}` + `ok()` / `summary()` / `to_json()`；`lint_dir` 先判目录、再 `from_dir`、最后逐条规则；**只读**，不建库、不改文件 |
| CLI | `crates/lumen-server/src/plugin_cli.rs` | `lumen plugin validate <dir> [--json]`；在 `run_inner` 里提前处理，连数据目录都不碰；有 `error` 退出码 1，只有 `warning` 退出码 0 |
| 接口 | `crates/lumen-api/src/routes/plugins.rs` | `POST /api/plugins/validate`，`{dir}` 支持绝对路径或相对 `data_dir`；目录不存在 400，有 `error` 仍 200 + `ok:false`（一次把问题列全比 4xx 有用） |
| 测试 | `crates/lumen-plugins/tests/lint.rs` | 12 例：全绿、缺 wasm / 0 字节 / 超限、页面缺失、密钥无描述、`min_lumen` 过高、工具无描述、未声明文件、坏清单冒错、目录不存在 |
| 宿主界面 | `web/src/components/settings/PluginsSettings.tsx` | 卡片「插件详情」里的「体检」按钮；`error` 红、`warning` 黄，无问题显示「清单没问题」 |

实测（`lumen plugin validate`，fixture 插件 `hello`）：

```text
✓ hello 0.1.0 · 2 工具 / 1 页面 / 2 配置项
⚠ 页面 `docs` 的 entry `docs.html` 不存在
⚠ 配置项 `api_key` 是密钥但没有 description（用户不知道该去哪里取）
⚠ 工具 `shout` 没有 description（模型靠它决定用不用）
✓ 体检通过（3 项警告）
```

把 wasm 换成 40 MB 的稀疏文件后同一命令退出码 1，`✗ wasm 文件 `hello.wasm` 有 40000000 字节，超过宿主上限 32 MiB，装不上`。
`POST /api/plugins/validate` 对 `plugins/cfgdemo` 返回 `ok:true` 且只有 warning，对不存在的目录返回 400「目录不存在：…」；
冒烟里这三条是固定项。

### 宿主体检里的会话引用项（`lumen doctor`）

上面那套「只回答不修」的哲学，0.73.0 也照搬到了 `lumen doctor` 的两项新检查上。区别是对象从插件清单换成了
**会话里的两处外部引用**：`session.meta.presetId`（这个会话套用过哪个预设）与 `session.meta.skills`
（技能白名单）。预设被删、数据目录换了、导入时技能没跟过来——引用就悬空了。

| `Line.id` | 判定 | 等级 | 为什么放进体检 |
| --- | --- | --- | --- |
| `sessions.preset-missing` | 会话的 `meta.presetId` 在 `agent_presets` 里查不到 | 1~4 个会话 → `warn`，≥5 → `fail` | 悬空引用会让「套用预设」这件事变成「看着套过、其实什么都没套」；攒到 5 个说明是批量事故 |
| `sessions.skill-missing` | 会话的 `meta.skills` 里有 `<data>/skills/<name>/SKILL.md` 不存在、或名字不合法 | 同上 | 白名单里留着不存在的技能，等于技能面板点进去就报错，而用户不知道为什么 |

两项都标成 `fixable: false`：**只报告、不自动修**。`--fix` 遇到它们只打一行
`跳过（需人工确认）：sessions.preset-missing`，会话表一个字节都不动。

为什么不顺手清掉？因为删/改会话是破坏性的：清 `meta.presetId` 抹掉的是「这个会话套过哪个预设」的历史，
从 `meta.skills` 里删名字改的是这个会话能用的技能边界，删会话更是不可逆。体检的职责是把不一致**摆出来**
（`detail` 按名字聚合，形如 `3 个会话引用了已删除的预设：深度研究（2）、临时（1）`），至于怎么修——重建预设、
把技能目录放回去、还是承认这条会话不再需要那个引用——只有人知道。这条线和小节开头那句「体检的结论要可复现、
可解释，一旦自动改文件就没人说得清」是同一条。

技术上守两条：**一次体检只读一次 `sessions` 表**（`Store::list_session_refs` 一条 `SELECT id, meta`，含归档
与队友内部会话）加一次 `agent_presets`，其余在内存里分组，几千条会话也是毫秒级；**不新建表**，读取只看现成的
`Store` 方法。

### 加载警告

体检是**站在目录上、手动点一下**才跑；真正装上、加载的那一刻，同样的「说得不对」以前只落进
`tracing::warn!`（日志里一行，界面看不到）和离线报告的第九条规则里。这既不对称也不够用：
AstrBot 的配置面板会把「清单声明的和你实际的」摆到用户眼前，用户装完就知道哪儿不对。

所以加载期把这类**不挡加载**的问题收进 `PluginInfo.warnings`（`crates/lumen-plugins/src/host.rs`
的 `load_warnings`）：插件照样 `loaded`，工具照样注册，只是多一段「它说的和它有出入」的清单。

| 告警 | 判据 | 文案（原文） |
| --- | --- | --- |
| 钩子 `kind` 与实际能力不符 | `PluginHookDecl::kind_mismatch()`：声明 `gate`/`notify` 与钩子点推导出来的不一致 | `钩子 `tool.before` 声明 kind = "notify"，但这个点的实际能力是 `gate`（宿主会采纳它的 deny）；改成 "gate" 或删掉这个字段` |
| `reads` / `writes` 里有未知字段 | `field_errors()`：字段名不在 `HOOK_FIELDS` 里（运行时会被静默裁掉） | `钩子 `tool.before` 的 reads 里有未知字段 `tool.secret`；可用 tool.name / tool.args / …` |
| `reads` / `writes` 合法但该点读/写不了 | `field_warnings()`：字段名合法，只是超出这个钩子点的能力 | `钩子 `turn.after` 写不了 `turn.note`：turn.after 的返回值被丢弃，改不了任何东西` |
| 页面 entry 缺失 | `[[pages]]` 的 `entry` 在插件目录里找不到文件 | `页面 `docs` 的 entry `docs.html` 不存在，界面上打不开` |
| `min_lumen` 比较不了 | 空串，或不是合法 semver（此时 `meets_min_lumen` 放行） | `min_lumen `1.0` 不是合法 semver：没法比较版本，已放行加载` |
| 目录里有未声明的文件 | 顶层 `.wasm` 名字 != `wasm`，或 `.html` 不在 `pages[].entry` 里 | `目录里有未声明的文件 `hello.old.wasm`：宿主不会加载它，界面里也看不到（打包漏了？删掉或写进清单）` |

三条边界，写清楚免得误读：

- **不是错误。** 致命问题（清单解析失败、wasm 编译失败、缺依赖、缺能力授权）继续走
  `status = "error"` / `"blocked"` + `lastError`；`warnings` 只装「能加载但说得不对」。
- **每次重算，不缓存。** 存储层没有这一列，`list()` / `get()` 从落库的 `manifest` JSON 现算
  （`recompute_warnings`）——所以改了 `plugin.toml` 点一次「重载」，告警跟着变；重启进程也不会
  拿着上一次的旧值。
- **运行期的事不算。** 「`turn.before` 声明了 `writes` 但一次都没真写」「wasm panic 的栈」这类只有跑过
  才知道的问题不进 `warnings`（理由见 [`known-gaps.md`](known-gaps.md)）。

界面上两处展示，一处展开、一处只提示：

| 位置 | 行为 |
| --- | --- |
| `web/src/pages/plugins/PluginsPage.tsx` 详情卡 | 错误横幅下方一块「加载警告 N 条」，橙色左边框 + `<ul>`，每条一行；`0` 条时整块不渲染 |
| `web/src/components/settings/PluginsSettings.tsx` 插件卡 | 状态徽标旁一个橙色小圆点，`title` 里带条数与第一条的摘要；不展开长文，点进 `/plugins` 看全文 |

接口与类型：`GET /api/plugins`、`GET /api/plugins/{id}`、`scan` / `reload` 的返回值都自带该字段，
`#[serde(default, skip_serializing_if = "Vec::is_empty")]`——**空数组不序列化**，没有告警的插件
JSON 形状与之前完全一样（详见 [`docs/API.md`](../API.md)）。离线体检（`lumen plugin validate`）仍然保留：
它比加载多了 `error` 级规则，而且装之前就能跑。

## 四之五、签名：先验钥匙再验内容

市场的 `sha256` 只回答「wasm 与索引是否一致」。它回答不了「这份索引是不是作者写的」：
把 `index.json` 里的 `sha256` 和 `path` 一起换掉，摘要校验照样通过。所以索引本身需要一个
**作者签名**——0.26.0 起仓库可以带 ed25519 签名链，格式号 `lumen-index/1`。

```
私钥（作者手里）→ 签 index.json → 公钥（安装方信任列表）→ 验签 → 再按 sha256 校验每个 wasm
```

**签名对象是规范化字节**，不是文件字节：把 `signature` 置成空串 `""`，其余字段（含 `keyId`）原样保留，
按 `RegistryIndex` 的 `#[derive(Serialize)]` 声明顺序 `schema → format → name → generatedAt → keyId → signature → plugins`
用 `serde_json::to_vec` 序列化成紧凑 JSON。字段顺序就是协议的一部分，换语言实现签名工具时要照抄这份序列，
不能依赖 map 迭代顺序；写盘时的缩进与换行不参与签名（验签方重新序列化即可得到同一份字节）。
`keyId` 是公钥 hex 的前 16 位，留在签名里是为了密钥轮换后还能认出这版是谁签的。

**验的是两层，顺序不能反**：

1. **钥匙**——`keyId` 声称的公钥能不能验过这段签名（`verify_with_key`）。这一步拦的是"索引被改过"。
2. **内容**——签名过了才轮到 `sha256` 逐条核对（`verify_entry` / `lumen plugin verify <index.json>`），拦的是"wasm 被换过"。

先验内容再验钥匙等于白验：内容清单本身就是不可信输入。

**信任策略放在设置里**（`AppSettings.plugins.trustedKeys` / `retiredKeys`，一行一个 32 字节公钥 hex）：

- 默认空 = **不强制签名**。这一条是为了兼容：0.26.0 之前生成的仓库没有 `signature`/`keyId` 字段，装了新版也不该突然装不上。
- 非空 = 强制。此时「没签名 → 拒装」「`keyId` 不在列表 → 拒装」，文案会区分这两种情况，并指出该把哪把公钥加进去、或让作者用 `--sign` 重签。
- 公钥归一化（`0x` 前缀、大小写、空行）在写入设置时就做掉，坏 hex 在 `PATCH /api/settings` 阶段 400，而不是等到安装时才炸。

**换钥匙需要过渡期**，所以信任分成两段。`trustedKeys` 是当前密钥：新包必须命中，否则拒装。`retiredKeys` 是已退役密钥：旧包命中它仍然能装，但会被打标——市场条目显示灰色「旧密钥」胶囊，安装响应带 `signatureWarning`，提示「旧密钥签名：…（建议用新密钥重签后重新索引）」。验签结论因此是三态：`Active`（当前密钥命中）/ `Retired`（退役密钥命中，打标放行）/ `Untrusted`（都没命中，拒装）；索引没签名时另记 `unsigned`。判定只做集合比较，真正的签名仍由 ed25519 验证，两者不混。

这样轮换就是三步：生成新钥匙 → 新公钥进「当前密钥」、旧公钥挪进「已退役密钥」→ 用新钥匙重新索引并重签旧插件，清完退役栏。关键在于 `trustedKeys` 为空时**依旧不强制签名**，`retiredKeys` 只扩大「可接受」集合、不负责收紧，所以老配置读进来行为不变。

CLI 侧：`keygen`（生成 `signing.key`/`signing.pub`，私钥 600，已存在拒绝覆盖）、`index --sign`（签名并写 `keyId`）、`verify <index.json> --pub`（验签 + 逐条摘要，失败退出码 1），`verify` 还可重复带 `--retired <pub>` 验旧索引，命中时打印「⚠ 旧密钥签名…建议重签」。界面侧市场面板显示签名胶囊（`已签名 · keyId abc…（可信）` / `旧密钥` / `未签名` / `签名不可信`），未通过信任策略时安装按钮禁用并就地给原因。

**边界**：签名保的是"索引与 wasm 的发布链路"，不保作者身份——公钥仍然要带外核对（仓库 README、作者主页）。也没有在线撤销列表：钥匙泄露只能换钥匙重签，并通知安装方更新信任列表；退役栏只解决「换钥匙时旧包不断档」，不能把已泄露的钥匙变成可信——它仍然要求签名本身验得过。

## 四之六、依赖：先说清需要谁

清单里可以写

```toml
[dependencies]
base-tools = ">=0.2.0"
text-kit = "*"
```

三件事由宿主负责，插件作者不用写安装脚本：

1. **顺序**：`registry::resolve_order` 做拓扑排序，同层按 id 字典序，保证同一份仓库每次给出同一份顺序；`lumen plugin deps <id>` 打印依赖树，环用 `↻` 标出并停止展开。
2. **缺失**：加载期不满足依赖的插件不加载，`status = "error"`、`lastError` 写明「缺少依赖 `x >=1.2.3`（当前未安装 / 当前 0.1.0）」。它仍然出现在列表里——用户能看到「为什么没生效」，而不是插件凭空消失。
3. **回滚**：`install` 装完发现依赖不满足，会把刚落盘的目录删掉再返回 400，避免留下一个永远加载失败的插件；`POST /api/plugins/install-order` 让前端在装之前就能预览顺序与缺失项。
4. **找环**：拓扑排序排不出来的部分就是环，`registry::dependency_graph` 把整张图摊开——`nodes` / `edges` / `order` / `cycles` / `missing`。环检测用 Tarjan 求强连通分量，每个带环的分量给**一条闭环路径**（`a → b → a`，自依赖是 `a → a`）：这里要回答的是「环在哪」，不是「能凑出多少条简单环」，两两互指的四个节点会有十几条简单环，逐个列只会把错误列表撑爆。环上的插件一律不加载（`status = "error"`，`lastError` 为「检测到依赖环：a → b → a」），`GET /api/plugins/graph` 与 `lumen plugin graph` 输出同一份结果（后者有环时退出码 1），插件页把它画成分层的方块 + 箭头图——环上的节点与边标危险色，缺依赖列在卡片底部。

设计取舍：约束只支持 `*` / `>=x.y.z` / `=x.y.z`，不做完整的 semver range。理由是插件之间的依赖关系通常只有「要这个 API」和「要这个修订」两种诉求，范围语法会带来「同一台机器装出不同组合」的排查成本，而 `>=` 已经能表达向下兼容。

## 四之七、安装一个插件，先把它欠的装上

上一节说的是「装进去之后不满足依赖会怎样」——不加载、标 error、能改配置但跑不起来。这一节补上前面那一步：
用户点的是一只插件，缺的依赖由安装口自己按顺序补齐，而不是让用户照着错误提示一个个去仓库里翻。

**先算账，再动手。** `registry::plan_install` 从目标出发，按清单里的 `dependencies` 在**同一个仓库**里递归取闭包，
每个依赖四选一：

1. 本机已装、版本满足约束 → 进 `already`，这次不碰（也不再往它自己的依赖里走）；
2. 本机已装、版本不满足 → 进 `version_issues`（`(id, 约束)`）。**不擅自升/降级**：机器的版本是用户的状态，
   安装口替它做决定会顺手破坏别的插件；
3. 本机没装、仓库里有 → 进待装闭包，继续递归它自己的依赖；
4. 本机没装、仓库里也没有 → 进 `missing`（`(依赖方, 需求标签)`，标签形如 `base >=0.2.0`）。

待装闭包交给现成的 `resolve_order_nodes` 排序（被依赖的在前、同层按 id 字典序），排不出来就是环，
文案沿用「检测到依赖环：a → b → a」。闭包里只留「这次真要装」的节点：已满足的和仓库里没有的已经记在案上了，
再塞进排序输入只会被当成缺依赖重报一遍。

**两个入口，两种语气。** `plan_install_report` 挡路也返回 `Ok`——界面要能拿出原因来显示，而不是只收到一句 400；
`plan_install` 是裁决版，挡路即 `Error::bad_request`，文案直接给人看：

```text
插件 `kit` 需要 `ghost *`，仓库里没有
本机 `base` 是 0.1.0，不满足 `>=0.2.0`
```

对应两个出口：

- `GET /api/plugins/market/plan?repo=&id=`：`{repo, id, order, already, install:[…条目摘要], blocked:{versionIssues, missing, reason}}`。
  `order` 是「这次会装的顺序」，`already` 是已满足的依赖；`blocked` 非空时**也是 200**，前端拿它禁用「继续安装」。
- `POST /api/plugins/market/install` 带 `withDependencies: true`：先 `plan_install`（有挡路就 400，一句原因），
  再按 `order` 逐个装（远程仓库每个包都要 `materialize` + 摘要校验，装完 `cleanup`；本地目录直接装），
  响应在原有字段之外多 `installed`（这次真装上的，按顺序）与 `already`（本来就满足的）。

**失败要说得清。** 任何一个包装不上，`withDependencies` 不回滚已经装好的那些——本地目录安装本来就没有事务，
假装回滚只会留下更乱的状态。响应改说清三件事：装到第几个失败、失败的是谁、已经装好的是哪些：

```text
按依赖安装失败：第 2/3 个 `kit` 没装上（插件 `kit` 要求 `base >=0.3.0`）；已经装好：base（不回滚，需要的话手动卸载）
```

CLI 是同一套判断（`lumen plugin install <id> --repo <dir|http> [--with-deps] [--dry-run]`）：

```bash
lumen plugin install kit --repo ./market --with-deps --dry-run
# 将安装：base 0.2.0 → kit 0.3.0（已满足：core）
lumen plugin install kit --repo ./market --with-deps --yes
```

`--dry-run` 只打印计划（挡路时打印「装不上：…」并退非零）；`--with-deps` 按计划逐个装，多只插件时确认文案带
「（第 n/总数 个）」。本地目录安装没有索引，算不出闭包，所以这两个参数必须配 `--repo`。

界面同理：市场条目声明了 `dependencies` 的，点「安装」先请求 plan，弹一层「需要先安装依赖」——按顺序列出
`id v版本`，标明哪个是目标、哪个已满足、哪个版本够不够；`blocked` 非空就把原因写在弹层里并禁用「继续安装」。
按钮是「取消」/「继续安装（含依赖）」。申请了 `http` 的条目仍然再过一层联网确认，两道确认都要过。

**边界**：只在同一个仓库里找依赖。跨仓库拼接需要用户明确指定「从哪个仓库补」，否则同名插件谁都能顶替，
是比缺少依赖更坏的事。

## 四之八、配置的历史：改错了要能退回去

DSH 的「补丁行可回滚」给了一个很具体的提示：只要每次落盘都能指认「改的是哪一行」「上一版长什么样」，
用户就敢在设置页里动手。插件配置照这个思路做，但粒度是**整份配置**而不是行——`[[config]]` 的键是插件声明的，
按行回滚会把「这一键的旧值」和「那一键的新值」拼成一份从未存在过的配置。

### 存储：快照是追加写的

`save_values` 成功写入且值与上一版不同时，在 `<data>/plugin-config/history/<plugin-id>/` 追加

```text
20261129T201430123Z-a1b2c3.json
{"savedAt":"2026-11-29T20:14:30.123Z","values":{"api_key":"sk-...","mode":"thorough"}}
```

- 文件名 = `%Y%m%dT%H%M%S%3fZ`（UTC，毫秒）+ 6 位十六进制随机后缀；时间与文件名都单调递增，`ls` 的顺序就是时间顺序，同一毫秒内连续保存也靠进程内 `AtomicI64` 保证不重名。
- 权限 600（先写同目录 `.xxx.tmp` 再 `rename`，崩在半路不会留下半个 JSON）。密钥**保留原值**：回滚要把它写回去；掩码只发生在读接口上。
- 最多 20 份（`config_history::MAX_VERSIONS`），超出删文件名最小的那份——它一定是最旧的。

### 接入点：放在 save_values 里

```text
PUT /config ─┐
CLI config-set ├→ save_values ─→ 与上一版比较 → 变了才 append 快照 → 裁剪到 20
导入 / 同步 import ─┘
```

比较的是「按当前清单归一化后的值」（缺键补默认值、清单外键忽略），所以「只提交了 `mode`、`api_key` 没动」这种
部分保存不会被误记成新版本；旧文件读坏时按「视为变化」处理，用户还能靠一次保存把坏文件覆盖掉。

### changed 怎么算

`ConfigVersion.changed` 是**与上一版相比变化的键**，首版为全部键。做法是列出全部快照后按时间正序两两 `diff`，
而不是在写盘时把差异记下来：快照会被 20 份上限裁剪、可能被手改或被同步工具塞进来，事后重算永远和磁盘一致。
界面拿它显示「时间 · 变化了哪些键」，省得用户逐版点开对比。

### 回滚：读 → 校验 → 写 → 再留档

`POST /api/plugins/{id}/config/rollback {"file":"..."}` 的顺序是固定的：

1. `read_version` 读出旧值——`file` 必须是 `list_versions` 里出现过的名字，`../x.json` 一律 400（白名单是「列表成员」，不是正则）；
2. 按**当前**清单逐键 `check`。插件升级后旧快照里的 `mode` 可能已经是废弃枚举，这时宁可 400 也不写进去；
3. `save_values` 写回，走的是与普通保存完全相同的一条路径（含未知键校验、tmp+rename）；
4. 这次写回本身又满足「与上一版不同」，于是再记一条快照——**回滚也是一次保存**，退回去之后还能再退回来。

响应里的 `values` 同样把 `secret` 掩码成 `••••`，`savedAt` 是这次写盘产生的时间。

### 界面

设置页「插件」的表单下面是可折叠的「历史版本」：一行一版，左边「时间 · 变化键（最多 3 个，多了写『等 N 个』）」，
右边「查看」（弹只读键值表，密钥显示 `••••`）与「恢复这一版」（二次确认）。恢复成功后重新 `GET /config` 刷新表单，
提示「已恢复到 <时间>」。少于 2 个版本时整块不显示——只有一版时没有可退的东西，露出来只会让人以为坏了。

### 边界

- **不记「谁改的」**：本地单用户应用，审计价值有限，反而要让快照格式背一份身份信息。
- **不合并快照**：内容是整份配置，20 份 × 最多 32 个键，体积上限不过几十 KB，压缩收益抵不上「历史可读」。
- **不跨插件**：目录按 plugin id 分。卸载插件只删 `plugins/<id>/`，`plugin-config/<id>.json` 与它的历史仍留在磁盘上（重装同一插件还能接着用），要清就手动删 `<data>/plugin-config/history/<id>/`。
- **只回滚值，不回滚清单**：`[[config]]` 的声明属于插件版本，跟 wasm 一起走。

### 跨机同步

历史本身也能跟着同步包走：`includeHistory`（API）或 `--history`（CLI）打开后，每个插件最多带 20 条快照，同名 `file` 跳过，历史里的 secret 始终掩码。实现、限制与回填规则见 [插件配置历史随同步包](plugin-config-history-sync.md)。

实测（临时实例端口 7893，`BIN=target/debug/lumen PORT=7893 bash scripts/smoke.sh`）：

- `cargo test --workspace` 433 项；新增 `crates/lumen-plugins/tests/config_history.rs` 8 例：保存两次得 2 条、值不变不记、`changed` 首版为全部键后只列变化键、写 25 次只剩 20、回滚写回旧值并再记一条、`../x.json` 400、快照权限 600、回滚按当前清单校验；
- smoke 263 项（原 260 + 3）：保存两次后 history ≥ 2 条、`GET .../history/{file}` 里 `api_key` 是 `••••`、回滚后 `GET /config` 的 `mode` 回到旧值。

## 四之九、配置改了啥，一眼看明白

「历史版本」只回答「有哪几版」，「查看」只回答「这一版长什么样」。真正要判断的是**改了哪一个键、从什么改成什么**：
`api_key` 换了、`mode` 从 fast 变成 thorough、某个键上一版有这一版没了。逐版点开对比是全靠眼睛的活，
所以差异由后端算，界面与 CLI 只负责画。

### 差异从哪来：还是磁盘上那两份快照

没有新增任何「变更日志」：两条路径，拿到的都是已经存在的两份 `{"savedAt","values"}` JSON。

```text
diff_versions(data, id, older, newer)        快照 ↔ 快照（两份都在 history 目录里）
diff_against_current(data, id, file, current) 快照 ↔ 当前配置（当前配置由调用方给）
```

`diff_against_current` 的当前值不由库自己读：API 层用 `manifest::load_values` 取（它与 `GET /config` 同源），
测试里可以直接喂一份 `Value`，不必真落盘。这样「历史里的一版」和「现在生效的一版」在同一个坐标系里比。

### 方向恒按时间，不按谁先被点到

每一行差异都是 `before` = 较早那一侧、`after` = 较晚那一侧，与请求顺序无关：

- 快照 ↔ 快照：按 `savedAt` 排；`VersionDiff.file` 是较新那份、`other` 是较旧那份；
- 快照 ↔ 当前：`file` 是快照、`other` 是 `current`（当前永远最新）。

所以「用新的一版对比旧的一版」和「用旧的一版对比新的一版」看到的是同一张表，界面不会因为先点了哪一行而反向。

### 三列怎么分类

| 形状 | 含义 | 界面上色 |
| --- | --- | --- |
| `before: null`、`after: 值` | 这一版**新加**了键 | `settings-diff-add`（绿） |
| `before: 值`、`after: null` | 这一版**删掉**了键 | `settings-diff-remove`（红） |
| 两侧都有值但不等 | 改值 | `settings-diff-change`（金） |
| 两侧取值相同 | 落进 `unchanged`（只给键名，不带值） | 不上色，收在表下一行 |

键名是两侧并集、字典序，所以同一份差异永远同一个顺序，截图对得上。比较用 `serde_json::Value` 的相等
（对象键序不影响判断，`1` 与 `1.0` 算不同值——配置本来就不该在这上面摇摆）。

### 密钥：只出现 ••••

清单里 `secret = true` 的键，两侧值一律换成 `••••` 且 `secret: true`，前端据此标「（密钥）」。
实现上不猜键名，而是读 `<data>/plugins/<id>/plugin.toml` 拿 secret 键集合：

- 清单读不到（插件已卸载/目录被挪走）→ **所有键都当密钥**。这是安全侧默认：宁可整表打码，也不把明文塞进响应；
- 密钥改过的话差异里会出现 `api_key: •••• → ••••`——**能看出「密钥换了」，看不出换成什么**；两侧相等则落进 `unchanged`，连 `••••` 都不出现。

这是与 `GET /config/history/{file}` 同一条规矩：明文只活在磁盘上，任何读路径都打码。

### 接口

```text
GET /api/plugins/{id}/config/history/{file}/diff?against=current|<file>
→ {"plugin":"kinds","diff":{"file":"2026...-a1b2c3.json","other":"current","changes":[{"key":"mode","before":"fast","after":"thorough","secret":false}],"unchanged":["api_key"]}}
```

- `against` 缺省 `current`；给别的快照文件名就是那两版对比；
- `{file}` 必是 `list_versions` 里的成员 → 不在就 404（与「这一版不存在」同语义）；
- `against` 不是 `current` 又不在列表里 → 400，提示只能是 `current` 或某一份快照的名字；
- 文件名必须只含 `[A-Za-z0-9._-]` 且不含 `..` → 否则 400。白名单仍然是「列表成员」，正则只是第一道闸；
- 历史为空 → 404（这一版不存在），不是 200 带一张空表：空表会让人以为「两版一样」。

### CLI

```text
$ lumen plugin config-history kinds
kinds 的配置历史（2 版，新 → 旧）
  2026-11-29 20:14:30 · 20261129T201430123Z-a1b2c3.json · 变更 1 个键
  2026-11-29 20:11:02 · 20261129T201102450Z-9f8e7d.json · 变更 2 个键
  看某一版改了什么：--diff <文件> [--against current|文件]

$ lumen plugin config-history kinds --diff 20261129T201430123Z-a1b2c3.json
kinds：20261129T201430123Z-a1b2c3.json ↔ current（1 个键变化，1 个未变）
  mode: fast → thorough
```

带 `--diff` 时不列版本、只打印差异：`key: 旧值 → 新值`，新增写 `(新增)`、删除写 `(删除)`，密钥两侧都是 `••••`。
`--against` 依赖 `--diff`（clap 的 `requires`），单给会被参数解析挡下；`--against` 指向不存在的快照是运行期报错，
提示里带上「跑 config-history 看现有版本」，不让人对着一个文件名干瞪眼。

### 界面

设置页「插件」的「历史版本」每行末尾从两个按钮变成四个：查看 / 对比当前 / 与上一版对比 / 恢复这一版。

- 「与上一版对比」= 与列表里下一行（更旧的那一版）比；最老的一版没有「上一版」，按钮 `disabled` 并带说明 title；
- 差异表就地展开在**被点的那一行下面**，不是弹窗：行与表的位置关系本身就说明「哪一版在跟谁比」，关掉窗口不会丢上下文；
- 一次只展开一行（再点另一行就换），表头写明两侧是谁，表下一行列出未变的键；
- 三条上色分别对应新增 / 删除 / 改值，深浅都走 `--diff-add-bg` / `--diff-del-bg` / `--accent-third`，明暗主题各一套。

少于两个版本时整块历史仍然隐藏——但判据从「≥2 版」放宽到「≥1 版」：只有一版时「对比当前」依然有意义
（那一版就是「上一次改之前」），只有「与上一版对比」没有对象。

### 边界

- **不算「谁改的」**：快照里没有身份，差异里也不编一个。
- **不做逐行 diff**：配置是键值对，不是文本；逐行 diff 会把 `{"a":1,"b":2}` 的重排当成改动。
- **不缓存差异**：每次请求现读两份文件、现算并集。20 份上限、每份几十个键，成本可以忽略；缓存反而要处理「快照被同步包塞进来」的失效。
- **`unchanged` 只给键名**：给值就等于给了一份 `GET /config` 的镜像，还得重新处理掩码。

实测（`cargo test --workspace` + smoke）：

- `crates/lumen-plugins/tests/config_diff.rs` 8 例：新增/删除键、改值、secret 掩码、显式 secret 键优先于清单、
  清单缺失时全掩码、`against=current`、非法文件名（含 `../`）、快照内容不可解析；
- `crates/lumen-api/tests/plugin_config_diff_api.rs` 3 例：对当前的差异形状与掩码、两版之间的时间方向、400/404 分支；
- smoke 加 4 项：历史为空时 diff 404、`--diff` 的 CLI 输出含 `mode:`、`against=nope.json` 400、diff 接口给出逐键差异。

## 四之十、指令：不进模型的快捷方式

钩子改的是「一次工具调用」，指令改的是「一整轮」。AstrBot 的 Star 可以注册命令，用户打
`/hello` 就直接进插件函数；在 Lumen 里这件事被压到清单上——`[[commands]]` 指向本插件的一个工具，
命中后宿主自己跑工具、自己写消息，**一个 provider 请求都不发**。

```toml
[[tools]]
name = "hello_greet"
description = "向指定名字打招呼"

[[commands]]
name = "hello"           # `^[a-z][a-z0-9_-]{0,31}$`，插件内唯一、宿主侧全局唯一
description = "打个招呼"  # 可选；composer 下拉与 `GET /api/commands` 都用它
tool = "hello_greet"     # 必须是本插件已声明的工具
```

### 为什么值得单独做一条路

- **省一次 prompt**：`/stats`、`/remember 一句话` 这类活答案由代码决定，让模型转述只是把确定的东西变不确定，还按 token 计费。
- **省一份上下文**：普通回合要把整段历史发给模型；指令回合不读历史、不建 prompt，长会话里也不会「因为查个状态顺手折叠一次」。
- **可预测**：工具返回什么，用户就看到什么。没有模型改写、没有半路拒答，调试插件时看到的就是真身。

代价是**表达力只到工具为止**：指令不能让模型接着往下想。需要模型参与就发普通消息，或者让工具自己调
（插件手里没有 provider，这条边界是刻意的）。

### 参数：原样交给插件，不猜语义

```json
{ "text": "世界 你好", "args": ["世界", "你好"] }
```

`text` 是 `/hello` 之后那段的原文（保留内部空白），`args` 按空白切分。宿主不解析位置参数、
不做引号分组——`/remind 10m 喝水` 与 `/echo "a b"` 的解释权都在插件：想结构化就自己拆 `args`，
想整段当自然语言就只读 `text`。这条取舍的理由和 `[[config]]` 一样：宿主少一个语法，插件就少一次
「升级后被宿主的新规则改行为」。

不想写解析就声明参数模板 `args = ["env", "replicas"]`：`/deploy staging 2` 的入参变成
`{"env":"staging","replicas":"2","args":["staging","2"],"raw":"staging 2"}`（一律字符串，类型转换
留给插件），少给一个词只回 `用法：/deploy <env> <replicas>` 且不调工具，多给的词仍留在 `args` 里；
没声明 `args` 的指令保持上面的 `{text,args}` 形状，旧插件不用改。

### 事件序列：和普通回合同一条管道

命中的回合复用现有 `ChatEvent`，不新增事件类型：

```text
turn_started → message_created(用户) → message_created(助手) → text_delta
             → message_updated → usage → context_updated → turn_finished
```

- `usage` 的 tokens 全 0、`costUsd` 0，`providerId`/`modelId` 记成 `plugin-command`：统计里**看得见这一轮**（`requests` +1），但 prompt 不增长；轨迹也不会出现「有消息没账」的空窗。
- 助手消息照常落库（`meta.pluginCommand.name` 记下命中哪条指令），刷新页面还在；`status` 与工具成败一致——工具报错时消息 `error`，正文是「插件指令 `/hello` 执行失败：…」。
- 跳过记忆抽取与自动折叠：这一轮没有模型输入，抽出来只会是用户自己的原话。`turn.after` **照发**——钩子订的是「回合结束了」，不是「模型跑过了」。

### 命中与不命中

第一段（去掉 `/`）能对上已注册指令才算命中；对不上就是普通文本：`/foo 你好` 整句进模型，
不报错、不吞字。理由是斜杠在中文输入里太常见（`/api/commands`、路径、正则），把「打错指令」变成红色错误
只会让用户不敢用。宿主侧重名也不报错：两个插件都注册 `hello` 时按插件 id 字典序先到先得，
后者被跳过并记一条 warn——装一个插件不该让整机起不来，用户想要的 `hello` 至少有一个能用。

### 三个接入点，一份数据

| 位置 | 用法 | 实现 |
| --- | --- | --- |
| 回合层 | 用户发 `/hello 世界` | `turn.rs` 在 `build_system_prompt` 之后、任何 provider 请求之前短路：`host.run_command(name, args)` |
| 接口 | 前端下拉的数据源 | `GET /api/commands` → `{items:[{name,description,plugin,tool,args}],pluginAvailable}`；没装宿主时 `items:[]` + `pluginAvailable:false`，不 500 |
| CLI | 终端里看装了哪些指令 | `lumen plugin commands [--json]`：只读目录扫描（和 `plugin deps` / `hooks` 一样不建库、不起服务） |

composer 的补全很克制：输入框以 `/` 开头且**还没打空格**时才浮出下拉（`name — description`，
声明了 `args` 时名字后跟灰色 `<env> <replicas>` 占位），点一下填成 `/hello `，`Escape` 收起；一条指令都没有时整块不渲染，输入框行为和没有这个功能时完全一样。

实测（`BIN=target/debug/lumen PORT=7891 bash scripts/smoke.sh`）：

- `cargo test --workspace` 456 项；`crates/lumen-plugins/tests/commands.rs` 11 例（清单解析、非法 name/未声明 tool/重复与超限被拒、重名先到先得、`run_command` 命中/未命中/工具报错、`text`+`args` 切分，以及参数模板的解析/非法与重复/超过 8 个被拒）与 `crates/lumen-agent/tests/plugin_commands.rs` 5 例（`/hello 世界` 时 mock provider 的请求计数为 **0**、助手消息是工具输出、usage 全 0；`/unknown` 与正文里的 `/api/commands` 都走模型；`/deploy staging 2` 的具名映射与多给词、少参数回用法行且仍 0 请求）；
- smoke 274 项：`GET /api/commands` 列出 fixture 的 `hello`、`lumen plugin commands` 输出含 `/hello`、发 `/hello` 后会话里出现插件写的助手消息、该轮 `lifetime.promptTokens` 增量为 0；参数模板再验 `args` 数组、`/deploy staging 2` 的入参写进助手消息、`/deploy staging` 回用法行。

## 四之十一、能力授权：签发在安装期，生效在加载期

市场那层「申请 `http` 要先确认」只覆盖了**一条安装路径**：本地目录安装、`lumen plugin install`、
装完直接改磁盘上的 `plugin.toml` 再重载，都能绕过那次点击。所以权威点不在安装期，而在
**宿主加载/启用期**——清单声明的是「申请」，`plugin_grants` 表里记的才是「授权」：

| 能力 | 级别 | 默认 | 未授权时 |
| --- | --- | --- | --- |
| `http` | 风险 | 不授予 | `status = blocked`：工具/指令/钩子不注册，`/pages` 409 |
| `kv` / `log` / `time` | 常规 | 首次加载自动授予（留一条 `auto` 审计） | 只在被显式撤销后拦，撤销后不会再被「默认」补回来 |

闸门插在 `HostInner::sync_one` 里、依赖与成环判定之后、`LoadedPlugin::open` 之前：
`status="blocked"` + `last_error = "需要授权：http（在「插件」页的能力授权里勾选，或用 \`lumen plugin grant <id> http\` 授权）"`。
授权/撤销都走 `POST /api/plugins/{id}/grants`，成功即**就地重载该插件**，不用重启进程；
正在跑的那一次工具调用不打断，下一次调用由 `check_permission` 拦住。

`lumen-plugins` 不认识 `lumen-store`（依赖方向要保持），所以宿主只依赖一个
`GrantResolver` trait，`StoreGrants` 实现放在 `lumen-api`（读 store + 200ms 缓存），
`lumen-server` 复用同一条 `plugins_bridge::new`。细节、v8 迁移的 SQL 与「为什么不放在安装期」
写在 [`plugin-capability-grants.md`](plugin-capability-grants.md)。

## 四之十二、待确认动作：宿主看得见，也能撤回

页面动作的确认权原来只长在 iframe 里：插件页面调一个可写工具 → 宿主回 202 + `approvalId`，
那条确认条渲染在页面自己身上。可令牌挂在**宿主内存**里，页面只是一块 `sandbox="allow-scripts"`
的 iframe：换了标签、关了浮层、页面脚本崩了，那条令牌就变成了没人管的东西——用户在别的地方
完全看不出「有个可写动作正卡着」。

所以把账本挪了一半出来：

| 接口 | 作用 |
| --- | --- |
| `GET /api/plugins/page-actions/pending` | `{ttlMs, max, items:[{id, plugin, page, tool, sessionId, ageMs, remainingMs}]}`，最老的排在最前 |
| `POST /api/plugins/page-actions/{id}/cancel` | body 可选 `{note}`；成功 `{ok:true, id, cancelled:true}` |

**令牌 TTL 120 秒**（`PAGE_APPROVAL_TTL`，同值以 `ttlMs` 回给前端做倒计时），内存里最多留 50 条
（`PAGE_APPROVAL_MAX`）。令牌一次性：允许、取消、过期、归属不匹配都会消耗它，`confirm` 再点一次是 400。

**为什么 GET 不清过期项**：清理只在 202 与 confirm 这两条路径上做，读接口纯粹是「看一眼」。
要是 GET 顺手把过期项删了，同一条令牌在两次读之间会时有时无，前端那个倒计时就没法解释自己
看到的数字；更糟的是 15 秒一次的轮询会把用户本该看见的「这条已经过期了」直接抹掉。读不做写：
过期的条目照旧留在 `items` 里，`remainingMs` 给 0，由界面自己淡化。

**取消写审计**：`kind=tool`、`subject=<plugin>:<tool>`、`action=deny`、`note=插件页面动作：<page>（已取消）`
（带自定义 note 时接 ` · ` 后缀），`meta={source:"page", approvalId, plugin, page}`，会话归属照抄令牌。
撤回和在 iframe 里点取消落的是同一张审计表，事后按「插件页面动作」查能一起看到。不存在的 id 是
404「确认号不存在或已处理」，已过期是 410「确认号已过期」——两种都不写审计：什么都没发生的事
不该在账上留一行。

**iframe 无权确认**：页面里那条确认条仍然要用户点，但它只是宿主渲染的一块界面——消息桥只放行
只读调用和「首发 202」，页面自己既列不出队列，也拿不到别的令牌的 id。撤回只从宿主页面发起：
`/api/plugins/page-actions/{id}/cancel` 不在 iframe 的 postMessage 通道上，只能由宿主界面
（`PluginsPage` 的「待确认的动作」横幅）带着会话令牌调。换句话说，把确认权收回来不是给 iframe
多加一个按钮，而是把入口搬到 iframe 外面。

前端这边：横幅 15 秒轮询一次（页面隐藏或卸载就停），倒计时每秒本地递减、归零自动重拉；
拉取失败一律静默——它是旁路，不该用错误打断用户手里的事。取消成功提示「已取消，这条确认号作废」，
列表随之变空且之前确实有条目时再补一句「已无待确认动作」。
`crates/lumen-api/tests/page_action_pending.rs` 三个用例钉住这三件事：202 之后列表里有它、
撤回之后列表干净且审计多一行 deny、不存在/过期分别 404/410。

## 四之十三、台账按天留存：重启也不丢趋势

运行时台账原来只有一份：`StatsRegistry` 里的 `Mutex<BTreeMap<插件, PluginStats>>`。它回答的是
「**这个进程**跑成什么样」——重启清零、没有历史，「昨天谁崩了多少次」在重启后就查不到了。把整份
台账定期序列化也不对：总计数会重复写，清零又会被下一次快照写回来。

所以分工是两份数据、两个问题：

| 数据 | 位置 | 生命周期 | 回答的问题 |
| --- | --- | --- | --- |
| 累计台账 | `StatsRegistry` 内存 | 进程内，`reset()` 清零 | 现在谁慢、谁错、谁被钩子拦了 |
| 按天台账 | `plugin_stats_daily` 表 | 落库，保留 90 天 | 昨天/上周的趋势，重启后仍在 |

**增量而不是快照**：`StatsRegistry::delta_batch()` 返回「当前 − 已提交水位」的差，**不动水位**；
调用方写库成功之后再 `commit_delta(generation)` 提交，水位才推进。宿主每 60 秒取一次增量，逐插件
写一行 `(plugin_id, day)`；周期里没有流量就什么都不写。`reset()` 会把水位一起清掉——否则清零后
第一次 flush 会算出负差，被 `saturating_sub` 压成 0，插件就像「从来没跑过」一样再也不进按天表。

### 写库失败不丢：两段式提交

0.47 之前是「取出即推进」：`take_delta()` 交出去的同时把水位推到当前值。于是某一条 upsert 失败
（数据库忙、磁盘满、WAL 回滚）时，那一轮的差已经不在台账里了——单条失败只留一行 `warn!`，
那一分钟的数字就永久丢了。趋势图上看不出来（少一点没人报警），但它确实是丢数据。

现在拆成两段，公开 API 三个口子：

| 调用 | 作用 | 失败时 |
| --- | --- | --- |
| `delta_batch() -> StatsDeltaBatch` | 拷贝「当前 − 已提交水位」，**不推进水位** | 无副作用，可以反复取 |
| `commit_delta(generation) -> bool` | 只有 `generation` 与最新批一致才推进水位、清窗口值 | 返回 `false`，水位与水窗口值原样不动 |
| `take_delta()` | 0.47 的单段兼容口子：取完立刻提交 | 写库挂了这份差就没了 |

`StatsDeltaBatch` 的形状：`generation: u64`（单调递增的批次号）、`entries: Vec<(插件 id, StatsDelta)>`
（按 id 升序）、以及一个私有的 `watermark`。语义三条：

1. **取不算数，提交才算数**：写库成功才 `commit_delta`。没提交的批次下一轮 `delta_batch()` 里
   原样还在，且**和新到的流量累加在一起**（水位没动，差自然是「旧的 + 新的」）。
2. **同一 `generation` 的批次自洽**：期间没有新流量时，重复 `delta_batch()` 返回同一批（同一
   `generation`、同样数字），所以「写库失败 → 重试同一批」是安全的。有新流量则给新 `generation`。
3. **旧 `generation` 提交通不过**：`reset()` 会让批次号前进一格并丢掉在飞的批次，所以「清零前
   取的、清零后才回来提交」的批次返回 `false`——否则它会把清零前的计数写回水位。

两个细节值得单独说：

- **提交推进的是「批次自己那份差」（`persisted += delta`），不是「把水位抄成当前值」**。批次
  生成之后新记的调用不在这一批里；抄当前值会把它静默标成已提交，那才是真丢数。多线程争抢下
  两种写法的差别就是「少一分钟」和「少一次调用」的差别。
- **窗口值（`max_micros` / `last_error`）只在「没被新流量顶掉」时才清**。批次交出去的
  `max_micros` 存在私有 `watermark` 里；提交时如果 `pending_max` 已经更大（批次取走之后又来了
  一笔更慢的），就留着让下一批再报一遍。落库那边 `max_micros` 是 `MAX()`、`last_error` 是
  `COALESCE`，重复报同一个数不会把数字算大，而漏报会让「这一天最慢的一次」凭空消失。

**为什么不做「失败条目排除表」**：那等于给「写失败的条目」盖一个「下次别再算」的章——可它从来
没成功写进去过，排除它就等于把这一分钟正式丢掉，只是丢得更安静。水位就是这张排除表的反面：
**没提交的，一律还在**。所以这里没有任何「已失败」状态，只有「已提交」和「还没提交」。

**写入口只有一处**：`crates/lumen-server/src/main.rs` 的 `spawn_stats_flush` 在 tokio 运行时里
起后台任务，`interval(60s)` 的第一个 tick 立即执行，所以启动后不用等一分钟就有数据；每 24 小时
顺手 `prune_plugin_stats_daily(90)`。落库失败只 `warn!`，不影响 HTTP 服务，也不阻塞启动——但
失败的批次不再提交，下一轮连同新流量一起重写。

- `LUMEN_STATS_FLUSH_SECS=2`：测试/演示用的短周期；
- `LUMEN_STATS_FLUSH_SECS=0`：**关闭**按天留存，退回纯内存台账（重启清零）；
- 不设或非整数：默认 60 秒（非整数会留一条 warning）。

**累加语义**：同一天多次 flush 是 `INSERT … ON CONFLICT(plugin_id, day) DO UPDATE`，计数列
`calls/failures/hook_runs/hook_denials/timeouts/total_micros` 相加；`max_micros` 取
`MAX(旧, 新)`（一天里最慢的那次不能被后来的快调用拉低）；`last_error` 用
`COALESCE(excluded.last_error, last_error)`——这一轮没出错就保留当天最近一次错误原文，
`updated_at` 总是取本轮时间。日期统一是 UTC 的 `YYYY-MM-DD`（`chrono::Utc`），跨时区不会把
「今天」算错，但也就意味着界面上的一天以 UTC 零点为界。

**读接口**：`GET /api/plugins/stats/history?days=14&plugin=hello` 与
`GET /api/plugins/{id}/stats/history?days=14`，返回 `{days, rows}`，行按 `day` 升序、同天按
`pluginId` 升序；`days` 夹在 1..90（传 0 或 999 都只是夹取，不报错），`plugin` 省略/空白表示全部。
`avgMs` 的分母是 `calls + hookRuns`，与内存台账同口径。前端 `StatsHistory` 组件按天分组、
最近的在上，7/14/30 天三个 chip 换窗口。

**边界**：一个数据目录只该有一个宿主进程——两个进程各自持有内存台账，各自 flush，按天表会被
双计（表本身不会写坏，只是数字偏大）。进程退出时**没提交的增量会丢**：台账只在内存里（这是
「进程内那份回答现在、按天那份回答趋势」的分工），两段式保住的是「写库失败的那一轮」，不是
「进程被 kill 掉的那一轮」——真要保住后者，得把增量先落盘，那就轮到 `plugin_audit` 这种审计
通道了。另外，同一个 `StatsRegistry` 只该有一个 flush 循环：两个循环会互相把对方的批次顶成
「旧 `generation`」，写库会变成「这一轮白写、下一轮全部重写」（数字会对，只是重复劳动）。
按天表是趋势视图，不承担审计职责，审计走 `plugin_audit`。

## 四之二、市场：装了才校验已经太晚

仓库 = 一个含 `index.json` 的目录，条目里带 `sha256`、`min_lumen`、权限与工具清单。
条目还带 `pages`、`hooks`、`tools`（数量）与 `dependencies`，市场面板在安装前就列出能力徽标（网络为红色）与页面名；
申请 `http` 的条目额外显示「可请求任意 http(s) 地址，包括 127.0.0.1 和内网」，点安装/升级要先过一层「仍要安装」确认。
注意这层确认只管市场这一条路径：装完真正生效与否由加载期的能力授权闸门决定（见下一节
「能力授权：签发在安装期，生效在加载期」），本地目录/CLI/改磁盘清单都绕不过去。
安装前 `registry::verify_entry` 逐项核对（id/version 与清单一致、摘要一致、`min_lumen` ≤ 当前版本），
任何一项不合就 400 并说明原因；装进来之后宿主加载时还会再比一次 `min_lumen`，不满足就标 `error`
而不是静默跑起来。前端「插件市场」面板展示 `installed` 与 `compatible` 两个标记，
不兼容的条目按钮直接禁用。条目还带 `installedVersion` 与 `hasUpdate`（semver 比较，与 `min_lumen` 同一套解析），
所以按钮分三态：`安装` / `升级到 x.y.z`（`upgrade=true` 才覆盖更高版本，响应带 `upgradedFrom`）/ `重新安装`（同版本）；
本机版本高于仓库一律 400 不降级。安装、升级、卸载成功后都自动重读一次索引，卸载入口就在市场条目上，
面板不再需要手点「读取索引」。

### 多仓库收藏

设置项 `plugins.marketRepos` 保存收藏的插件源（`http(s)://…` 或 `/` 开头的绝对路径），
PATCH `/api/settings` 时与 `trustedKeys` 一起深合并，落库前按「去空白、去重、保序、最多 12 条、
只收远程地址或绝对路径」规范化，非法项直接丢弃而不是整份请求失败。市场面板顶部是仓库下拉：
每项显示名称与插件数，不可达的源带红点，原因挂在 `title` 上；右侧「+ 添加仓库」只改收藏，
「移除」二次确认且不动已装插件。选中后自动读索引，`localStorage['lumen.market.repo']` 继续记上次选择，
新地址可以临时读取一次但不自动收藏。

`GET /api/plugins/market/repos` 逐个探测（远程 `fetch_index` 自带 20 秒超时，最多 4 个并发），
返回 `{repos:[{url,kind,name,reachable,plugins,error,signed,trust,generatedAt,stale,entryIssues}]}`；
单个源坏了只是 `reachable:false` 加一句 `error`，不影响其它源。CLI 同一套规则：
`lumen plugin market repos` 列收藏与可达性，`lumen plugin market add <url>` / `remove <url>` 写回设置。

### 源健康巡检

收藏多了以后，「哪个源该留着」不能只看连不连得上。`GET /api/plugins/market/health` 一次返回
`{checkedAt, repos:[…], summary:{total, reachable, stale, unsigned, trusted}}`：`repos` 与
`/market/repos` 同形（老 6 个字段顺序不变，新增字段追加在末尾），`summary` 由**服务端**汇总，
前端与 CLI 不各算一遍，口径只维护一处：

- `signed` / `trust`：`trust` 是 `active` / `retired` / `untrusted` / `unverified`，与市场列表
  `signature.trust` 同一套验签判定（按设置里的 `trustedKeys` / `retiredKeys` 判档）；没签名时
  `signed:false`、`trust:null`——不把「没签」硬塞进四档里。
- `generatedAt` / `stale`：`generatedAt` 是索引原文；`stale` 表示它距今超过 7 天，或者缺失/不是
  RFC3339（后者在 `error` 里写清原因）。源本身读不到时 `stale` 固定 `false`：坏源已经由
  `reachable:false` + `error` 表达，不在同一行再报一次「过期」。
- `entryIssues`：索引里 `minLumen` 高于当前宿主版本的条数（与市场条目 `compatible` 同一口径），
  告诉你「这个源里有几个包装上也加载不了」。
- `summary.unsigned` 只数**可达**的源（坏源没有签名信息，算进来会重复计数）；
  `summary.trusted` 含退役密钥命中（能装，但要提示重签）。

市场面板工具栏的「巡检全部」调这个端点，在面板顶部画一张 `.plugin-market-health` 卡：一行
`2/3 可达 · 1 个索引过期 · 1 个未签名` 摘要，下面逐源一行（可达圆点、名字、插件数、签名胶囊、
生成时间，过期时橙色「索引已过期」、错误一句话，右侧「选用」直接切到该源）；结果只存组件 state，
不写 `localStorage`。CLI 是 `lumen plugin market health [--json]`，`--json` 与 HTTP 响应同形，
文本模式每源一行（`✓ 可达 · e2e-market · 7 个插件 · 签名 active · 生成于 …`）并在末尾给出摘要行。

### 一键升级

市场条目已经有「已装 / 可升级」标记，但源里攒了七八个更新时一个个点太笨，0.42 起加了批量入口：
`POST /api/plugins/market/upgrade-all`（body `{repo, dryRun?, allowHashMismatch?}`）一次把「本机装了且仓库版本更高」
的插件按依赖序升完，单个失败不中断。

- **只升已装的**：没装过的条目不会被顺手装进来（那是「安装」，不是「升级」）；本机版本高于仓库的进
  `skipped`，理由写「本机版本更新（1.2.0 > 1.0.0），不降级」——宁可不动，也不替人回退。
- **先过两道闸**：`minLumen` 不满足（「需要 Lumen ≥ 99.0.0（当前 0.41.0）」）与签名不可信
  （索引没签名但本机要求强制校验、或 keyId 不在信任列表里）都在计划阶段就落进 `skipped`，不白下载一次 wasm。
- **顺序来自 `plan_install`**：候选都从「已装表」里摘掉再逐个算计划，于是拓扑序算出的是「被依赖的在前」，
  同一批里 A 依赖 B 就先升 B；闭包里有候选之外的依赖 → 跳过并说明「需要先安装依赖 X（一键升级只升已装的，不装新插件）」。
- **失败不连坐**：每个插件各自 `stage`（远程仓库即 `materialize` + 摘要校验）→ 安装 → `cleanup`，
  某一只的 wasm 摘要对不上就只把它记成 `{ok:false, error}`，后面的照升。结果结构：
  `{repo, dryRun, upgraded:[{id, ok, fromVersion, toVersion, error}], skipped:[{id, reason}], summary:{candidates, upgraded, skipped, failed}}`。
- **dryRun**：`upgraded` 里照样列出会升谁、从哪版到哪版，但一个都不装——smoke 用它验「算得对、版本没动」。
- **CLI**：`lumen plugin market upgrade <repo> [--dry-run] [--json]`，`--json` 与 HTTP 响应同形；
  文本模式 dry-run 打「可升级 N 个插件（dry-run，一个都没装）：」，真跑打「升级完成：成功 N 个，失败 N 个，跳过 N 个（候选 N）」。
- **界面**：工具栏的「全部升级 (N)」只在该源有 `hasUpdate` 条目时出现，点开先弹确认层（列出 `名字 旧 → 新`），
  确认后才发请求；完成后把报告摊成一小段列表（成功绿勾、跳过灰字带理由、失败红字），再 `load(true)` 重读索引。
  仓库签名不可信时按钮禁用（`signature.detail` 进 tooltip）。

*边界*：一次性请求没有逐条进度，界面只能显示「正在升级 1/N」然后直接换结果列表。想要真正的 i/N 得让后端
用 SSE 流式回报，或者前端退回「逐个调单装接口」——后者会丢掉后端的依赖排序与跳过理由，不划算，所以先这样。

## 四之一、四步闭环

```
plugin.toml [[config]]  →  GET/PUT /api/plugins/{id}/config  →  设置页表单  →  host_call("config_get")
      声明                        校验/落盘                      人填               插件读
```

四步都有测试与实测，插件的配置从此不靠环境变量、不靠改代码。

工具调用前后、回合前后的**插件钩子**（`[[hooks]] name = "tool.before" / "tool.after" / "turn.before" / "turn.after"`，
`tool.before` 可拒绝这次调用，`turn.before` 只往本轮 `<runtime_state>` 动态段追加一段 note）
是同一套「声明 → 宿主执行」思路的下一步，契约、失败即放行的理由与安全边界见
[`plugin-hooks.md`](plugin-hooks.md)。调试时不必真的聊天：插件详情里钩子徽标旁的「试跑」按钮、
`lumen plugin hooks list|try`、`POST /api/plugins/{id}/hooks/{point}/try` 会用默认 payload 真跑一次，
返回 allow/deny、理由与耗时毫秒（CLI 在一次性临时库里执行，不碰数据目录）。

钩子的**副作用面**也写进清单：`[[hooks]]` 新增可选的 `description`（≤200 字符）、`kind`（`gate`/`notify`）、
`reads` / `writes`（白名单：`tool.name` / `tool.args` / `tool.result` / `turn.text` / `turn.note` /
`session.id` / `plugin.config` / `plugin.kv`）。市场条目显示成一行「钩子 · 工具调用前（拦截）· 读：工具名 / 参数」，
插件页展开 description 与读写标签；`kind` 与实际能力不符（例如 `tool.after` 标成 `gate`）进 lint 与加载日志，
但**不阻止加载**（0.40 起例外：`reads`/`writes` 里的未知字段在体检里是 Error，因为它就是裁剪依据）。
声明 ≠ 安全边界：给了字段就是整份内容，能读什么、能不能拦仍由钩子点与能力授权决定，详见
[`plugin-hook-contract.md`](plugin-hook-contract.md) 第六节「声明即边界」。
完整契约（每个钩子点的真实 payload、能做的动作、「试跑 ≠ 安全」）见
[`plugin-hook-contract.md`](plugin-hook-contract.md)。

## 五、下一轮（按优先级）

1. ~~**市场**~~：**已完成（0.13.0）**——仓库索引（`index.json`，含 wasm SHA-256 与 `min_lumen`）→ 设置页「插件市场」面板 → `POST /api/plugins/market/install` 按 id 校验后安装；清单新增 `repository`/`license`/`min_lumen`，加载阶段再拦一次版本不符的插件。远程下载已在 0.16.0 补上：`repo` 是 http(s) 时拉 `<repo>/index.json`，再逐文件取清单、wasm 与页面，落盘前用索引里的 sha256 校验。
2. **插件页面**：插件声明 `[[pages]]`（name/title/entry html），宿主用 iframe + postMessage 桥接只读 API——等价 AstrBot 的 plugin pages，但不让插件碰宿主 DOM。
3. **版本约束与升级**：借鉴 DSH 的「补丁行 + 可回滚」，把启用状态与配置一起纳入导出/导入。

## 四之十四、失败要说清是哪一种

插件的错误以前只有两种面目：成功，或者「执行失败: <wasmi 的英文错误>」。真挂掉的时候
（Rust 的 `panic!` / `abort()` / 断言失败编译到 wasm 里是 `unreachable`）看起来跟
「插件返回了一个错误」一模一样，得拿着 wasmi 的原文去查。

现在宿主分三层把话说清：

| 表面 | 判定方式 | 文案 |
| --- | --- | --- |
| wasm trap | `wasmi::Error::as_trap_code()` | `（wasm 燃料耗尽…）` / `（插件执行到 unreachable：多半是它自己 panic!/abort 了）` / `（插件越界访问线性内存）` / `（调用栈溢出…）`，后面跟 `[trap: UnreachableCodeReached]` 这样的码 |
| 宿主线程 panic | `catch_unwind` + panic 钩子 | `插件 \`x\` 执行 \`tool\` 时宿主线程 panic：<消息> at <file:line>` |
| 超时 | 外层 5s / 8.5s 两档 | `超过 Ns 硬超时，已放弃等待` |

宿主线程 panic 之后这个实例会被**标记为不可用**：`panic` 可能发生在 `host_call` 里，
那时 wasm 调用栈已经半途中断、`Mutex` 也被毒化；继续调只会把「一次 panic」放大成
「每次调用都失败」，而且错误文案更难查。之后的调用直接返回
`插件 \`x\` 已停用：在 \`tool\` 里 panic：… （重载插件后恢复）`，重载（scan/reload）会造新的
`LoadedPlugin`，标记自然清掉。

### 栈里是偏移，不是函数名

release 构建是 `[profile.release] strip = true` 的：符号表被剥掉，`Backtrace` 打不出
`函数名 at file:line`，只剩 `0x55d0c3a1f2a0` 这种绝对地址——ASLR 让同一个 bug 每次启动
地址都不一样，`addr2line` 拿它无从下手。

所以宿主把每一帧里的地址折成**相对可执行文件装载基址的偏移**（Linux 读
`/proc/self/maps` 找映射到 `current_exe()` 的那几段、取最低的 `start`；其它平台读不到就
原样保留），strip 过的 release 里崩溃记录看到的是：

```
lumen+0xa2f2a0
lumen+0xa2ff10
0x7f3c9a1b2c30
```

debug 构建里帧本来就能解出符号名，那就只留符号名、不再重复给地址；上面第三行是 libc
里的帧——不在 `lumen` 里，折不成偏移，原样留着。

拿偏移去问同一份二进制：

```bash
addr2line -f -C -e <lumen 可执行文件> 0xa2f2a0
# -> lumen_plugins::runtime::LoadedPlugin::invoke_with_session
```

两条必须记住：

- **要带符号的那份二进制**：strip 过的 `lumen` 自己没符号，用同一次构建产出的
  debug 文件 / 未 strip 的副本（CI 里 `split-debuginfo` 落下的那份）。
- **只有同一版本能对上**：偏移是「相对装载基址」的，代码一改（甚至只改一行、链接顺序
  变了）偏移就跟着变。换版本之后旧栈只能留作线索，不能硬套。

`lumen doctor` 的「插件」项在真有崩溃时会多打一行 `↳ 符号化：addr2line …`，
panic 的日志里也紧跟一行同样的提示（`crates/lumen-plugins/src/host.rs` 的
`symbol_hint()`）。算不出来（帧属于 libc、地址解析失败）就原样保留裸地址——宁可给人一个
原始地址，也不要把整帧丢掉。

失败类型同时进运行时台账的 `lastError`（见「运行时台账」一节），所以插件页能直接看到
「最近一次是 trap 还是超时」。

## 四之十五、自动升级：策略只做建议，落盘要人点

AstrBot 的插件管理有一条很值得抄的规矩：**策略归策略，落盘前一定给人确认**。这一节把那条规矩
落成三件事——一份设置、一份计划、一次带确认的执行，任何一步都不会偷偷装东西。

### 策略：`plugins.autoUpgrade`

```jsonc
{ "plugins": { "autoUpgrade": { "enabled": false, "channel": "patch", "trustRequired": true } } }
```

| 字段 | 取值 | 说明 |
| --- | --- | --- |
| `enabled` | bool，默认 `false` | 只影响界面默认动作：关着时按钮还是「全部升级」，打开后变「按策略预览」 |
| `channel` | `"patch"` / `"minor"`，默认 `"patch"` | `patch` 只吃 `0.1.0 → 0.1.x`；`minor` 也吃 `0.1.0 → 0.x.0`。**major 永远不吃** |
| `trustRequired` | bool，默认 `true` | 打开时未签名 / 不可信的源整片挡住 |
| `checkEveryHours` | 整数，默认 `0`（关着时**不出现在 JSON 里**），合法 `0..=168` | 定期检查的间隔：`0` = 不自动检查；`1..=168` = 每 N 小时给收藏源各算一次建议。超出范围 → 400「检查间隔只支持 0–168 小时（0 表示不自动检查），收到：999」 |

`channel` 只认这两个值：反序列化时其它值回落 `patch`（老配置文件不至于读不出来），但
`PATCH /api/settings` 收到别的值直接 400「自动升级通道只支持 patch / minor，收到：major」——
不让人以为写进去了。`enabled=false` 时另外两个字段照旧保留，关开关不等于丢配置。

判定顺序（`GET /api/plugins/market/upgrade-plan` 就是按这个顺序出结论的）：

| 顺序 | 条件 | `action` | `reason` |
| --- | --- | --- | --- |
| 1 | `hasUpdate` 为假 | `skip` | `已是最新` |
| 2 | major 变了，或 `channel=patch` 且 minor 变了 | `skip` | `超出通道（major）` / `超出通道（minor）` |
| 3 | `trustRequired` 且 `trust != active` | `blocked` | `未签名，策略要求可信` / `签名不可信，策略要求可信` / `签名来自已退役密钥，策略要求可信` |
| 4 | `missingDependencies` 非空 | `blocked` | `依赖缺失：base-tools`（多个用「、」连接） |
| 5 | `minLumen` 高于当前宿主 | `skip` | `需要 Lumen ≥ 99.0.0（当前 0.53.0）` |
| 6 | 依赖自己在计划里被挡住了 | `blocked` | `需要先升依赖 base` |

第 6 条是固定的不动点迭代（不是一遍扫描）：依赖被挡住时**下游跟着 `blocked`**，而不是算 `skip`——
它本来该升，只是现在升不了，说成 skip 会让人以为「没必要升」。版本比较用现成的
`lumen_plugins::registry::compare_versions`，只额外读 major/minor 两段数字判通道。

### 计划：只看不装

```
GET /api/plugins/market/upgrade-plan?repo=<本地目录或 http(s) 索引>
```

```json
{
  "repo": "/tmp/lumen-auto-upgrade-demo/repo",
  "channel": "patch",
  "enabled": true,
  "items": [
    { "id": "hello", "installedVersion": "0.1.0", "availableVersion": "0.1.1",
      "action": "upgrade", "reason": "补丁版本" },
    { "id": "needy", "installedVersion": "0.1.0", "availableVersion": "0.1.1",
      "action": "blocked", "reason": "依赖缺失：base-tools" }
  ],
  "upgradable": 1,
  "blocked": 1
}
```

只对本机**已装**的条目出建议（没装属于安装，不属于升级）。`repo` 不传就看设置里收藏的第一个源，
一个收藏都没有 → 400「还没有收藏插件仓库…」。这个端点不 `stage`、不下载、不写盘——它只读索引与本机版本表。

### 执行：只有 `upgrade` 那几条会进安装器

```
POST /api/plugins/market/upgrade-plan/apply
{ "repo": "/tmp/lumen-auto-upgrade-demo/repo", "dryRun": false }
→ { "applied": [{"id":"hello","from":"0.1.0","to":"0.1.1"}], "failed": [], "skipped": 1 }
```

`skipped` 是计划里 skip + blocked 的条数（一个字都没动的那些）。顺序复用 `upgrade-all` 的依赖拓扑序
（同一个 `order_candidates`），单个失败只进 `failed`，后面的照装。`dryRun:true` 走完全同一套判定，
但不进安装器——`applied` 里照列 `from`/`to`，磁盘上的 `plugin.toml` 一个字节都不变。

### CLI 与界面

```
lumen plugin market plan <repo> [--json]              # 表格：↑ 可升 · · 跳过 · ✗ 挡住 + 末尾计数
lumen plugin market auto [<repo>] [--apply] [--dry-run]
```

`auto` 不带 `<repo>` 时读设置里的收藏列表（空则报「收藏里还没有插件仓库…」）；策略关着时额外打一行
「策略是关着的，这次只出建议」；`--apply` 才真装，`--apply --dry-run` 按 dry-run 处理（宁可少装）。

设置页市场面板里，策略三件套（开关 / 通道下拉 / 只装可信签名）与「全部升级」同区：开关打开后按钮
变成「按策略预览」，点开是确认层——绿=会装、灰=跳过、橙=挡住（后面跟 reason），底部「执行（N 项）」，
执行完就地列出 applied / failed，不用再看第二次弹窗。

## 四之十六、定期检查：只出建议，结果只活在内存里

策略是「要不要升」，计划是「这一轮能升什么」，但两者都得有人伸手点一下才有内容。这一节补的是
**没人点的时候**：后台按间隔给每个收藏源各算一份计划，结果存进进程内存，界面与 CLI 只读它。
默认关闭（`checkEveryHours: 0`），打开也不装任何东西。

### 调度判据：只看「上次检查 + 当前间隔」

```text
每 60 秒醒一次（SCHEDULED_CHECK_TICK_SECS）
  ├─ checkEveryHours == 0        → Off（不记日志、不动快照）
  ├─ 一个收藏源都没有            → Off（算了也是空单）
  ├─ 内存里没有上次检查           → Due（进程刚起来，补一轮）
  ├─ 上次 + N 小时 <= 现在       → Due
  └─ 其它                        → NotDue
```

`nextCheckAt` 的定义就一句：**`checkedAt + checkEveryHours`**。这带来两个推论：

- **重启不清配置，但清零快照**：快照只在内存里，进程一重启「上次检查」就没了，第一轮立刻到点，
  于是重启后最多 60 秒就会补算一次。代价是重启频繁时会重算几次（每次都只是读索引，可接受），
  好处是不用为了「上次什么时候查的」引入一张表。
- **改间隔按新间隔重排**：判据用**当前**设置里的 N，不是上次那轮的 N。把每天改成本天更短（一周 →
  6 小时）之后，「上次 + 6 小时」通常早已过去，于是下一轮 60 秒内就跑；反过来改长也不会提前
  触发。不需要「改了立刻跑一次」的特判——设置变小本身就够快了。
- 时间戳解析不了（手改坏了配置文件）按「到点」处理：宁可多算一次只读计划，也别永远不跑。

### 结果：`GET /api/plugins/market/upgrade-plan/last`

```json
{
  "enabled": true,
  "everyHours": 6,
  "checkedAt": "2026-12-01T06:40:00Z",
  "nextCheckAt": "2026-12-01T12:40:00Z",
  "sources": [
    { "repo": "https://example.com/plugins", "ok": true, "upgradable": 2, "blocked": 1 },
    { "repo": "/srv/lumen/plugin-repo", "ok": false, "upgradable": 0, "blocked": 0,
      "error": "读取仓库目录 /srv/lumen/plugin-repo 失败：No such file or directory (os error 2)" }
  ],
  "summary": { "upgradable": 2, "blocked": 1, "sources": 2 }
}
```

- **纯读**：不触发检查、不装东西、不写库。从没跑过 → `checkedAt: null`、`nextCheckAt: null`、
  `sources: []`，客户端据此显示「未开启自动检查」，不要自己编一个时间。
- **单源失败只脏自己那一项**：`ok: false` + `error` 原文，其它源照算。`summary.sources` 是问过的
  源数（含失败的），所以 `upgradable`/`blocked` 之和可能小于「全部源都成功」时的值。
- `enabled` 只看间隔（`0` = 关），和「有没有收藏源」无关：收藏为空时开关是开着的、但后台不动手，
  界面正好能显示「每 6 小时检查（还没有收藏源）」。

### 为什么放内存不落库

它是**派生视图**：同一份数据随时能用 `GET /api/plugins/market/upgrade-plan?repo=` 重算出来。
落库要付三笔账——多一张要迁移的表、多一份要清理的历史、以及一份**会和真实索引对不上**的旧结论
（索引换了、插件卸了，库里的建议还停在上周）。放内存就只有一句「进程活着才有上次检查」，而这句
话正好是我们要的语义。真要历史，那是台账该干的事，不是建议。

### CLI 与界面

```
lumen plugin market plan --last [--json]   # 打印上次检查的时间 + 每个源一行结论；不触发新检查
```

`--last` 读的是**服务进程**里那份快照，所以经由 `GET /api/plugins/market/upgrade-plan/last` 拿
（`config.host/port/token`，`0.0.0.0` 换成 `127.0.0.1`）。服务没起来就直接说「先 `lumen serve`
再试」，而不是打印一句「从没检查过」——CLI 自己这个进程的快照永远是空的。

设置页策略卡里多一档下拉「定期检查：关闭 / 每 6 小时 / 每天 / 每周」，保存走
`PATCH /api/settings`；下面一行小字显示 `上次检查 …`（读 `/upgrade-plan/last`）并写明
「只算建议，不会安装」。「按策略升级」那套开关、通道、确认层一个字都没改。

### 已知会踩的坑

- **多进程**：快照是每个进程各一份。起两个 `lumen serve`（不该有，但 `--data-dir` 不同就能）时
  两边各算各的，`/last` 返回的是「你问的那个进程」的答案，两边答案可以不一样。
- **改小间隔不会立刻跑，而是「60 秒内跑」**：判据是 60 秒一次的 tick，不额外插队。这是刻意的——
  设置保存路径不碰后台任务，省掉一条「保存时通知谁」的耦合。
- **收藏源多 + 远端索引慢**：一轮是串行算完的，最坏要等所有源各自超时。慢的是后台任务，不挡 HTTP。

## 四之十七、日志续导提示：读列表，不读响应头

- **为什么不用响应头**：导出走 `window.location.assign`，页面拿不到 `x-lumen-truncated`；提示只能读列表事实——`hasMore` 与最早一行的 `at`（`(at, id)` 倒序，最后一行即最早）。
- **`until` 是闭区间**：存储层是 `at <= ?4`，用最早那条的 `at` 当 `until` 会把同毫秒的并列行**再导一次**——重复只落在文件边界，不会漏，所以文案写「含这一条」。
- **命令按当前筛选拼**：`--limit`（默认 5000）与 `--out`（默认 stdout）用默认值不写，`--level all` 也不出现；只有真设过的阈值/时间窗/插件/搜索词才进命令。
