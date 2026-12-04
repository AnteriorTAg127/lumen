# 技能库（Skills）

技能是「做法」，不是「能力」。一个技能就是一段写给模型看的提示词流程：什么时候该用、第一步做什么、什么算做完、哪些做法是错的。这份文档说明它为什么落在文件系统里、`SKILL.md` 长什么样、怎么被发现和注入，以及它和 wasm 插件的边界；最后一段讲模型只能「提」、人才能「采纳」的候选技能（draft）。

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
| `description` | 否 | 一行说明，注入 `<runtime_state>` 的就是它；缺省取正文第一条非空行（去掉标题井号，截断 120 字符）。**短于 12 字符会被体检标出来**，见下「描述怎么写（12 字门槛的由来）」 |
| `enabled` | 否 | `true/false/1/0/yes/no`，缺省 `true`。其它值按 `true` 处理并给 warning |

解析是手写的逐行 `key: value`：忽略空行与 `#` 注释，值去掉首尾空白与成对引号，键名统一小写。不引 YAML 依赖是有意的——技能头部就这几行，手写解析的错误信息还能直接指出是哪一行；真正复杂的结构化数据应该进插件配置，而不是技能头。

正文的写法建议按四段来，写不出来通常说明这个技能还没想清楚：

1. **触发条件**：什么请求、什么上下文下该用它（以及明确不该用它的情况）；
2. **步骤**：可执行的顺序，一步一件事，标出需要哪些工具；
3. **判据**：怎么算完成，输出应该长什么样，验证方式是什么；
4. **反例**：最常见的错误做法，以及为什么错。

## 描述怎么写（12 字门槛的由来）

`<runtime_state>` 里的技能清单只有「name + description」两列（见下「缓存友好」）。模型没有别的信息可用来判断「这个请求该不该用这个技能」——正文要等它调用 `skill_read` 才看得到，而决定要不要读，靠的就是这一句描述。所以描述太短不是文风问题，它是**「被挑中却没读过」的头号原因**：清单里只有「起草文档」四个字，模型既不知道什么场景算起草、也不知道产出是什么，只能靠猜，猜错就漏读。

`SkillSummary.descriptionChars`（`trim` 后的字符数）与 `thinDescription`（它 `< 12`）是一对：**字数是服务端算的**——store 解析 frontmatter 时数一次，HTTP、`skill list --json`、`skill show`、体检全都读同一个数，编辑器（`/skills` 页面）只显示它，不再自己数一遍。数两遍就有两套口径，迟早出现「页面上写着 12 字、体检却说这条太短」。这两个字段与服务端的体检项 `skills.thin-description` 就是给这件事的**启发式体检**。0.84.0 起，使用台账的复盘条（`GET /api/skills/usage` 的 `gaps[]`）也用同一把尺子：**复盘条会用这个判据给 gap 标上已知原因**（`thinDescription`，全量计数在 `totals.thinGaps`），于是「被挑中却没读过」里有多少条是补一句说明就能解决的，不用逐条去猜。

- **口径**：`description` 去首尾空白后按**字符数** `< 12`（`THIN_DESCRIPTION_CHARS`，`crates/lumen-store/src/skills.rs`）。空串、全空白必然算 thin；没写 `description` 的技能回落成正文首行后照同一把尺子量。
- **为什么按字符，不按词**：中文不用空格分词，按词切会把「起草文档」当成一个词（1 个"词"），阈值被迫定在 2–3，英文那边又不够用。按字符简单、可解释、用户能自己数：12 个汉字或 12 个字母，是「一句能被读懂的话」而不是「一句足够长的话」的下限。也不按显示宽度——全角半角混排时宽度没人算得清，「我写了 12 个字」必须和经验一致。
- **这是启发式，不是校验**：12 字不保证描述写得好（「把东西弄好，别弄坏」也有 12 字），超过 12 字也不保证。它只负责把明显不够判断的那批挑出来排给你看，**不阻断任何使用**——短描述技能照样进清单、照样能读、照样能用 `skill_read` 打开。别把它当质量评分，它没有那个能力。
- **为什么只到 `warn`、不分级**：`sessions.skill-missing` 那种 1~4 warn / ≥5 fail 的分级成立，是因为「引用断了」会随数量升级为「这个会话基本没法用」。描述短不会：50 个短描述和 5 个短描述是同一类问题，都不影响技能能不能跑，只影响模型会不会挑中它。升级成 fail 还会逼人**删技能**来灭火——那比描述短糟得多。所以这一项封顶 `warn`，`fixable: false`，`remedy` 只指路（`lumen skill show <name>` + 本节）。
- **为什么写入侧只拦空、不拦短**：`skill_write` 的 `description` 去空白后为空 → 400（清单里只剩一个名字，等于没写）；短于 12 字 → **照写**，只在响应的 `display.thin_description` 和体检里标出来。拦短描述会把已有技能逼成不可写：改一行正文也得先编出一段够长的说明，那是拿启发式当校验。空描述则是另一种东西——它连「一句描述」都不存在。
- **为什么草稿允许空描述**：候选本来就是半成品，「先落下来」比「想清楚再写」重要。所以 `skill_draft` 接受空 `description`，但 `DraftSummary.thinDescription` 会透出来（空描述的草稿必然是 `true`），提醒采纳前补一句。候选不进清单、不注入、不影响模型，属于「还没到体检范围」的那一层。
- **技能库为空时不出这一项**：没有技能就没有可判断的描述，一条「0 个技能的描述太短」只会教人忽略体检。
- **另一项体检：`skills.idle`（冷技能）**：描述短只是「可能看不明白」，比它更硬的信号是**根本没人用它**。`GET /api/doctor` / `lumen doctor` 拿技能库全量减掉最近 7 天台账里露过面的名字（`picked` / `searched` / `read` / `blocked` 任一 > 0 就算露过面），剩下的就是冷技能：1~4 个 → `warn`、≥5 个 → `fail`，`fixable: false`，`remedy` 指向和本节同一条路——把那句「什么时候该用」补上并加进某个会话/预设的白名单，或者干脆删掉它。它必须按「全量减出现过」算：台账只记有事件的行，冷技能在 `skill_usage` 的 `items` 里连一行都没有（没有 0 增量的写入）。

