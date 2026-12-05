# Lumen 迭代路线（第一轮迭代）

Web 版已经把「对话 + 工具 + 上下文 + 记忆 + 会话 + wasm 插件」这条主链路跑通（66 个测试、50 项 smoke、Linux/Windows 双产物）。这一轮迭代的目标不是加更多按钮，而是让 Lumen 从「能聊」变成「能干活」：

- 干活要能落地到本机（桌面壳、真实文件改动、MCP 工具生态）
- 干活要能跨回合、跨任务（多智能体编排、定时任务）
- 干活要记得住（语义记忆与本地知识库，而不是 LIKE 匹配）
- 干活要花得明白（模型路由、预算、prompt 版本、请求追踪）

## 本轮选定方向

| 编号 | 方向 | 文档 | 优先级 |
| --- | --- | --- | --- |
| A | 桌面工作台 + MCP 客户端 | [desktop-mcp.md](desktop-mcp.md) | P0 |
| B | 多智能体与任务编排 | [agent-teams.md](agent-teams.md) | P0 |
| C | 记忆与知识库语义化 | [memory-knowledge.md](memory-knowledge.md) | P1 |
| E | 成本与可靠性治理 | [cost-reliability.md](cost-reliability.md) | P1 |

第二轮追加（用户 m02608「继续做完」、m02618「GH = 选项 G + 选项 H」之后）：

| 编号 | 方向 | 文档 | 状态 |
| --- | --- | --- | --- |
| G | 工程化护城河 | [engineering.md](engineering.md) | ✅ `v0.5.0-g` |
| H | 交互深化 | [interaction.md](interaction.md) | ✅ `v0.6.0-h` |
| D | 插件生态 | [plugin-ecosystem.md](plugin-ecosystem.md) | ✅ `v0.7.0-d` |
| F | 协作与远程 | [collaboration.md](collaboration.md) | ✅ `v0.8.0-f` |

## 进度（2026-12-03）

| 里程碑 | 状态 | 证据 |
| --- | --- | --- |
| M1 桌面壳 + MCP + 两阶段写文件 | ✅ 完成（`v0.2.0-m1`） | `crates/lumen-mcp`、`desktop/`、`scripts/smoke.sh` 64 项、`docs/API.md` |
| M2 编排（B） | ✅ 完成 | 8 表 + `lumen-agent/src/teams`、25 个端到端接口、30 秒调度器、`/teams` 页面、smoke 编排 12 项 |
| M3 记忆与知识库（C） | ✅ 完成 | 5 表 + `knowledge` 存储/服务、13 个接口、5 个知识工具、`/knowledge` 页面、smoke 知识 7 项 |
| M4 成本与可靠性（E） | ✅ 完成（`v0.4.0-m4`） | 迁移 v4（8 表）+ `governance`、31 个端到端接口、27 个 API 端点、`/cost` 页面与追踪 Tab、smoke 成本可靠性 31 项 |
| M5 工程化（G） | ✅ 完成（`v0.5.0-g`） | `docs/features/engineering.md`、`/api/diagnostics`、SSE 事件快照、`scripts/bench.sh` + `docs/bench.md`、CI 六 job（fmt/clippy/wasm 转硬门禁）、smoke 121→122 项 |
| M6 交互深化（H） | ✅ 已完成（`v0.6.0-h`） | `docs/features/interaction.md`；命令面板（四组 + 前缀直达 + Tab 分组）、平台化快捷键、贴图三通道与灯箱、语音输入/朗读、引用与消息操作条；后端 32 MB 聊天体、6 张图 / 8 MB 单图校验、Mock 图片回显；smoke 132 项含图片 4 项 |
| M7 插件生态（D） | ✅ 已完成（`v0.7.0-d`） | `docs/features/plugin-ecosystem.md`、`crates/lumen-plugins/src/registry.rs`（仓库索引 + sha256 + 版本策略）、`lumen plugin` 七个子命令、`plugins/index.json`、smoke 插件 CLI 7 项（总 132 项） |
| M9 缓存与记忆（P） | ✅ 已完成（`v0.9.0-p`） | 前缀稳定化（system 只留稳定段 + `<runtime_state>` 注入本轮消息 + Anthropic 三断点）、记忆抽取节奏（每 4 轮/空闲 5 分钟/折叠时，`memorySeq` 增量）、写入合并（`content_key` + Dice 0.85）、`usage_events` 落库与 `/api/stats` 的 `lifetime`、统计页「总平均缓存命中率」、`/api/providers/*/discover-models`、对话区滚动不再抢手；实测真实上游命中率 38% → 95%+；smoke 160 项 |
| M8 协作与远程（F） | ✅ 已完成（`v0.8.0-f`） | `docs/features/collaboration.md`；迁移 v5 五表、设备配对（6 位一次性码）、AES-256-GCM 同步包（新建/合并导入 + 冲突裁决）、远程工具代理（HMAC 票据 + 只读 allowlist + 逐次审批）、`lumen pair`/`lumen device` CLI、前端「协作与远程」页；smoke 153 项（协作 21 项，含冲突裁决） |

| M10 模型与能力（Q） | ✅ 已完成（`v0.10.0-q`） | 模型模态（`ModelSpec.modality` 8 种 + 关键词猜测）、`/models` 模型管理页（按模态筛选/搜索/拉取/设为默认）、`AppSettings.capabilities` 六槽位能力绑定与设置页「能力模型」、`ProviderKind::jev` 决策适配器（`POST {base}/decisions`）、`decision_ask` 工具（noul/choice/score/text 四题型）；smoke 168 项 |

`SCHEMA_VERSION` 当前为 25（v1 基线 + B/C/E/F + v6 `memory_entries.content_key` + v7 放宽 `sync_conflicts` + v8 `plugin_grants` + v9 `approval_events` + v10 `plugin_logs` + v11 `plugin_stats_daily` + v12 `agent_presets` + v13 `agent_presets.skills` + v14 预设使用计数 + v15 `page_action_tokens` + v16 `skill_usage_daily` + v17 `skill_registry` + v18 `skill_usage_daily.blocked` + v19 `session_schedules` + v20 定时任务的最近结果 `last_message_id`/`last_summary` + v21 `session_schedule_runs` + v22 停因 `steps`/`stop_reason` + v23 `session_schedules.paused_reason` + v24 恢复对比 `recovered_at`/`verdict`/基线 + v25 `session_schedule_prompts`）；新里程碑继续按顺序占号，不重排已发布条目。

## 里程碑

- **M1 桌面壳可用**：Tauri 2 壳 + 托盘 + 全局快捷键 + 单实例 + 自动拉起内嵌服务；`lumen` 二进制作为 sidecar。
- **M2 工具生态接入**：MCP 客户端（stdio + Streamable HTTP），MCP 工具并入同一张工具注册表，审批与插件一致；同时落下工具结果的 diff 预览与应用（写文件前先看再确认）。
- **M3 编排**：任务板（共享任务列表 + 依赖 + 认领/完成）+ 并行子代理 + 工作流脚本（fan-out/pipeline）+ 长任务续跑 + 定时任务。
- **M4 记忆与成本**：嵌入检索与文档库、记忆图谱；模型路由/预算/prompt 版本/trace 面板。已全部落地。

每个里程碑内部按「可编译 + 可提交」切成小步，一步一个 git 提交。

## 跨文档的共同约定

### 1. 数据库迁移

现状：`crates/lumen-store/src/schema.rs` 只有 `SCHEMA_VERSION = 1` 与「版本落后就整段 `execute_batch(SCHEMA)`」的粗放策略，无法演进。本轮统一改成**顺序迁移表**。

版本号已固定分配：**B = 2、C = 3、E = 4**（A 不新增表、不占号）。各文档的 SQL 按自己的号写；先合并的里程碑保持自己的号，后合并的顺延到 `max + 1`，已发布条目一律不改。

```rust
// crates/lumen-store/src/schema.rs
pub const SCHEMA_VERSION: i64 = 4; // 随迁移递增；最终值取决于最后合并的里程碑
const MIGRATIONS: &[(i64, &str)] = &[
    (1, SCHEMA_V1),   // 现有 SCHEMA 原文
    (2, SCHEMA_B),    // 里程碑 B：任务板 / 子代理 / 工作流 / 定时任务
    (3, SCHEMA_C),    // 里程碑 C：记忆图谱 / 文档库 / 向量
    (4, SCHEMA_E),    // 里程碑 E：路由 / 预算 / prompt 模板 / trace
];

pub fn migrate(conn: &mut Connection) -> Result<()> {
    let current: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    for (version, sql) in MIGRATIONS.iter().filter(|(v, _)| *v > current) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
        tracing::info!(from = current, to = version, "迁移完成");
    }
    Ok(())
}
```

