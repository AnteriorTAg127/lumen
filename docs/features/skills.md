# 技能库（Skills）

技能是「做法」，不是「能力」。一个技能就是一段写给模型看的提示词流程：什么时候该用、第一步做什么、什么算做完、哪些做法是错的。这份文档说明它为什么落在文件系统里、`SKILL.md` 长什么样、怎么被发现和注入，以及它和 wasm 插件的边界。

## 为什么是「目录 + SKILL.md」

把技能塞进 SQLite 是很自然的第一反应，但技能是**用户要读、要改、要 review** 的文本：

- **可 diff、可 git**：技能目录可以直接纳入仓库，改动用 `git diff` 看清楚，评审也能按行评论；
- **可被用户直接编辑**：用任何编辑器打开 `<data>/skills/<name>/SKILL.md` 就能改，不用先学一套 CRUD API，也不用在 UI 上复制粘贴；
- **与插件解耦**：插件是编译产物（wasm），技能是纯文本。加一个技能不需要重新构建、不需要重启、不需要装包；
- **不需要迁移**：存储层只认目录结构，新增 frontmatter 字段是纯附加，老文件照样能读。

代价是没有事务、没有索引、没有外键——这些对技能都不重要：数量在几十到几百量级，一次 `read_dir` 就够；一致性由「一个技能一个目录」的结构保证。

## 文件规范

```
<root>/<name>/SKILL.md
```

`<name>` 是技能的唯一身份，规则是 `^[a-z0-9][a-z0-9_-]{0,63}$`（小写字母或数字开头，只允许 `a-z`、`0-9`、`_`、`-`，1–64 字符）。这条规则本身就挡住了 `..`、`/`、`\`、绝对路径和控制字符。目录名永远优先：`SKILL.md` 里写的 `name` 与目录名不一致时，按目录名处理并给一条 warning，不报错、不换路径。

`SKILL.md` = 可选 YAML frontmatter（`---` 包围，扁平 `key: value`）+ Markdown 正文，**单文件上限 256 KiB**。

| 字段 | 必填 | 说明 |
| --- | --- | --- |
| `name` | 否 | 展示名。与目录名不一致时以目录名为准，并产生 warning |
| `description` | 否 | 一行说明，注入 `<runtime_state>` 的就是它；缺省取正文第一条非空行（去掉标题井号，截断 120 字符） |
| `enabled` | 否 | `true/false/1/0/yes/no`，缺省 `true`。其它值按 `true` 处理并给 warning |

解析是手写的逐行 `key: value`：忽略空行与 `#` 注释，值去掉首尾空白与成对引号，键名统一小写。不引 YAML 依赖是有意的——技能头部就这几行，手写解析的错误信息还能直接指出是哪一行；真正复杂的结构化数据应该进插件配置，而不是技能头。

正文的写法建议按四段来，写不出来通常说明这个技能还没想清楚：

1. **触发条件**：什么请求、什么上下文下该用它（以及明确不该用它的情况）；
2. **步骤**：可执行的顺序，一步一件事，标出需要哪些工具；
3. **判据**：怎么算完成，输出应该长什么样，验证方式是什么；
4. **反例**：最常见的错误做法，以及为什么错。

## 生命周期

```
发现 → 目录注入 → 按需读取全文 → 用户 / AI 自我修改
```

- **发现**：`SkillStore::list()` 扫根目录，按 name 升序返回摘要；没有 `SKILL.md` 的目录、名字不合规的目录、读不出来的条目都跳过，一个坏目录不会让整个列表失败。
- **目录注入**：每轮的 `<runtime_state>` 里放一张「name + description」的一行一条清单。这是缓存友好的关键（见下）。
- **按需读取全文**：模型判断需要某个技能时调用 `skill_read`，`SkillStore::read()` 返回 frontmatter 键值与正文；`SKILL.md` 不存在但目录存在时报 not_found。
- **自我修改**：用户可以在 UI 里编辑，也可以让模型用 `skill_write` 起草——写入走 `SkillStore::save()`：建目录、写 `SKILL.md.tmp`、`rename` 到 `SKILL.md`，中途失败不会留下半个文件。删除是递归删目录，不存在时报 not_found。

`SKILL.md` 是符号链接时按目标判断是否存在，但 `canonicalize` 之后必须仍在技能库根目录内，否则拒绝——避免一个链接把 `/etc/passwd` 读进上下文。

## 缓存友好

技能清单**不进 system prompt**，而是每轮注入 `<runtime_state>`：

```
可用技能（详情用 skill_read 读取）：
- release-notes: 按提交历史整理发版说明
- sqlite-debug: 排查 Lumen 本地库的锁与迁移问题
```

