# 插件钩子的副作用契约

钩子让插件能「在工具调用前后插一脚」，但很长一段时间里，`[[hooks]]` 只声明一个 `name`：
用户在插件页看到「工具调用前」，在市场条目看到「钩子：工具调用前」，除此之外一无所知——
它能看到什么、会不会改东西、能不能拦下这次调用、会不会拖慢每一次工具调用，全靠读插件源码。

这个契约把「副作用面」搬进清单：作者写清楚，宿主如实展示，用户装之前就能判断。
**它是透明度，不是安全边界**——真正的边界仍然是能力授权（见文末）。

## 一、清单字段

四个新字段全在 `[[hooks]]` 下、全部可选、全部 `#[serde(default)]`：老清单不带它们照样加载，
落库的清单 JSON 也不会因为升级多出 `null`（`description`/`kind` 为 `None`、
`reads`/`writes` 为空数组时都不序列化）。

```toml
[[hooks]]
name = "tool.before"                                  # 必填，白名单：四个钩子点之一
description = "工作目录外的写入一律拒绝"                # 可选，≤200 字符
kind = "gate"                                         # 可选：gate | notify，缺省按钩子点推导
reads = ["tool.name", "tool.args"]                    # 可选：声明能读到什么
writes = []                                           # 可选：声明能改什么
```

| 字段 | 类型 | 校验 | 不合法时 |
| --- | --- | --- | --- |
| `name` | string | `tool.before` / `tool.after` / `turn.before` / `turn.after`，最多 4 条、不可重名 | **报错**，插件不加载 |
| `description` | string? | 按 `char` 计 ≤ 200（`MAX_HOOK_DESCRIPTION_LEN`） | **报错**，插件不加载 |
| `kind` | `"gate"` \| `"notify"`? | 白名单，去空白后转小写比对 | **报错**，插件不加载 |
| `reads` | string[] | 取值白名单见下 | **warning**，照常加载 |
| `writes` | string[] | 取值白名单见下 | **warning**，照常加载 |

`reads` / `writes` 的取值白名单（`crates/lumen-plugins/src/hooks.rs` 的 `HOOK_FIELDS`）：

`tool.name` · `tool.args` · `tool.result` · `turn.text` · `turn.note` · `session.id` · `plugin.config` · `plugin.kv`

为什么前三个字段报错、后两个只 warning：`description` 和 `kind` 是**展示层**的承诺，
写坏了市场条目就会撒谎，必须拦住；`reads` / `writes` 是**对账**用的声明，
写错只是这一行不准确，宿主不会因此改变行为，没必要让整个插件装不上——
于是它们进 lint（`⚠`）与加载日志，用户和作者都能看见。

`plugin.config` / `plugin.kv` 不在 payload 里：它们是插件通过宿主函数读自己的配置与键值，
本来就受能力授权（`config` / `kv`）约束，与钩子点无关，所以任何钩子点都可以声明。

### `kind` 只是声明

宿主**永远**按钩子点决定要不要采纳返回值（`HookPoint::can_deny`），`kind` 不改变行为：

| 钩子点 | 实际能力 | 实际 `kind` |
| --- | --- | --- |
| `tool.before` | 返回值被采纳：可以 `deny` 这次工具调用 | `gate` |
| `tool.after` | 返回值被忽略 | `notify` |
| `turn.before` | 返回值只用来取 `note`（`deny` = 本插件本轮不参与） | `notify` |
| `turn.after` | 返回值被忽略 | `notify` |

所以把 `tool.after` 写成 `kind = "gate"` 不会让它突然拦得住东西，只会被指出：
lint 报一条 `⚠ 钩子的 kind·reads·writes 与实际能力不符`，加载时 `tracing::warn!` 打一行
「钩子声明与实际能力不符」。**不静默**是这条契约的核心：用户可以接受一个不会拦的钩子，
但不能接受页面上写着「拦截」、实际什么都不做。

## 二、每个钩子点的真实 payload 与能做的动作

字段名逐字来自 `crates/lumen-plugins/src/hooks.rs`，不是「大意如此」。

### `tool.before`

```json
{ "hook": "tool.before", "tool": "write_file", "arguments": { "path": "a.txt" }, "sessionId": "s-1" }
```

- 能读：工具名、完整参数、会话 id。
- 能返回：`{"action":"deny","reason":"工作目录外的写入一律拒绝"}`——这一次工具调用被拒绝，
  模型收到「被插件 `id` 拒绝：`reason`」。返回别的东西、返回非法 JSON、超时、trap，统统按 `allow` 处理。
- 多个插件订阅时按插件 id 字典序回调，**第一个 `deny` 短路**，后面的插件不再被调用。

### `tool.after`

```json
{ "hook": "tool.after", "tool": "write_file", "arguments": { "path": "a.txt" },
  "result": { "isError": false, "preview": "wrote 12 bytes" }, "sessionId": "s-1" }
```

- 能读：上面的全部 + 结果是否出错 + 结果预览（前 200 字符，`MAX_PREVIEW_CHARS`，按字符边界截断）。
- 能返回：**什么都不能**。返回值被忽略，只留 debug 日志——它天生是 `notify`。

### `turn.before`

```json
{ "hook": "turn.before", "sessionId": "s-1", "userText": "帮我把 /tmp 下的日志清一下" }
```

- 能读：用户这一轮的原文（前 2000 字符，`MAX_USER_TEXT_CHARS`）+ 会话 id。
- 能返回：`{"action":"allow","note":"用户在 /tmp 里有未备份数据"}`，`note` 会被塞进本轮上下文
  （前 800 字符，`MAX_NOTE_CHARS`；同一轮最多取 4 条，`MAX_TURN_NOTES`）。