规则：迁移只增不改；每条迁移必须幂等可重放（用 `IF NOT EXISTS`）；新表一律带 `created_at/updated_at`；跨表引用用 `ON DELETE CASCADE`。每份功能文档里的「数据模型」章节都按这个格式给 SQL。

### 2. 新模块的落点

后端严格按现有分层加代码，不新建第 10 个 crate，除非文档明确说明理由：

- 纯数据类型 → `crates/lumen-core/src/models.rs`（或 `models/` 子模块）
- 持久化 → `crates/lumen-store/src/<domain>.rs`（`lib.rs` 里 `pub use` 出必要类型）
- 外部协议/长连接 → 现有 crate 内新模块（如 `crates/lumen-tools/src/mcp/`、`crates/lumen-agent/src/teams.rs`）
- HTTP → `crates/lumen-api/src/routes/<domain>.rs` + `openapi.rs` 登记
- 事件 → `crates/lumen-core/src/events.rs` 的 `ChatEvent` / `GlobalEvent`，新增变体必须 `rename_all_fields = "camelCase"`
- 前端 → `web/src/pages/`、`web/src/components/<domain>/`、`web/src/lib/{api,types}.ts`

### 3. API 与事件约定

- REST 前缀 `/api`，错误体恒为 `{error, code, detail}`，中文文案，`code` 用 snake_case 机器码。
- 流式统一 SSE（`text/event-stream`），`event:` 名 snake_case、`data.type` camelCase，帧封装走 `crates/lumen-api/src/sse.rs`。
- 新增响应字段只加不删（前端按可选字段处理）；破坏性变更必须同时改 `docs/API.md` 与 `web/src/lib/types.ts`。
- 每个新端点都要在 `crates/lumen-api/src/openapi.rs` 登记，否则 `docs/API.md` 的审计脚本会报缺。

### 4. 测试与验收

每个里程碑必须同时给出：

- 单元/集成测试（`cargo test --workspace` 保持全绿）
- `scripts/smoke.sh` 新断言（端到端，走真实二进制）
- 前端 `tsc --noEmit` + `pnpm build`
- `cargo clippy --workspace --all-targets` 零告警
- 文档同步：`docs/API.md`（契约）、`README.md`（能力表）、对应 `docs/features/*.md` 的状态行

### 5. Git 约定

- 分支：`main` 保持可运行；本迭代功能在 `feat/<milestone>` 分支上推进，完成一个里程碑合回 `main`。
- 提交粒度：一个可编译、可测试的最小步。提交信息用 Conventional Commits（`feat:` / `fix:` / `docs:` / `refactor:` / `test:` / `chore:`），正文写「为什么」。
- 每个里程碑结束打 tag（`v0.2.0-m1` 这种预发布 tag）。
- 文档与代码分开提交，方便回滚。

## 状态

| 文档 | 状态 |
| --- | --- |
| desktop-mcp.md | 待确认 |
| agent-teams.md | 待确认 |
| memory-knowledge.md | 待确认 |
| cost-reliability.md | 待确认 |
| M11 技能与生成能力（R） | ✅ 已完成（`v0.11.0-r`） | 磁盘型技能库（`<data_dir>/skills/<name>/SKILL.md`、frontmatter、原子写、路径穿越拦截、256 KiB 上限）、`skill_list`/`skill_read`/`skill_write`/`skill_delete` 四工具（写删走审批）、技能清单注入 `<runtime_state>`（不击穿前缀缓存）、`/skills` 页面、图像/音乐/视频生成适配器与三个工具（按能力槽位绑定、b64 落盘 `workspace/generated/`）；smoke 178 项 |

