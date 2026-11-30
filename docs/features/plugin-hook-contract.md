# 插件钩子的副作用契约

钩子让插件能「在工具调用前后插一脚」，但很长一段时间里，`[[hooks]]` 只声明一个 `name`：
用户在插件页看到「工具调用前」，在市场条目看到「钩子：工具调用前」，除此之外一无所知——
它能看到什么、会不会改东西、能不能拦下这次调用、会不会拖慢每一次工具调用，全靠读插件源码。

这个契约把「副作用面」搬进清单：作者写清楚，宿主如实展示，用户装之前就能判断。
0.40 起它不只是展示：**声明就是边界**——写了 `reads`，宿主只把声明过的字段交给钩子；
没写 `writes = ["turn.note"]`，`turn.before` 的 `note` 会被丢弃（见第六节）。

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
| `reads` | string[] | 取值白名单见下 | 未知字段 **报错**；合法但该点读不到 → warning |
| `writes` | string[] | 取值白名单见下 | 未知字段 **报错**；合法但该点写不了 → warning |

`reads` / `writes` 的取值白名单（`crates/lumen-plugins/src/hooks.rs` 的 `HOOK_FIELDS`）：

`tool.name` · `tool.args` · `tool.result` · `turn.text` · `turn.note` · `session.id` · `plugin.config` · `plugin.kv`

四种情况的边界在哪：

- `description` / `kind` 写坏是**展示层**撒谎，也会让用户误判「它拦不拦」，必须拦住（报错）；
- `reads` / `writes` 里的**未知字段**是**约束失效**：裁剪按字段名逐字比对，写错一个字母就等于
  什么都没声明，作者以为「我只让它看工具名」，实际它看到全量——这必须是 **Error**（`✗`），
  体检退出码 1，装不上也发不出去；
- 字段名合法但这个钩子点**读不到 / 写不了**（比如 `tool.after` 写 `reads = ["turn.text"]`）
  只是「表达不准确」，宿主照旧按钩子点裁剪，所以是 **Warning**（`⚠`）；
- `kind` 与实际能力不符同理：`tool.after` 标成 `gate` 不会让它拦得住东西，Warning。

加载时这些仍然只打日志、不拒绝启动（老插件不能因为升级就装不上），但 `lumen plugin lint`
和插件页的体检会给出 `✗`。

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

上面写的是**每个钩子点可能出现的全部字段**。钩子声明了非空 `reads` 时，宿主先裁剪再调用：
只保留声明过的顶层键，外加永远可见的 `hook` / `sessionId`——规则见第六节。

任何钩子调用都受 `HOOK_TIMEOUT = 5s` 约束：插件卡住不会卡住工具调用，超时按 `allow` 放行。
这也是「会不会拖慢每一次工具调用」的答案：最坏 5 秒，且失败不阻断。

## 三、市场与插件页怎么展示

- 市场条目：一行 `钩子 · 工具调用前（拦截）· 读：工具名 / 参数`；点开（或悬停 `title`）能看到
  `description` 与 `writes`。没写 `description` 的钩子仍然显示，但缺一句人话——
  lint 会为此报警，用户可以据此判断这个插件是不是懒得说。
- 插件页（`/plugins`）：徽标显示同一行摘要，下面一块是 `description` + `读 X` / `写 Y` 小标签；
  没有写能力的钩子挂一个「改不了任何东西」的标签，比空着更有信息量。
- 声明了 `reads` 或 `writes` 的钩子，徽标旁多一个「受约束」小标签（`hookDetails[].enforced`）：
  鼠标悬浮说明「只会收到声明过的字段」。它标记的是**会被裁剪**，不是「更安全」——见第六节。
- 「拦截 / 通知」永远由宿主展示，不由插件自报：即便清单写 `kind = "gate"`，
  `tool.after` 的徽标也只会显示「通知」。

前端对老后端是降级的：列表端点没给 `hookDetails` 时按钩子点推导 `title` / `kind`，
只在 `reads` / `writes` 上留空（显示「不读任何宿主数据」），不会把页面弄崩。

## 四、HTTP 字段

- `GET /api/plugins`：每项仍保留老契约的 `hooks: string[]`（名字数组），新增
  `hookDetails: [{ name, title, kind, description, reads, writes, enforced }]`。老客户端不受影响。
  `enforced` 为 `true` = 声明了 `reads` 或 `writes`，宿主会按声明裁剪载荷 / 写回；
  两者都没有（或老后端没给这个字段）就是 `false`。
