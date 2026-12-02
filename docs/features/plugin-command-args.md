# 插件指令的参数模板

斜杠指令（`[[commands]]`）原本只知道「后面那一段是参数」：工具收到
`{"text": "世界 你好", "args": ["世界", "你好"]}`，怎么解释完全由插件自己写。这够灵活，
但订单一多就露出两个问题：

- 插件作者要为每条指令再写一遍 `args[0]` / `args[1]` 的下标解析和缺参提示；
- 宿主和前端都不知道一条指令「长什么样」，composer 只能显示 `/deploy`，用户得去翻插件文档。

这一轮给指令加**参数模板**：清单里声明参数名，宿主按位置把词映射成具名入参，参数不够时
直接回一行用法，不调用工具。目标只有一个——**确定的东西交给清单，不确定的东西才交给代码**。

## 清单形状

```toml
[[tools]]
name = "deploy_run"
description = "按环境部署"

[[commands]]
name = "deploy"
description = "部署到环境"
tool = "deploy_run"
args = ["env", "replicas"]   # 顺序即位置：第 1 个词给 env，第 2 个给 replicas
```

`args` 是**简单可变长字符串数组**，不是对象数组。`args` 省略时行为与旧版完全一致
（见「向后兼容」）。声明了就受三条约束，任一违反都是清单校验失败：

1. 名字匹配 `^[a-z][a-z0-9_]{0,23}$`（小写字母开头，最多 24 字符，只含小写字母、数字、`_`）；
2. 最多 8 个（`MAX_COMMAND_ARGS`）；
3. 同名参数不能重复。

这组规则故意比工具 JSON Schema 松：这里只是**位置占位**，没有类型、没有默认值、没有嵌套。
类型转换、枚举校验、默认值都留在插件里——宿主一旦开始解释类型，就得处理「`2` 是数字还是
字符串」「`true` 还是 `"true"`」，插件升级时行为会被宿主改掉，这是最不该发生的事。

## 调用语义

用户发 `/deploy staging 2`，宿主把参数按空白切分，再按声明顺序映射：

```json
{
  "env": "staging",
  "replicas": "2",
  "args": ["staging", "2"],
  "raw": "staging 2"
}
```

四条规则：

- **参数永远以字符串传**。`2` 是 `"2"`，`true` 是 `"true"`；想当数字就自己 `parse()`。
- **位置由声明顺序决定**，与名字无关；换名字不改语义，调顺序才改。
- **`args` 始终是全部词**（含多出来的），**`raw` 是 `/deploy` 之后那段的原文**（去掉首尾空白，
  内部空白保留）。
- 具名键与 `args`/`raw` 同时存在：插件可以用具名键走快路径，也可以把 `args` 原样再解析一遍。

### 参数不够：回用法行，不调工具

`/deploy staging` 只有 1 个词、声明了 2 个参数，宿主**不执行工具**，助手消息直接回：

```text
用法：/deploy <env> <replicas>
```

这一轮同样不发 provider 请求，事件序列与命中的指令回合一致（`turn_started` → 两条
`message_created` → `text_delta` → `message_updated` → `usage` → `context_updated` →
`turn_finished`），只是助手消息的 `status` 是 `error`、`meta.pluginCommand.usage = true`。
统计里仍然记一条零 token 的 `plugin-command` 账，用户能看出「这一轮用了指令、没走模型」。

用法行由 `lumen_plugins::usage_line(spec)` 生成，`<env>` / `<replicas>` 直接取自清单，
所以插件改参数名时提示会自动跟着变，不需要在两处维护文案。

### 参数给多了：不报错

`/deploy staging 2 extra1 extra2` 仍然执行工具：`env`/`replicas` 取前两个词，后两个只出现在
`args` 里。理由是「多给」通常是用户顺手补了上下文，报错只会逼人重打一遍；而「少给」意味着
工具一定拿不到必要输入，提前拦住比让插件半路失败更清楚。

## 向后兼容：没声明 `args` 的指令保持原样

```json
{ "text": "世界 你好", "args": ["世界", "你好"] }
```

`text` 保留原文（内部空白原样保留），`args` 按空白切分，宿主不解析、不校验、不拦截。
旧插件一行代码都不用改，旧清单一个字段都不用补。声明了 `args` 的指令改收具名键 + `args` +
`raw`，不再有 `text`——`raw` 就是它在「声明了参数」世界里的替身。