- `{"action":"deny"}` 在这里**不是**否决用户输入，而是「本插件这一轮不参与」——`note` 也会被丢掉。
- 它是唯一能「写」的钩子点：`writes = ["turn.note"]`。

### `turn.after`

```json
{ "hook": "turn.after", "sessionId": "s-1", "assistantPreview": "已清理 3 个日志文件……" }
```

- 能读：会话 id。payload 里还有一个 `assistantPreview`（助手回复前 200 字符），
  但 `reads` 白名单里没有它的字段名——读得到，却声明不出来（见文末「已知缺口」）。
- 能返回：**什么都不能**，返回值被忽略。

任何钩子调用都受 `HOOK_TIMEOUT = 5s` 约束：插件卡住不会卡住工具调用，超时按 `allow` 放行。
这也是「会不会拖慢每一次工具调用」的答案：最坏 5 秒，且失败不阻断。

## 三、市场与插件页怎么展示

- 市场条目：一行 `钩子 · 工具调用前（拦截）· 读：工具名 / 参数`；点开（或悬停 `title`）能看到
  `description` 与 `writes`。没写 `description` 的钩子仍然显示，但缺一句人话——
  lint 会为此报警，用户可以据此判断这个插件是不是懒得说。
- 插件页（`/plugins`）：徽标显示同一行摘要，下面一块是 `description` + `读 X` / `写 Y` 小标签；
  没有写能力的钩子挂一个「改不了任何东西」的标签，比空着更有信息量。
- 「拦截 / 通知」永远由宿主展示，不由插件自报：即便清单写 `kind = "gate"`，
  `tool.after` 的徽标也只会显示「通知」。

前端对老后端是降级的：列表端点没给 `hookDetails` 时按钩子点推导 `title` / `kind`，
只在 `reads` / `writes` 上留空（显示「不读任何宿主数据」），不会把页面弄崩。

## 四、HTTP 字段

- `GET /api/plugins`：每项仍保留老契约的 `hooks: string[]`（名字数组），新增
  `hookDetails: [{ name, title, kind, description, reads, writes }]`。老客户端不受影响。
- `GET /api/plugins/{id}/hooks`：返回 `{ id, hooks: [{ name, label, title, kind, description, reads, writes }] }`，
  `label` 与 `title` 同值（`label` 是历史字段名）。
- 市场索引（`GET /api/plugins/market`）：条目同样 `hooks: string[]` + `hookDetails: HookEntry[]`。
- 索引文件（`index.json`）里 `plugins[].hooks[]` 现在既可能是裸字符串（老索引 / 没写新字段的条目），
  也可能是详情对象；只有名字的条目**仍然写成裸字符串**，所以老索引重新序列化后逐字节不变，
  已签名仓库不会因为这次升级验签失败。

## 五、和「试跑」的关系

插件页的「试跑」会用一份默认 payload 调一次钩子，告诉你它能不能跑通、返回了什么、花了多少毫秒。
它能证明的只有**能跑通**：插件没崩、返回的是合法 JSON、当前权限够用。

**它不能证明这个钩子没有副作用。** 试跑只发一次固定 payload（工具名 `time_now`、空参数、
会话 `cli`），插件完全可以在别的参数、别的会话、第 N 次调用时才动手；
`turn.before` 的 `note` 也只会在真实回合里进入上下文。把「试跑通过」当成「安全」会误判。

## 六、透明度不是安全边界

这份契约让用户**看见**副作用，但没有任何一条字段能**阻止**副作用：

- 写错 `reads` 不会让插件少读一个字段，payload 该有的还是会有；
- 声明 `kind = "notify"` 不会让 `tool.before` 失去否决权；
- 声明 `writes = []` 不会让 `turn.before` 的 `note` 失效。

真正的边界是能力授权：插件能读哪些文件、能不能发网络请求、能不能用 `kv` / `config`，
由 `permissions` 与用户在插件页逐项授予决定（见 `plugin-management.md` 的授权一节）。
钩子契约解决的是「我以为它只是看看，结果它动手了」这种信息不对称，不是权限控制。

## 七、兼容与旧行为

- 老清单（只有 `name`）：加载、落库、`hook_names()`、`hook_subscribed()` 行为全部不变。
- 老索引：`hooks: ["tool.before"]` 反序列化成 `HookEntry { name, .. }`，再序列化仍是裸字符串，
  `canonical_bytes()` 与升级前逐字节一致（`crates/lumen-plugins/tests/hook_contract.rs::old_index_hooks_strings_keep_canonical_bytes`）。
- 新索引：写了新字段的钩子序列化成对象 `{ name, title, kind, description, reads }`，
  省略空字段；签名流程不变（`keyId` + `signature` 照旧）。

## 八、已知缺口（发现但没改）

- `lumen-server` 的 `plugin hooks list`（`crates/lumen-server/src/plugin_cli.rs`）只打印
  `name` 与 `label`，读不到 `description` / `reads` / `writes`；它有自己的本地 `hook_label`，
  不走 HTTP。要补齐得改 CLI 与它的测试。
- 「试跑」的 payload 是写死的：没有让用户填参数，也没有「用真实会话重放」的入口，
  所以它天然只能证明「能跑通」。
- `turn.before` 的 `deny` 语义（本插件本轮不参与）在名词上容易和 `tool.before` 的否决混淆，
  文档只能解释，改语义会破坏既有插件。
- `reads` 白名单（8 个字段）里没有 `assistantPreview`：`turn.after` 拿得到回复预览，
  却没法在清单里声明出来，只能声明 `session.id`。要补就得扩白名单，属于另一轮的事。