- `GET /api/plugins/{id}/hooks`：返回 `{ id, hooks: [{ name, label, title, kind, description, reads, writes }] }`，
  `label` 与 `title` 同值（`label` 是历史字段名）。
- 市场索引（`GET /api/plugins/market`）：条目同样 `hooks: string[]` + `hookDetails: HookEntry[]`。
- 索引文件（`index.json`）里 `plugins[].hooks[]` 现在既可能是裸字符串（老索引 / 没写新字段的条目），
  也可能是详情对象；只有名字的条目**仍然写成裸字符串**，所以老索引重新序列化后逐字节不变，
  已签名仓库不会因为这次升级验签失败。

## 五、和「试跑」的关系

试跑（插件页的「试跑」按钮 / `lumen plugin hooks try <id> <point>` / `POST /api/plugins/{id}/hooks/{point}/try`）
真的执行一次插件自己的钩子，告诉你它能不能跑通、返回了什么、花了多少毫秒。
它能证明的只有**这一个载荷能跑通**：插件没崩、返回的是合法 JSON、当前权限够用。

**它不能证明这个钩子没有副作用。** 插件完全可以在别的参数、别的会话、第 N 次调用时才动手；
`turn.before` 的 `note` 也只会在真实回合里进入上下文。把「试跑通过」当成「安全」会误判。

## 试跑的真实载荷

0.35.0 之前试跑只会发一份写死的 payload（工具名 `time_now`、空参数、会话 `cli`），
所以它只能证明「能跑通」。现在三种取样方式都拿**真实存在过的数据**当样本，
用来复现「这一次调用被拒了 / 这个钩子崩了」。

### 三种取样来源

| 来源 | CLI | HTTP body | 页面 | 样本从哪来 |
| --- | --- | --- | --- | --- |
| `payload` 手填 JSON | `--payload '<json>'` | `payload`（任意 JSON 对象） | 「载荷」区 → 手填 JSON | 你自己写的整份载荷，**原样发送、不补字段** |
| `audit` 审计记录 | `--from-audit <id>` | `fromAuditId` | 暂未开放入口（CLI / API 可用） | `approval_events` 里一条 `kind=tool` 的记录：`subject` 是工具名，`meta.arguments` 是参数 |
| `session` 会话历史 | `--from-session <session_id> [--tool <name>]` | `fromSessionId` + 可选 `toolName` | 「载荷」区 → 当前会话里的真实调用 | 该会话**最近一次**该工具调用的 `Message.tool_calls[].arguments` 原文；不给 `--tool` 就取最近一次任意工具调用 |
| `default` 默认载荷 | 都不给 | body 省略或 `{}` | 「载荷」区 → 默认载荷 | 保持老行为：`tool.*` 是 `time_now` + `{}` + `cli`，`turn.*` 是 `hello` |

优先级：`payload` > `audit` > `session` > `default`。三种来源**互斥**，
同时给两种会直接报错，不会悄悄挑一个：

```
只能选一种取样方式，收到 2 种：payload（手填 JSON） / fromAuditId（审计记录） / fromSessionId（会话历史）
```

工具名只能配会话取样（`--tool` 必须跟 `--from-session`），单独给会被拒；
`--from-session ''`（空会话 id）也会被拒。

### 各种取样的真实形状

- **会话取样**按钩子点分别取：`tool.before` / `tool.after` 取工具调用的参数原文；
  `turn.before` 取该会话最近一条用户消息的文本（截 2000 字符）；`turn.after` 取最近一条助手消息的预览（截 200 字符）。
  `tool.after` 还会去找 `tool_call_id` 对得上的那条结果消息，把 `result.isError` / `result.preview` 填实；
  找不到就留空并在 `payloadNote` 里说明。
  > 0.35.0 的工具调用存在 `Message.tool_calls`（`ToolCall { id, name, arguments }`，`arguments` 是 JSON 文本），
  > 不是 `ContentPart::ToolCall`；取样读的就是这份原文，所以 `arguments` 与历史逐字段一致。
- **审计取样**用记录里的工具名 + 参数重建同样的 `{"hook","tool","arguments","sessionId"}`。
  两条限制写死在这里，不伪造：
  - 只有 0.35.0 起写的审批记录带 `arguments`（≤ 4000 字节；超了只留 `argumentsBytes` + `argumentsTruncated`），
    老记录只有工具名，取不到就明确报错让你换 `--from-session` 或手填；
  - 审计记录是**工具审批**，没有回合文本，所以 `turn.*` 不接受 `--from-audit`；
    而且审计里没有工具结果，`tool.after` 从审计取样时 `result.preview` 只能是空。