好描述的形状（也是 `skill_write` 提示里劝的）：**先说什么时候用它，再说它产出什么**——「把会议记录整理成带负责人的待办清单」比「会议」有用，「审查 PR 时按这份清单查漏」比「代码审查」有用。12 字只是下限，不是目标。

### 在终端里：`lumen skill list` 的 `~`

页面之外的第二个入口是 CLI：`lumen skill list` 的人读表格给薄描述技能的名字**紧跟**一个 `~`，表尾再多一行汇总。

```
  doc-draft~                   109 B  起草文档
  release-notes                181 B  把一次发布整理成给人看的变更摘要，写清影响面、验证步骤与回滚方式

2 个技能（/…/skills）
⚠ 1 个技能的描述不到 12 个字（model 难以判断何时该用）：doc-draft
```

- **`~` 长在名字里，不另起一列**：它是「这条说明太短」的附注，不是技能的一个属性列。单独一列会让每一行都多出一个几乎总为空的列，把 28 字宽的名字列和人读的说明列一起推歪；按列取字段的 `awk` / `cut` 脚本也得跟着改。技能名很少到 27 字，跟在名字后面既不占宽，也能一眼对上是谁。
- **`thin == 0` 时没有那一行**：正常的库不该每次都被提醒「一切正常」，打出来只会教人忽略这一行。
- **`skill show <name>` 多一行字数**：头部两行（名字 · 字节、`SKILL.md` 路径）之后、`---` 之前打一行 `描述 32 字`；不到 12 字时写成 `描述 11 字（不到 12 字，模型难判断何时该用）`。数字就是 `descriptionChars`，CLI 不另数——`list` 的 `~`、`show` 的这一行、`--json` 的字段三处永远一致。`skill show --json` 的 `summary` 里同样是 `descriptionChars`（与 `GET /api/skills` 逐字段对齐）。
- **`--json` 的 `thinCount` 是「本页」口径**：只算 `--limit` / `--offset` 之后真正打出来的那几条，**不是全库**——全库有几个薄描述技能看 `lumen doctor` 的 `skills.thin-description`（那一项永远看全库）。同一页里每项还带 `thinDescription`，与 `GET /api/skills` 完全同名字段。
- **最多点名 5 个**，再多就在名单后面写「等 N 个」（N 与句首的数字相同，是这一页的总数），全量名单看 `--json`。

## 生命周期

```
发现 → 目录注入 → 按需读取全文 → 用户 / AI 自我修改
```

- **发现**：`SkillStore::list()` 扫根目录，按 name 升序返回摘要；没有 `SKILL.md` 的目录、名字不合规的目录、读不出来的条目都跳过，一个坏目录不会让整个列表失败。
- **目录注入**：每轮的 `<runtime_state>` 里放一张「name + description」的一行一条清单。这是缓存友好的关键（见下）。
- **按需读取全文**：模型判断需要某个技能时调用 `skill_read`，`SkillStore::read()` 返回 frontmatter 键值与正文；`SKILL.md` 不存在但目录存在时报 not_found。
- **自我修改**：用户可以在 UI 里编辑，也可以让模型用 `skill_write` 起草——写入走 `SkillStore::save()`：建目录、写 `SKILL.md.tmp`、`rename` 到 `SKILL.md`，中途失败不会留下半个文件。删除是递归删目录，不存在时报 not_found。

`SKILL.md` 是符号链接时按目标判断是否存在，但 `canonicalize` 之后必须仍在技能库根目录内，否则拒绝——避免一个链接把 `/etc/passwd` 读进上下文。

## 候选技能（draft）

技能库可以被模型直接写（`skill_write`），但「某个做法该不该进库」不该由模型说了算：一旦进库，它就会出现在每轮的清单里、被注入、被当成本项目的规范。所以模型只能把经验写成**候选**，采纳权留在人手里。

```
<data>/skill-drafts/<name>.md     # 候选：一个名字一个平铺文件
<data>/skills/<name>/SKILL.md     # 采纳之后才是这个
```

候选**与技能库平级、不进库**：它不在 `SkillStore::list()` 里，不进 `<runtime_state>`，也不出现在 /skills 表格中。只有人点采纳（页面上，或 `POST /api/skills/drafts/{name}/promote`）或丢弃（`DELETE /api/skills/drafts/{name}`）才会改变技能库。

- **名字与大小**：名字规则与技能完全一致（复用 `SkillStore::is_valid_name`，`^[a-z0-9][a-z0-9_-]{0,63}$`）；单文件上限同样是 256 KiB；候选最多 **200** 个，满了写新候选返回 `400`，文案提示先采纳或丢弃。
- **写入**：`save_draft` 用和 `save` 同风格的 `tmp` + `rename` 原子写，写前 `ensure` 建目录。同名候选存在时直接覆盖（草稿改是常态）；**同名真技能已存在时返回 `409`**，文案指向 `skill_write` / `/skills` 页——候选只用于技能库里还没有的名字。
- **列表**：`list_drafts` 按 `proposed-at` 降序、同名升序；读坏的文件跳过并 warn，一个坏文件不会让整批列表失败。每条带 `ageDays` / `bucket`（见下节「沉睡与清理」），也可以 `list_drafts_in(Some(bucket))` 只取一档。

frontmatter 是扁平 `key: value`（与技能同风格，值统一加引号）：