| M12 生成协议与出网代理（U） | ✅ 已完成（`v0.12.0-u`） | 生成协议按提供商类别分派（OpenAI 兼容 / MiniMax 原生）：图像、语音（`audio_generate`）、音乐、视频四类，含 H3 家族模型发现、hex 音频解码、`resolution`/`ratio` 兜底；`settings.network` 运行时可换代理（http/https/socks5、直连互斥、`noProxy` 名单），`GET /api/network`、`POST /api/network/test` 与设置页「网络与代理」面板；技能读写不再走审批；smoke 183 项 |
| M13 | 插件管理模式 | `v0.12.1-v` | 声明式插件配置（`[[config]]` + `/api/plugins/{id}/config`）、AstrBot/DSH 借鉴清单 |
| M14 | 插件配置闭环 | `v0.12.2-w` | 设置页按声明渲染表单、`config_get` ABI（插件读自己的配置）、smoke 190 项 |
| M15 | 插件市场 | `v0.13.0-x` | 仓库索引（摘要 + `min_lumen` 校验）→ 市场面板 → 按 id 安装；清单新增 `repository`/`license`/`min_lumen` |
| M16 | 插件页面 | `v0.14.0-y` | `[[pages]]` 声明 + CSP sandbox iframe + postMessage 只读桥（`self`/`tools`/`config`） |
| M17 | 插件状态打包 | `v0.15.0-z` | 导出启用与配置（密钥默认抹除、标 `redacted`）→ 导入只对齐已装插件、版本不符跳过、`--dry-run` 预演 |
| M18 | 远程插件仓库 | `v0.16.0-a1` | `repo` 支持 http(s)：拉索引、逐文件下载（清单/wasm/页面）、sha256 校验后才装 |
| M19 | 插件命令行与设置页 e2e | `v0.17.0-b2` | `plugin config-get/config-set`（同一条校验路径，`type` 别名兼容 AstrBot）；e2e 覆盖设置页插件表单、插件页 iframe 桥与网络面板（35 项断言 / 7 页） |
| M20 | 插件页面 CLI 与状态同步 | `v0.18.0-c3` | `plugin page list/export`（越界路径、512 KB 上限）；`plugin sync export/import` + `/api/sync/plugin-state/{export,import,push}`，包格式升级 `LMNSYNC2`（`kind: session \| plugin-state`，兼容读 `LMNSYNC1`）；e2e 扩到 11 页 56 项 |
| M21 | 生成协议五形状与插件页桥扩展 | `v0.19.0-d4` | 音乐/视频按厂商分派 Suno / Veo / Kling / MiniMax / OpenAI 五种形状（判定表 + 20 例回放）；插件页桥新增 `sessions` / `stats` 只读键（只回元数据） |
| M22 | 插件冲突可裁决 | `v0.20.0-e5` | 插件状态导入覆盖本机配置时写 `entity=plugin` 的待裁决冲突（密钥掩码），`POST /api/sync/conflicts/{id}/apply` 支持 local / remote 回滚；迁移 v7 放宽 `session_id` 与 `entity` 白名单；e2e 覆盖插件市场（12 页 65 项） |
| M23 | 接口清单与路由对账 | `v0.21.0-f6` | OpenAPI 从 161 条补到 **174 条**（= 实际路由总数），修 `{blockId}`→`{block_id}`，声明 409 与路径参数；`docs/API.md` 新增「冲突裁决」表讲清 `/resolve` 记账、`/apply` 只服务插件并真写回 |
| M24 | 插件升级语义与冲突清理 | `v0.22.0-g7` | 市场条目带 `installedVersion`/`hasUpdate`，`install` 支持 `upgrade`（低版本覆盖、高版本拒绝降级、同版本重装），装完自动重读索引；同步冲突 `GET /conflicts/stats` + `POST /conflicts/prune`（pending 永不删、已裁决默认 30 天、`0` 只清 1 小时）+ CLI `sync stats/prune`；e2e 13 页 75 项、smoke 239 |
| M25 | 插件冲突就地裁决 + 插件页桥 e2e | `v0.23.0-h8` | 设置页插件区块直接列出 `entity=plugin` 的待处理冲突（本机/对方两栏、密钥掩码、用本机/用对方/忽略、409 人话提示、裁决后刷新插件列表）；e2e 用 `Page.createIsolatedWorld` 进 sandbox iframe 断言 `sessions`/`stats` 真渲染，13 → 14 页 90 项 |
| M26 | 清单体检 + 桥安全边界 | `v0.24.0-j9` | `lumen-plugins::lint`（9 条规则：2 Error 文件级超限 + 7 Warning 可运行性）→ `lumen plugin validate <dir> [--json]`、`POST /api/plugins/validate`、设置页「清单体检」；e2e 加桥安全断言（白名单外 `ok:false`、config 只回 `hasValue`、宿主正文不含密钥明文）→ 98 项；smoke 242 |
| M27 | 插件钩子（tool.before / tool.after） | `v0.25.0-k1` | 清单 `[[hooks]]` + `op="hook"` 回调（复用 `call_tool` 的线程通道与硬超时）；`tool.before` 可 deny 并走工具失败同一路径，超时/非法 JSON 一律放行；设置页展示钩子徽标；smoke 247 / e2e 100 / 测试 384 |
| M28 | 回合钩子 + 钩子试跑 | `v0.26.0-m2` | `turn.before` 的 note 只进 `<runtime_state>`（动态段末尾，800 字符 / 4 条上限 / deny 即不参与），system 与历史字节不变（`crates/lumen-agent/tests/turn_note_cache.rs` 三轮严格前缀断言）；`turn.after` fire-and-forget 通知；`lumen plugin hooks list/try`、`GET /api/plugins/{id}/hooks`、`POST /api/plugins/{id}/hooks/{point}/try`（真跑 wasm，10s 外层超时）与设置页「试跑」按钮；smoke 253 / e2e 100 / 测试 399 |
| M29 | 插件依赖与仓库签名 | `v0.27.0-n3` | 清单 `[dependencies]`（`*` / `>=x.y.z` / `=x.y.z`，≤16 条）→ `registry::resolve_order` 拓扑排序（同层按 id，环给闭环路径）、加载期缺失依赖 `status=error` 且说明原因、安装失败回滚目录、`POST /api/plugins/install-order` 预览顺序、`lumen plugin deps <id>`；仓库索引 ed25519 签名（`keygen` / `index --sign` / `verify --pub`，签名对象是 `signature=""` 的规范字节），设置里 `plugins.trustedKeys` 非空即强制；市场显示签名胶囊与缺依赖标记；测试 423 / smoke 260 |
| M30 | 插件配置历史与回滚 + 依赖/签名 e2e | `v0.28.0-p4` | `plugin-config/history/<id>/<ts>-<hex>.json` 快照（0600、同毫秒严格递增、保留 20 版、值没变不记），`changed` 读时两两 diff；`GET /api/plugins/{id}/config/history`、`/history/{file}`（secret 掩码）、`POST /config/rollback`（按当前清单校验后先写配置再留档）；设置页折叠「历史版本」支持查看与恢复；e2e 扩到 17 页 124 项（签名三态、缺依赖禁用、依赖详情、拓扑序预览） |
| M31 | 插件指令（`[[commands]]`） | `v0.29.0-q5` | 清单声明徽标式指令 → 命中时在**任何 provider 请求之前**直接跑插件工具（`turn.rs:370`），复用普通回合的事件序列，`usage`/`cost` 全 0 但落一条 `plugin-command` 用量事件；未命中按普通文本走模型；`GET /api/commands`、`lumen plugin commands [--json]`、composer 输入 `/` 弹指令面板；测试 444 / smoke 268 / e2e 124 |
| M32 | 斜杠指令的浏览器级 e2e + 配置历史跨机同步 | `v0.30.0-r6` | 聊天页 `/` 面板 8 项断言（真键盘/真鼠标，`promptTokens=0` 证明没走模型，e2e 124→132 项 18 页）；同步包新增 `history` 层（旧→新最多 20 条、恒掩码、`file` 幂等、超限保留最新），API/CLI 走 `includeHistory`/`--history`，导入用本机值回填 `redacted` 键 |
| M33 | 插件指令参数模板 + 独立插件管理页（权限审计） | `v0.31.0-s7` | `[[commands]]` 增加 `args`（≤8、位置映射、少参回用法行不调工具、多参保留在 `args`、未声明保持旧契约），`GET /api/commands`/CLI/面板都带 `<env> <replicas>`；侧栏新增 `/plugins` 全宽页（hero + 列表 + 详情 + 配置历史 + 钩子试跑 + 页面预览 + 市场），权限审计矩阵按 log/kv/http/time 摊开并标红「可访问网络」 |
| M34 | 安装前能力预览 + 依赖环检测与可视化 | `v0.32.0-u9` | 市场条目带 `permissions`/`pages`/`hooks`/`tools`(数)/`dependencies`，`http` 条目安装/升级前弹确认层；`Graph{nodes,edges,order,cycles,missing}`（Tarjan SCC + 单条闭环路径），加载期文案「检测到依赖环：a → b → a」，`GET /api/plugins/graph` + `lumen plugin graph`（有环退出码 1）+ 插件页 SVG 依赖图（环用危险色、缺依赖列底部） |
| M35 | 插件能力授权闸门（加载期）+ 依赖图/市场确认的 e2e | `v0.33.0-v10` | 迁移 v8：`plugin_grants` + `plugin_grant_events`；`http` 默认不授予、`log`/`kv`/`time` 首次加载自动授予（记 `auto` 事件）；加载链「清单 → min_lumen → 禁用 → 依赖/环 → 能力授权 → 实例化」，未授权的风险能力让插件停在 `blocked`（工具/指令/钩子不注册、页面回 409），`last_error` 给出授权路径；`GrantResolver` trait 在宿主侧、`StoreGrants`（200ms 缓存 + 懒补默认授予）在 api 侧；`GET/POST /api/plugins/{id}/grants`、`GET /api/plugins/grants`、`/grants/events`、CLI `plugin grants/grant/revoke`、插件页「能力授权」卡片；e2e 21 页 178 项（依赖图 7 条、市场能力徽标与网络确认层 10 条）；测试 481 / smoke 282 |
| M36 | 审批日志（工具审批 + 插件授权合一） | `v0.34.0-w11` | 迁移 v9：`approval_events(kind tool/plugin, subject, action allow/deny/always/grant/revoke/auto, actor, at, session_id, note, meta)`，写入后同事务裁到最近 5000 条；工具审批三态在 `turn.rs` 落库（拒绝含超时/主动停止），插件授权在 `StoreGrants` 写镜像（旧 `plugin_grant_events` 保留不动）；`GET /api/audit?kind&action&subject&sessionId&limit`（只读，DELETE 405）、`lumen audit [--kind] [--action] [--limit] [--json]`、`/audit` 页（kind chips + 会话过滤 + 动作彩标） |
| M37 | 插件仓库签名密钥的信任轮换 | `v0.34.0-w11` | `PluginSettings.retired_keys`（`#[serde(default)]`，老配置照读）；`Trust{Active, Retired{key}, Untrusted}` + `trust_of`（先 active 再 retired，密码学仍是 ed25519）；`retired` 允许安装但带 `signatureWarning`、市场灰胶囊「旧密钥」，`untrusted` 仍 400；`active` 为空照旧不强制（`enforces_signature()` 只读 active）；CLI `plugin verify --retired <pub>`；设置页两栏「当前密钥 / 已退役密钥」 |
| M38 | 插件钩子的副作用透明化 | `v0.35.0-x12` | `[[hooks]]` 增可选 `description`(≤200) / `kind`(gate\|notify) / `reads` / `writes`（8 个字段白名单）；`kind` 与实际能力不符、`reads/writes` 不认识、缺 `description` 都只是 lint Warning + 加载日志，**透明度 ≠ 安全边界**（真正的边界仍是能力授权）；`RegistryEntry.hooks` 升级为 `Vec<HookEntry>` 且**老索引 canonical_bytes 逐字节不变**（已签名仓库不因升级验签失败，测试钉住）；`GET /api/plugins` 保留 `hooks: string[]` 并新增 `hookDetails`；插件页/市场显示「工具调用前（拦截）· 读：工具名 / 参数」（0.40 起改为**声明即边界**：`reads` 裁剪载荷、未声明 `writes` 的 `note` 丢弃、未知字段升 Error，见 [`plugin-hook-contract.md`](plugin-hook-contract.md) 第六节） |
| M39 | 审批日志的聚合视图 | `v0.35.0-x12` | `Store::audit_rollup(filter)` 一次查询产出 `by_subject`（≤100，按次数排序）/ `by_day`（最近 14 天、缺日补 0）/ `totals`（六类动作 + first/last），三条 SQL 共用同一套 `AND kind/action/subject/session_id` 条件；`GET /api/audit/summary?days`、`lumen audit --summary [--json]`；`/audit` 页新增 KPI 卡、14 天纯 SVG 柱状（deny 红色叠层）、按对象表格（点行把列表筛到该 subject） |

