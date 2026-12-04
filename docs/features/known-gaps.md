# 已知缺口与「故意没做」的边界

> 这份清单是给「要不要现在就补」用的，不是待办列表的装饰。每条都写清**现在是什么样、为什么这样、要补的话动哪里**。
> 最近更新：0.92.0（`v0.92.0-c69`）。历史逐条对账见 [审计表](../audit-user-requests.md)。

## 一、插件与钩子

| 缺口 | 现状 | 为什么没做 / 要补就动这里 |
| --- | --- | --- |
| CLI `plugin hooks list` 看不到 description / reads / writes | **已补（0.76.0）**：直接读已解析的清单，每个钩子打三行——`名字 + 中文标签`、`类型 · 读 … · 写 …`（空列表不打，避免被当成缺失）、`description`；`kind` 缺省显示「按钩子点默认」，与插件页看到的是同一份声明 | 仍不做：`--json`（要输出就得定死一份对外 JSON 契约，而清单本身已经能 `plugin show` 出来） |
| doctor 没有独立特性页 | **有意不建**：`docs/API.md` 的「体检（Doctor）」一节已经是唯一权威（十三项检查表、`facts` 字段、退出码、`--watch` 去抖、`--webhook` 载荷、`--fix` 四件产物全在那儿）。再写一页只会变成第二份要同步的稿子——这正是 0.65.0 那批「文档回声」事故的成因 | 已把指针加进 `docs/features/README.md` 的索引表，让人搜得到 |
| 钩子「试跑」原本只能跑死载荷 | 0.36.0 起支持 `--payload` / `--from-audit` / `--from-session` 三种取样（见 `docs/features/plugin-hook-contract.md`） | **已补（0.36.0）**；仍不执行真实工具、也不写审计，这是刻意的——试跑只回答「这段代码拿到这份载荷会怎么判」 |
| `reads` 白名单没有 `assistantPreview` | `turn.after` 的实现能读到回复预览，但声明不出来，只能写 `session.id` | 白名单一旦扩就会成为对外契约，得连带 lint 与文档一起改；短期按「只声明能证明的」保守处理 |
| `turn.before` 的 `deny` 语义与 `tool.before` 同名不同义 | 前者是「本插件本轮不参与」，后者是「否决这次工具调用」 | 改名会破坏已有插件；已在 `plugin-hook-contract.md` 里明写区别。要彻底解决得引入 `abstain` 这样的第三个动作 |
| 加载期的「声明与实际不符」原本没有接口通道 | **已补**：`PluginInfo.warnings: string[]`（空数组不序列化），覆盖钩子 `kind` 不符、`reads`/`writes` 越界或未知字段、页面 entry 缺失、`min_lumen` 比较不了、目录里有未声明的 `.wasm`/`.html`；插件页详情卡有「加载警告 N 条」区块，设置页卡片只给一个圆点 + `title` | 已定：数据不落库，`list()` / `get()` 每次从落库的清单 JSON 重算（`crates/lumen-plugins/src/host.rs` 的 `load_warnings` / `recompute_warnings`），所以改清单重载即生效、重启不会拿旧值。**仍然不做**：① 跑一次才知道的「声明了 `writes` 却一次都没真写」，要做得在 `hooks.rs` 的写回路径记账；② wasm 运行时 panic 的栈（不进 `warnings`，只看插件日志与 `lastError`）；③ 宿主开机时对全量插件跑完整 lint（`error` 级规则仍只由 `plugin validate` 手动触发） |
| 插件页面动作 | 页面桥仍是五个只读键（`self` / `tools` / `config` / `sessions` / `stats`）；动作可调只读工具，也可调会改动机器的工具，但必须由宿主界面二次确认（202 + approvalId → confirm） | 已补（两步确认）：**不允许在 iframe 内确认**——iframe 是插件自己的代码，给它授权权等于让插件自批；确认层由宿主渲染，令牌一次性、120 秒过期、校验插件/页面/工具归属，允许与取消两态都写审计 |
| 插件日志只收 `host_call("log")` | 0.40.0 起这些行会落库（每插件 2000 条上限），但宿主侧的 `tracing` 与插件的 stdout 都不进这张表 | wasm 里本来没有 stdout；宿主自己的日志另有出口。硬要合并会在同一张表里混两种来源、筛选反而变难。要收宿主输出得在 `host.rs` 的 `invoke_on_thread` 外面挂 writer |

| 一键升级没有逐条进度 | 一次 `POST /api/plugins/market/upgrade-all` 装完才返回，界面只能显示「正在升级 1/N」然后直接换结果列表 | 要逐条回报得把 handler 换成 SSE 流式响应，smoke 与前端都要跟着改；前端退回「逐个调单装接口」能拿到真进度，但会丢掉后端的依赖排序与跳过理由，不划算 |

## 二、审批日志与审计