| 字段 | 必填 | 说明 |
| --- | --- | --- |
| `name` | 是 | 候选名。与文件名不一致时以文件名为准，并给 warning |
| `description` | 否 | 一行说明；缺省取正文第一条非空行 |
| `proposed-by` | 是 | 谁提的：`session:s_xxx` / `agent` / `api`；`skill_draft` 记 `session:<当前会话 id>` |
| `proposed-at` | 是 | UTC RFC3339（毫秒）；排序用它，非法值回退文件 mtime 并给 warning |
| `updated-at` | 是 | UTC RFC3339（毫秒）；**最后一次动过**，`save_draft` 每次写入都刷新它；分档与清理按它算，缺失或非法时回退文件 mtime |
| `source-session` | 否 | 这条经验来自哪个会话 |

- **采纳**：`promote_draft` 读候选 → 渲染成 `SKILL.md`（description 用候选的、正文原样，另把 `proposed-by` / `proposed-at` / `source-session` 写进 frontmatter 作溯源）→ `SkillStore::save()` 原子落盘 → 删候选文件。同名技能已存在时默认 `409`，要覆盖必须显式 `overwrite: true`。
- **与 `skill_write` 的分工**：已经进库的技能用 `skill_write` 改（整体覆盖，改完当轮生效）；还没进库的新做法用 `skill_draft` 提。两者不是同一件事，所以同名时 `skill_draft` 会拒绝。
- **为什么采纳权在人**：模型侧**故意没有** `skill_promote` / `skill_discard` 工具——与页面动作「确认权只属于宿主」同一条原则。模型能提不能收，才能保证每一条进库的「规范」都经过一次人类确认。

### 沉睡与清理

200 个候选的上限是一道很便宜的保护，但光有上限只会把「堆满」变成「堆满之后写不进去」：草稿一旦不会自己退场，满 200 之后就再也提不了新的，而人也不愿意一条条读着删。所以候选有年龄，年龄由**分档**表达、由**人**执行清理。

分档只看 `updated-at`（距今天数 `ageDays`，向下取整，未来时间按 0 算）：

| 分档 | `ageDays` | 含义 |
| --- | --- | --- |
| `fresh` | `< 7` | 刚提或刚改过，还在讨论中 |
| `stale` | `7–29` | 一周没人碰，该有人看一眼了 |
| `sleeping` | `>= 30` | 一个月没动，基本是没人要的草稿 |

- **为什么按 `updated-at` 而不是 `proposed-at`**：`proposed-at` 是「谁什么时候提的」，写一次就固定；`updated-at` 是「最后一次动过」，同名候选覆盖时会刷新。刚改过的草稿是活的，哪怕它是 40 天前提的——按 `proposed-at` 算会把它判成沉睡，而真正该清的是「提完就没人再碰」的那些。反过来，排序/展示仍然用 `proposed-at`：那是历史，不该被写入覆盖。
- **为什么是 7 / 30**：7 天是「一个人这一周还会回来看」的自然粒度，超过一周还没动，说明它没进任何人的工作循环，值得提示但不该自动删；30 天跨过一个月，跨过一次迭代的草稿基本可以认定没有下文。两个数字都远小于 200 个候选自然堆满所需的时间，所以清理提示会先到、上限后到。
- **为什么清理必须由人触发**：store 只提供 `purge_drafts(older_than_days, dry_run)`，模型侧**没有** purge 工具——与「采纳权在人」同一条原则。删除是不可逆的（候选正文没有备份），而模型无法判断一条草稿是「过期」还是「下个季度才做」；把阈值交给模型等于让它替人做「什么值得留」的判断。`dryRun: true` 先给 `matched` / `names`（按 `updatedAt` 升序、最久没动的在前，最多 200 个），人看过再真删。
- **闭区间与部分失败**：命中条件是 `ageDays >= olderThanDays`，所以「30 天」包含正好 30 天的那条；`olderThanDays` 夹在 `1..=3650`，HTTP 层对缺省/越界直接 400 而不是替人补默认值。删单个文件失败（权限、被占用、竞态）只 warn 并跳过，`deleted` 只算真删掉的数，那一批剩下的留到下一次。

### HTTP 路由

六条路由都挂在 `/api/skills/drafts` 下（不另开 `/skill-drafts` 前缀，前端只学 skills 一个命名空间）：

| 方法与路径 | 作用 |
| --- | --- |
| `GET /api/skills/drafts?bucket=` | `{count, items:[DraftSummary…]}`，按 `proposedAt` 降序；`bucket=fresh\|stale\|sleeping` 只取一档 |
| `POST /api/skills/drafts` | body `{name, description?, body, sourceSession?, proposedBy?}` → `DraftSummary` |
| `POST /api/skills/drafts/purge` | body `{olderThanDays, dryRun?}` → `{matched, deleted, names}`；清理沉睡候选 |
| `GET /api/skills/drafts/{name}` | `{ ...summary, body }`；名字非法 400、不存在 404 |
| `POST /api/skills/drafts/{name}/promote` | body `{overwrite?}` → `{skill, promoted: true}` |
| `DELETE /api/skills/drafts/{name}` | `{deleted: true, name}` |

**路由顺序**：drafts 的静态子路径（`drafts` 本身、`drafts/purge`）必须注册在 `/api/skills/{name}` 与 `/api/skills/drafts/{name}` **之前**，否则 `{name}` 会把 `drafts` / `purge` 当成名字吃掉（axum 的 matchit 虽然优先静态段，但显式排序让这条约束在代码里可见）。以后再加静态子路径，插在同一位置。

## 检索索引

`skill_search`（工具）与 `GET /api/skills/search`（HTTP）共用同一份进程内倒排索引：按技能库根目录缓存一个 `SkillIndex`，中文按「单字 + 相邻双字」切词，查询侧 AND，正文只存命中行、不存全文。

### 指纹刷新，而不是 fs watcher

每次检索前先 `refresh`：扫一遍根目录拿 `(name, bytes, updated_at)`，与上次的指纹比对，**只有变了的技能才重读 `SKILL.md`**。技能库依旧「用任何编辑器改文件、放进目录就生效」——不用重启，也没有监听进程：