- **页面**不提供任意 session id 输入框：只认 URL 的 `?session=`（其次 `localStorage` 里的当前会话），
  列表取该会话最近 5 次工具调用（按工具名去重、保留最新一次），选哪条就重放哪条。

### 脱敏规则

`payloadPreview`（HTTP 响应 / CLI 的 `payload:` 行 / 页面的「载荷预览」）最多 **2000 字符**，
超出按字符截断并补 `…`，并且先过一遍脱敏：

| 命中 | 处理 |
| --- | --- |
| `sk-` 开头的令牌 | 整段换成 `sk-••••` |
| `key=` / `token=`（含 `api_key=`、`access_token=`，大小写不敏感） | `=` 后面的值换成 `••••`，到 `&`、空白、引号、`}`、`]` 为止 |
| JSON 字段名是 `key` / `*_key` / `apikey`，或含 `token` / `secret` / `password` / `authorization` | 整个值换成 `••••`（对象、数组也一样） |

脱敏只作用于**展示**：真正发给插件钩子的载荷保持原文，否则「重放」就不是重放了。
会话列表接口 `GET /api/plugins/hook-calls?sessionId=…&limit=5` 的参数预览用同一套规则，截到 300 字符。

### 试跑不做什么

- **不执行真实工具**，只把载荷喂给插件的钩子（`op = "hook"`）；`allow` 就是 allow，没有副作用；
- **不写审计**、不改消息表、不动会话：取样只发 `SELECT`（`approval_events` / `messages`），
  不插入任何行；CLI 里的 wasm 宿主仍跑在临时数据目录里，本机数据库只用来看样本
  （以读写连接打开、顺带跑幂等迁移，但没有写入业务数据）；
- `turn.before` 返回的 `note` 不会进入任何上下文，`turn.after` 也不会真的结束回合。

CLI 的样子：

```console
$ lumen plugin hooks try hello tool.before --from-session 3f1c9a2e-…
hello · tool.before
  载荷来源：会话历史（会话 3f1c9a2e · 工具 time_now · 消息 m00002）
  payload: {"hook":"tool.before","tool":"time_now","arguments":{"timezone":"Asia/Shanghai"},"sessionId":"3f1c9a2e-…"}
  allow（1 ms）
```

## 六、声明即边界

0.40 起，`reads` / `writes` 是**运行时约束**，不是注释。三条规则都在
`crates/lumen-plugins/src/hooks.rs` 里：`filter_payload()` 裁载荷，`collect_turn_notes()`
裁写回，`ALWAYS_VISIBLE` 定义例外。

### 6.1 `reads`：载荷裁剪

某个钩子声明了非空 `reads`，宿主在调用它之前把载荷裁到只剩声明过的**顶层键**：

| 声明 | 拿到的键 | 说明 |
| --- | --- | --- |
| `tool.name` | `tool` | |
| `tool.args` | `arguments` | 整个参数对象，不按子键裁 |
| `tool.result` | `result` | 只有 `tool.after` 读得到 |
| `turn.text` | `userText` | 只有 `turn.before` 读得到 |
| `session.id` | `sessionId` | 不声明也有，见下 |

- **没写 `reads`（空数组）= 收全量**：0.35 之前的老清单不懂这个字段，升级后不能突然变哑。
- **永远可见**：`hook`（它在哪个点被回调）与 `sessionId`（日志 / 幂等的锚点）由宿主注入，
  不用声明；`plugin.config` / `plugin.kv` 走 ABI（`config_get` / `kv_get`），也不在载荷里。
- **未知字段、这个点读不到的字段、写字段混进 `reads`**：忽略，不报错（lint 里前者是 Error）。
  裁剪后哪怕只剩 `{"hook":…,"sessionId":…}` 也照发——插件能分辨「这次什么都没给它」。
- **裁剪只影响看到的载荷，不影响判定**：`tool.before` / `turn.before` 的 `allow` / `deny`
  与裁剪无关，gate 语义没变。

### 6.2 `writes`：写回裁剪

目前唯一可写的是 `turn.before` 的 `note`：

- 声明了 `writes = ["turn.note"]` → note 进本轮上下文（仍受 800 字符 / 4 条上限约束）；
- 没声明却返回了 `note` → **丢弃**，并打一行警告日志，文案是
  「钩子 `<id>` 返回了没声明写权限的 `turn.note`，已忽略」；
- 返回值里的其它字段（`reason` 等）在这个点本来就被忽略，与 `writes` 无关。