| M42 | 配置项类型补齐到九种 | `v0.37.0-z14` | 新增 `text`（多行、`max_chars` 缺省 8000/硬顶 20000、按字符计）、`int`（`Value::as_i64`，`1.0` 也算浮点被拒）、`float`（整数输入归一成 f64）、`json`（顶层只能 object/array，`max_bytes` 缺省 16 KiB/硬顶 64 KiB）、`file`（插件目录内相对路径，存在/是文件/canonicalize 后不越界/≤2 MiB）；声明自相矛盾（超硬顶、`min>max`、给非数字写 `min/max`）是清单硬错误，语义可疑（text 没写上限、file 默认值不存在、json 默认不是对象）只 lint Warning；`save_values` 三参签名不变，新增 `save_values_in` 收 `plugin_dir` 让 `file` 校验有可信目录；`GET config` 的 `fields[]` 固定十二键（用不上的给 `null`，`maxChars`/`maxBytes` 给算好的有效值） |
| M43 | 审批记录可读、可分页 | `v0.37.0-z14` | `ApprovalEvent.sessionTitle` 由 `LEFT JOIN sessions` 实时取（**表不加外键**：`CASCADE` 会删掉历史、`RESTRICT/SET NULL` 会改历史，都违背「会话删了历史仍在」）；`AuditMetaView::from_meta` 只读派生工具名/参数预览/调用 id/审批 id/能力/插件/source，未知键进 `rawKeys`、解析失败置 `rawInvalid`，原始 `meta` 一字节不改；`GET /api/audit/page` 游标分页（`id DESC` + `id < cursor`，`total` 走同一组过滤但不带 cursor，`nextCursor` 取最后一条），老 `GET /api/audit` 仍返回数组并拒绝 cursor；前端会话列显示标题、行尾展开摘要、`已加载 N / 共 M 条`、「只看被拒绝」 |

**已知缺口与边界**：[`known-gaps.md`](known-gaps.md) —— 按插件/审计/构建/生成/同步/测试六类列出「现在什么样、为什么这样、要补动哪里」，每轮收尾更新。
| M40 | 钩子试跑可重放真实载荷 | `v0.36.0-y13` | 三种取样互斥：`payload`（手填）> `fromAuditId`（读 `approval_events` 的 `subject`+`meta.arguments`）> `fromSessionId`+`toolName`（会话里最近一次真实调用）> 写死默认；审批记录从只记工具名补到记 `arguments`（≤4000 字节，超了只留长度标记并拒绝重放）；`GET /api/plugins/hook-calls` 给页面按工具去重列最近 5 次；预览脱敏（`sk-`、`key=/token=`、敏感 JSON 键）但钩子拿到的是原文；**试跑不执行工具、不写审计** |
| M41 | 审批日志的时间范围、导出与跳转 | `v0.36.0-y13` | `AuditFilter.since`（RFC3339 归一成 UTC 毫秒；`YYYY-MM-DD` 等价 UTC 当天 00:00；非法 400；与 `days` 同给时 `since` 优先，summary 的窗口从 `since` 当天补到今天最多 90 天）；`GET /api/audit/export?format=json|csv`（CSV 带 UTF-8 BOM + CRLF，超 5000 条置 `x-lumen-truncated: 1`）；插件记录 → `/plugins?plugin=`（真选中）、工具记录 → `/?session=`（能继续该会话而不是只看轨迹）、聚合表 subject → `/audit?subject=`；e2e 22 页 191 项 |
| M44 | 兼容 AstrBot 的 `dict` / `list` 配置类型 | `v0.38.0-a15` | `CONFIG_KINDS` 变 11：`dict` 只收 JSON 对象（默认 `{}`）、`list` 只收 JSON 数组（默认 `[]`），两者与 `json` 共用 `check_json` 与 `max_bytes`（缺省 16 KiB / 硬顶 64 KiB），但 `kind` 保留声明名不折叠；`default` 与声明形态冲突是清单硬错误；`GET config` 的 `fields[].kind` 逐字回 `dict`/`list`，前端三种共用同一 textarea、按 kind 校验形态与占位；`json` 行为未变（仍两种都收），`lumen plugin validate` 对别名只出 Warning（AstrBot 兼容写法） |
| M45 | 审批日志 CLI 游标与摘要 | `v0.38.0-a15` | `lumen audit --cursor <id>`（存储层 `id < cursor`，末尾打印「下一页：lumen audit --cursor N」并带上本次过滤条件）、`--all`（100 条一页翻到底，与 `--limit` 互斥、退出码 2）、`--total`（只打印 `共 N 条`，`--json` 给 `{"total":N}`）；默认输出每行加「摘要」「会话」两列（摘要把 `metaView` 压成人话，会话优先标题、回落到 id 前 12 位）；CLI 不自己拼 SQL，全部复用 `Store::list_audit_page`，`total` 不随游标缩小 |
| M46 | 装一个插件，先把它欠的装上 | `v0.39.0-b16` | `InstallPlan { order, already, version_issues, missing }` + `plan_install`（严格，给 POST）与 `plan_install_report`（宽松，给 GET，挡路也 200）；`GET /api/plugins/market/plan` 返回这次会装的顺序、已满足的依赖与两类挡路原因；`POST /market/install` 的 `withDependencies` 按拓扑序逐个装（远程逐包 `materialize` + sha256 校验 + 装完 `cleanup`），失败回报「装到第几个、已装哪些」；CLI `plugin install --with-deps [--dry-run]`；市场面板弹「需要先安装依赖」确认层，`blocked` 时禁用继续 |
| M47 | 配置历史的逐键差异 | `v0.39.0-b16` | `FieldChange { key, before, after, secret }` / `VersionDiff { file, other, changes, unchanged }`，`diff_versions`、`diff_against_current`（当前值由调用方传入，库不自己读清单）；`GET /api/plugins/{id}/config/history/{file}/diff?against=current|文件`（非法文件名/未知快照 400/404，密钥两侧都是 `••••`）；CLI `plugin config-history <id> --diff <file>`；设置页历史每行「对比当前 / 与上一版对比」，差异表就地展开，增/删/改三色 |

| M48 | 插件日志落库与查询 | `v0.40.0-a1` | 迁移 v10：`plugin_logs(id, plugin_id, level, message, at, session_id)` + `(plugin_id, at DESC)` / `(at DESC)` 两索引，无外键（卸载后日志还在、CLI 仍可读）；插件调 `host_call("log")` 时除 `tracing` 外落一份，等级归一成 `debug/info/warn/error`（`warning`/`fatal` 等记 `info`）、消息按字符截 2000、同事务裁到每插件 2000 条（`PLUGIN_LOG_RETAIN`），写库失败只 `tracing::warn!` 不影响插件调用；`GET /api/plugins/{id}/logs?limit=`（默认 200、夹 1–500，`total` 是全量）、`DELETE /api/plugins/{id}/logs`、`GET /api/plugins/log-counts`；CLI `plugin logs <id> [--limit N] [--json] [--clear]`；插件页「日志」卡（全部/警告/错误筛选、最多 200 行、时分秒 + `data-level` 上色）；测试 5（存储）/ 1（宿主）/ 2（API）、smoke +4（总 319 项） |
| M49 | 插件日志按会话归属 + 市场多仓库收藏 | `v0.41.0-d18`；`plugin_logs.session_id` 有值、`?sessionId=` 过滤与 `sessions[]` 汇总、CLI `--session`；`plugins.marketRepos` + `/api/plugins/market/repos` 并发探测 + 仓库选择器 |
| M50 | 0.42.0 | 插件日志按会话汇总（`/logs/sessions`、warn/error 计数、未归属回合单独统计）；收藏源健康巡检（`/market/health`、签名档位、索引过期、`plugin market health`） |
| M51 | 0.43.0 | 日志时间范围与未归属不截断（`?since=` 严格 RFC3339，orphan 单独聚合不占会话名额）；市场一键升级（`POST /api/plugins/market/upgrade-all`：拓扑序逐个装、单个失败不中断、`dryRun` 只算不装，面板「全部升级 (N)」+ 确认层 + 结果列表，CLI `plugin market upgrade`） |
| M52 | 0.44.0 | 插件页面受控动作（`[[pages]].actions` 只能指向本插件的只读工具；`POST …/pages/{name}/actions/{tool}`；`lumen:action` 桥与 requestId 配对；成功写 `kind=tool` 审计）；`PluginInfo.warnings` 加载警告通道（每次 scan/reload 重算，`/plugins` 详情与设置页卡片展示） |

---