- fs watcher 要处理事件合并、编辑器「写临时文件再 rename」、网络盘/容器挂载不投递事件、监听句柄泄漏。为几百篇的目录维护一条只在部分平台上可靠的事件管线，代价远大于收益；
- 指纹刷新是**惰性**的：没人搜就一次盘都不读；有人搜也只读「变了的那几篇」。最坏情况（全变了）才退化成 O(n) 读盘，与没有索引时一样；
- `bytes + mtime` 足以覆盖正常改动：内容变了，字节数或 mtime 至少变一个。两者都不变而内容变了，只可能是有人故意把 mtime 改回去——技能库不是对抗环境。

`refreshed` 就是这次 `refresh` 真正重读的篇数：`0` = 全命中缓存（目录没变），大于 `0` = 库刚被改过。**删除不算重读**（被删的篇不再进索引，但不会去读它），所以删完技能后 `refreshed` 可能是 0，而 `docs` 已经变小。`GET /api/skills/index` 每次先 `refresh` 再报数，看到的是当前规模，不是上次搜索的快照。

### 切词：中文单字 + 相邻双字，查询侧 AND

- **索引侧**：拉丁文按整词（`deploy-check` → `deploy`、`check`）；CJK 按**每个字**和**相邻两字**都进词表（「构建流程」→ `构`、`建`、`流`、`程`、`构建`、`建流`、`流程`）。
- **查询侧**：有双字/整词时丢掉单字，剩下的 token 必须**全部**命中（AND）。所以「构建流程」搜得到「先跑构建流程再发版」，搜不到「构建脚本」——`建脚` 这个词在库里根本不存在；也不会因为共享「构建」前缀就把无关技能带出来。
- **打分**：每个命中 token 计 1 分，稀有词（≤ 3 篇）计 2 分，命中落在名字/说明里再 +3；同分按 name 升序。`lines` 取正文里包含**整个查询串**的行（最多 3 条、每条截到 160 字符），只在名字/说明命中的技能 `lines` 为空。
- **为什么不用 jieba**：技能库没有那份词典，「构建」与「构建流程」的边界只能靠语料自己长出来。单字 + 双字是最小可用集：零依赖、零词典、专有名词也能用；召回略保守，靠 AND 压噪声。

### 三个上限

| 上限 | 值 | 超了怎么办 |
| --- | --- | --- |
| 技能篇数 | 2000 | 多出来的直接跳过；`droppedDocs` 目前恒为 0（不单独计数） |
| 词表 | 10 万 | 新词不进表，计入 `droppedTokens`；已有词照常命中 |
| 倒排项 | 200 万 | 同上：超出的 posting 不再追加 |

上限是为了让「一次搜索」的内存与耗时有天花板：2000 篇 × 每篇数百 token 在几 MB 到几十 MB，进程内常驻可以接受。真撞上时先删技能、或把大段无关正文挪出 `SKILL.md`——索引只该装「做法」，不该装日志。

### 两边看到的数字不一样

工具侧 `skill_search` 先按**当前会话/预设的白名单**过滤命中，`total` 只数白名单内的，`partial` 据此判断「索引里还有更多，只是没取出来」；HTTP 没有会话上下文，**不套白名单**，搜的是整个库。两边的 `scanned`（索引比对过的篇数）一致，`total` 可以不同——这是有意的：白名单回答「这一轮给模型看什么」，不是「库里有什么」。

## 使用台账

「这个技能有没有被用上」需要数字，不是感觉。`skill_usage_daily` 按 **UTC 天 × 技能名** 记四列计数（0.89.0 起多了 `blocked`），一次 `ON CONFLICT DO UPDATE` 累加：

| 列 | 含义 |
| --- | --- |
| `day` | UTC 日期 `YYYY-MM-DD`，主键之一 |
| `skill` | 技能名（与目录名同一套规则），主键之二 |
| `picked` | 被提示词挑进 `<runtime_state>` 技能清单的次数 |
| `searched` | 出现在 `skill_search` 命中里的次数（命中即计，不看后续读没读） |
| `read` | `skill_read` **成功**拿到正文的次数 |
| `blocked` | 本该凭话题进 12 个槽位、却被会话/预设白名单挡在候选清单之外的次数（0.89.0，迁移 v18；白名单为空时恒 0，不进 `unread` 也不算 `picked`） |
| `last_at` | 该 (day, skill) 最后一次计数的 UTC RFC3339（毫秒） |

写入只有一条 SQL：

```sql
INSERT INTO skill_usage_daily(day, skill, picked, searched, read, blocked, last_at)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
ON CONFLICT(day, skill) DO UPDATE SET
  picked = picked + excluded.picked,
  searched = searched + excluded.searched,
  read = read + excluded.read,
  blocked = blocked + excluded.blocked,
  last_at = excluded.last_at
```

`REPLACE INTO` 在这里是错的：它先删后插，同一天已有的计数会被清零，台账变成「最后一次长什么样」而不是累计。累加语义还有一个副作用要记住：**同一轮里同一个技能被计两次就是 2**（比如检索被调用两次），不做按轮去重——去重需要请求 id，而台账是旁路观测，不值得为它引入会话状态。

### 哪天算哪天：UTC

`day` 由服务端在写的时候取 `Utc::now().date_naive()`，**不含本地时区**。东八区用户在早上八点前后会看到「今天」翻页，这是刻意选的：聚合必须有一个无歧义基准，本地日历要让所有客户端各自解释夏令时、跨区出差、容器 UTC 的差异，代价远大于收益。真要看本地日历，读的时候按 `since` 自己换算——接口本来就把 `since` 原样给出来了。

### 三个信号在哪写

台账只有三个调用点，都在程序里（没有 HTTP 写入口，用户改不了计数）：

