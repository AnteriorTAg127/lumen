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
kind = "string"        # string | number | boolean | select
label = "API Key"
description = "去服务商控制台创建"
secret = true          # 读接口不回显，只回 hasValue

[[config]]
key = "mode"
kind = "select"
default = "fast"
options = ["fast", "thorough"]
```

| 层 | 文件 | 内容 |
| --- | --- | --- |
| 声明与校验 | `crates/lumen-plugins/src/manifest.rs` | `PluginConfigField`、`CONFIG_KINDS`、`MAX_CONFIG_FIELDS = 32`；查重、kind 白名单、select 必须有 options、默认值自检 |
| 取值 | 同上 | `config_dir(data_dir)`、`load_values`、`save_values`（按清单校验、补默认值、拒绝未知键、`tmp + rename` 原子写） |
| 接口 | `crates/lumen-api/src/routes/plugins.rs` | `GET /api/plugins/{id}/config`（fields + values；secret 只给 `hasValue`）、`PUT` 校验后落盘；未知插件 404、非法 id 400 |
| 测试 | `crates/lumen-plugins/tests/config_schema.rs` | 3 例：默认值与 secret、重复 key / 坏 kind / select 缺 options、保存+读回+类型错误+未知键 |
| 宿主表单 | `web/src/components/settings/PluginsSettings.tsx` | 每个插件一段「插件配置」抽屉：按 `kind` 渲染 string/number/boolean/select，secret 用 password + 「已保存，留空表示不修改」占位，保存只提交改动过的密钥 |
| 注入插件 | `crates/lumen-plugins/src/{abi,runtime,host}.rs` | ABI op `config_get`（不需要能力）：`HostState.config` 在 `LoadedPlugin::open` 时由 `load_values` 合并默认值后注入；插件 `host_call("config_get", {})` 即得自己那份 JSON |

实测（临时实例端口 7820，fixture 插件 `demo`）：

- `GET` → `fields` 两项，`values` 只有 `mode:"fast"`，`api_key` 为 `hasValue:false`
- `PUT {"api_key":"sk-demo","mode":"thorough"}` → 落盘；再次 `GET` 时 `api_key.hasValue:true` 且**值不回显**
- `PUT {"mode":"slow"}` → **400**（不在 options 内）
- `GET /api/plugins/nope/config` → **404**
- 前端实测（临时实例 7831，fixture 插件 `demo`）：设置页「插件」展开「插件配置」→ 4 个字段渲染为 password / select / number / checkbox；把 `mode` 改成 `thorough`、`api_key` 填 `sk-ui-1234` 后保存 → 页面提示「配置已保存，下次插件调用即生效」，`GET` 回读 `mode:"thorough"`、`api_key.hasValue:true` 且值不回显
- 插件侧实测（`crates/lumen-plugins/tests/host.rs::plugin_reads_saved_config`）：`save_values` 写入 `{"greeting":"你好，世界"}`，WAT 插件调 `config_get` 读到该值，未设置的 `retries` 自动补默认 `3`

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

## 四之二、市场：装了才校验已经太晚

仓库 = 一个含 `index.json` 的目录，条目里带 `sha256`、`min_lumen`、权限与工具清单。
安装前 `registry::verify_entry` 逐项核对（id/version 与清单一致、摘要一致、`min_lumen` ≤ 当前版本），
任何一项不合就 400 并说明原因；装进来之后宿主加载时还会再比一次 `min_lumen`，不满足就标 `error`
而不是静默跑起来。前端「插件市场」面板展示 `installed` 与 `compatible` 两个标记，
不兼容的条目按钮直接禁用。条目还带 `installedVersion` 与 `hasUpdate`（semver 比较，与 `min_lumen` 同一套解析），
所以按钮分三态：`安装` / `升级到 x.y.z`（`upgrade=true` 才覆盖更高版本，响应带 `upgradedFrom`）/ `重新安装`（同版本）；
本机版本高于仓库一律 400 不降级。安装、升级、卸载成功后都自动重读一次索引，卸载入口就在市场条目上，
面板不再需要手点「读取索引」。

## 四之一、四步闭环

```
plugin.toml [[config]]  →  GET/PUT /api/plugins/{id}/config  →  设置页表单  →  host_call("config_get")
      声明                        校验/落盘                      人填               插件读
```

四步都有测试与实测，插件的配置从此不靠环境变量、不靠改代码。

## 五、下一轮（按优先级）

1. ~~**市场**~~：**已完成（0.13.0）**——仓库索引（`index.json`，含 wasm SHA-256 与 `min_lumen`）→ 设置页「插件市场」面板 → `POST /api/plugins/market/install` 按 id 校验后安装；清单新增 `repository`/`license`/`min_lumen`，加载阶段再拦一次版本不符的插件。远程下载已在 0.16.0 补上：`repo` 是 http(s) 时拉 `<repo>/index.json`，再逐文件取清单、wasm 与页面，落盘前用索引里的 sha256 校验。
2. **插件页面**：插件声明 `[[pages]]`（name/title/entry html），宿主用 iframe + postMessage 桥接只读 API——等价 AstrBot 的 plugin pages，但不让插件碰宿主 DOM。
3. **版本约束与升级**：借鉴 DSH 的「补丁行 + 可回滚」，把启用状态与配置一起纳入导出/导入。