| 缺口 | 现状 | 要补就动这里 |
| --- | --- | --- |
| 会话标题 | **已补（0.37.0）**：`approval_events` 查询 `LEFT JOIN sessions`，删了会话历史仍在（表本身无外键） | — |
| `meta` 的结构化展示 | **已补（0.37.0）**：`metaView{ tool, argumentsPreview, callId, mode, approvalId, capability, pluginId, source, rawKeys, rawInvalid }`，解析失败保留原文 | 仍不做：给每种 `kind` 一个专用渲染器（现在是通用摘要） |
| 分页 | **已补（0.37.0）**：`GET /api/audit/page` 用 `(id desc)` 复合游标，`total` 忽略游标 | 老 `GET /api/audit` 仍是数组 + `limit`，为了兼容保留 |
| 审批超时与「停止回合」都落成 `deny` | 只靠 `note` 区分；0.53.0 补了 TTL 与 410（过期）但终止原因仍未分型 | `ApprovalHub` 要区分 `timeout` / `aborted`，牵动 `turn.rs` 与审批弹窗文案 |
| 镜像写库失败只 `warn` | 两张表可能漂移（`plugin_grant_events` 仍是授权权威） | 想彻底解决就把授权真值也搬到 `approval_events`，但那要迁移历史与改 `StoreGrants` |
| mock 模式下不写审计 | mock 提供商跑回合不产生 `approval_events` | 演示环境本来就不会有真实审批；要的话得给 mock 补一个「模拟拒绝」路径 |
| 页面动作令牌与工具审批分两张表 | **已收口（0.76.0）**：页面令牌落库（迁移 v15 `page_action_tokens`），120 秒内跨重启仍可确认，「已裁决 / 已过期」成为库里的事实；两个入口共用同一个 resolve 校验 | 仍**不**合成一张表：页面令牌带 `plugin/page/tool/args` 四元组与 120 秒 TTL，工具审批带 `callId`、600 秒 TTL 与 5 分钟墓碑，硬塞会让收件箱查询长出一串 `CASE`。机理不同但用户看到的行为已经一致 |

## 三、构建与磁盘

| 项 | 现状 | 备注 |
| --- | --- | --- |
| `target` 体积 | 有 `scripts/target-budget.sh`（默认只报告，`--enforce` 才回收） | 仍是人工触发；没有 CI 体积断言，也没有 pre-commit 钩子。预算 32 G，日常峰值 50 G+（多路并行编译），收尾必清 `incremental` 与 `build/*/lumen-*/out/*` 里 >20 M 的测试二进制 |
| 测试二进制堆积 | cargo 1.100 把集成测试可执行文件放进 `target/debug/build/<pkg>/<unit-hash>/out/`，整份复制（单个 459 MB） | 回收第一刀就砍这里；成因写在 `engineering.md §5` |
| `target/release` | 守卫脚本永不删 | 发布产物要能直接跑，重建要几十秒且可能需要联网 |
| release 崩溃栈只有裸地址 | **已补（0.76.0）**：抓栈改用 `{:#}`（默认 `Display` 在 strip 后每帧只吐 `<unknown>`，连地址都没有），按 `/proc/self/maps` 的 exe 映射基址折成 `lumen+0x…`，`doctor` 在有崩溃时多打一行 `addr2line -f -C -e <lumen> 0x…` | 仍不做：①跨二进制符号化（换版本偏移就变，这是 release 的固有性质）②非 Linux 的基址解析（`dladdr`/Mach-O 要各写一套，`None` 时原样保留裸地址） |

## 四、生成能力与协议

| 项 | 现状 | 备注 |
| --- | --- | --- |
| 厂商协议 | `GenProtocol{OpenAi, MiniMax, Suno, Veo, Kling}` 五形状，靠 base URL 与模型名判定 | 未覆盖的厂商会落进 `OpenAi` 形状；新厂商要加分支 + 回放测试（`crates/lumen-llm/tests/generate_protocols.rs`） |
| MiniMax 音乐 | 官方 `/v1/music_generation` 自 2026-08-20 起对新用户关闭 | 已有付费用户仍可用；自托管见官方 `guides/local-deploy-music-3.md`，我们没有做本地部署封装 |
| 图像生成非幂等 | MiniMax 图像接口重试会重复计费 | 工具层不做自动重试，失败如实报错 |

## 五、同步与协作

| 项 | 现状 | 备注 |
| --- | --- | --- |
| 插件冲突两处入口 | 设置页就地裁决（0.23.0）与协作页全局视图并存 | 两处都调 `applySyncConflict`，行为一致；只是入口重复 |
| 冲突历史清理 | `POST /api/sync/conflicts/prune`，`pending` 永不删 | 默认 30 天；`older_than_days=0` 只清 1 小时前 |

## 六、测试覆盖