| 信号 | 调用点 | 记什么 |
| --- | --- | --- |
| `picked` | `crates/lumen-agent/src/prompt.rs` 的 `render_skills`（`pick` 之后） | 这一轮进了 `<runtime_state>` 技能清单的那些名字；排在 12 个槽位之外的不记 |
| `searched` | `crates/lumen-tools/src/skill_tools.rs` 的 `skill_search`（白名单过滤 + `limit` 截断之后） | 真正返回给模型的那几条；索引里被截掉的不记 |
| `read` | `crates/lumen-tools/src/skill_tools.rs` 的 `skill_read`（成功读到正文之后） | 只记成功；读失败不计数 |
| `blocked` | `crates/lumen-agent/src/prompt.rs` 的 `render_skills`（与 `picked` **同一批**一次写入） | 不带白名单时会被挑中、实际却不在白名单里的那些名字；白名单为空（= 不限）时一个都不记 |

被白名单挡掉是**第四个**信号，但它回答的不是「用上了吗」而是「白名单紧不紧」：它刻意不并进 `picked`——模型根本没看见那些名字，混进去会把「挑中没读」的缺口算到白名单头上，`gaps` 也跟着变脏。

四处都是「旁路观测」：写台账失败只 `tracing::warn!`，绝不让这一轮对话或这次工具调用失败。这也是「后台计数」该有的态度——它是观察结果，不是业务状态。

### 为什么不做实时计数器

「每个技能当前被用了多少次」听起来更直观，但它是**会漂移的缓存**：内存计数器一重启就归零、多进程/多实例各算各的、也没有时间维度可回溯。按天落库是单调的、可审计的，重启和多实例都只是继续往同一天加数；要「当前」就查窗口，要趋势就拉长 `days`。代价是写路径多一次 upsert——在技能被挑中/检索命中/读完这三处，本来就是每轮至多几次的量级，不构成瓶颈。

为此**不做实时计数器，也不做内存缓存**：`GET /api/skills/usage` 每次都走 SQL（`WHERE day >= since` 单索引范围扫，窗口最多 365 天 × 技能数），读数永远和服务端一致，不需要「缓存失效」这种第二种真相。

### 窗口读法

`Store::skill_usage(days)`：`days` 夹在 `1..=365`，`since = 今天(UTC) − (days − 1)`，SQL 里 `WHERE day >= since` 后按 `(day, skill)` 聚合：

- `picked/searched/read` 用 `SUM` 跨天累加；
- `last_at` 用 `MAX`，得到窗口内最后一次计数时间；
- 排序：三列之和降序，同分按 `skill` 升序（名字稳定，图表不抖）；
- `totals.skills` 是窗口里出现过的**不同技能数**（= `items.length`），不是行数——它是「这几天有多少个技能被碰过」这个最容易读错的数。

HTTP 层（`GET /api/skills/usage?days=7`）只是把它原样透出，并负责把 `days` 的笔误说清楚：缺省 7，非整数或越界一律 400（「days 必须是 1–365 的整数」），不静默 clamp。

### 复盘：被挑中却没读过

三列里只有一段是「有损」的：技能被挑进了这一轮的候选清单（`picked`），模型却没去取正文（`read`）。这不是错误，但它是最值得每周看一眼的信号——**放进了清单却没人翻开**，说明挑人的规则在往 `<runtime_state>` 里塞模型不需要的东西，或者技能的名字/说明写得让人提不起兴趣。所以窗口里每行多一个派生列 `unread = max(picked − read, 0)`，摘要里再多一份 `gaps`（`{skill, picked, read, gap, kind}`，只留 `gap > 0`，按 `gap` 降序、同分按名字升序），CLI 的人读表格末尾也多一列「未读」和一行复盘摘要（`kind` 见下一节）。

几处取舍值得写下来：

- **为什么是 `picked − read` 而不是 `picked + searched − read`**：`searched` 是「主动找过、并且命中」，命中本身就说明模型知道它存在；找过没读和挑中没读是两种不同的犹豫，混成一个数就谁也解释不了。差值只留最干净的那一段漏斗。
- **为什么不再加一列**：`unread` 完全能由同一行的 `picked/read` 现算。入库就变成「同一事实存两遍」——写入点要维护、库被直改（测试造数、手工修数）时列会和主键数据打架，而这张表的口径本来就只有一条 SQL（`WHERE day >= since` + `GROUP BY skill`）。现算的代价是每次读窗口一次 O(n) 过滤，n ≤ 365 × 技能数，可以忽略。`gaps` 同理：从已聚合的 `items` 里算，不另写 SQL，复盘和主表永远同一批数字。
- **为什么数组上限 20、`totals.gaps` 却不设上限**：数组回答「先修哪几个」，一屏放不下就是没人读的报表；`totals.gaps` 回答「一共有几个技能被冷落」，是健康度指标，如果它跟着数组一起截断，21 个和 200 个在仪表盘上看起来一样。所以先数全量、再 `truncate(20)`。
- **`read > picked` 怎么办**：理论上不该出现（读之前必然先被挑中或被检索到），但库能被直接改。这时 `unread` 压成 `0` 而不是负数：负数不但没法渲染，还会去抵掉别的技能的真实缺口，把「一共几个技能被冷落」算小。这一列是给人看的信号，不是账本。
- **要一次看全薄缺口，用 `thinOnly=1`（名单上限放到 50 条；`totals` 仍是全量）**：0.85.0 起 `GET /api/skills/usage?thinOnly=1` 把 `gaps[]` 换成只含 `thinDescription` 为真的名单（页长缺省 50 条）。它是给「描述太短」这条已知原因开的一扇窗：排序先看 `gap` 大小，薄但缺口小的技能本来排在 20 条之外，页面上每组又只画 3 颗 chip，于是「有 12 个薄缺口」看起来像 3 个。**只换名单，不换账**：`totals`（`gaps` / `newcomers` / `thinGaps`）与 `items` 仍是全量——分母跟着视图跳变，用户会以为数据丢了。
- **超过 50 条靠 `limit` / `offset` 翻页（0.86.0）**：50 条是**页长缺省**，不是天花板——`GET /api/skills/usage?thinOnly=1&limit=20&offset=60` 取第 4 页，`matched` 说「这个视图一共几条」，`hasMore` 到最后一页才 false。显式 `limit` 限 1–200、`offset` ≥0，越界（含空串、小数、负数）一律 400；但 `offset` 大于 `matched` 是空页而不是 400：翻页竞态（两次请求之间台账变短）不该把页面打成报错。