**从 README 搬出来的使用细节**：[overview-details.md](overview-details.md) —— 架构图与 crate 职责、命令行参数与环境变量、
首次使用与接入提供商、内置工具与审批、插件清单与 ABI（含沙箱上限）、上下文折叠与提示词缓存、记忆抽取速查、
MiniMax 接法、出网代理、常见问题。设计取舍仍在各专题文档里，这里只做检索入口。
| M53 | 0.45.0 | 插件页面动作的两步确认：`[[pages]].confirm` 声明必须确认的非只读动作；首发 202 + approvalId（不执行），`/confirm` 才执行；令牌一次性 / 120 秒 / 归属校验；确认与否都进审计 |
| M54 | 0.46.0 | 插件运行时台账（`/api/plugins/stats`、`/{id}/stats`、`/stats/reset`：调用/失败/钩子/拒绝/超时/平均/最长与最近一次错误，只在宿主内存里；插件页表格 + `lumen plugin stats`）；页面动作待确认上提（`/plugins/page-actions/pending` 与 `/{id}/cancel`：宿主页横幅、倒计时、撤回写 deny 审计） |
| M55 | 0.47.0 | 台账按天留存（迁移 v11 `plugin_stats_daily`，宿主每 60 秒累加落库、保留 90 天、`LUMEN_STATS_FLUSH_SECS=0` 可关；`/api/plugins/stats/history` 两条）与钩子调用记录（`hook_log` 环形 500 条只记键名与字节数；`GET/DELETE /api/plugins/{id}/hook-log`）；插件页新增「按天台账」与「调用记录」 |
| M56 | 0.48.0 | 一个数据目录只允许一个宿主（`lumen.lock`，第二个进程退出码 3；`LUMEN_ALLOW_MULTI=1` 旁路；陈旧锁接管并 warn；心跳 60 秒）；台账写库两段式（`delta_batch`/`commit_delta`，失败那一轮下一轮重试，`reset` 让在飞批次失效）；依赖关系图导出 SVG |
| M57 | 0.49.0 | 锁改用 `flock` 收尾（拿到才算持有、复核 `(dev, ino)`、心跳原地覆写持锁 fd、`Drop` 先删文件再关 fd）；插件失败三层分类（wasm trap / 宿主线程 panic 停用实例 / 超时）；单插件状态报告导出 Markdown（密钥 `••••`） |
| M58 | 0.50.0 | 插件状态**总览**报告（`lumen-plugins-all-<日期>.md`：摘要 + 逐插件节，复用单插件报告）；e2e 补模型页 / 协作页 / 设置页三个 390×844 窄屏页组（31 页 267 项） |
| M59 | 0.51.0 | 诊断包 `GET /api/diagnostics` 重做成可交付的排查包（脱敏：provider 密钥与 headers 完全不输出、baseUrl 抹 `token=`、代理剥 `user:pass@`、路径只留末段、信任公钥换成等长 `••••`、插件 secret `••••`、超 2 MiB 三级降级并写 `limits.degraded`），`/audit` 页「导出诊断包」；插件最近一次崩溃进 `PluginInfo.lastCrash`（trap / panic 两个 kind，只存内存，重载即清）并显示在插件页与报告里；e2e 补 `/traces`、`/audit`、`/knowledge` 三个窄屏页组（**34 页 297 项**）；修 `/audit` 点范围 chip 再点「只看被拒绝」会把地址栏 `since` 抹掉的真 bug |
| M60 | 0.52.0 | 待确认收件箱 `GET /api/approvals/inbox`（工具审批 + 插件页面动作统一形状、`detail` 脱敏、GET 只读不动过期项），审计页顶部「待确认」卡（允许 / 拒绝直接打各自的 resolve 端点）；插件崩溃记录补 `op` 与 `argsPreview`（脱敏、按字符截 200）；e2e 窄屏从「看得见」升级到「点得通」（知识库弹窗 / 导出菜单 / 轨迹切换，**34 页 309 项**）；修导出菜单在 390 宽下左溢出的真 bug（`≤620px` 改左对齐并夹宽）并给菜单补「点空白 / Escape 收起」 |
| M61 | 0.53.0 | 待确认的**唯一裁决入口** `POST /api/approvals/resolve`（按 `pa_` 前缀分流页面动作与工具审批，200/400/404/410 四种状态，过期留 5 分钟墓碑）；工具审批补 TTL（默认 600 秒、`LUMEN_APPROVAL_TTL_SECS` 可改，过期项不进收件箱但裁决回 410）；收件箱两类的 `expiresAt`/`remainingMs` 都有值，前端倒计时按秒递减、过期行灰化禁用；`scripts/smoke.sh` 363 项、e2e 34 页 311 项 |
| M62 | 0.54.0 | `v0.54.0-q31` | 自动升级策略（patch/minor 建议 + 计划预览 + dryRun）、收件箱按来源过滤、插件详情与轨迹页窄屏真交互 |
| M63 | 0.55.0 | `v0.55.0-r32` | 待确认只留一个读入口（旧端点带 deprecated）、`lumen doctor` 十项体检（现为十三项） |
| M64 | 0.56.0 | `v0.56.0-s33` | 删除旧 `GET /api/approvals`（读只留收件箱）、`lumen doctor --fix` 三件安全动作 |
| M65 | 0.57.0 | `v0.57.0-t34` | 审批队列事件优先（SSE 供内容、10 秒轮询只补 id、空闲不发请求） |
| M66 | 0.58.0 | `v0.58.0-u35` | 插件日志级别/时间过滤与游标翻页、市场定期检查（只出建议）、崩溃记录带调用栈 |
| M67 | 0.59.0 | `v0.59.0-v36` | 插件日志跨插件聚合页 `/logs`（四张级别计数卡、按插件 tally 吃时间窗与阈值而 levels 不吃、`(at,id)` 全序游标、未知插件不 404）、`lumen doctor --remote <url>`（读远端进程状态，与 `--fix` 互斥，四种失败文案） |
| M68 | 0.60.0 | `v0.60.0-w37` | 插件日志按内容搜索（`%`/`_` 按字面、200 字符截断、`levels` 不吃搜索而 tally 吃）、`lumen doctor --watch` 只打变化（默认 30 秒、`--watch-count` 便于测试、与 `--json`/`--fix` 互斥） |
| M69 | 0.61.0 | `v0.61.0-x38` | 单插件日志卡接上内容搜索（与聚合页同一套防抖/回车/清空，URL 键分开为 `?logSearch=`）；聚合页不再手拼 URL；`lumen doctor --watch` 加 `--only-changes` / `--fail-only`（只影响打印，不动退出码，首轮永远整表） |
| M70 | 0.62.0 | `v0.62.0-y39` | 插件日志**导出**（`GET /api/plugins/logs/export?format=csv\|json`：BOM + CRLF + RFC4180、上限 5000 行、截断只给 `x-lumen-truncated: 1`、不接 `beforeId`）、`/logs` 聚合页页头导出按钮；把单插件卡与聚合页的筛选控件抽成共用组件 `LogFilters.tsx`（类名与 `aria-label` 一个字没改，插件卡仍用 `aria-pressed`、聚合页仍用 `data-active`） |
| M71 | 0.63.0 | `v0.63.0-z40` | 日志导出 CLI 对等（`lumen plugin logs-export [--format] [--out] [--limit] [--level] [--since] [--until] [--plugin] [--search]`：`--out -` 不补换行、截断提示只走 stderr、库不存在时不建库，退出码 0 成功 / 2 用法 / 1 运行）；单插件日志卡也加「导出 CSV/JSON」 |
| M72 | 0.64.0 | `v0.64.0-a41` | `lumen doctor --webhook <URL>`（变化推 JSON，失败只 stderr 不改退出码、URL 打印脱敏）与 `--webhook-all`；导出可带「口径指纹」：HTTP 多 `x-lumen-meta-sha256`（口径 JSON 的哈希，不是 CSV 正文），CLI `--meta [path]` 写 `<导出>.meta.json` 并回读磁盘算 sha256 |
| M73 | 0.65.0 | `v0.65.0-b42` | `logs-export --all` 分窗续导完整历史（按 `(at,id)` 去重、`--until` 是闭区间所以「先过滤多要再截断」、整毫秒边界给前一毫秒 `…999Z`、停下给可续导的 `--until`）；前端日志页「更早的还没加载」引导条附可复制的 CLI 命令；12 份停在旧日期的特性文档补齐回声 |
| M74 | 0.66.0 | `v0.66.0-c43` | `POST /api/approvals/resolve-batch` 批量裁决（保序去重、上限 200、固定 200 + 逐条 `code`，`always` 含页面令牌先整体 400）、`note` 拒绝理由透传；审计页勾选 + 批量允许/批量拒绝；`doctor --webhook-repeat` / `--webhook-min-interval` 推送去抖与合并 |
| M75 | 0.67.0 | `v0.67.0-d44` | **会话预设（Agent Preset）**：迁移 v12 `agent_presets`，6 条路由，套用把预设物化成 `preset:<id>` 人格再指过去（不给 agent crate 加分支），`meta.presetId`/`promptTemplate` 落会话；设置页「会话预设」Tab、聊天页「套用预设」浮层与徽标 |
| M76 | 0.68.0 | `v0.68.0-e45` | 预设生命周期：复制、`GET …/export`（`lumen-preset/1`，文件名走 `content-disposition`）、`POST …/import`（重名 409、`renameOnConflict` 改「副本 N」）；`POST /api/sessions` 支持 `presetId`（不存在 404 且不建半成品会话，body 显式字段优先）；侧栏「新建对话」浮层直接选预设 |
| M77 | 0.69.0 | `v0.69.0-f46` | 预设带**技能白名单**：迁移 v13 `agent_presets.skills`，最多 32 个、名字按 `^[a-z0-9][a-z0-9_-]{0,63}$` 校验；`skill_list/read/write/delete` 都过闸（列表 `total` 是全量、`matched` 是过滤后），提示词清单只列白名单内的技能 |
| M78 | 0.70.0 | `v0.70.0-g47` | 会话头直接开关技能（`PATCH /api/sessions/{id}` 的 `skills`，`[]` 移除键 = 不限；与预设**后写覆盖先写**），浮层 `[aria-label="会话技能白名单"]`；修两处测试债（`.toast` 断言、崩溃栈不钉函数名） |
| M79 | 0.71.0 | `v0.71.0-h48` | 套用前**预览**（`GET /api/sessions/{id}/preset/{preset_id}/preview`：只算不写、`changes[{field,label,before,after}]`、notice「将套用」与真正套用逐字同构）+ 聊天页差异表确认浮层 |
| M80 | 0.72.0 | `v0.72.0-i49` | 插件日志补**会话**维（`session=` 透传到已存在的 `?2` 条件、会话不存在不 404、导出与 CLI `--session` 同步）；预设**可撤销**（`meta.presetUndo` 存 7 个字段 + `POST /api/sessions/{id}/preset/undo`，只回退一步、与 `after` 冲突 409 点名字段、孤儿人格不回收） |
| M81 | 0.73.0 | `v0.73.0-j50` | doctor 补 `sessions.preset-missing` / `sessions.skill-missing` 两项引用完整性（1–4 warn、≥5 fail，`--fix` 只提示不自动改会话）；预设**使用计数**（迁移 v14 `use_count`/`last_used_at`，只有真正落库的套用才 +1；列表仍按名字排，「用过优先」只留在新建会话下拉） |
| M82 | 0.74.0 | `v0.74.0-k51` | 预设导出可**连同技能打包**（`?withSkills=1` → `lumen-preset/2`，正文取 `SKILL.md` 原文，缺失名进 `skillsOmitted`；导入先落技能再建预设，`skillConflict` 三值、改名后白名单写回落地名、预设失败不回滚技能、白名单外条目计 `ignored`）；导出浮层可勾选；演示模式与后端同构 |
| M83 | 0.76.0 | `v0.76.0-m53` | 页面动作令牌**落库**（迁移 v15 `page_action_tokens`，120 秒 TTL 跨重启仍可确认，裁决走 CAS；不存在 400 / 已裁决或过期 410）+ release 崩溃栈偏移（`/proc/self/maps` 折 `lumen+0x…`、附 `addr2line` 一行；抓栈改 `{:#}`，因为默认 `Display` 在 strip 后每帧只吐 `<unknown>`） |
| M84 | 0.77.0 | `v0.77.0-n54` | **候选技能（draft）**：模型用 `skill_draft` 提、人才能采纳（页面或 `POST /api/skills/drafts/{name}/promote`），没有 promote 工具；宏观上把「自我管理」切成「模型能提、人能验收」两半；`skill_search` 与 `lumen skill` CLI 一并进 |
| M85 | 0.78.0 | `v0.78.0-o55` | 候选按**多久没动**分档（`fresh`/`stale` 7 天/`sleeping` 30 天，按 `updatedAt` 而不是提议时间）+ 批量清理（先 dryRun 再确认，只由人触发）；`lumen skill drafts`；`scripts/verify-windows.ps1` 真机校验 16 项 |
| M90 | 0.83.0 | `v0.83.0-t60` | **技能描述体检**：`THIN_DESCRIPTION_CHARS = 12` + `thin_description()` 单一判据（trim 后按字符、空串必 thin）；`SkillSummary`/`DraftSummary` 下发 `thinDescription`；医生第 13 项 `skills.thin-description`（按需出现、最高 warn、`fixable:false`、带 remedy）；`skill_write` 只拒**空**描述；`/skills` 行内提示「描述太短，模型难判断何时该用」 |
| M91 | 0.84.0 | `v0.84.0-u61` | **复盘条标出「描述太短」**：`gaps[].thinDescription` + `totals.thinGaps`（全量、截断前），排序 `gap → thin → 名字`（thin 只是「多一个已知原因」，不盖过 gap 大小），前端 chip 带「描述短」标记与组内提示；顺带把 `lumen skill` 四个命令的 JSON 从手写串换成 `serde_json`（`SkillView`/`UsageView` 等，键名与 HTTP 一致） |
| M92 | 0.85.0 | `v0.85.0-v62` | **看全薄缺口**：`GET /api/skills/usage?thinOnly=1` 只换 `gaps[]`（上限放到 50 条，`totals`/`items` 仍是全量），前端复盘条加「只看描述短」开关（筛选时每组 8 颗 + 「还有 N 条」，空态不藏整块）；`lumen skill usage --thin-only`；`skill_draft` 返回时说明「描述只有 N 字」 |
| M96 | 0.87.0 | `v0.87.0-x64` | **名单能翻页，终端与概览也看得见「描述太短」**：`GET /api/skills/usage` 加 `limit`/`offset`（缺省 20 / 薄视图 50，1–200 与 ≥0 各自 400），响应恒带 `matched`/`hasMore`/`limit`/`offset`（`totals` 分页前后整对象相等；越界回空而非 400，因为翻页期间台账会变短）；复盘条「还有 N 条」变成可点按钮（追加式、关筛选清累积）；`lumen skill usage --limit/--offset`、`lumen skill list` 名字后 `~` 与表尾汇总（`thinCount` 只算本页）；`/skills` 顶栏「N 个描述太短」与条目同用 `thinDescription`；openapi 加两个 query 参数与四个响应字段 |
| M97 | 0.88.0 | `v0.88.0-y65` | **描述字数是服务端算的**：`SkillSummary`/`DraftSummary` 加 `descriptionChars`（与 `thinDescription` 同一次 `trim().chars().count()` 出，`description_metrics` 是唯一判据）；`lumen skill show` 打出「描述 N 字（不到 12 字…）」；编辑器实时显示「N / 12 字 · 再写 M 个字」——显示不 trim（打字时数字要动）、判定 trim（与后端同源），`11 字 + 1 空格` 的不对称被 e2e 钉住 |
| M98 | 0.89.0 | `v0.89.0-z66` | **台账第四列「挡掉」**：迁移 v18 加 `skill_usage_daily.blocked`；提示词装配时「能在话题下挑中、却被会话/预设白名单挡在 12 槽位之外」的技能记 `Blocked`——白名单为空（不限）时恒 0，且 `blocked` 不进 `gap`（gap 的主语是模型看见过的技能）。`/skills` 新建五列台账表，0 显示 `—`（`0` 是断言、`—` 是无值），合计 >0 才出解释句。附带修掉演示模式里 `readSkill`/`saveSkill`/`toggleSkill`/`deleteSkill` 没有替身、`?demo=1` 仍打真接口留 404 的老 bug |
| M99 | 0.90.0 | `v0.90.0-a67` | **台账时间窗可切 1 / 7 / 30 天**：档位记在 URL（`?usageDays=30`，`replaceState`，不写 localStorage——口径该可分享可断言）；切档同时做三件事：`offset: 0`、作废累积名单、`thinEpoch` 让在途旧页作废。**任何一次请求的 offset 只能对应当前 `days` 那一份名单** |
| M100 | 0.91.0 | `v0.91.0-b68` | **冷技能**：医生加 `skills.idle`（当时的 12 项固定 + 2 项按需；现为 13 项固定）；冷 = 技能库全量 − 台账里四列有任一 >0 的名字，因为「四列全 0 的行」在数据里结构上不可能产生），1–4 warn / ≥5 fail，`--fix` 只打「跳过（需人工确认）」；`/skills` 左栏给冷技能标「没被用过」并加「只看没被用过的 N 个」开关（URL `?idleOnly=1`），**加载中一律不标**——「还不知道」不能画成「没用过」 |
| M110 | 0.101.0 | `v0.101.0-l78` | **连续空产出变成体检项**：`Store::empty_streaks()`（每任务最近 5 条、至少 3 条、`ok` 为 0、只看 enabled，一条 SQL）；医生第 15 项 `schedules.empty-streak`（1–2 warn / ≥3 fail，`fixable:false`，`detail` 写「连续 N 轮无产出 · 停在 <停因中文短标签>」，hint 按停因给三种改法）；`lumen schedule runs <id> [--limit] [--json]` 让运行历史在终端可读 |