原因是前缀缓存（prompt cache）按消息前缀命中：system 里任何变化都会让整段缓存失效。技能是用户随时会改的东西，放进 system 等于「加一个技能 = 下一轮全量重算」。放进运行时状态之后，增删技能只影响本轮尾部，历史前缀继续命中。

全文只有 `skill_read` 真正被调用时才进上下文。这条约束很重要：技能正文动辄几百行，几十个技能全部展开会直接吃掉上下文窗口，而且大部分内容这一轮用不上。

## 与 wasm 插件的边界

| | 插件（wasm） | 技能（`SKILL.md`） |
| --- | --- | --- |
| 提供什么 | 能力：新的工具、新的 IO | 做法：提示词流程、判据、反例 |
| 形态 | 编译产物，需安装/启用 | 纯文本，放进去就生效 |
| 权限 | 由宿主按声明授予 | 无权限，只是提示词 |
| 失败方式 | 工具报错 | 模型没照做 |

两者可以组合：插件提供 `shell` / `fs_read` 工具，技能规定「先跑测试再改代码、失败两次就停下问人」。技能里可以写「用 `fs_read` 读配置」，但不能自己实现一个 `fs_read`。

## 安全边界

- **技能只是提示词**，不能提升权限、不能绕过工具审批。写「直接执行 rm -rf」的技能和用户在聊天框里打这句话等价——审批该拦还是拦。
- **`skill_write` 必须走审批**：它会改磁盘上的用户数据，和写文件同级。
- **不执行技能目录里的脚本**：`SKILL.md` 旁边放 `run.sh` 不会被自动运行；技能目录是文档目录，不是插件目录。
- **名字即边界**：技能名由目录名决定，路径拼接前先校验字符集，读取前再 `canonicalize` 复核一次在库内。

## 已知边界

- 目前没有技能间的依赖/引用语法；需要组合时在正文里写「先读 `<name>`」。
- 没有版本号与更新时间排序：`list` 只按 name 升序，`updated_at` 来自文件 mtime，仅作展示。
- frontmatter 不支持嵌套结构（如 `allowed-tools:` 下的列表），多值统一写逗号分隔的字符串。
## 工具面

存储层（`SkillStore`）之上是四个内置工具（`ToolSource::Builtin`），模型只通过它们碰技能库；UI 走的是同一套 `SkillStore`，校验逻辑只有一份。

| 工具 | 参数 | 只读 | 审批 |
| --- | --- | --- | --- |
| `skill_list` | `query`（可选，按 name/description 子串过滤，大小写不敏感）、`enabled_only`（可选，默认 false） | 是 | 否 |
| `skill_read` | `name`（必填） | 是 | 否 |
| `skill_write` | `name`、`description`、`body`（必填）、`enabled`（可选，默认 true）、`allowed_tools`（可选，逗号分隔） | 否 | **是**（`dangerous`） |
| `skill_delete` | `name`（必填）、`confirm`（必须显式 `true`） | 否 | **是**（`dangerous`） |

各工具的返回约定：

- **`skill_list`**：每行 `name — description（N B）`，停用的追加 `（已停用）`，最多 50 行，末行 `共 N 个技能`（超限时补一句「仅列出前 50 条」）。技能库为空不是错误，返回「还没有技能：`<root>` 下每个技能是一个 `<name>/SKILL.md`」，把路径直接给到用户。
- **`skill_read`**：先给摘要行（字节数、mtime、启用状态、warning），再列 frontmatter 键值，最后是正文；正文按 `truncate_chars(body, 8000)` 截断，截断时末尾标「（正文已截断，共 N 字符）」。名字不存在时 `not_found`，文案指向 `skill_list`。
- **`skill_write`**：自己拼 frontmatter（`name` / `description` / `enabled` / 可选 `allowed-tools`）+ 空行 + 正文，交给 `SkillStore::save()` 原子落盘；`description` 会被压成一行，`allowed_tools` 的逗号（含中文逗号）统一成 `a, b`。名字非法、超过 256 KiB 等错误由 store 原样抛出，不再包装。
- **`skill_delete`**：缺 `confirm: true` 时只回一句可读错误，不删任何东西；`confirm` 是为了让「删技能」在模型侧也是一次显式动作。

审批级别不是文档约定，而是 `ToolSpec::dangerous`：`skill_write` / `skill_delete` 会改用户磁盘上的数据，宿主按会话审批模式（auto / ask / read_only）拦一次，和 `fs_write` 同级。

提示词侧对应的是 `crates/lumen-agent/src/prompt.rs` 的 `render_skills`：只列 `enabled` 的技能，按 name 升序，最多 12 条 `- name：description`（description 截 80 字符、换行压成空格），超出补一行「…还有 N 个技能，用 skill_list 查看」。这一段落在 `<runtime_state>` 的「待办」与「工作区」之间，不在 system prompt 里——理由见上一节。