### 首见时间与新旧判定

「挑中 3 次、读 0 次」有两种完全不同的解释，而台账本身回答不了：

- 这个技能是这几天才进库的——12 个槽位还没轮到它，等就是了；
- 它一直在清单里，模型每次都绕开——说明说明写坏了，或者它根本不该在这。

区别只在「第一次被看见」是什么时候。所以 v17 新增一张 `skill_registry`：

```sql
CREATE TABLE skill_registry(
  skill TEXT PRIMARY KEY,
  first_seen_at TEXT NOT NULL,   -- 只写一次，之后永不更新
  last_seen_at  TEXT NOT NULL    -- 每次装配刷新
);
CREATE INDEX IF NOT EXISTS idx_skill_registry_first ON skill_registry(first_seen_at);
```

写入只有一个点：`render_skills` 里挑完 12 个技能之后，与 `bump_skill_usage(Picked)` **同一批名字**调
`Store::touch_skill_seen`。upsert 的形状决定了语义：

```sql
INSERT INTO skill_registry(skill, first_seen_at, last_seen_at)
VALUES (?1, ?2, ?2)
ON CONFLICT(skill) DO UPDATE SET last_seen_at = excluded.last_seen_at
```

三个取舍：

- **为什么首见记在提示词装配，而不是搜索**：`skill_search` 的频次高得多，但「被搜到」不等于「进过候选
  清单」——搜到却没读的技能可能一次都没被模型看见。把首见挂在文件系统遍历（`skill_list`）上更糟：
  那是「存在」，不是「被看见」。装配是唯一一次「这些名字真的进了这一轮上下文」的时刻，也是唯一
  不会把首见提前的地方。
- **为什么 `first_seen_at` 永不更新**：如果每次装配都刷新它，首见就等于「最后一次被挑中」，
  `stale` 永远判不出来——所有缺口都会显得是新的。只写一次，才有「从哪天起它就在这儿」。
- **为什么没登记按 newcomer 算**：v17 之前就在库里的技能没有首见记录。把它们当 `stale` 等于凭空断言
  「它被跳过很久了」，那是猜测；判成 `newcomer` 只会让升级后的第一个窗口多报几条「新来的」，
  它们下一次被装配挑中、写进 `skill_registry` 之后就自然收敛。**这是一次性的、方向已知的偏差**
  （偏保守：宁可多报新的，也不误伤老的），用户会看到一次，之后消失。

判定口径（`Store::skill_usage` 里 `kind_of`）：

| `first_seen_at` | `kind` |
| --- | --- |
| 日期前缀 `>= since` | `newcomer` |
| 早于 `since` | `stale` |
| 没有登记（`null`） | `newcomer` |

只比 `YYYY-MM-DD` 前缀（两侧都是 UTC，取前 10 字节做字符串比较），不解析时间、不换算时区：
「哪天」不该被运行时区影响。首见当天算窗口内。`totals.newcomers` 数全部 `kind == "newcomer"` 的缺口，
和 `totals.gaps` 一样在 `truncate(20)` **之前**统计，所以它可以大于 `gaps` 数组里能看到的条数。

CLI（`lumen skill usage`）的人读摘要因此分两段，每段最多列 3 个：

```
新来的 2 个（窗口内才出现，还没轮到）：fresh-a(1)、fresh-b(1)
一直被跳过的 1 个：old-skill(3)
```

没有缺口时仍是原来那句「没有被挑中却没读过的技能」；全量数字看 `--json`。

### 从诊断到修（0.92.0）

台账和左栏的冷标记回答的是「哪个技能没人碰」，答案本身不会让技能被碰一次。0.92.0 补的是中间那一步：
**从「它没被用过」直接落到那个能改的地方**，光标已经在描述框里。

- **深链**：`/skills?skill=<name>&focus=description`。进来就选中左栏那一条、把详情读完，然后把焦点送进
  描述输入框并 `scrollIntoView({ block: 'center' })`。地址里的名字不在库里时不发那次读详情请求——
  清单已经是权威（清单是全量、详情是单条），再问一次后端只会把「名字被改名/删了」变成一个控制台里的
  404 和一句笼统的「请求失败」。右栏这时给的是自己的面板：`data-skill-missing`，「没有这个技能」。
- **入口**：左栏每条冷技能的标记旁边、台账里 `picked = 0 && read = 0` 的那一行，都有一颗「去补描述」的
  链接（`a[data-skill-idle-fix]`，`target="_self"`，点击走 `history.pushState` 不整页刷新）。它指向的地址
  会把当前的口径原样带走——`?demo=1`、`?usageDays=`、`?idleOnly=` 一个不少。不带走的话，「去修」这个
  动作会顺手把你的台账切回 7 天、把「只看没被用过的」关掉，回到列表时看到的是另一个人生的页面。
- **焦点只送一次**：用 `useRef` 记住已经送过的名字，`<name>` 或 `focus` 变了才重置。**不能用
  `requestAnimationFrame` 排队**：详情加载完成、弹窗关闭、面板卸载都会「把焦点还回去」，rAF 那一帧撞上
  它就是你刚点进描述框、字还没打、光标已经被拽走。`useEffect` + ref 是幂等的：渲染几次都只送一次，
  用户随后点别处也不会被拉回来。
- **编辑器里那段提示**（`data-skill-idle-hint`，`role="note"`）只说一件事：**补描述不会让它自动被看见**。
  技能进不进得去提示词，取决于它是否在某个会话或预设的技能白名单里；描述只决定「被挑中之后模型愿不愿意
  读」。所以提示的最后一句是「补完还要把它加进某个会话或预设的技能白名单」——这一版存在的理由就是这句，
  少了它，用户补完描述、回台账看到数字还是 0，会以为功能坏了。冷技能的口径：最近 7 天（`?usageDays=7`
  这一档，不是当前视图）没被挑中、没被搜到、也没被读过；从 `?focus=description` 进来但台账还没读到时也先
  当冷技能处理——用户是被诊断引过来的，被引过来这件事本身就是证据。