| M111 | 0.102.0 | `v0.102.0-m79` | **连续空产出就自己停**：迁移 v23 加 `session_schedules.paused_reason`；`Store::pause_session_schedule` / `resume_session_schedule` / `consecutive_non_ok_runs`（最新往旧数到 `ok` 停，≤20）；调度器 `AUTO_PAUSE_AFTER = 5`（与体检窗口同数不同义：提醒 vs 止损）在写历史之后判定，暂停失败只 warn、这一轮仍返回 Ok；`POST /api/session-schedules/{id}/resume`（没有 `/pause`：人想停就是停用），恢复不改 `next_run_at`；页面「已自动暂停」三态 + 原因块 + 「恢复运行」 |
| M112 | 0.103.0 | `v0.103.0-n80` | **被暂停之后有路可走**：`GET /api/session-schedules/{id}/rescue` 给出「诊断（最近 5 轮停因分布，headline 说最近一次停在哪）+ 建议（按停因给改法，恒定一条『触发太勤』）+ 提示词草稿（末尾追加收敛条件，已含则不重复追加）」；未暂停也 200（headline「这个任务没有被自动暂停」）；页面救急浮层：诊断、最近 5 轮、建议纯文本、可编辑草稿、「用这份提示词恢复」/「只恢复」 |
| M113 | 0.104.0 | `v0.104.0-o81` | **恢复之后有没有变好**：迁移 v24 加 `session_schedules.recovered_at` 与 `session_schedule_runs.verdict/baseline_runs/baseline_ok`；`resume` 打时间戳，`record_session_schedule_run` 在同一事务里写判定并清空（只标一次）；判定 `Ok→better`、非 `Ok` 且基线无 `ok` → `same`、基线有 `ok` → `worse`；运行历史每行带「变好了/还是一样/更差了」chip 与基线 tooltip；顺手修掉 `/traces` 默认按「第一个 active 会话」过滤导致列表看起来是空的问题（空 `session` = 全部会话） |
| M114 | 0.105.0 | `v0.105.0-p82` | **恢复过几次、每次结果如何**：迁移 v25 `session_schedule_prompts`（改提示词时先存旧版，每任务留 20 条）；`Store::list_schedule_prompts`/`recovery_attempts`（只认 `verdict` 非空的行）/`recovery_trend`（计数按窗口全量、结论只看最新两条）；`GET /api/session-schedules/{id}/attempts` 与 `/rescue` 的 `previousPrompts`；页面时间线圆点 + 连续两次更差时「回退上一版提示词」并在浮层里确认；顺手修掉 `[data-schedule-run]` 在 e2e 里把按钮当记录的旧错 |
| M115 | 0.106.0 | `v0.106.0-q83` | **改了什么、结果如何并排**：`RecoveryAttempt.promptIndex` 按「第一个 `replaced_at > ran_at` 的版本」归属；`PromptVersion` 给出每版的 attempts/better/same/worse（**明细可截、战绩不截**：`limit` 只截 `items`）；`/attempts` 回执加 `versions`；advice 第 4 条「这一版 2 轮没变好、但第 N 版曾变好 → 先回到那一版」；页面版本块 + 「回到这一版」复用回退浮层 |
| M120 | 0.111.0 | `v0.111.0-v88` | **连续两次调高都没用就改口**：`capacity.noEffectStreak` 从最近一次往旧数（夹 `worked`/`pending` 即断），窗口上界取「下一次改动」而非 `now`——否则后一次的成功会倒回去给前一次平反、streak 恒为 0；`advice` 只在 ≥2 时给「步数不是瓶颈」；`InsightTarget.lastMessageId` 让「看那一轮」可点 |
| M119 | 0.110.0 | `v0.110.0-u87` | **改完到底有没有用**：迁移 v26 `capacity_changes(field, from_value, to_value, at)`，`PATCH /api/settings` 在值真变时记一条；`insights.capacity` 回访只看「变更前撞过步数上限」的那批任务，给出 `pending / worked / no-effect` 三态（`no-effect` 直接指向「工具调用没收敛」）；persistence 与「现状」分离——历史不能被下一次修改覆盖 |
| M118 | 0.109.0 | `v0.109.0-t86` | **从透视到动作**：insights 增 `targets`（只挑 `max_steps`、窗口内 ≥2 轮、只看启用中、按轮数降序最多 5 条），把「哪类停因」变成「哪几条任务」；页面点名可跳转高亮，底部一档按钮把 `max_turn_steps` 提高 4（封顶 32，确认浮层写明「所有会话下一轮生效、在跑的那轮不变」）；CLI 同名名单、只报告不改设置 |
| M117 | 0.108.0 | `v0.108.0-s85` | **跨任务停因透视**：`schedule_insights(days)` 一条 SQL 按 `stop_reason` 聚合结局与恢复判定，NULL 桶（0.100.0 前没记停因）固定在列、排序垫底；桶级建议「撞到上限多半是结构问题，先调 `max_turn_steps`」要求该桶 ≥3 轮；前端页头透视卡三档时间窗与三段比例条，`worse > better` 的桶加琥珀竖条；CLI `lumen schedule insights` 同一份数据 |
| M116 | 0.107.0 | `v0.107.0-r84` | **每一版改了哪几句**：`prompt_diff(previous, current)` 行级 LCS，只回变化行、先删后加、40 行截断（`PROMPT_DIFF_LINES_MAX`），`previous` 为空直接空数组；`PromptVersion.diff`/`diffTruncated` 随 `/attempts` 下发；页面每版可展开看 `+`/`−` 行，最早那版写「没有上一版可对比」而不是「与上一版相同」 |
| M109 | 0.100.0 | `v0.100.0-k77` | **运行历史记步数与停因**：迁移 v22 给 `session_schedule_runs` 加 `steps`（`i64`）与 `stop_reason`（可空，**不加 CHECK**——它是诊断标签不是状态机）；`stop_reason ∈ text/tools/max_steps/empty/canceled/error`，由 `scheduler.rs` 的纯函数按短路优先级判定（用 `ToolStarted` 计工具次数，不数 `ToolCallDelta` 的流式碎片）；`empty` 从此能区分「只调了工具」「撞上限」「没产出」；页面每行写「3 步 · 正常回答」 |
| M108 | 0.99.0 | `v0.99.0-j76` | **定时任务每轮留一条记录**：迁移 v21 `session_schedule_runs`（`outcome` 只允许 `ok/empty/failed`，任务删掉连带清）；`Store::record_schedule_run` 写入后一条 SQL 只留最新 50 条；调度器**先历史后聚合**，历史写失败只 `warn`（记录失败不能把成功的一轮变成失败）；`GET /api/session-schedules/{id}/runs?limit=`；`/schedules` 行内懒加载展开三种结局，`count > items` 时补「另有 N 轮」 |
| M107 | 0.98.0 | `v0.98.0-i75` | **从别处跳进某条消息**：聊天页认 `?message=<id>`（会话加载完才试、同 id 只试一次、命中后 `replaceState` 去掉参数；找不到就什么都不做，地址栏一个字符不改）；定时任务的 user 消息带 `meta.scheduleId` + `meta.scheduleName`，聊天记录里渲小号徽标「定时任务 · 早报」；`/schedules` 的「最近结果」跳转改成 `?session=&message=` |
| M106 | 0.97.0 | `v0.97.0-h74` | **定时任务跑完之后**：迁移 v20 给 `session_schedules` 加 `last_message_id`/`last_summary`；`Store::record_session_schedule_result` 用 `COALESCE` 写两列（失败一轮只记 `lastError`，**不清上次的结果**）；调度器从 `TextDelta`/`MessageUpdated`/`TurnFinished` 三个事件里取最后一条助手消息，压平空白按字符截 200 + `…`；`/schedules` 行内「最近结果：」两行截断、点击展开、重试时淡出；`lumen schedule list` 多一行「最近：…」 |
| M105 | 0.96.0 | `v0.96.0-g73` | **失败的定时任务要看得见**：`Store::failing_session_schedules`（`last_error` 非空 **且 enabled**；禁用的不算，用户已经关了它）、医生第 14 项 `schedules.failing`（1–2 warn / ≥3 fail，`--fix` 不碰用户任务，一条都没有则不占行）、`lumen schedule list --failing`、`/schedules` 页两个档位计数与 URL `?filter=failing`、失败行按钮改「重试」（只置到期，**不清 `lastError`**——错误是下一轮的结论） |
| M104 | 0.95.0 | `v0.95.0-f72` | **会话定时任务**：表 `session_schedules`（避开 v2 编排表的 `schedules`，`CREATE TABLE IF NOT EXISTS` 会静默 no-op）；新建即 `next_run_at = now + every`、改字不重置节奏、禁用保留到期时间；`/api/session-schedules` 六条路由（`/schedules` 已被编排计划占用，axum 建路由时会直接 panic）；`POST /{id}/run` 只置到期不执行；服务端 15 秒 tick、单 tick 最多 4 条、并发上限 2、同任务声明集去重、同会话有回合就让路；`lumen schedule list/add/rm/run`；`/schedules` 页（表格 + 新建表单 + 立即执行 + 启停 + 删除，窄屏转卡片） |
| M103 | 0.94.0 | `v0.94.0-e71` | **数据目录的文件系统**：医生新增第 13 项固定检查 `data.dir-fs`——从 `/proc/self/mountinfo` 按最长前缀认出数据目录所在挂载点，NFS/CIFS/9p/fuse.sshfs 报 warn（`flock` 在那类盘上可能不互斥，独占锁保证变弱），本地盘报 ok；非 Linux 只写「不检查」；纯函数 `fstype_for_path` 可单测 |
| M102 | 0.93.0 | `v0.93.0-d70` | **加进会话白名单**：冷技能两种病，描述短只治一半——不在白名单里就进不了提示词。左栏冷行与台账技能名各一颗「加进会话…」，浮层列出会话、已在白名单的灰行标出、PATCH 前做**并集**（整数组替换，只传新名字会清掉旧白名单）；`skills: []` 等于不限（删键）说清在浮层里；顺手补齐 `/cost /stats /chat /teams` 四页窄屏断言 |
| M101 | 0.92.0 | `v0.92.0-c69` | **从诊断到修**：冷技能的判据下沉成 store 纯函数 `idle_skills(library, seen)`（只吃两份现成数据 → 体检与 CLI 不可能给出两份名单），CLI 新增 `lumen skill idle [--days N] [--json]`（一次看全，不像体检只列前 5 个）；`/skills?skill=<name>&focus=description` 深链把焦点直接送到描述框，并提示「补完描述还要加进会话/预设白名单」——补描述不会让技能自动被看见 |
| M89 | 0.82.0 | `v0.82.0-s59` | **技能复盘分清新旧**：迁移 v17 `skill_registry(skill, first_seen_at, last_seen_at)`（upsert 只更新 `last_seen_at`，首见永不改写）+ `Store::touch_skill_seen`，唯一写入点是提示词装配（与 `Picked` 同批）；`skill_usage` 行加 `firstSeenAt`、`gaps[].kind`（`newcomer`/`stale`，窗口边界只比日期前缀）、`totals.newcomers`（全量、不受 20 条截断）；`/skills` 复盘条分两组、每组最多 3 个 chip |
| M88 | 0.81.0 | `v0.81.0-r58` | **技能复盘**：`SkillUsageRow.unread = max(picked − read, 0)` + `gaps[]`（只含 `unread > 0`，`gap` 降序同分名字升序，最多 20 条）+ `totals.gaps`（全量，不受截断）；`gaps` 从已聚合的 `items` 现算，不新增 SQL/列；`/skills` 页复盘条「最近 7 天：N 个技能被挑中却没读过」+ 名字 chip（点击选中该技能） |
| M87 | 0.80.0 | `v0.80.0-q57` | **技能使用台账**：迁移 v16 `skill_usage_daily`（UTC 天 × 技能，`picked`/`searched`/`read` 三列 + `last_at`，`ON CONFLICT DO UPDATE` 累加）；三个写入点都在程序里（提示词挑中、检索命中、`skill_read` 成功），**没有 HTTP 写入口**；`GET /api/skills/usage?days=7`、`lumen skill usage`、`/skills` 页每行「7 天：挑中 X · 检索 Y · 读 Z / 没被用上」 |
| M86 | 0.79.0 | `v0.79.0-p56` | 技能检索换成**倒排索引**（`crates/lumen-store/src/skill_index.rs`：CJK 单字+双字切词、`len+mtime` 指纹增量刷新、字段命中 ×3、稀有词 ×2）；工具短查询 AND、提示词按本轮话题挑 12 个；`GET /api/skills/search` 与 `/api/skills/index`；`/skills` 页检索面板 |