`tool.before` 只能 `allow` / `deny`，没有改参数的通道，所以没有可裁的写回；将来如果加了
`args` 改写，按同一规则（必须声明，否则丢弃）。

### 6.3 裁剪不是沙箱

这一点必须说清楚，否则「受约束」会被读成「安全」：

- 裁剪只决定**给不给你这个字段**；给了就是整份内容。声明了 `tool.args` 的钩子能看到
  参数里的全部路径、全部文本，包括用户粘贴的密钥——宿主不做字段级脱敏。
- 钩子仍然能 `deny`、仍然能通过 ABI 用 `kv` / `http` / `config`（受 `permissions` 约束），
  仍然会占用最坏 5 秒（`HOOK_TIMEOUT`）。
- 声明写错（未知字段）不会让插件变安全，只会让它少看东西——所以 lint 把未知字段判 **Error**，
  让作者在发布前就撞上。

真正的边界仍是能力授权：插件能读哪些文件、能不能发网络请求、能不能用 `kv` / `config`，
由 `permissions` 与用户在插件页逐项授予决定（见 `plugin-management.md` 的授权一节）。
`reads` / `writes` 解决的是「我以为它只看看工具名，结果它拿走了整段参数」这种信息不对称，
让声明可核对——不是权限控制。

## 七、兼容与旧行为

- 老清单（只有 `name`）：加载、落库、`hook_names()`、`hook_subscribed()` 行为全部不变；
  没有 `reads` 就收全量载荷，没有 `writes` 就写不回 `note`——后者是唯一的行为变化，
  且在 0.40 之前从未被真正采纳过写权限声明，属于「说得到做不到」变成「说到做到」。
- 老索引：`hooks: ["tool.before"]` 反序列化成 `HookEntry { name, .. }`，再序列化仍是裸字符串，
  `canonical_bytes()` 与升级前逐字节一致（`crates/lumen-plugins/tests/hook_contract.rs::old_index_hooks_strings_keep_canonical_bytes`）。
- 新索引：写了新字段的钩子序列化成对象 `{ name, title, kind, description, reads }`，
  省略空字段；签名流程不变（`keyId` + `signature` 照旧）。

## 八、已知缺口（发现但没改）

- `lumen-server` 的 `plugin hooks list`（`crates/lumen-server/src/plugin_cli.rs`）只打印
  `name` 与 `label`，读不到 `description` / `reads` / `writes`；它有自己的本地 `hook_label`，
  不走 HTTP。要补齐得改 CLI 与它的测试。
- 「试跑」现在能重放真实载荷，但仍然**不执行工具、也不写审计**：它验证的是钩子对这份载荷的反应，
  验证不了「这次工具调用会不会真的出问题」。审计取样也只对 0.35.0 起写的审批记录有效（更早的记录没存参数），
  插件页也还没做「按审计记录试跑」的入口（只有 CLI / HTTP 有）。
- `turn.before` 的 `deny` 语义（本插件本轮不参与）在名词上容易和 `tool.before` 的否决混淆，
  文档只能解释，改语义会破坏既有插件。
- `reads` 白名单（8 个字段）里没有 `assistantPreview`：`turn.after` 拿得到回复预览，
  却没法在清单里声明出来，只能声明 `session.id`。要补就得扩白名单，属于另一轮的事。
- 钩子调用记录（下一节）看不到三种情况：订阅者列表为空（`hook_subscribers` 为空时宿主根本不调用，
  自然没有记录，所以「装了钩子但一直没触发」和「钩子点没人订阅」在界面上都是空表）；
  没有 tokio 上下文的同步路径（`invoke` 的直调分支，见 `hooks.rs`）不会套 5 s 超时，
  所以那里永远出不了 `timeout` 行，只有 `allow` / `deny` / `error`；
  多个插件订阅同一个点时，`tool.before` 一旦有人 `deny` 就短路返回，排在后面的插件
  这一轮根本没被调用——记录里没有它们，是正常的，不是漏记。

## 运行时证据：最近 500 次钩子调用

0.47.0 起，宿主在自己的内存里留一份**逐条**的钩子调用记录，回答「上一次回调到底看到了什么、
拦没拦、花多久」。这是契约的执行面：清单说「我订阅了 `tool.before`」，这里才能证明它真的被叫过。

- `GET /api/plugins/{id}/hook-log?point=tool.before&limit=50` →
  `{ plugin, items: [...], capacity: 500 }`，`items` **倒序**（最新在前）；`limit` 省略按 50，
  clamp 到 1–200；`point` 省略等于不筛，给了非法值回 400
  「未知钩子点 `x`；可用 tool.before / tool.after / turn.before / turn.after」。