- **为什么不自动补**：描述是模型的输入，不是模板填空。自动生成一句「用于 X 场景」会让 `picked` 涨、
  `read` 不涨，把「没人用」换成「被挑中却没读」，台账上更难看且更难查。

窄屏（≤720px）下这段提示与入口都不许把页面撑出横向滚动：提示用 `overflow-wrap: anywhere` 换行，
左栏的入口跟着卡片一起在横向列表里滚。

### 加进会话白名单（0.93.0）

上一节解决「点得进去」，这一节解决「改得对」。冷技能有两种病：描述太短（模型看不出该不该用）、不在白名单
（`render_skills` 根本没把它放进提示词）。前者进编辑器，后者给一颗「加进会话…」。

- **没有新接口**：复用 `PATCH /api/sessions/{id}` 的 `skills` 字段（0.70.0 就有）。加进白名单本质是
  `meta.skills` 的一次写入，另开一条 `POST /api/skills/{name}/add-to-session` 只会让同一个事有两个入口、
  两套鉴权、两处日志。
- **必须并集**：`PATCH` 是整数组替换。客户端先读会话的现值、把新名字并进去、再去重后提交；只传
  `[新名字]` 会把这会话原来的白名单清空——那是「静默收窄了这个人所有别的技能」，比不做更糟。
- **空白是不限，不是全禁**：`skills: []` 会删掉 `meta.skills` 键（`write_session_skills` 对空切片走
  `remove`），效果是「这个会话不限技能」。所以浮层说明里必须写「空白等于不限」——把「清空」说成「禁止全部」
  会让用户以为自己在收紧权限，实际是放开了。
- **灰行不是不让点，是「已经是了」**：已在白名单的会话那行 `disabled` + 文案「已在白名单」，而不是隐藏。
  隐藏会让用户以为「这个会话为什么不列出来」，禁用 + 一句话才是答案。
- **失败不关浮层**：PATCH 失败时把错误留在 `[data-skill-whitelist-error]` 里、浮层不动，用户可以直接重试；
  关掉重开要重新读一遍会话清单，多一次失败的机会。
- **入口两处**：左栏冷技能行（`data-skill-whitelist-add`）与台账表里 `picked = 0 && read = 0` 的技能名列。
  两处指向同一张浮层，因为「冷」在两个视图里是同一件事，只是表格里能一次看到更多行。
- 不做：批量加进所有会话（一个手误会收紧所有会话）、一键从所有会话移除（同一颗按钮两个方向后果不对称）。

### 冷技能：`lumen skill idle` 与 `skills.idle`（0.92.0）

「谁没被看见」原本只有一处实现：体检 `skills.idle`（`crates/lumen-api/src/routes/doctor.rs` 的
`skills_idle_check`）。终端里想看一眼就得把服务跑起来、带上令牌去 `GET /api/doctor`。0.92.0 把判据
下沉成 store 里的一个**纯函数**，于是有了第六条只读子命令：

```bash
lumen skill idle            # 最近 7 天一次都没被看见的技能
lumen skill idle --days 30  # UTC 天，1–365；越界退出码 2（与 usage --days 同一句文案）
lumen skill idle --json     # 给脚本/jq
```

人读输出（`M` 为 0 时不列名字，只留一句「最近 N 天每个技能都被看见过」）：

```
最近 7 天没被看见的 2 个技能
aa-idle-cold  把一次发布整理成给人看的变更摘要，写清影响面与回滚方式
zz-bare  （无描述）

补一句「什么时候该用」并加进会话/预设白名单，或删掉它。
```

`--json`（与 HTTP/体检同一套 camelCase；`since` 是与台账同口径的 UTC 窗口起点，`total` 是**全量**）：

```json
{"days":7,"since":"2026-11-27","idle":[{"name":"aa-idle-cold","description":"…"}],"total":2}
```

描述缺失时 JSON 里是空串（占位符「（无描述）」只属于人读层——调用方不该靠比较中文来判断有没有写描述）。
没有技能库（或库是空的）时打「还没有技能库」、退出码 0，**不 `mkdir`**：`SkillStore::ensure()` 只属于写路径。

**为什么把判据下沉成一个不吃 `Store` 的纯函数**（`crate::skill_usage::idle_skills(library, seen)`）：

- **一条判据，两处调用，不可能漂**。判据是「库全量 − 出现过」这个集合运算，与 async、SQLite、文件系统
  都无关。体检负责取数据（`SkillStore::list()` + `store.skill_usage(days)`）并拼 `Check`，CLI 负责取同一
  两份数据并渲染；集合运算在一处。两头各写一遍，迟早出现「体检说 3 个、终端说 2 个」。
- **判据能被直接测**。收 `&Store` 就得起 tokio 运行时、建库、造事件才能验证排序和「`seen` 里多出来的
  名字不影响结果」——那测的是管道，不是判据。现在单测喂两份 `Vec` 就够（`crates/lumen-store/tests/skill_idle.rs`）。
- **不能按「`items` 里四列全 0」判**。`bump_skill_usage` 一次只加一列、从不写 0 增量，所以「四列全 0」的行
  在数据里结构上不可能产生：没有事件就没有行，冷技能在 `items` 里连一行都不占。按它筛恒得空集，
  然后永远报「都看过」——那是最坏的一种谎报 `ok`。详见 `docs/API.md` 的「冷技能体检」。