| 层 | 现状 |
| --- | --- |
| Rust 单元/集成 | `cargo test --workspace` **1021 passed**（0.94.0） |
| API 冒烟 | `scripts/smoke.sh` **598 项**，跑真实二进制（debug 或 release） |
| 浏览器 e2e | `scripts/e2e-web.sh` **917 项 / 63 组**，headless Chromium 走 CDP |
| 未覆盖 | Windows 的**运行期**（独占锁、WAL、路径拼接）仍没有真机跑测——`scripts/verify-windows.ps1` 已写好六节 16 项，缺的只是一台机器；窄屏（390×844）已覆盖 `/plugins`、`/skills`（含候选分档）、`/models`、`/collab`、`/settings`、`/traces`、`/audit`、`/knowledge`、`/cost`、`/stats`、`/chat`、`/teams`（0.93.0 补齐后四页），其余页面（`/sessions` 之外的首页、`/skills?skill=` 深链态等）仍只按桌面宽度断言 |

## 七、插件日志与体检（0.59–0.60 新增能力的边界）

| 项 | 现状 | 备注 |
| --- | --- | --- |
| 搜索只折叠 ASCII 大小写 | `LIKE` 天然只折 ASCII；`Ä/ä`、`İ/i` 不折 | 要 Unicode 折得 `LOWER(message) LIKE LOWER(?)`，会失去索引；中文无大小写，够用 |
| 聚合端点三次查询串行 | 明细 + `levels` + tally 依次 `await`，最坏三者相加（实测全窗 76.6 ms + tally 50.4 ms） | 真成瓶颈再上 FTS5 `trigram`，不为假想负载先买复杂度 |
| `levels` 不吃搜索与阈值 | 它回答「这个窗口里到底有没有日志」；吃了会把「真没日志」与「都被筛掉」混成同一屏 0 | 口径写死在 `plugin_logs.rs` 注释与单测里 |
| 聚合页与单插件卡各有一个搜索框 | **已补（0.61.0）**：单插件卡也接上了，两处同一套 250 ms 防抖 + 回车立即 + 清空；聚合页走 `api.aggregateLogs`，不再手拼 URL | 两处共用 `normalize_log_search`，截断 200 字符；URL 键故意分开（`?q=` 与 `?logSearch=`），因为插件详情页会把整个 query 带给别的 tab |
| `doctor --watch` 只打变化 | 首轮整表；之后 `↑/↓/±`、新增 `+`、消失 `-`、无变化一行；`fail` 抬退出码但继续 | 头一两轮必有 `± 数据库`/`± 磁盘`：每轮开库触发 checkpoint，字节数真变了 |
| `doctor --remote` 读的是「那个进程」的状态 | 锁的 pid、`plugins` 内存清单、自动升级快照都属于远端宿主 | 跨进程的写/修被 `--fix` 与 `--remote` 互斥挡住；诊断可远程读，修必须在本机 |
| NFS/CIFS 上的 `flock` 语义 | **已加体检提醒（0.94.0）**：`data.dir-fs` 读 `/proc/self/mountinfo`，按最长前缀找数据目录所在挂载点的 fstype（解 `\040` 等转义），命中 `nfs` / `nfs4` / `cifs` / `smb3` / `smbfs` / `9p` / `fuse.*` 报 `warn`——`flock` 在这类文件系统上可能不互斥、也可能只在同一挂载点内有效，两个宿主会都以为自己独占；`fixable:false`（搬目录是人的事），非 Linux 记 `unknown` | **仍未做真机验证**：没在真的 NFS/CIFS 挂载点上跑过「两个宿主同时 `acquire` 同一个 `lumen.lock`」这个实验，跨挂载点的互斥边界全按服务端实现推断。要补得有台 NFS 服务端 + 两个 `--data-dir` 同盘的实例，断言第二个被拒并退出码 3；那之前这一项只负责把风险说出来 |
| 没有推送通道 | **已补（0.64.0）**：`--webhook <URL>`（`--webhook-all` 连「没变化」也推），载荷 `{kind:"lumen.doctor",at,source,summary,changes,report}`，失败只 `eprintln!` 不改退出码；0.66.0 起还有 `--webhook-repeat N` 与 `--webhook-min-interval S` 去抖 | 没做的：桌面通知（收件人是人还是宿主进程还没定）、推送失败重试队列 |
| 技能描述写得好不好没法评分 | **已有启发式体检（0.83.0）**：`SkillSummary.thinDescription` 与 doctor 的 `skills.thin-description` 把「`trim` 后 < 12 字符」的描述按字数排出来（封顶 `warn`、`fixable:false`、技能库为空时不出该项） | **仍无质量评分**：一句描述「能不能让人或模型挑对」是语义判断，字数规则做不到——「把东西弄好，别弄坏」也够 12 字。要补就得接模型打分（离线批量 + 人工标注对齐口径），成本远大于一个体检项；短期只保证「明显不够判断的」会被看见 |
| 技能检索只有字面匹配 | **已补（0.79.0）**：倒排索引 + 指纹增量刷新，短查询 AND（「构建脚本」不命中「构建流程」）、长句 OR（提示词按话题挑 12 个）；`/skills/search` 与 `/skills/index` 暴露 `scanned/refreshed/partial` | 仍不做：分词、同义词、拼音、模糊匹配——中文这几件都要词表，不是加一个 `LIKE` 的事；`droppedDocs` 恒为 0（见 `skill_index.rs` 注释） |
