# Lumen

**本地优先的 AI 对话与工作台。** Rust 单二进制（`lumen`）+ React Web UI + WASM 插件：对话、工具调用、上下文管理、长期记忆、多智能体编排都在你自己的机器上跑完。前端由 `rust-embed` 在编译期内嵌，运行时不依赖 Node、不需要单独的数据库服务，也没有账号体系——拿到二进制、启动、打开浏览器就能用。

![License](https://img.shields.io/badge/license-MIT-blue.svg)
![Rust](https://img.shields.io/badge/rust-1.85%2B-orange.svg)
![Platforms](https://img.shields.io/badge/platform-linux%20%7C%20windows-lightgrey.svg)

## 30 秒跑起来

前置：**Rust stable**、**Node ≥ 20 + pnpm**（仅构建前端需要）、C 工具链（Linux `build-essential`；Windows Visual Studio Build Tools 的「C++ 生成工具」）。

```bash
pnpm --dir web install && pnpm --dir web build   # 必须先构建前端：rust-embed 在【编译期】读 web/dist
cargo build --release -p lumen-server            # wasmi 与 SQLite 在 debug 下会明显变慢
./target/release/lumen                           # 打开 http://127.0.0.1:7787
```

- **默认地址** `http://127.0.0.1:7787`。要上局域网或公网就 `--host 0.0.0.0 --token <TOKEN>`；除 `GET /api/health` 外所有请求都要 `Authorization: Bearer <TOKEN>`。
- **数据目录**：Linux `~/.local/share/lumen`、Windows `%APPDATA%\lumen`（`--data-dir` / `LUMEN_DATA_DIR` 可改），`lumen.db`、`sessions/`、`files/`、`workspace/`、`plugins/` 都在里面，删掉整个目录即彻底重置。
- **零密钥就能跑**：首次启动自带内置 **Mock** 提供商与默认人设「Lumen」，流式输出、工具调用、审批弹窗、上下文折叠、统计面板都是真的。
- 全部命令行参数、环境变量、首次使用步骤与常见问题：[使用细节与 FAQ](docs/features/overview-details.md)。

### 直接运行二进制

```bash
./lumen --open          # Linux；Windows 是 .\lumen.exe --open
```

`--open` 是**显式开关**：不传它、也没设 `LUMEN_OPEN` 时程序不会自动拉起浏览器（适合服务器部署）。

### 开发模式

```bash
cargo run -p lumen-server                  # 终端 A：后端
pnpm --dir web dev                         # 终端 B：前端热更新，Vite 把 /api 代理到 7787
```

改前端不需要重编二进制；直接跑已编好的二进制时，也可以用 `--web-dir` 指向磁盘上的前端产物。

### 第一次打开

1. 打开 `http://127.0.0.1:7787`，直接对话即可——Mock 会按固定节奏吐字，用来验证前后端链路。
2. 接真实模型：「设置 → 提供商 → 新建」，按类型填 Base URL 与 API Key（OpenAI 兼容 / Anthropic / Gemini / MiniMax / Jev 决策 API）。
3. 每个模型条目可单独设上下文窗口、最大输出、单价、工具/视觉/缓存/推理标签，成本估算与上下文占用比例都基于这些字段。
4. 想省事就直接读 [使用细节](docs/features/overview-details.md)；CLI 用法是 `./target/release/lumen --help`。

## 功能一览

| 能力 | 一句话 | 文档 |
| --- | --- | --- |
| 对话与工具调用 | SSE 逐字推送正文/思维链/工具参数，`Auto` / `Ask` / `ReadOnly` 三档审批，写文件先给 diff 再落盘 | [API](docs/API.md) |
| 提供商与模型 | OpenAI 兼容（OpenAI/DeepSeek/Moonshot/Groq/Ollama/vLLM…）、Anthropic、Gemini、MiniMax、零密钥 Mock，每会话独立选模型 | [模态](docs/features/models.md) |
| MCP 客户端 | stdio 子进程或 Streamable HTTP，工具自动挂成 `mcp__server__tool`，服务器级审批只能收紧不能放宽 | [桌面壳与 MCP](docs/features/desktop-mcp.md) |
| 插件（WASM） | wasmi 沙箱 + 能力授权（`kv`/`time`/`http`/`log`）、市场与签名、自带页面与动作（只读直连、会改动机器的两步确认）、四个钩子、斜杠指令、11 种配置类型、插件日志 | [插件](docs/features/plugin-management.md) |
| 上下文管理 | 超阈值把旧消息折成 `b1`、`b2`… 摘要块（块账本可查、原文可检索可还原），提示词分层让前缀缓存持续命中 | [细节](docs/features/overview-details.md#上下文折叠与提示词缓存) |
| 记忆 | `global` / `session` 两种作用域 × `fact`/`preference`/`decision`/`insight`/`task` 五类，按节奏抽取、按相关度注入 | [记忆](docs/features/memory-knowledge.md) |
| 会话预设 | 把模型 / 人设 / 工具白名单 / 提示词模板 / 工作区存成一套，一键套到任意会话（物化成 `preset:<id>` 人格，删预设不级联） | [预设](docs/features/agent-presets.md) |
| 技能（Skills） | 磁盘上的 `SKILL.md`：清单每轮注入、全文按需读，模型可用四个工具自我维护 | [技能](docs/features/skills.md) |
| 多模态生成 | `image` / `music` / `audio` / `video` 四个槽位，按提供商类别分派 OpenAI 兼容或 MiniMax 原生协议 | [模态与生成](docs/features/models.md) |
| 成本与可靠性 | 路由候选链 + 回退、结构化重试与熔断、日/月/会话预算、Prompt 模板版本与灰度、每回合 Trace | [成本](docs/features/cost-reliability.md) |
| 多智能体编排 | 工作流 → 运行 → 任务板：按依赖与写范围分轮调度，预算预占结算，可取消、可回放 | [编排](docs/features/agent-teams.md) |
| 协作与同步 | 6 位配对码互信、AES-256-GCM 会话同步包（新建/合并 + 冲突裁决）、`remote__device__tool` 只读工具、HMAC 票据 + 逐次审批 | [协作](docs/features/collaboration.md) |
| 审计与审批日志 | 工具审批与插件授权写进同一本只追加账本：游标分页、聚合视图、CSV/JSON 导出 | [审批日志](docs/features/approval-ledger.md) |
| 出网代理 | 所有出网走同一个客户端：`http/https/socks5(h)`、`noProxy` 名单、直连互斥，保存即生效 | [Network](docs/API.md#出网与代理network) |
| 跨平台 | Linux（glibc / musl）与 Windows（MSVC）各一个可执行文件，前端内嵌；可选 Tauri 桌面壳 | [构建](docs/BUILD.md) |

### 插件市场与自动升级

- 市场按依赖拓扑序装、单个失败不中断；源可以是本地目录也可以是 `http(s)` 索引，先验仓库签名与 wasm 摘要，再验 `minLumen`。
- `plugins.autoUpgrade`（通道 patch/minor、只装可信签名）只是策略：`lumen plugin market plan <repo>` 出建议、`lumen plugin market auto <repo> --apply` 才落盘，界面上也要点一次确认。

### 插件页面

插件页面在 `sandbox="allow-scripts"` 的 iframe 里运行，只能读五个只读数据键；要执行工具得走页面动作。只读工具直接返回结果，会改动机器的工具必须先由**宿主界面**弹出确认层——授权在宿主界面，不在插件页面里，iframe 自己说「已确认」不算数。令牌一次性、120 秒过期，确认与取消都写审批账本。

## 架构

浏览器 ← HTTP / SSE ← `lumen-api` ← `lumen-agent`（回合编排）→ `lumen-llm` / `lumen-tools` / `lumen-plugins` / `lumen-mcp` → `lumen-store`（SQLite）。完整流程图与每层职责见 [使用细节](docs/features/overview-details.md#架构与-crate-职责)。

三个选型让「一个文件」成立：**rustls**（不依赖 OpenSSL，交叉编译不折腾系统 TLS）、**rusqlite bundled**（SQLite C 源码随 crate 编译，运行时不依赖 `libsqlite3`）、**wasmi**（纯 Rust 解释器，无 JIT、无平台相关依赖）。

## 目录结构

```text
crates/
  lumen-core/      领域模型、配置解析、时区、token 估算（不依赖 DB / HTTP / 供应商）
  lumen-store/     SQLite：会话、消息、上下文块、记忆、用量、审批账本
  lumen-llm/       OpenAI 兼容 / Anthropic / Gemini / MiniMax / Mock 适配，统一流式事件
  lumen-tools/     工具注册表 + 内置文件、shell、web、记忆、上下文、技能工具
  lumen-mcp/       MCP 客户端：stdio 与 Streamable HTTP、版本降级、工具映射
  lumen-plugins/   wasmi 宿主：清单校验、能力授权、钩子、指令、页面、日志
  lumen-agent/     回合编排：提示词组装、工具循环、审批、折叠、记忆、多智能体
  lumen-api/       axum：REST + SSE、鉴权中间件、静态资源回退到前端
  lumen-webui/     rust-embed 内嵌 web/dist，产物就是 lumen 这一个文件
  lumen-server/    可执行入口：clap CLI、tracing、优雅退出
sdk/ 插件 SDK（wasm32）   web/ React SPA   plugins/ 示例插件 crate   desktop/ Tauri 壳
```

## 常用命令

| 命令 | 作用 |
| --- | --- |
| `scripts/dev.sh` | 缺 `web/dist` 时先构建前端，然后 `cargo run -p lumen-server`；`--no-web` 跳过前端 |
| `scripts/smoke.sh` | 临时数据目录起真二进制，跑 **674 项**端到端断言（`BIN=… PORT=… bash scripts/smoke.sh`） |
| `scripts/e2e-web.sh` | 真浏览器 e2e：headless Chromium 走 **66 组 / 1115 项** DOM 断言，需本机 chromium（`CHROME_BIN` 可指定），默认不联网 |
| `scripts/build-plugins.sh [name]` | 构建 `plugins/*` 到 `wasm32-unknown-unknown`，中间产物收在 `target/plugins-wasm/` 再按清单拷回 |
| `scripts/verify-windows.ps1` | **真机 Windows 校验**（PowerShell 5.1+）：在临时数据目录里跑六节 16 项——CLI 能跑、起服务与健康检查、第二个实例退出码 3（独占锁）、硬杀后接管且会话仍在（WAL）、技能与候选读写、`lumen skill` 读同一份数据、`doctor --json` 的形状。默认自建自删，不碰 `%LOCALAPPDATA%\lumen`；失败退出码 1。Linux 侧只有交叉编译与 CI 的编译+单测，锁与 DDL 的**运行期**行为只能靠它 |
| `scripts/cross-windows.sh` | 在 Linux 上交叉编译 Windows 可执行文件（mingw-w64 + `x86_64-pc-windows-gnu`） |
| `scripts/target-budget.sh` | 构建目录守卫：报告 `target/` 分项体积，`--enforce` 按预算回收（`target/release` 永不删） |
| `scripts/bench.sh` | 性能基线：冷启动、首 token、生成速度、会话列表、检索、RSS，产出 Markdown 表到 `docs/bench.md` |
| `lumen plugin …` | 插件 `list` / `install` / `verify` / `index` / `deps` / `graph` / `logs` / `logs-export`（`--all` 一次导出完整历史：一窗一份 `<主干>-partNN.csv`，边界按 `(at, id)` 去重）/ `grant`，与服务同一张表，不启服务也能用 |
| `lumen skill list\|show\|drafts\|search\|usage\|idle` | 只读地看一眼磁盘上的技能库（`--json` 打与 `GET /api/skills` 同名字段，方便 `jq`）；`list --query` 过滤名字/说明、`list --enabled-only` 只列启用的、`list [--limit N] [--offset M]` 分页（人读表格里描述不到 12 字的技能名字后面紧跟一个 `~`，表尾一行汇总点名；`--json` 的 `thinCount` 只算**本页**）、`search <词>` 在正文里找并打出命中行（每技能最多 3 行、超长按**字符**截断）、`drafts [--bucket fresh\|stale\|sleeping]` 列出候选技能并标出「N 天没动」（分档按 `updatedAt` 算，7 天陈旧 / 30 天沉睡）、`usage [--days N] [--thin-only] [--limit N] [--offset M]` 读技能使用台账（挑中 / 检索 / 读过 / 挡掉四列，UTC 天；`--thin-only` 只列描述不到 12 字的那些，`--limit` 1–200 与 `--offset` 分页并在 `--json` 里回显「筛后命中数」`matched`、`hasMore`，`totals` 恒是全量；库里没有台账时不建库），`idle [--days N]` 列出最近 N 天**一次都没被看见**的技能（与体检 `skills.idle` 同一判据——判据在 `lumen_store::idle_skills`，两条路径不可能给出两份名单；体检只列前 5 个，这条命令一次看全，末尾给一句「补一句『什么时候该用』并加进会话/预设白名单，或删掉它」）。**一个字节都不写**：建/改/删与「候选技能采纳」留在 `/skills` 页——写入需要 review 与二次确认，不该在脚本里一行带过。库目录不存在时报「还没有技能库」而不是顺手 `mkdir`；退出码 0 正常、1 运行期失败（目录读不了）、2 参数错（名字不合法、搜索词为空、`--limit`/`--days` 越界） |
| `lumen schedule list\|add\|rm\|run\|runs\|insights` | 会话定时任务：到点把一段提示词喂给某个会话（`--every` 秒，60..=2592000；`add` 建好即算「从现在起每隔 N 秒」，不立刻跑；`list [--session ID]` 过滤、`--json` 打与 `GET /api/session-schedules` 同名字段）。`run` **只置到期**（把 `nextRunAt` 拉到 now 并打「已排到下一轮 tick：…」），真正执行由服务端调度器的下一轮 tick 领走——同步跑一轮对话会挂几分钟，还会绕开 tick 的并发上限与错误记录；`runs <id> [--limit N] [--json]` 看最近 N 轮：结局、步数、停因（`--limit` 缺省 10、1–200，越界退 2；`--json` 的 `items` 与 `GET /api/session-schedules/{id}/runs` 同名字段，id 不存在退 1）；`insights [--days N] [--json]` 是**跨任务透视**：这段时间各停因坏了多少轮、恢复后更好/一样/更差各几次、`null` 桶（0.100.0 前没记停因的历史）与 0–3 条结论（`--days` 缺省 30、1–365，越界退 2；`--json` 字段与 `GET /api/session-schedules/insights` 一致；有 `max_steps` 集中时会再打一份「该动手的名单」——只列窗口内 ≥2 轮撞上限、且仍启用的任务，按轮数降序最多 5 条，不改任何设置）；退出码 0 成功、1 运行期失败、2 参数错（`--every` / `--limit` / `--days` 越界或非整数、必填缺失） |
| `lumen doctor [--json] [--fix [--dry-run]]` | 体检：十五项固定检查 + 七项按需出现的检查（挂载类型、定时任务失败/空产出、会话引用、技能描述与冷技能）一次问清「现在为什么不对劲」，与服务端 `GET /api/doctor` 同一份报告；没有 fail 退出 0，可进 CI。`--fix` 只做三件安全动作（建 `exports/`、清超龄 `.tmp`、修剪 90 天前的台账）并额外落一份 `exports/skills-missing.md`（缺失技能清单），做完不重跑检查；`--dry-run` 一个字节都不改 |
| `lumen doctor --remote http://127.0.0.1:7787 --watch` | 周期性体检：每 `--interval` 秒（默认 30，5–3600）重跑同一份报告，**只打印变化**（首轮整表 + 一行「之后只打印变化」，之后无变化一行 `… 12:30:05 无变化（ok 9 · warn 1）`，有变化 `↑/↓/± 标题：旧 → 新`）；`--watch-count n` 跑 n 轮退出（0 = 无限，给 CI），出现 fail 只把退出码变成 1、**循环不停**（Ctrl-C 才停）；只打一次性行、不动光标，管道里也读得懂；与 `--json` / `--fix` 互斥（退出码 2）。`--webhook <url>`（只配 `--watch`，只收 http/https）：这一轮「变差」就 POST 一份 `{"kind":"lumen.doctor","at","source","summary","changes","report"}` 到 `<url>`（`--webhook-all` 放宽到任意变化），失败只警告、不打断、不改退出码，日志里的地址剥掉 query 与 `user:pass@`；`--webhook-repeat <N>` 去抖（同一 `(id, kind, level)` 连续 N 轮最多推 1 次，缺省 0 = 不去抖，1 = 要「先恢复再变差」才再推），`--webhook-min-interval <secs>`（0–3600）压推送节奏、被压住的那轮合并进下一次推送 |
| `lumen doctor --remote http://127.0.0.1:7787 --watch --only-changes` | 安静监视：`--watch` 之上**不打印「无变化」那一行**，只在变坏（`↓`）、新增 warn/fail、消失的 ok 项时出声；一整轮只有变好就压成一行 `↑ 12:30:05 变好：N 项`（加 `--verbose` 才逐项）。给 `tail -f`、定时抓取、CI 日志用——没事的时候一个字都不刷。`--fail-only` 更严：只打 fail 相关（变差到 fail、fail 项改说明、新增/消失的 fail 项），两者同时给时 `--fail-only` 说话。两个开关都**只改输出**：首轮仍是整表、退出码照旧（有 fail 就是 1），且都只配 `--watch`、与 `--json` / `--fix` 互斥（退出码 2） |
| `lumen doctor --remote http://127.0.0.1:7787` | 读**正在跑的那个宿主**（`GET /api/doctor`，令牌用 `--token` 或 `LUMEN_TOKEN`）：不打本机库，所以能看见只有 serve 进程才知道的东西（`upgrade` 项的「上次定期检查」）。渲染与本地逐字一致，顶部多一行 `来源：…（远程宿主）`；`--remote` 与 `--fix` 互斥（退出码 2） |
| `cargo test --workspace` | 质量门禁：**1126 passed**（CI 七个 job 全绿）；另有 `fmt --check`、`clippy -D warnings`、`tsc --noEmit`、openapi **251 ops / 203 paths** |
| `git config core.hooksPath .githooks` | 每个新克隆都要跑一次：启用提交前的高熵字符串扫描（`scripts/check-secrets.sh`） |

## 文档索引

| 主题 | 文档 |
| --- | --- |
| 迭代路线与里程碑 | [features/README.md](docs/features/README.md) |
| 用户需求逐条对账 | [docs/audit-user-requests.md](docs/audit-user-requests.md) |
| 使用细节与 FAQ | [docs/features/overview-details.md](docs/features/overview-details.md) |
| REST / SSE / TypeScript 类型 | [docs/API.md](docs/API.md) |
| 构建、交叉编译与发布 | [docs/BUILD.md](docs/BUILD.md) |
| 性能基线与诊断 | [docs/bench.md](docs/bench.md) · [engineering.md](docs/features/engineering.md) |
| 交互、成本、桌面壳与 MCP | [interaction.md](docs/features/interaction.md) · [cost-reliability.md](docs/features/cost-reliability.md) · [desktop-mcp.md](docs/features/desktop-mcp.md) |
| 记忆、技能、模型、编排 | [memory-knowledge.md](docs/features/memory-knowledge.md) · [skills.md](docs/features/skills.md) · [models.md](docs/features/models.md) · [agent-teams.md](docs/features/agent-teams.md) |
| 插件：管理、仓库、授权、签名 | [plugin-management.md](docs/features/plugin-management.md) · [plugin-ecosystem.md](docs/features/plugin-ecosystem.md) · [plugin-capability-grants.md](docs/features/plugin-capability-grants.md) · [plugin-trust-rotation.md](docs/features/plugin-trust-rotation.md) |
| 插件：钩子、指令、页面、日志、同步 | [plugin-hook-contract.md](docs/features/plugin-hook-contract.md) · [plugin-hooks.md](docs/features/plugin-hooks.md) · [plugin-command-args.md](docs/features/plugin-command-args.md) · [plugin-page-actions.md](docs/features/plugin-page-actions.md) · [plugin-logs.md](docs/features/plugin-logs.md) · [plugin-state-sync.md](docs/features/plugin-state-sync.md) · [plugin-config-history-sync.md](docs/features/plugin-config-history-sync.md) |
| 协作、审批与缺口 | [collaboration.md](docs/features/collaboration.md) · [approval-ledger.md](docs/features/approval-ledger.md) · [known-gaps.md](docs/features/known-gaps.md) |

## 数据与隐私

- 会话、消息、记忆、文件与插件全在数据目录里；API Key 存在本地 `lumen.db`（明文，单机自用足够），暴露端口时务必设 `--token`。
- 知识库远程嵌入默认关闭：不开 `knowledge.remoteEmbed`，文档正文一个字都不离开本机。
- Trace 只记白名单 span 属性（provider / model / 状态 / token / 成本），**不记录提示词与正文**。

## 边界

插件、MCP server 与钩子都**不是安全沙箱**（只接可信来源）；Windows 的 stdio MCP 子进程只在 Linux 实测过，没有真机跑测；审计账本只留最近 5000 条、插件日志每插件 2000 条。逐条「现状 / 为什么 / 要动哪里」见 [已知缺口](docs/features/known-gaps.md)。

## 许可证

[MIT](LICENSE) © Lumen Contributors