`GET /api/commands`、`lumen plugin commands`、composer 下拉都是**追加字段/追加展示**：
`args` 是新增键，没声明参数的指令返回 `[]`，旧客户端忽略它即可。

## 从清单到界面的链路

| 位置 | 变化 |
| --- | --- |
| 清单 | `[[commands]] args = [...]`，校验在 `PluginManifest::validate` |
| 宿主 | `CommandSpec.args`；`run_command` 返回 `CommandOutcome::{Usage, Done}` |
| 回合 | 参数不足时 `turn.rs` 直接发用法消息，工具与 provider 都不碰 |
| 接口 | `GET /api/commands` 每项带 `args`（`string[]`，无参数时 `[]`） |
| CLI | `lumen plugin commands` 第一列显示 `/deploy <env> <replicas>`，`--json` 带 `args` |
| 前端 | composer 下拉在名字后用灰色小字渲染 `<env> <replicas>`；点击仍只填 `/deploy ` |

composer 的补全条件没变：以 `/` 开头且还没打空格时才浮出下拉。参数占位只是**提示**，不是
输入框里的强制模板——用户可以先点进 `/deploy ` 再自己敲参数，也可以整句手打。

## 为什么不是别的形状

- **为什么数组而不是 `{ env = { required = true } }`**：这一层只要位置和名字。对象会立刻引来
  `required` / `default` / `type` / `description` 的雪球，最后变成一个半成品 JSON Schema，
  与工具自己的 `parameters` 打架。真要类型信息，工具声明里已经有 JSON Schema 了。
- **为什么不在宿主做类型转换**：字符串进、字符串出，插件的行为只由插件决定；宿主版本升级
  不会悄悄改变 `replicas` 是 `2` 还是 `"2"`。
- **为什么上限是 8**：斜杠指令是「一句话的快捷方式」，超过 8 个位置参数说明这件事该走普通
  对话或工具调用。上限存在只是为了防止清单写出一个没法读的用法行。
- **为什么 `usage_line` 放在 `host.rs`**：`CommandSpec` 定义在宿主层，它才知道重名裁决后
  真正生效的是哪一条；`PluginCommandDecl` 只是单条声明，拿不到全局视图。用法行必须和实际
  执行的 spec 同源，否则两个插件都声明 `deploy` 时提示可能指向被跳过的那条。

## 校验失败长什么样

```text
插件 `demo` 的指令 `deploy` 声明了 9 个参数，超过上限 8
插件 `demo` 的指令 `deploy` 的参数名 `Env` 必须以小写字母开头
插件 `demo` 的指令 `deploy` 的参数名 `env` 含非法字符 `-`：只允许小写字母、数字、`_`
插件 `demo` 的指令 `deploy` 的参数名 `env` 重复
插件 `demo` 的指令 `deploy` 的参数名 `a…a` 超过 24 个字符
```

清单校验失败与其它清单错误同一条路径：插件 `status = "error"`、`lastError` 写原因，
`POST /api/plugins/validate` 与 `lumen plugin validate` 给同一套文案。

## 测试与验证

- `crates/lumen-plugins/tests/commands.rs`：解析 `args` 与占位展示、非法/重复参数被拒、
  超过 8 个被拒；
- `crates/lumen-agent/tests/plugin_commands.rs`：`/deploy staging 2` 的具名映射、多给参数
  落进 `args`、少参数回用法行且 `requests == 0`；
- `scripts/smoke.sh`：`GET /api/commands` 带 `args`、带参数指令把入参写进助手消息、
  少参数回用法行。

「命中指令就不调模型」在账本上看得见：`crates/lumen-agent/src/turn.rs` 给这条指令记一条
`usage`（`provider_id` / `model_id` 都是 `plugin-command`、tokens 全 0），助手消息的
`model` 写 `plugin-command`，`meta.pluginCommand` 带 `usage = true`。所以按模型统计用量时
不会凭空多一次上游请求，`/cost` 也不会把用法行算成钱；回一条消息的延迟里没有 provider 那一段。

实测见 `docs/features/plugin-management.md` 的四之十节与本轮交付说明。