- `DELETE /api/plugins/{id}/hook-log` → `{ id, cleared: n }`。**幂等**：本来就没有记录也回 200 与
  `cleared: 0`，不校验插件是否存在（和运行时台账的清零同口径）。
- 每条记录长这样（字段名与 HTTP 一致，`micros` 是微秒，`ms` 是宿主顺手换算的毫秒）：

  ```json
  {
    "id": 6,
    "plugin": "hookdemo",
    "point": "tool.before",
    "verdict": "deny",
    "micros": 702,
    "ms": 0.7,
    "at": "2026-11-30T16:15:31.034Z",
    "sessionId": "s_de8efd870d524aa8961e8ba156917e4f",
    "tool": "time_now",
    "note": "这个目录不许写（演示：钩子调用记录）",
    "payloadKeys": ["hook", "sessionId", "tool"],
    "payloadBytes": 89
  }
  ```

  `payloadKeys` 里只有三个键，正是因为这份清单声明了 `reads = ["tool.name", "session.id"]`：
  真实回合里 `arguments` 被裁掉了，插件只看到工具名，记录里也就只有工具名。
  注意「试跑」（`POST /api/plugins/{id}/hooks/{point}/try`）走的是另一条路——它把取样到的
  载荷**原样**交给插件，不套 `reads` 裁剪，所以试跑产生的记录会多出 `arguments` / `result`
  这类键。想知道真实回合到底给了什么，看回合里跑出来的那几条。

### 只存形状，不存内容

`payloadKeys` 是**裁剪之后**真正交给插件的 payload 顶层键（排序去重），`payloadBytes` 是它的 JSON
字节数——**载荷内容一个字都不留**。理由不是节省内存，是隐私：`tool.before` 的 `arguments`
是模型挑的参数（可能含路径、正文、密钥），`tool.after` 的 `result.preview`、
`turn.before` 的 `userText`、`turn.after` 的 `assistantPreview` 都是用户原文。
把这些留在宿主内存里再经由 HTTP 回给页面，等于给「钩子记录」开了一个读对话内容的旁路。

所以界面上只能看到「它拿到了 `arguments` 与 `tool`，共 96 字节」。想知道内容，走插件自己的日志
（`GET /api/plugins/{id}/logs`，那是插件主动写下来的东西，作者自己负责），或者用试跑面板重放一份。

### 环形缓冲 500 条，重启清零

- 上限 `HOOK_LOG_CAP = 500` 条（`crates/lumen-plugins/src/hook_log.rs`），满了丢**最旧**的。
  按一天几百次回调算，这就是「最近一段时间」，不是全量审计——要全量得插件自己写日志。
- 只在宿主进程内存里：重启清零，也不进库、不进导出包。和运行时台账（`/plugins/stats`）一样是
  「这个进程的现场」，不是历史。
- 只在**真正调用插件**时记一条：`hook_subscribers` 为空不记，所以「装了钩子但还没被触发」时
  列表是空的——这是正常状态，不是接口坏了。

### `verdict` 的四种取值

| verdict | 含义 | `note` 里放什么 |
| --- | --- | --- |
| `allow` | 插件返回了非 `deny` 的结果（或返回值被忽略的点正常返回） | 空 |
| `deny` | 插件返回 `{"action":"deny"}`（只认这一个值），工具调用被否决 | 插件的 `reason`，**截 200 字符** |
| `error` | 插件 trap、返回的不是 JSON 对象、ABI 出来非零、调用线程挂了 | 错误摘要，**截 200 字符** |
| `timeout` | 钩子 5 s 没返回，宿主放弃等待并按放行继续 | 固定文案「钩子 5s 内没有返回，宿主放弃等待并按放行继续」 |

`timeout` 和 `error` 分开记，是因为两者对插件作者的含义完全不同：`error` 是插件自己写坏了
（trap、返回垃圾），暂停在这个插件；`timeout` 是插件太慢或被死循环卡住，宿主已经**不再等它**，
本轮按放行继续，但那条 wasm 线程还在后台跑——它之后就算跑完了也不会再补一条记录
（记录靠一次性票据认领，超时分支先领走了，所以不会像运行时台账那样被记两次）。

`note` 截断是硬规则：`reason` 来自插件，长度不受宿主控制，一条几万字符的理由会把整张表撑坏，
也会把别的记录挤出内存。200 字符足够说清「为什么不许」，剩下的建议插件写进自己的日志。