## 文档索引

上面是里程碑流水，按专题找文档走这张表（新文档都进这里，别再只写在里程碑行里）：

| 文档 | 讲什么 |
| --- | --- |
| [overview-details.md](overview-details.md) | 架构与 crate 职责、CLI/环境变量、内置工具与审批、插件清单与 ABI、上下文折叠、FAQ |
| [interaction.md](interaction.md) | 命令面板、快捷键、图片与灯箱、语音、引用；窄屏页组与聊天滚动粘底 |
| [plugin-ecosystem.md](plugin-ecosystem.md) | 仓库格式、`lumen plugin` 子命令、版本/升级/热重载、依赖与签名 |
| [plugin-capability-grants.md](plugin-capability-grants.md) | 能力闸门、v8 `plugin_grants`、`GrantResolver`、审计与兼容 |
| [plugin-hooks.md](plugin-hooks.md) | `tool.before/after`、`turn.before/after`、优先级与超时、调用记录 |
| [plugin-hook-contract.md](plugin-hook-contract.md) | 钩子的 `reads`/`writes` 契约（声明即边界） |
| [plugin-page-actions.md](plugin-page-actions.md) | 页面受控动作、两步确认与一次性令牌 |
| [plugin-command-args.md](plugin-command-args.md) | 斜杠指令的 `args` 模板与用法行 |
| [plugin-state-sync.md](plugin-state-sync.md) | 状态同步包、`LMNSYNC2`、插件冲突裁决 |
| [plugin-config-history-sync.md](plugin-config-history-sync.md) | 配置历史 20 版、回滚、随包跨机 |
| [plugin-trust-rotation.md](plugin-trust-rotation.md) | 当前/退役密钥三档与轮换步骤 |
| [plugin-logs.md](plugin-logs.md) | 插件日志、崩溃栈、筛选与导出 |
| [agent-presets.md](agent-presets.md) | 会话预设：把模型 / 人设 / 工具白名单存成一套，套到任意会话 |
| [skills.md](skills.md) | 技能库格式（`SKILL.md`/frontmatter/名字规则）、会话与预设的技能白名单、候选技能（draft）与它的分档/清理、检索索引与三个上限、使用台账（挑中/检索/读/挡掉 · 时间窗 · 翻页 · 复盘）、冷技能与 `lumen skill idle`、从诊断到修的深链 |
| [plugin-management.md](plugin-management.md) | `/plugins` 页、运行时台账、备份与报告 |
| [approval-ledger.md](approval-ledger.md) | 审批账本 v9、`/api/audit`、`/audit` 页、`lumen audit`、待确认收件箱 |
| `lumen doctor`（无独立页，见 [API.md](../API.md) 的「体检（Doctor）」） | 十五项固定检查（含 `schedules.empty-streak`：最近 5 轮无 `ok`、至少 3 条的空产出任务）+ 七项按需出现的检查（挂载类型、定时任务失败/空产出、会话引用、技能描述过短、冷技能）、`--fix` 三件安全动作 + 缺失技能清单、`--remote`、`--watch` 去抖、`--webhook` 推送 |
