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

实测（临时实例端口 7820，fixture 插件 `demo`）：

- `GET` → `fields` 两项，`values` 只有 `mode:"fast"`，`api_key` 为 `hasValue:false`
- `PUT {"api_key":"sk-demo","mode":"thorough"}` → 落盘；再次 `GET` 时 `api_key.hasValue:true` 且**值不回显**
- `PUT {"mode":"slow"}` → **400**（不在 options 内）
- `GET /api/plugins/nope/config` → **404**

## 五、下一轮（按优先级）

1. **前端表单**：`PluginsSettings` 增加「配置」抽屉，按 `fields` 渲染 string/number/boolean/select，secret 用 password 输入 + 「已保存」占位。
2. **注入插件**：新增 ABI op `config_get`（无需能力，配置本来就是用户给的），guest 通过 `host_call("config_get", …)` 拿合并后的 JSON。
3. **市场**：清单增 `repository`/`minLumen`；`/api/plugins/install` 支持 git/zip 来源 + 校验。
4. **插件页面**：插件声明 `[[pages]]`（name/title/entry html），宿主用 iframe + postMessage 桥接只读 API——等价 AstrBot 的 plugin pages，但不让插件碰宿主 DOM。
5. **版本约束与升级**：借鉴 DSH 的「补丁行 + 可回滚」，把启用状态与配置一起纳入导出/导入。