顺带一个语义细节：`seen` 里出现**库里已经没有的名字**（技能被删、台账还留着行）是常态，减法从
`library` 出发，多出来的名字既不会凭空造一条冷技能，也不会把谁挤出名单；结果按名字升序去重，
体检列的前 5 个与终端打印的整份名单顺序一致。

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
- **`skill_write` / `skill_delete` 不走审批**：它们只改数据目录下的 Markdown，不执行代码，也不越出技能根目录；删除仍要求显式 `confirm: true` 兜底。审批与否由 `ToolSpec::dangerous` 决定，这一组技能工具的 `dangerous` 都是 `false`。
- **采纳权在人**：模型没有 `skill_promote` / `skill_discard` 工具；`skill_draft` 只写 `skill-drafts/`（技能库之外），所以既不改清单也不触发审批。
- **不执行技能目录里的脚本**：`SKILL.md` 旁边放 `run.sh` 不会被自动运行；技能目录是文档目录，不是插件目录。
- **名字即边界**：技能名由目录名决定，路径拼接前先校验字符集，读取前再 `canonicalize` 复核一次在库内。

## 已知边界

- 目前没有技能间的依赖/引用语法；需要组合时在正文里写「先读 `<name>`」。
- 没有版本号与更新时间排序：`list` 只按 name 升序，`updated_at` 来自文件 mtime，仅作展示。
- frontmatter 不支持嵌套结构（如 `allowed-tools:` 下的列表），多值统一写逗号分隔的字符串。
- `skill_search` 走倒排索引，但**不是模糊匹配**：中文只切单字与相邻双字、查询侧 AND，所以「关键字」这类同字不同词的近义词不命中；只想按名字/说明找技能时用 `skill_list` 的 `query`（子串过滤，大小写不敏感）。
- 候选目录没有纳入「技能清单」的任何统计：`GET /api/skills` 的 `root` 只指向 `skills/`，候选要看 `/api/skills/drafts` 或 `skill_drafts`。
## 工具面

存储层（`SkillStore`）之上是七个内置工具（`ToolSource::Builtin`），模型只通过它们碰技能库与候选目录；UI 走的是同一套 `SkillStore`，校验逻辑只有一份。

| 工具 | 参数 | 只读 | 审批 |
| --- | --- | --- | --- |
| `skill_list` | `query`（可选，按 name/description 子串过滤，大小写不敏感）、`enabled_only`（可选，默认 false） | 是 | 否 |
| `skill_read` | `name`（必填） | 是 | 否 |
| `skill_search` | `query`（必填；走倒排索引：中文单字+双字、AND 语义、名字/说明命中加权）、`limit`（可选，默认 10，上限 30） | 是 | 否 |
| `skill_write` | `name`、`description`、`body`（必填）、`enabled`（可选，默认 true）、`allowed_tools`（可选，逗号分隔） | 否 | 否 |
| `skill_delete` | `name`（必填）、`confirm`（必须显式 `true`） | 否 | 否 |
| `skill_draft` | `name`、`description`、`body`（必填）、`sourceSession`（可选） | 否 | 否（只写候选目录，不碰技能库） |
| `skill_drafts` | 无 | 是 | 否 |

各工具的返回约定：

- **`skill_list`**：每行 `name — description（N B）`，停用的追加 `（已停用）`，最多 50 行，末行 `共 N 个技能`（超限时补一句「仅列出前 50 条」）。技能库为空不是错误，返回「还没有技能：`<root>` 下每个技能是一个 `<name>/SKILL.md`」，把路径直接给到用户。
- **`skill_read`**：先给摘要行（字节数、mtime、启用状态、warning），再列 frontmatter 键值，最后是正文；正文按 `truncate_chars(body, 8000)` 截断，截断时末尾标「（正文已截断，共 N 字符）」。名字不存在时 `not_found`，文案指向 `skill_list`。
- **`skill_write`**：自己拼 frontmatter（`name` / `description` / `enabled` / 可选 `allowed-tools`）+ 空行 + 正文，交给 `SkillStore::save()` 原子落盘；`description` 会被压成一行，`allowed_tools` 的逗号（含中文逗号）统一成 `a, b`。名字非法、超过 256 KiB 等错误由 store 原样抛出，不再包装。
- **`skill_delete`**：缺 `confirm: true` 时只回一句可读错误，不删任何东西；`confirm` 是为了让「删技能」在模型侧也是一次显式动作。
- **`skill_search`**：每个命中技能输出 `name — description`（停用的追加 `（已停用）`），下面最多 3 条命中行（去掉行首空白、每行按字符截到 160），末行 `共 N 个命中（扫描 M 个技能）`，超 `limit` 时补「仅显示前 K 个」。`total` 是**白名单内**的命中总数（索引命中先按白名单过滤，`partial` 据此判断）、`scanned` 是索引比对过的篇数（不是命中数，也不受白名单影响），`refreshed` 是本次因指纹变化重读的篇数（`0` = 目录没变）。结构化 `display` 里 `total` / `scanned` / `refreshed` / `partial` / `hits` 都有。
- **`skill_draft`**：成功回「已存为候选技能 `X`，需要在 /skills 页（或 `POST /api/skills/drafts/{name}/promote`）由人采纳后才会进入清单。」；同名真技能存在时返回 `conflict`（`409`），文案指向 `skill_write`；白名单外的名字和其它读写工具一样 `400`。
- **`skill_drafts`**：每行 `name — description（proposed-by，proposed-at）`，最多 50 行、按提议时间降序；没有候选时回「还没有候选技能（`<drafts root>`）」，不是错误。

审批级别不是文档约定，而是 `ToolSpec::dangerous`：这一组工具全部是 `false`——技能（和候选）都是用户自己攒的「做法」，改的是数据目录下的 Markdown，不执行代码、不越出根目录，所以按日常读写处理；危险感由 `confirm: true`（删除）和「采纳权在人」（候选）来兜，而不是审批弹窗。

提示词侧对应的是 `crates/lumen-agent/src/prompt.rs` 的 `render_skills`：只列 `enabled` 的技能，按 name 升序，最多 12 条 `- name：description`（description 截 80 字符、换行压成空格），超出补一行「…还有 N 个技能，用 skill_list 查看」。这一段落在 `<runtime_state>` 的「待办」与「工作区」之间，不在 system prompt 里——理由见上一节。
