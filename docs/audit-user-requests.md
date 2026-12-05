# 用户输入逐条核对（2026-11-29 复查）

这份表是「你说过的每一条 → 现在的状态 → 证据」的清单。状态只有三种：
**已交付**（有代码 + 有测试/实测）、**部分**（主链路在，缺口写明）、**未做**（并说明为什么）。

版本基线：`v0.111.0-v88`，`cargo test --workspace` 1185 passed、release smoke 685 项、
release e2e 1133 项（66 组）、openapi 253 ops / 205 paths，Linux release 51,586,232 B。
（0.92.0 时的基线是 1012 / 595 / 869；0.96.0 时是 1048 / 621 / 996。）

## 一、初始目标（m00001）

| 需求 | 状态 | 证据 |
| --- | --- | --- |
| Rust + TypeScript 的对话/工作服务，先做 Web 版 | 已交付 | `crates/lumen-*` 11 个 crate + `web/`（React+Vite），`/` 即对话页 |
| 前端交给 GPT 子代理写，简洁美观大气 | 已交付 | 早期由 `a6/gpt-6.2-sol` 完成骨架；后按 m02623 全面切换到 `a6/deepseek-v4.1-flash-1017` |
| 提供商更换 | 已交付 | `/api/providers` 增删改查 + 设置页「提供商」+ 模型级绑定；`providers.rs` |
| 工具调用 | 已交付 | 28 个内置工具 + MCP 动态工具 + 插件工具；`/api/tools` |
| 记忆 | 已交付 | 自动抽取（每 4 轮/空闲 5 分钟/折叠时）+ `content_key` 精确合并 + Dice≥0.85 近邻合并 + `memory_*` 工具 |
| 时间感知 | 已交付 | `build_turn_state` 注入 `<runtime_state>`，含本地时间/时区/工作区 |
| Token 速度、消费、缓存 Token 查看 | 已交付 | `usage` 事件含 `ttftMs/durationMs/tokensPerSec/costUsd/cachedTokens/cacheWriteTokens`；统计页与回合轨迹页 |
| 缓存命中率 | 已交付 | `/api/sessions/{id}/stats` 的 `cacheHitRate`；`/api/stats` 增 `lifetime` 总平均；实测三轮 38.0%→95.9%→95.5% |
| 人设 | 已交付 | `personas` 表 + `/api/personas` + 设置页；人设进 system 稳定段 |
| billion-context 式上下文管理 | 已交付 | 折叠块（b1…）/`context_status`/`context_compress`/`context_search`/`context_expand`，账本页见 `/traces` |
| 会话管理 | 已交付 | 会话 CRUD、归档、搜索、重命名、导出；`sessions.rs` |
| 一切皆插件的 wasm 插件 | 已交付 | `crates/lumen-plugins`（wasmi + 能力白名单 kv/time/http/log）+ 插件 CLI + `/api/plugins` |
| 一套代码跨平台 Linux/Windows | 已交付 | `scripts/cross-windows.sh`（mingw）产出 `PE32+ x86-64` 44.3 MB |
| 不能减需求，只能加 | 遵守 | 里程碑 M1–M12 逐层叠加，未回退任何已交付能力 |

## 二、里程碑反馈（按提出顺序）

| 你的输入 | 状态 | 落地 |
| --- | --- | --- |
| 桌面壳 + MCP（m01000 左右） | 已交付 | `desktop/`（Tauri）+ `lumen-mcp`，工具名 `mcp__{server}__{tool}` |
| 两阶段写文件（先暂存再提交） | 已交付 | `staging.rs` FNV 基线 + 30 分钟 TTL + 审批 diff |
| 编排 B / 知识库 C | 已交付 | 多智能体编排页 + 知识库（分片/向量/检索） |
| 成本与可靠性 E | 已交付 | 重试 1+2、熔断 3 次/30s、预算日/月/会话、prompt 灰度桶、trace span |
| 工程化 G（CI/bench/诊断） | 已交付 | `.github/workflows/ci.yml` 6 job、`docs/bench.md`、`lumen doctor` |
| 交互深化 H | 已交付 | 键盘快捷键、命令面板、消息操作、滚动粘底状态机 |
| 插件生态 D | 已交付 | 插件清单/工具/能力/CLI/安装卸载 |
| 协作与远程 F | 已交付 | 配对码、AES-GCM 同步包、冲突四裁决（含 dismissed）、HMAC 远程调用 |
| 「先出文档再实现、多小步提交」 | 遵守 | 每个里程碑先 `docs/features/*.md`，提交按路径拆分 |
| 「别用 GPT（太贵）」 | 遵守 | 之后所有子代理一律 flash 模型 |
| 「你这活干的，你的 sub agent 到哪去了」 | 遵守 | 后续 skills-store/media-tools/skills-tools/skills-ui/e2e-web 均派子代理，我只接线与门禁 |

## 三、0.9.0 六件事（m03466）

| 你指出的问题 | 状态 | 证据 |
| --- | --- | --- |
| ① 拉取并添加模型列表有前端 bug | 已交付 | `POST /api/providers/{id}/discover-models`；a6 实测 176 个模型；提供商表单/模型页均可勾选导入 |
| ② 提示词构建导致缓存命中率低 | 已交付 | system 只留稳定四段 + 状态注入本轮消息 + Anthropic 三断点；实测 38.0→95.9% |
| ③ 记忆创建太频繁、无关紧要也记 | 已交付 | `memory_extract_every=4`、`memory_min_importance=0.45`、importance<0.4 不输出、最多 4 条 |
| ④ 助手手动建记忆会重复 | 已交付 | `upsert_memory_by_content`：content_key 精确命中 + 近邻合并，手动与自动同路径 |
| ⑤ 长输出反向滚动抢手 | 已交付 | `pinned`/`programmatic` 状态机 + 「回到底部 · N 条」；63 次采样不被拽回 |
| ⑥ 加一个总平均缓存命中率 | 已交付 | `/api/stats` 的 `lifetime` + 统计页「总平均缓存命中率」大卡（实测 87.1%） |

## 四、前端与知识库（m03913 / m04012 / m04013 / m04015）

| 你的输入 | 状态 | 落地 |
| --- | --- | --- |
| 「轨迹页面太小了，根本不好看」 | 已交付 | 独立全宽 `/traces`：轨迹列表 + 8 KPI + 可折叠瀑布 + span 属性 + 尝试账本 + 导出 |
| 「这个位置前端页面不太对吧」 | 已交付 | 知识库补 `section-page`/`page-inner` 容器，页面居中、顶栏不再被卷走 |
| 「一次请选择一个文件」 | 已交付 | 批量上传：多选/拖入、2 并发、队列状态、失败重试、去重与格式过滤 |
| 「知识库的向量模型不知道从哪写入」 | 已交付 | 「向量模型与索引」面板（远程嵌入开关/提供商/模型/维度/分片/重叠/保留天数/记忆关联） |
| 「加入 Skills 及自我管理工具」 | 已交付 | `SkillStore`（SKILL.md + frontmatter + 原子写）+ `skill_list/read/write/delete` + `/skills` 页 + 清单注入 |

## 五、模型与生成能力（m04102 / m04459 / m04836 / m04949）

| 你的输入 | 状态 | 落地 |
| --- | --- | --- |
| 仿 AstrBot 的模型选择界面 | 已交付 | `/models`：提供商栏 + 模态 chips（带计数）+ 搜索 + 卡片/紧凑视图 + 拉取弹窗 + 设为默认 |
| One-shot 决策模型（Jev） | 已交付 | `ProviderKind::Jev` + `decision.rs`（四题型/96KB/40 问/90s）+ `decision_ask` 工具 + 能力槽位 |
| 音乐 / 视频 / 图像生成模型 | 已交付 | `music_generate`/`video_generate`/`image_generate` + 两套协议（OpenAI 兼容 / MiniMax 原生） |
| 「兼容 OpenAI API 的兼容生成模型呢」 | 已交付 | `GenProtocol::OpenAi`：`/images/generations`、`/audio/speech`、`/music/generations`、`/videos/generations` |
| 「minima music、h3 这种接口怎么接入」 | 已交付 | MiniMax：`/v1/music_generation`（hex 解码）、`/v2/video_generation` + `/v2/query/...`、`/v1/images/generations`、`/v1/t2a_v2`；`discover_minimax` 内置 H3 家族 |
| 「正常技能加载不需要走审批」 | 已交付 | 技能四工具全部 `dangerous=false`（删除仍要 `confirm: true`）；审批只对危险工具弹 |
| 「网络访问需要处理代理服务！！」 | 已交付 | `net.rs` 统一客户端（http/https/socks5、noProxy、超时、直连互斥）+ `/api/network` + `/api/network/test` + 设置页面板；实测经本地代理 CONNECT 跑通真实回合 |

## 六、m05260（本轮）与剩余缺口

| 你的输入 | 状态 | 落地 |
| --- | --- | --- |
| 参考 AstrBot 的管理模式 + DSH 插件逻辑 | 已交付（0.12.1 → 0.16.0） | 研究见 `docs/features/plugin-management.md`；`[[config]]` 声明+表单+`config_get`（0.12.2）、`[[pages]]` + CSP sandbox iframe + postMessage 只读桥（0.14.0）、`lumen-plugins/1` 状态打包导出/导入（0.15.0）、远程仓库 `repo=https://…` 逐文件下载 + sha256（0.16.0）、插件市场与 `min_lumen` 双重拦截（0.13.0） |
| 回看每一个输入、核对是否做完 | 已交付 | 本文档 |
| 多监控磁盘，别写满 | 遵守 | 每轮收尾查 `df -h` / `du -sh target`；`/tmp` 4.1 GB 残留已清（1.2 GB），`target/debug` 峰值 53 G 两次清理（`incremental` + `cargo clean -p`）→ 30 G；根分区稳定 26–28%（147 GB 可用） |
| 明早 9 点验收 | 本次交付 | 见回复中的验收清单 |

**仍然没做的（明确列出，不糊弄）**

1. ~~**插件配置的 UI**~~：**已完成（0.12.2）**——设置页「插件 → 插件配置」按声明渲染表单，secret 不回显；插件侧 `config_get` 可读自己那份配置（`tests/host.rs::plugin_reads_saved_config`）。
2. ~~**插件市场**~~：**已完成（0.13.0 + 0.16.0）**——本地目录与 http(s) 仓库、索引 sha256 + `min_lumen` 双重校验、加载期再拦版本不符；CLI 同样支持。
3. ~~**插件页面扩展点**~~：**已完成（0.14.0）**——`[[pages]]` 声明、`text/html` + CSP `sandbox allow-scripts`、postMessage 白名单（`self`/`tools`/`config`），路径越界 404。
4. ~~**Suno / Veo / 可灵官方协议**~~：**已完成（0.19.0）**——`GenProtocol` 五形状（OpenAi / MiniMax / Suno / Veo / Kling），`protocol_for` 判定表 + 20 例厂商回放；Veo 走 predictLongRunning + 下载 mp4、Suno 同步 `audio_url` 不等轮询、Kling 轮询 `task_status`。
5. ~~**e2e 覆盖**~~：**已完成（0.17.0）**——`scripts/e2e-web.sh` 现覆盖 **22 个页面 191 项断言**（0.36.0，含独立插件页 `/plugins` 的清单选中/配置表单/权限审计危险色/预览浮层/侧栏高亮、聊天页 `/` 指令面板、插件市场签名三态、缺依赖禁用与依赖详情）：技能、模型、轨迹、统计、知识库、插件页、设置页·插件（配置表单渲染/密钥 password/`示例页面` iframe sandbox/宿主侧桥状态）、设置页·网络与代理（`.network-grid` 与「测一次」）、设置页·提供商/人设/Prompt 模板/关于、设置页·插件市场（索引、版本门槛、安装→卸载→重读）、插件状态导出（`Browser.downloadWillBegin`）与导入（`Page.fileChooserOpened`）。
6. ~~**插件状态进入协作同步**~~：**已完成（0.18.0）**——同步包升级 `LMNSYNC2`，明文带 `kind`（`session` / `plugin-state`），`/api/sync/plugin-state/{export,import,push}` 三条端点 + `plugin sync export/import` CLI，密钥默认不随包走，`LMNSYNC1` 仍可读。
7. ~~**CLI 覆盖**~~：**已补齐（0.17.0 / 0.18.0）**——`plugin config-get/config-set`、`plugin page list/export`、`plugin sync export/import` 全部有命令行入口，且与 HTTP 走同一条校验路径。

## 七、0.12.1 → 0.21.0 的连续交付（逐轮可追溯）

| 版本 | tag | 这轮补的洞 |
| --- | --- | --- |
| 0.12.1 | `v0.12.1-v` | `[[config]]` 声明 + `/api/plugins/{id}/config` + 落盘校验（借 AstrBot `_conf_schema.json`） |
| 0.12.2 | `v0.12.2-w` | 设置页按声明渲染表单（secret 不回显）+ 插件 `config_get` 读自己的配置 |
| 0.13.0 | `v0.13.0-x` | 插件市场：索引 sha256 + `min_lumen` 校验，加载期二次拦截 |
| 0.14.0 | `v0.14.0-y` | 插件页面：`[[pages]]` + CSP `sandbox allow-scripts` iframe + postMessage 只读桥 |
| 0.15.0 | `v0.15.0-z` | 插件状态打包 `lumen-plugins/1`：导出/导入启用与配置，密钥默认抹除 |
| 0.16.0 | `v0.16.0-a1` | 远程仓库 `repo=https://…`：逐文件下载 + 摘要校验 + 页面随包 |
| 0.17.0 | `v0.17.0-b2` | `plugin config-get/config-set`；e2e 覆盖设置页插件与网络 |
| 0.18.0 | `v0.18.0-c3` | `plugin page list/export`；插件状态进设备同步（`LMNSYNC2`）；e2e 11 页 |
| 0.19.0 | `v0.19.0-d4` | `GenProtocol` 五形状（OpenAi/MiniMax/Suno/Veo/Kling）；桥加 `sessions`/`stats` |
| 0.20.0 | `v0.20.0-e5` | 插件状态覆盖留可裁决冲突（`entity=plugin`）+ 迁移 v7；e2e 覆盖市场 |
| 0.21.0 | `v0.21.0-f6` | OpenAPI 对账到 174 条（= 路由总数）；`/resolve` 与 `/apply` 分工讲清；e2e 69 项 |
| 0.22.0 | `v0.22.0-g7` | 插件升级语义（`hasUpdate`/`upgrade`/拒绝降级）+ 市场面板自动重读；同步冲突统计与清理（pending 永删保护）；e2e 75 项 |
| 0.23.0 | `v0.23.0-h8` | 插件冲突在设置页就地裁决（不再跳协作页）；e2e 用隔离世界进 sandbox iframe，断言 `sessions`/`stats` 真渲染（14 页 90 项） |
| 0.24.0 | `v0.24.0-j9` | 清单体检（9 条规则 / CLI / API / 设置页入口）；e2e 加桥安全边界（白名单外 `ok:false`、config 只回 `hasValue`、页面与宿主都不出现密钥明文） |
| 0.25.0 | `v0.25.0-k1` | 插件钩子：`[[hooks]]` + `tool.before` 可否决、`tool.after` 只通知；失败即放行；设置页钩子徽标；e2e 100 项 |
| 0.26.0 | `v0.26.0-m2` | 回合钩子 `turn.before`/`turn.after`：note 只进 `<runtime_state>`（800 字符 / 4 条 / 按 id 排序 / deny 即不参与），system 与历史字节不变（三轮严格前缀测试钉住）；`lumen plugin hooks list/try` + `POST /api/plugins/{id}/hooks/{point}/try` + 设置页「试跑」 |
| 0.27.0 | `v0.27.0-n3` | 插件依赖（`[dependencies]` → 拓扑序 / 缺依赖 `status=error` / 装失败回滚 / `install-order` 预览 / `plugin deps`）与仓库 ed25519 签名（`keygen`/`index --sign`/`verify --pub`，`plugins.trustedKeys` 非空即强制，市场签名胶囊） |
| 0.28.0 | `v0.28.0-p4` | 插件配置的历史快照与回滚（20 版、值不变不记、secret 落盘但接口掩码）；e2e 补签名三态、缺依赖禁用、依赖详情与拓扑序预览（17 页 124 项）；target 预算 32 GiB 与回收顺序写进文档 |
| 0.29.0 | `v0.29.0-q5` | 插件斜杠指令：`[[commands]]` → 不进模型直接跑工具（usage 全 0、事件序列与普通回合一致）、未命中按普通文本走模型、`GET /api/commands` + `lumen plugin commands` + composer 指令面板 |
| 0.30.0 | `v0.30.0-r6` | 斜杠指令的浏览器级 e2e（真键盘/真鼠标、`promptTokens=0`）与配置历史跨机同步（同步包 `history` 层、恒掩码、`file` 幂等、超限保留最新，`includeHistory`/`--history`） |
| 0.31.0 | `v0.31.0-s7` | 插件指令参数模板（`args` 位置映射、少参回用法行、多参留在 `args`）；独立 `/plugins` 全宽页（详情 + 配置历史 + 钩子试跑 + 页面预览 + 市场 + 权限审计矩阵）；456 tests / 274 smoke / 158 e2e |
| 0.31.1 | `v0.31.1-t8` | 插件页 26 条 e2e（权限矩阵危险色、预览浮层 `sandbox`、卸载后列表消失）；修 5 处 flaky（幂等记忆、`location.assign` 销毁上下文、`<details>` 只点一次） |
| 0.32.0 | `v0.32.0-u9` | 市场安装前的能力预览与网络确认层（`permissions`/`pages`/`hooks`/工具数 + 「仍要安装」二次确认）；依赖环检测（Tarjan SCC）+ `/plugins/graph` + `lumen plugin graph` + `/plugins` 页依赖图；老索引 canonical_bytes 不变（已签名仓库不因升级验签失败） |
| 0.33.0 | `v0.33.0-v10` | 能力授权闸门：迁移 v8 `plugin_grants` + `plugin_grant_events`，`http` 默认不授予、未授权即 `blocked`（不实例化 wasm、工具/指令/钩子不注册、`/pages` 409），`kv/log/time` 首次加载自动授予并记 `auto`；`GET|POST /api/plugins/{id}/grants`、`plugin grants|grant|revoke`、插件页「能力授权」卡片；e2e 178 项 / 21 页 |
| 0.34.0 | `v0.34.0-w11` | 审批日志 `approval_events`（v9）：工具审批三态 + 插件授权合成一本只读账本（保留 5000 条、无删改接口、旧 `plugin_grant_events` 保持权威）、`GET /api/audit`（kind/action/subject/sessionId）+ `lumen audit` + `/audit` 页；签名信任轮换 `plugins.retiredKeys`（退役密钥放过旧包但打标，`active` 为空仍不强制） |
| 0.35.0 | `v0.35.0-x12` | 插件钩子副作用透明化（`description`/`kind`/`reads`/`writes`，lint 只警告、老索引字节不变）；审批日志聚合视图（`by_subject`/`by_day` 补 0/`totals`、`/api/audit/summary`、`lumen audit --summary`、`/audit` 页 KPI + 14 天 SVG + 按对象表格）；新增 `scripts/target-budget.sh` 构建目录守卫（超预算按固定顺序回收，`target/release` 永不删） |
| 0.36.0 | `v0.36.0-y13` | 钩子试跑可重放真实载荷（`--payload` / `--from-audit` / `--from-session`，预览脱敏、绝不执行工具也不写审计；审批记录开始带参数摘要）；审批日志加时间范围（`since`，`since` 优先于 `days`）、`GET /api/audit/export?format=json|csv`（BOM + CRLF + `x-lumen-truncated`）与交叉跳转（插件 → `/plugins?plugin=`、工具 → `/?session=`）；e2e 22 页 191 项 |
| 0.37.0 | `v0.37.0-z14` | 配置项类型 4 → 9（`text/int/float/json/file`，各有上限与目录内校验）；审批记录带会话标题（`LEFT JOIN`，不加外键）+ 结构化 `metaView` + `GET /api/audit/page` 游标分页；e2e 覆盖**远程市场**（本地 `http.server`）；534 tests / 295 smoke / 198 e2e（23 页） |
| 0.38.0 | `v0.38.0-a15` | 兼容 AstrBot 的 `dict`/`list`（`json` 受限别名，保留原名）+ 11 种 kind；`lumen audit --cursor/--all/--total` 与「摘要/会话」两列（复用存储层分页）；e2e 加 `/plugins` 窄屏 390×844（无横向溢出、两栏堆叠）；549 tests / 299 smoke / 206 e2e（24 页） |
| 0.39.0 | `v0.39.0-b16` | 市场安装先算依赖闭包：`GET /market/plan` + `withDependencies` 按拓扑序逐个装（远程逐包摘要校验）、`plugin install --with-deps --dry-run`、市场面板「需要先安装依赖」确认层；配置历史逐键差异（`diff_versions` / `/history/{file}/diff` / `plugin config-history --diff` / 设置页差异表）；568 tests / 307 smoke / 206 e2e |
| 0.40.0 | `v0.40.0-c17` | 插件日志落库（迁移 v10 `plugin_logs`，每插件 2000 条，`GET/DELETE /api/plugins/{id}/logs`、`/logs/counts`、`lumen plugin logs`、`/plugins` 详情日志卡）；钩子 `reads/writes` 变成运行时边界（声明后只收到声明字段，未声明 `turn.note` 的写回被丢弃，未知字段升 Error，`hookDetails.enforced`）；587 tests / 319 smoke / 206 e2e |
| 0.42.0 | `v0.42.0-e19` | 插件日志按会话汇总（`GET /api/plugins/{id}/logs/sessions`，warn/error 计数、首末时间、未归属回合单独统计；日志卡加会话 chip 与「打开会话 / 看这轮轨迹 / 复制 id」）；收藏插件源健康巡检（`GET /api/plugins/market/health`：可达性、签名档位、索引是否过期、`minLumen` 高于宿主的条目数，面板「巡检全部」+ `lumen plugin market health`）；599 tests / 332 smoke / 206 e2e |
| 0.43.0 | `v0.43.0-f20` | 日志时间范围（`?since=` 严格 RFC3339，非法 400；三个 time chip；CLI `--since`）与未归属回合单独聚合（不再被会话 `LIMIT` 截断）；市场一键升级（`upgrade-all`，依赖拓扑序、失败不中断、`dryRun`，CLI `plugin market upgrade`，面板「全部升级 (N)」）；607 tests / 342 smoke / 206 e2e（24 页） |
| 0.41.0 | `v0.41.0-d18` | 插件日志带上回合会话（`call_tool_in` → `HostState.session`，`?sessionId=` 与 `sessions[]`、CLI `--session`、日志卡会话下拉）；插件市场多仓库收藏（`plugins.marketRepos`、`/api/plugins/market/repos` 4 路并发探测、市场面板换仓库选择器 + 添加/移除、CLI `plugin market`）；594 tests / 327 smoke / 206 e2e |

**现在真正还差的（诚实清单）**

1. ~~**插件「升级」没有独立语义**~~：**已完成（0.22.0）**——`installedVersion`/`hasUpdate`/`upgrade`，低版本覆盖、高版本拒绝降级、同版本重装，装完自动重读索引。
2. ~~**插件市场面板不实时**~~：**已完成（0.22.0）**——安装/升级/卸载后自动 `load(true)` 重读索引，e2e 断言「卸载后自动回到安装态」。
3. ~~**同步冲突的 UI 只在协作页**~~：**已完成（0.23.0）**——设置页插件区块列出待处理插件冲突，两栏对照 + 三个裁决按钮 + 409 人话提示；协作页仍保留全局视图。
4. ~~**`sync_conflicts` 的历史数据没有压缩策略**~~：**已完成（0.22.0）**——`/conflicts/stats` + `/conflicts/prune`（pending 永不删、已裁决默认 30 天、`0` 只清 1 小时）+ CLI `sync stats/prune` + 协作页「清理已裁决」。
5. ~~**插件冲突没在设置页就地展示**~~：**已完成（0.23.0）**——设置页插件区块直接列出待处理插件冲突，两栏对照 + 三个裁决按钮 + 409 人话提示，裁决后自动刷新。
6. ~~**插件之间不能声明依赖**~~：**已完成（0.27.0）**——`[dependencies]` + 拓扑序 + 缺失拦截 + 安装回滚；签名链也已补（0.27.0）。
7. ~~**权限只在安装期警告**~~：**已完成（0.32.0）**——权威点移到加载/启用期：`http` 默认不授予、未授权即 `blocked`（工具/指令/钩子不注册、`/pages` 409），`kv`/`log`/`time` 首次加载自动授予并留 `auto` 审计；本地目录安装、`lumen plugin install`、改磁盘 `plugin.toml` 再重载都要过同一道闸门。`plugin_grants` + `plugin_grant_events`（schema v8）、`GET|POST /api/plugins/{id}/grants`、`lumen plugin grants|grant|revoke`、插件页「能力授权」卡片；见 [`docs/features/plugin-capability-grants.md`](features/plugin-capability-grants.md)。
8. **`target` 仍需人工看门**：已把「测试二进制堆在 `build/<pkg>/out/`」与回收顺序写进 `docs/features/engineering.md §5`，但目前没有自动化守卫（没有 CI 里的体积断言，也没有 pre-commit 钩子）；每轮靠 `du -sh target` 人工盯。
9. ~~**能力授权与工具审批是两套日志**~~：**已完成（0.33.0）**——`approval_events`（schema v9）把工具审批的 `allow/always/deny` 与插件授权的 `grant/revoke/auto` 汇成一本只追加的账本，`GET /api/audit`、`lumen audit` 与侧栏「审批日志」页共用；`plugin_grant_events` 保留为旧端点 `/grants/events` 的权威来源，新表只写一条镜像事件。保留最近 5000 条，无删除/修改接口；见 [`docs/features/approval-ledger.md`](features/approval-ledger.md)。

10. ~~**插件钩子只有名字可看**~~：**已完成**——`[[hooks]]` 加可选 `description`/`kind`/`reads`/`writes`（`crates/lumen-plugins/src/manifest.rs`），`tool.after` 标成 `gate` 这类声明与实际能力不符的情况进 lint（`⚠`）与加载日志而不阻止加载；`GET /api/plugins` 与市场条目保留老契约 `hooks: string[]` 并新增 `hookDetails`，插件页显示「工具调用前（拦截）· 读：工具名 / 参数」+ description + 读写小标签；索引里只有名字的钩子仍写成裸字符串，老索引 `canonical_bytes` 逐字节不变（`tests/hook_contract.rs::old_index_hooks_strings_keep_canonical_bytes`）。契约见 [`docs/features/plugin-hook-contract.md`](features/plugin-hook-contract.md)。

## 八、0.34.0 的复核：你说的每一条现在在哪

这一节是照你 m05260 的「回去看看我每一个输入是什么，以及你是否已经做完了」逐条对账，**每条都指到可以自己验证的地方**。

| 你的要求（原话要点） | 现在的状态 | 自己怎么验 |
| --- | --- | --- |
| 参考 AstrBot 的管理模式 | 已交付 9 项：声明式配置 `[[config]]`（自动表单 + 校验 + 历史 + 回滚）、插件页 `[[pages]]`（CSP sandbox iframe + postMessage 只读桥）、插件市场（本地/远程 + sha256 + `min_lumen` + ed25519 签名 + 升级语义）、依赖声明与拓扑序、热重载与启用开关、导入/导出状态包、清单体检（9 条规则）、斜杠指令（含参数模板）、权限审计 | `docs/features/plugin-management.md` 一页看全；侧栏「插件」页即这些能力的入口 |
| 参考 DSH 的插件逻辑 | 已交付 5 项：bundle 形态的状态包（可 `--dry-run`、可回滚）、插件生命周期（扫描/安装/启用/停用/卸载，卸载保留配置与历史）、宿主侧白名单能力（`log/kv/http/time`）、`min_lumen` 版本闸门、跨机同步（`LMNSYNC2` + 插件状态 + 配置历史） | `lumen plugin --help` 与 `lumen plugin sync --help`；`docs/features/plugin-config-history-sync.md` |
| 「回去看每一个输入，核对做完没有」 | 本文件就是账本：初始目标 13 条、里程碑 10 条、0.9.0 六件事、前端/知识库 5 条、模型与生成 7 条，再加本文这一张 | 从第一节往下读，每条都有版本号 |
| 「多监控磁盘，别又弄炸了」 | 每轮收尾固定 `df -h` / `du -sh target`；0.30.0 回收嵌前端副本 41.3 GiB，0.33.0 又定位到 **cargo 1.100 把集成测试可执行文件堆在 `target/debug/build/<pkg>/<unit-hash>/out/`**（`lumen-api` 一度 8.5 G），一次 `find` 删掉后 39 G → 11 G；成因与命令写进 `docs/features/engineering.md §5` | `du -sh target`（现 6.8 G）、`df -h /` |
| 「我安装了 cargo-clean-targets，target 限制 32G 内」 | 本机没有这个 bin，可用的是 `cargo target-gc scan/clean`；维持 ≤32 GiB 的既定顺序：①`find target/debug/build -maxdepth 5 -path "*/lumen-*/out/*" -type f -size +10M -delete`（回收测试二进制副本，最省事）②`rm -rf target/debug/incremental` ③按 crate `cargo clean -p` ④兜底 `cargo clean --profile dev`（release 保留） | `du -sh target`、`df -h /` |
| 「不要什么事都自己干，子代理是个好东西」 | 自 m06206 起每轮 1–2 个子代理（`a6/deepseek-v4.1-flash-1017`），我只做接线、审 diff、跑门禁、提交；本轮两个子代理并行（指令参数模板 / 独立插件管理页），第三个在跑（插件页 e2e） | `docs/features/README.md` 的 M 表逐版可追溯 |

## 九、0.37.0 的复核：这一轮补的两处「能查但读不懂」

| 你的要求（原话要点） | 现在的状态 | 自己怎么验 |
| --- | --- | --- |
| 「参考 AstrBot 的管理模式」——配置项类型 | **十一种 kind**（`string/text/number/int/float/boolean/select/json/dict/list/file`；`dict`/`list` 是 `json` 的受限别名，只收对象/数组，为兼容 AstrBot 的 `_conf_schema.json` 保留原名）：多行文本带字数上限、整数拒 `1.0`、结构化 JSON 只收对象/数组且限字节、文件只收插件目录内相对路径（存在/是文件/不越界/≤2 MiB）；声明自相矛盾是清单硬错误，语义可疑只 lint 警告；老四种 kind 的清单一个字不用改 | `lumen plugin validate plugins/kinddemo`；设置页插件配置面板（`/settings` → 插件 → 展开配置） |
| 「审批日志能查但读不懂」 | 一行记录现在有会话标题（`LEFT JOIN sessions`，**表不加外键**：会删/改历史）、摘要（工具名 + 参数预览 + 调用 id + 审批 id + 能力 + 插件 + source）、展开看原始 JSON；`GET /api/audit/page` 游标分页（不重不漏，`total` 实时），老 `/api/audit` 仍返回数组 | `/audit` 页「加载更多」与「已加载 N / 共 M 条」；`curl /api/audit/page?limit=3` |
| 「多监控磁盘」 | 本轮 `target` 峰值 33 GiB → `scripts/target-budget.sh --enforce` 回收到 14 GiB；现在 11 GiB（根分区 20% 可用） | `du -sh target`、`df -h /` |
| 「子代理是个好东西」 | 本轮两个子代理并行（配置类型 / 审计详情），我只做接线、审 diff、跑门禁与提交；新页面与接口的 e2e 断言由我自己补（远程市场） | `docs/features/README.md` 的 M42/M43 两行 |

## 十、0.38.0 的复核：AstrBot 清单能照抄，审计日志能在终端翻

| 你的要求（原话要点） | 现在的状态 | 自己怎么验 |
| --- | --- | --- |
| 「参考 AstrBot 的管理模式」——`_conf_schema.json` 里的 `dict` / `list` | 已交付：`dict`（只收 JSON 对象、默认 `{}`）、`list`（只收 JSON 数组、默认 `[]`）作为 `json` 的受限别名，与 `json` 共用 `max_bytes`（缺省 16 KiB / 硬顶 64 KiB），`kind` 保留原名不折叠；声明与默认值形态冲突是清单硬错误；`json` 本身行为一个字没改（仍两种都收） | `lumen plugin validate plugins/astrbot-demo`（只警告「AstrBot 兼容写法」）；设置页插件配置面板里两个字段的占位符分别是 `{"key":"value"}` 与 `["a","b"]` |
| 「审批日志能查但读不懂」——终端里也要能读 | 已交付：`lumen audit --cursor <id>` 翻页（提示下一页命令并带过滤条件）、`--all`（100 条一页到底，与 `--limit` 互斥）、`--total`（只打总数）；默认每行加「摘要」「会话」两列，会话优先标题、回落 id 前 12 位；CLI 复用 `Store::list_audit_page`，不自己拼 SQL | `lumen audit --limit 2`、`lumen audit --total --kind plugin`、`lumen audit --all` |
| 「多监控磁盘」 | 本轮 `target` 峰值 34 G → 删 `build/<pkg>/out` 测试副本 + `incremental` → 11 G；根分区 40 G 已用 / 157 G 可用（21%）；`scripts/target-budget.sh` 可一键复现 | `du -sh target`、`bash scripts/target-budget.sh` |
| 「子代理是个好东西」 | 本轮两个子代理（AstrBot 别名 / 审计 CLI 翻页），我只做接线、补窄屏 e2e（`plugins-narrow`，390×844）、统一门禁与提交 | `docs/features/README.md` 的 M44/M45 两行 |

## 十一、0.39.0 的复核：装插件不再「装完才发现缺东西」，配置改动看得见

| 你的要求（原话要点） | 现在的状态 | 自己怎么验 |
| --- | --- | --- |
| 「参考 AstrBot 的管理模式」——插件安装 | 已交付：`GET /api/plugins/market/plan` 先算依赖闭包（这次装哪些、哪些已满足、哪些挡路），`POST /market/install` 的 `withDependencies` 按拓扑序逐个装，远程仓库逐包 `materialize` + sha256 校验；缺依赖/版本不满足/成环都在装之前拒绝，文案带具体需求（`本机 base 是 0.1.0，不满足 >=0.2.0`）；CLI `plugin install --with-deps --dry-run` | 市场面板点「安装」会先弹「需要先安装依赖」；`lumen plugin install kit --repo /tmp/lumen-market-repo --with-deps --dry-run` |
| 「配置改了啥看不出来」 | 已交付：`GET /api/plugins/{id}/config/history/{file}/diff?against=current|文件` 逐键给 `before/after`，密钥两侧都是 `••••`（能看出换了，看不出换成什么）；CLI `plugin config-history <id> --diff <文件>`；设置页历史每行「对比当前 / 与上一版对比」，差异表就地展开、增删改三色 | `/settings` → 插件 → 展开配置 → 历史版本；`lumen plugin config-history hello --diff <文件名>` |
| 「子代理是个好东西」 | 本轮两个子代理并行（依赖安装计划 / 配置差异），我只做裁决（openapi 计数统一改、文件归属划分）、补 e2e 的依赖确认层、统一门禁与提交 | `docs/features/README.md` 的 M46/M47 两行 |
| 「多监控磁盘」 | `target` 峰值 36 G → 删 `build/<pkg>/out` 测试副本 + `incremental` → 12 G；根分区 41 G 已用 / 156 G 可用（21%） | `du -sh target`、`bash scripts/target-budget.sh` |

## 十二、0.40.0 的复核：插件说的话能查了，钩子的声明开始算数

| 你的要求（原话要点） | 现在的状态 | 自己怎么验 |
| --- | --- | --- |
| 「参考 AstrBot 的管理模式」——插件出问题要能查 | 已交付：`host_call("log")` 落 `plugin_logs`（迁移 v10），等级归一（`debug/info/warn/error`）、消息截 2000 字符、每插件保留最近 2000 条；`GET /api/plugins/{id}/logs`（limit 1–500）、`DELETE`、`/api/plugins/log-counts`；CLI `plugin logs <id> [--limit] [--json] [--clear]`；`/plugins` 详情「日志」卡带等级筛选与清空 | `/plugins` 选中一个插件看「日志」卡；`lumen plugin logs hello --limit 20`；写库失败只 warn，插件调用不受影响 |
| 「钩子的透明度能不能变成约束」 | 已交付：声明了 `reads` 的钩子只收到声明过的字段（`hook`/`sessionId` 始终可见），空 `reads` 保持全量（旧清单行为不变）；`turn.before` 返回 note 但没声明 `writes=["turn.note"]` → 丢弃并 warn；未知字段从 Warning 升为 Error（`lumen plugin validate` 退出码 1）；`hookDetails[]` 增 `enforced`，`/plugins` 页徽标加「受约束」胶囊 | `lumen plugin validate plugins/hookdemo`；`/api/plugins` 里看 `hookDetails[].enforced`；文档 `docs/features/plugin-hook-contract.md` 第六节写清「裁剪不是沙箱」 |
| 「多监控磁盘」 | `target` 峰值 32 G → 回收后 12 G；根分区 61 G 已用 / 136 G 可用（32%） | `du -sh target` |
| 「子代理是个好东西」 | 本轮两个子代理并行（插件日志 / 钩子约束），我只做裁决（同一批文件的两处改动合并提交）、统一计数、跑门禁与 e2e | `docs/features/README.md` 的 M38（0.40 指针）与 M48 两行 |

## 十三、0.42.0 的复核：日志能落到会话上，插件源能一眼看健康

| 你的要求（原话要点） | 现在的状态 | 自己怎么验 |
| --- | --- | --- |
| 「插件出问题要能查，最好能对上哪一轮」 | 已交付：`session_id` 由宿主写入 `plugin_logs`；`GET /api/plugins/{id}/logs/sessions` 单条聚合出每个会话的 `total/warn/error` 与首末时间，`session_id IS NULL` 归「(未归属回合)」；日志卡顶部会话下拉 + 「全部会话 / 只看异常」chip，选中会话后可一键「打开会话」「看这轮的轨迹」「复制会话 id」 | `/plugins` → 选中插件 → 日志卡；或 `curl -s localhost:7787/api/plugins/hello/logs/sessions` |
| 「插件源多起来以后要能看谁坏了」 | 已交付：`GET /api/plugins/market/health` 汇总 `total/reachable/stale/unsigned/trusted`，每个源带可达性、签名档位（active/retired/untrusted/unverified）、生成时间与是否过期（>7 天）、`entryIssues`；市场面板「巡检全部」渲染健康卡并能直接「选用」该源；CLI `lumen plugin market health [--json]` | 设置页 → 插件 → 市场 → 「巡检全部」；`lumen plugin market health` |
| 「多监控磁盘」 | `target` 38 G → 清 `incremental` 与 `build/*/*/out` 大产物 → **31 G**（限制 32 G 内） | `du -sh target` |
| 「子代理是个好东西」 | 本轮两个子代理并行（日志会话视图 / 源健康巡检），我只做 openapi 登记、门禁、e2e 与提交 | `docs/features/README.md` 的 M50 行 |

## 十四、0.44.0 的复核：插件页面能操作了，声明写错能看见

| 你（或文档）提过的点 | 状态 | 证据 |
| --- | --- | --- |
| 「AstrBot 的插件能带自己的界面并操作」 | 已交付（**只读边界**） | `[[pages]]` 加 `actions`（≤8，必须是本插件已声明且 `read_only = true` 的工具，违反是清单硬错误）；`POST /api/plugins/{id}/pages/{name}/actions/{tool}`；宿主 `PluginHost::call_page_action` 二次校验；前端桥加 `lumen:action` → `lumen:action-result`（requestId 配对，未声明动作本地拒绝、不发请求）；`plugins/hello/page.html` 的「打个招呼」按钮实测返回 `{"message":"你好，世界！"}`，并落一条 `kind=tool` 审计（`subject=hello:hello_greet`、`note=插件页面动作：overview`、`meta.source=page`）；被拒的调用不留审计 |
| 「插件清单写错了，界面上根本看不出来」 | 已交付 | `PluginInfo.warnings`（空数组不序列化，老客户端不受影响）；`host.rs` 的 `load_warnings`/`recompute_warnings` 在每次 scan/reload 重算；实测 `warndemo` 两条真实文案（kind 与实际能力不符、`reads` 里有未知字段 `tool.secret`），插件仍 `loaded`；`/plugins` 详情「加载警告 N 条」，设置页卡片加小圆点 |
| 「插件页面能不能调会改东西的工具」 | **故意不做** | 页面动作只放只读工具；会改磁盘/发网络的工具必须回到对话里走工具审批。理由写在 `docs/features/plugin-page-actions.md`「两层拒绝」 |
| 「页面动作能不能弹审批」 | **部分完成**（0.45 + 0.46） | 0.45：宿主自己渲染确认条 + 一次性令牌（120 秒）——是「页面动作自己的审批」，不进统一审批中心。0.46：`GET /api/plugins/page-actions/pending` 把待确认动作**上提到宿主页**（插件页横幅，每秒递减、过期返回 410），`POST /api/plugins/page-actions/{id}/cancel` 可撤回并落 deny 审计。仍未做：并入统一审批中心（`ApprovalHub` 按 `session + message` 索引，页面动作没有回合上下文，要新开一条「非回合请求」通道） |
| 「e2e 要覆盖新界面」 | 已交付 | 新增 `plugins-page-action`（iframe 内真点按钮 → `#action-status` 以「动作：ok」开头、`#action-output` 非空）与 `plugins-warnings`（warndemo 有 2 条、pagedemo 0 条）两个页组，e2e **214 项 / 26 页**，release 与 debug 各跑两轮全绿 |
| 「磁盘别炸」 | 达标 | 期间 `target` 峰值 41 G（另两个子代理并行编译），按规则删 `incremental` 与 `build/*/lumen-*/out` 里 >50M 的测试二进制后回到 **15 G**；根分区 153 G 可用 |

本轮门禁：`cargo test --workspace` **613 passed**、release smoke **347/347**、release e2e **214/214（26 页）**、clippy/fmt/tsc/build 全绿、openapi **204 ops / 165 paths**。

## 十五、0.45.0 的复核：会改动机器的页面动作，要人在宿主点一下

| 用户要求 | 状态 | 落地与证据 |
| --- | --- | --- |
| 插件页面能操作，但不能悄悄改机器（0.44 遗留） | 已交付 | `[[pages]].confirm` 声明必须确认的子集（非只读工具漏写即清单错误）；首发 `POST …/actions/{tool}` 对需确认的动作返回 **202 + approvalId** 且**不执行**；`POST …/actions/{tool}/confirm {approvalId, approve}` 才真跑，令牌**一次性 / 120 秒 / 最多 50 条 / 校验插件-页面-工具归属**；确认与否都写审计（`note` 区分「已确认」「已取消」） |
| 前端确认层由宿主自己渲染 | 已交付 | `PluginPage.tsx` 内联确认条（不把令牌交给 iframe）；`lumen:action` → 202 → 用户点「确认执行」→ `lumen:action-result` |
| 门禁 | 绿 | `cargo test --workspace` **657 passed**、release smoke **354/354**、release e2e **234/234（28 页）**、clippy/fmt/tsc/build 全绿、openapi **210 ops / 171 paths** |

顺带修的两处：`scripts/smoke.sh` 的 `json()` 表达式里补上 `json` 模块（此前 `json.loads(d["content"])` 恒抛 `NameError`，导致「confirm 允许后执行」这项假红）；`crates/lumen-plugins/tests/hooks.rs::new_host_is_reachable_for_turn_side_hooks` 加串行锁（`current_host()` 是进程唯一 `Weak`，并行建宿主会互相顶掉）。

## 十六、0.46.0 的复核：插件到底跑了多少次、错在哪，宿主自己数

| 用户要求 | 状态 | 落地与证据 |
| --- | --- | --- |
| 「一切皆插件」要可观测（长程目标里的管理面） | 已交付 | `crates/lumen-plugins/src/stats.rs` 的 `StatsRegistry` 在 `call_tool_in` / `call_hook` 两个真入口记账：调用、失败、钩子次数、钩子拒绝、超时、总耗时、最长耗时、最后一次错误与时间；`GET /api/plugins/stats`、`/api/plugins/{id}/stats`、`POST …/stats/reset`、CLI `plugin stats`；插件页「运行时台账」表（截图 `/tmp/plugins-ledger.png`：`调用 1 · 平均 33.07 ms · 没有失败过`） |
| 页面动作走两步确认后，待办要看得见 | 已交付 | `GET /api/plugins/page-actions/pending`（`ttlMs` / `remainingMs` / 最多 50 条，**读接口不清过期项**，过期返回 410 而不是 404）+ `POST …/pending/{id}/cancel`（作废令牌并写 `deny` 审计）；插件页横幅每秒递减、15 秒轮询、隐藏即停 |
| 门禁 | 绿 | `cargo test --workspace` **657 passed**、release smoke **354/354**、release e2e **234/234（28 页）**、clippy/fmt/tsc/build 全绿、openapi **210 ops / 171 paths**；CI run 46448838163 七个 job 全 success |

顺带修的：`crates/lumen-plugins/src/hooks.rs` 的宿主登记从「单槽 `Weak`」改成「名单 `Vec<Weak>`」，`current_host()` 取最后一个仍存活的登记者，新增 `registered_hosts()`；测试不再假定「我是最后一个」（此前 Ubuntu 单核调度下必踩，本机连跑三遍不复现）。

仍未做（下一轮候选）：台账只存进程内存，重启清零；钩子真实读到的 payload 没有逐次证据；多实例共享 `--data-dir` 时待确认令牌与台账各看各的，需在文档里写清。

## 十七、0.47.0 的复核：台账会留到明天，钩子真被跑过也留了证据

| 用户要求 | 状态 | 落地与证据 |
| --- | --- | --- |
| 「长程运行的东西不能一重启就归零」 | 已交付 | 迁移 v11 建 `plugin_stats_daily(plugin_id, day, …)`；宿主每 60 秒把内存增量按 UTC 日期**累加**落库（`max_micros` 取大、`last_error` COALESCE、保留 90 天，`LUMEN_STATS_FLUSH_SECS=0` 可关）；`take_delta()` 用 persisted 游标，`reset()` 同步清游标；`GET /api/plugins/stats/history`、`/api/plugins/{id}/stats/history`；插件页「按天台账」卡片（7 / 14 / 30 天）。实测两次调用 → 等 4 秒 → 行 `calls=2 · avgMs 34.84 · maxMs 64.5`，重启后内存台账为空而历史不变 |
| 「钩子声明是声明，运行起来到底读到了什么」 | 已交付 | `crates/lumen-plugins/src/hook_log.rs` 环形缓冲 500 条，只记**形状**（裁剪后交给插件的顶层键名 + JSON 字节数），不存内容；`GET/DELETE /api/plugins/{id}/hook-log`；插件页钩子小节新增「调用记录」表（时间/钩子点/结果/耗时/会话/工具/触发的键/说明，15 秒刷新、隐藏即停）。真实记录样例：`{"point":"tool.before","verdict":"deny","ms":0.7,"payloadKeys":["hook","sessionId","tool"],"payloadBytes":89,"note":"这个目录不许写（演示：钩子调用记录）"}` |
| 门禁 | 绿 | `cargo test --workspace` **657 passed**、release smoke **354/354**、release e2e **234/234（28 页）**、clippy/fmt/tsc/build 全绿、openapi **214 ops / 174 paths** |

顺手补的两处：`take_delta()` 里 `max_micros` 不做差（高水位差会把「两次各 3000µs」算成 0），改为记窗口内最大值；`HookLog` 的 `id` 与在飞票（timeout 先占号）分开两套自增，列表里不再出现号段断档。

仍未做：台账 flush 是「先取增量再写库」，某轮 upsert 失败会丢这一分钟的差（只 warn）；多进程共享同一 `--data-dir` 会双计（表不会坏，数字偏大），文档已写明「一个数据目录只该有一个宿主进程」。

## 十八、0.48.0 的复核：一个数据目录只许一个宿主，台账不再丢分钟

| 你提过的点 | 状态 | 落地与证据 |
| --- | --- | --- |
| 「别又弄炸了」（同一个数据目录被两个进程写） | 已交付 | `crates/lumen-server/src/instance.rs`：`<data_dir>/lumen.lock`（`{pid, instance, startedAt, heartbeatAt, exe}`）；unix 靠 `/proc/<pid>` + 心跳判活，活着就**退出码 3**并打三行文案（宿主 pid、数据目录、`LUMEN_ALLOW_MULTI=1` 旁路）；陈旧锁接管时 warn「接管了 pid … 留下的陈旧锁」；`LUMEN_ALLOW_MULTI=1` 只写 `lumen.lock.<pid>`、不删别人的锁。实测：7787 上第二个实例 `exit=3`，`kill -9` 后新进程接管，两个 SIGTERM 后目录里无锁残留 |
| 「台账别丢数据」 | 已交付 | 两段式：`StatsRegistry::delta_batch()` 取批次（水位不动）→ 逐条 `upsert_plugin_stats_daily`（200ms×2 重试）→ 全成功才 `commit_delta(generation)`；`reset()` 让 generation 前进，在飞的旧批次提交会被拒。9 个用例含「8 线程 ×100 次不丢不双计」 |
| 「插件页要能把图发给别人」 | 已交付（顺带） | 依赖关系图卡片头「导出 SVG」，序列化前补 `xmlns`/宽高、内联写死配色、去掉交互属性，`lumen-plugin-deps-<日期>.svg` 可直接贴进 issue；e2e 用 `Browser.downloadWillBegin` 验文件名 |

门禁：`cargo test --workspace` **672 passed**、release smoke **360/360**、release e2e **236/236（28 页）**、clippy/fmt/tsc/build 全绿。

仍未做：Windows 上仍是「`create_new` + 心跳 5 分钟」，`create_new` 与写 JSON 之间有窄窗口（要 `CreateMutexW`/`LockFileEx` 才能对称解决）；pid 复用会误判 Busy（宁误报不并行写）；`/proc` 在容器里可能看不到别的命名空间的进程。

## 十九、0.49.0 的复核：失败要分得清，锁要真的硬

| 你提过的点 | 状态 | 落地与证据 |
| --- | --- | --- |
| 「插件失败别只给一句英文」 | 已交付 | 三层分类：**wasm trap**（`wasmi::TrapCode`：燃料耗尽 / `unreachable`＝多半它自己 panic 了 / 越界 / 栈溢出，末尾附 `[trap: …]`）、**宿主线程 panic**（`catch_unwind` + 一次性 panic 钩子记录 `消息 at file:line`，该实例立即标记停用，后续调用直接说「已停用，重载后恢复」——避免一次 panic 被放大成每次调用都失败）、**超时**（5s / 8.5s 外层）。真实输出见 `TRAP_WAT` 用例 |
| 「两个进程同时判锁陈旧」 | 已交付 | unix 改用 `flock(LOCK_EX\|LOCK_NB)`（6 行 `extern "C"`，不引 `libc` 依赖）：拿到才算持有；拿到后复核 `(st_dev, st_ino)`，路径被换就重开重试；心跳**原地覆写持锁 fd**（`rename` 会换 inode 把锁弄丢）；`Drop` 先删文件再关 fd（反方向会留「别人刚 flock 成功、我们把文件 unlink、第三个进程建新文件又能拿锁」的双开窗口） |
| 「插件状态要能发给别人看」 | 已交付 | 插件详情「导出报告」→ `lumen-plugin-<id>-<日期>.md`：清单 / 配置 / 能力授权 / 运行时台账 / 加载警告 / 最近日志；**secret 一律 `••••`**（后端本就不返回值，前端还要先判 `field.secret` 再走默认值回退）；样例 `grep -c "sk-"` = 0 |

门禁：`cargo test --workspace` **682 passed**、release smoke **360/360**、release e2e **238/238（28 页）**、clippy/fmt/tsc/build 全绿、CI run 46497267173 **七个 job 全 success**。

**这一轮 CI 抓到我自己写的真 bug**：Windows 上没有 flock，我把 `Contended` 当 unix 语义用，导致**任何陈旧锁都再也接管不了**——`kill -9` 之后数据目录在 Windows 上永远起不来；另有两条 cfg 相关（`Barrier` 未用、接管 warn 读到的是删完后的空文件）。三条都不是放宽断言解决的，而是改实现；`concurrent_acquire_only_one_wins` 收成 unix-only，并补一条 `stale_lock_is_taken_over_without_flock` 把「Windows kill -9 后还能起来」钉住。

仍未做：Windows 的窄竞态（同上）；混跑 ≤0.47 的旧二进制会通过 `rename` 把锁文件换成新 inode、让新版的 flock 失去意义（升级期间别让新旧版本共用一个数据目录）；NFS/CIFS 上 flock 语义不可靠。

## 二十、0.50.0 的复核：报告能整份发出去，窄屏真的量过

| 你提过的点 | 状态 | 落地与证据 |
| --- | --- | --- |
| 「插件状态要能发给别人看」（0.49 只做了单个） | 已交付 | 插件页 hero 区「导出全部」→ `lumen-plugins-all-<日期>.md`：摘要（总数 / 已加载 / 被禁用或出错 / 网络权限未授权）+ 每个插件一节，正文复用单插件报告（`pluginReportSections` 抽出，单插件输出与 0.49 逐字节一致）；15 个插件的真实样例 538 行 / 8313 字节，`grep -c "sk-"` = **0** |
| 「网络权限未授权」怎么算 | 已交付（口径写进报告） | 不能只看 `permissions.includes('http')`（那只是声明）：用 `status === 'blocked'` 且从 `lastError` 的「需要授权：…」里解析待授权项；解析不到才退回「非默认能力」。两例单测钉住：`kv` 被撤销不算网络待授权、`http` 未授权计 1 |
| 「窄屏别只看插件页」 | 已交付 | e2e 新增 `models-narrow` / `collab-narrow` / `settings-narrow` 三个 390×844 页组：页面级 `scrollWidth <= innerWidth + 2`、骨架与关键控件可见、设置页两个标题 `scrollIntoView` 后量 `getBoundingClientRect()`（**不看 `textContent`**——`hidden` 的面板里文本照样有值）、模型卡用 `:not(.models-card-skeleton)` 排除骨架、点卡片用真鼠标并 `elementFromPoint` 命中校验 |
| 「断言要能真的失败」 | 已交付 | 负向验证一次：把「记忆节奏」标题改成不存在的字符串 → 该条红、两条邻居仍绿、总数 266/1、`EXIT=1`，改回后 267/0 |

门禁：`cargo test --workspace` **682 passed**、release smoke **360/360**、release e2e **267/267（31 页）**、clippy/fmt/tsc/build 全绿。

仍未做：`/audit` 页还没有「导出全部状态」的入口（现在只有 JSON / CSV 导出与单插件报告）；窄屏还没覆盖 `/traces`、`/audit`、`/knowledge`。

## 二十一、0.51.0 的复核：诊断包能直接发给别人，崩溃有据可查

| 你提过的点 | 状态 | 落地与证据 |
| --- | --- | --- |
| 「出问题别让我一条条告诉你要查什么」 | 已交付 | `GET /api/diagnostics` 从「实例健康」扩成完整诊断包（`providers` / `plugins` / `settings` / `grants` / `stats` / `audit` / `limits`），`/audit` 页一键导出 `lumen-diagnostics-<日期>.json` |
| 「发出去不能带密钥」 | 已交付 | provider `apiKey` 与 `headers` **完全不输出**、`baseUrl` 抹 `token=`、代理剥 `user:pass@`、`workspaceRoot`/`marketRepos` 只留末段、信任公钥换成等长 `••••`（保留「是否强制验签」这一位信息）、插件 secret `••••`；4 条测试 + 实测 `grep -c "sk-live"` = 0 |
| 「包太大怎么办」 | 已交付 | 2 MiB 上限，三级降级 `stats.rows→200` → `plugins.hooks→数量` → `stats.rows→[]`，实际用到的档位写进 `limits.degraded` 且 `truncated=true`，不静默截断 |
| 「插件崩了要能看见」 | 已交付 | `PluginInfo.lastCrash{at,kind,detail}`（`trap` 只这次调用坏、`panic` 会把实例停用；只存内存，重载清空），插件页红条 + 报告里「最近一次崩溃」小节；`crates/lumen-plugins/tests/host.rs` 钉住 kind/detail/清空 |

门禁：`cargo test --workspace` **686 passed**、release smoke **360/360**、release e2e **297/297（34 页）**、clippy/fmt/tsc/build 全绿。

**顺手修的真 bug**（子代理跑窄屏断言时发现）：`/audit` 的 `toggleDenyOnly` 用渲染闭包里的旧 `since` 调 `syncUrl`，先点「最近 1 小时」再点「只看被拒绝」，第二次 `replaceState` 会把地址栏的 `since` 抹掉——分享出去的链接就丢了时间范围。

仍未做：页面动作并入统一审批中心（现在仍是页面自己的确认条 + 待确认横幅）；Windows 上锁的窄竞态；`/plugins` 之外的窄屏只覆盖到「骨架 + 关键控件可见」，没做到交互全覆盖。

## 二十二、0.52.0 的复核：待确认收在一处，窄屏从「看得见」到「点得通」

| 你提过的点 | 状态 | 落地与证据 |
| --- | --- | --- |
| 「页面动作的确认和工具审批能不能在一起看」 | 已交付（收件箱） | `GET /api/approvals/inbox` 把 `ApprovalHub` 的工具审批与插件页面动作待确认合成一张表（统一 `source/title/subject/sessionTitle/remainingMs/detail/resolve`），`detail` 先脱敏再截 200；审计页顶部「待确认」卡，两个计数胶囊 + 每行「允许 / 拒绝」直接打各自的 resolve 端点；GET 只读（不顺手清过期项，否则「过期」没法回 410） |
| 「工具审批什么时候过期」 | 事实：不过期 | `ApprovalHub` 不记到期时间，所以 `source=tool` 的 `expiresAt/remainingMs` 是 `null`，界面显示「不自动过期」；页面动作是 120 秒 TTL，过了留在列表里 `remainingMs=0`。这条如实写进文档，没有假装统一 |
| 「崩溃记录只知道坏了，不知道当时在干什么」 | 已交付 | `PluginCrash` 增 `op`（哪个工具 / `lumen_alloc` / 钩子点）与 `argsPreview`（键名命中 key/token/secret/authorization… → `••••`，值以 `sk-`/`ghp_` 开头 → `••••`，按**字符**截 200）；插件页红条与状态报告都显示 |
| 「窄屏别只断言骨架在」 | 已交付 | `/knowledge` 真点「上传」开弹窗、`Escape` 关、向量面板控件 rect 都在视口内；`/audit` 真点导出开菜单、点空白收起、点范围 chip 后地址栏 `since` 仍在（0.51.0 那个旧闭包 bug 的回归钉）；`/traces` 点第二条换 `?trace=` |
| 「发现了 bug 就修，别拿断言钉住」 | 已交付 | 导出菜单原来 `absolute; right:0; min-width:214px`，390 宽下左溢出 90px、文字被切；修法是 `≤620px` 改 `left:0; right:auto` 并 `max-width: calc(100vw - 24px)`，顺带给菜单补「点空白 / Escape 收起」。e2e 那条从「钉住溢出」改成「完全在视口内」 |

门禁：`cargo test --workspace` **692 passed**、release smoke **360/360**、release e2e **309/309（34 页）**、clippy/fmt/tsc/build 全绿、openapi **215 ops / 175 paths**。

仍未做：页面动作并入工具审批的**同一条 resolve 路径**（现在只是同一张表、两个端点）；工具审批的到期时间；`PluginsPage` 之外的窄屏交互只覆盖这三页。

## 二十三、0.53.0 的复核：裁决只有一条路，过期是明确的一件事

| 你提过的点 | 状态 | 落地与证据 |
| --- | --- | --- |
| 「页面动作和工具审批能不能走同一个裁决入口」 | 已交付 | `POST /api/approvals/resolve` 是唯一入口：`pa_` 前缀走页面动作、其余走 `ApprovalHub`；旧的 `POST /api/approvals/{id}`、`.../confirm`、`/page-actions/{id}/cancel` 三条全部保留（内部同一段逻辑）。`crates/lumen-api/tests/approval_resolve.rs` 8 例、`crates/lumen-agent/tests/approvals.rs` 5 例 |
| 「工具审批什么时候过期」 | 已交付（默认 10 分钟） | `ApprovalHub` 记 `expires_at`，默认 600 秒、`LUMEN_APPROVAL_TTL_SECS` 可改；`pending()` 过滤过期、过期项留 5 分钟墓碑（≤512 条）以便裁决回 **410** 而不是 404；`LUMEN_APPROVAL_TTL_SECS=1` 实测 1.5 秒后 410，同一 id 走旧端点也是 410 |
| 「收件箱里得过期时间要说清」 | 已交付 | 两类条目都带 `expiresAt`/`remainingMs`；前端每行按秒递减（`剩 1:59` / `剩 42 秒` / `不自动过期`），归零后行变灰、按钮禁用、文案「已过期，请让发起方重试」，下一次轮询消失；410/404/409 各有行内文案 |
| 「窄屏点得通要稳定」 | 已修（偶发红） | 收件箱卡异步出现会把列表下推，`scrollIntoView` 后坐标会 stale——e2e 改成「重新量 → 点 → 确认 `aria-pressed` 真翻了，最多三次」，不再靠一次点击赌运气 |

门禁：`cargo test --workspace` **709 passed**、release smoke **363/363**、release e2e **311/311（34 页）**、clippy/fmt/tsc/build 全绿、openapi **216 ops / 176 paths**。

已收口：`GET /api/approvals` 在 0.56.0 删除，读待确认只剩 `GET /api/approvals/inbox`（旧路径回 404，smoke 与 e2e 都用真请求断言）。仍未做：墓碑上限 512 条，极端刷屏时过期会退化成 404。~~`scope=always` 对页面动作只是忽略 + warn~~ —— **0.75.0 已收口**：单条与批量入口对 `pa_` + `scope=always` 都是 400，校验在取令牌之前（被拒的请求不消费令牌，随后仍能用 once）。

## 二十四、0.54.0 的复核：自动升级只出建议

| 这轮做了什么 | 为什么不这么做 | 证据 |
| --- | --- | --- |
| `plugins.autoUpgrade`（enabled / channel / trustRequired）只影响建议，`upgrade-plan` 每条写明 upgrade / skip / blocked 与理由 | 全自动安装会让「装了什么」变成用户不知道的事；建议 + 一次确认层既省力又留痕 | `crates/lumen-api/tests/market_upgrade_plan.rs` 11 例；真实响应见上方 0.54.0 小节 |
| `apply` 只装计划里的 upgrade，按依赖拓扑序，单个失败不中断；`dryRun` 不下载不写盘 | dryRun 若走安装器就可能留下临时目录与部分状态，宁可不校验摘要也不假装装过 | 断言 `plugin.toml` 仍 0.1.0 |
| 依赖被挡住时下游标 `blocked` 而不是 `skip` | 它本来就该升，只此刻升不了；标 skip 会让人以为不用管 | `blocked_dependency_cascades_to_downstream` |
| 收件箱加 `?source=tool\|page`，非法值 400 | 非法参数回 200 里塞 error 是假成功 | `approvals_inbox.rs` 7 例 |
| 窄屏 e2e 从「可见」到「点得通」：预览浮层、台账清零、授权撤销/授予、瀑布选行/折叠、导出 JSON | 「元素在」不等于「能用」，390 像素下最容易坏的是按钮点了没反应 | 330 项两遍全绿；负向验证只红一条 |

## 二十五、0.55.0 的复核：只剩一个入口，另加一份体检

| 这轮做了什么 | 为什么不这么做 | 证据 |
| --- | --- | --- |
| `GET /api/approvals` 不再是裸数组，改成与收件箱同构的信封 + `deprecated`/`replacement` | 两套读接口会长期分叉：一边加了倒计时、一边没有，客户端按哪个写都是猜 | `legacy_list_returns_inbox_envelope` 等 3 例；smoke 断言 `deprecated=true` |
| 工具项在 `?include=request` 时多带原始 `ApprovalRequest` | 审批弹窗靠 `preview.diff` 渲染两阶段写入的 diff，3 秒轮询整表替换会把 diff 静默降级成裸 JSON | `include_request_is_opt_in_and_detail_stays_redacted` |
| `GET /api/doctor` + `lumen doctor [--json]`：十项检查（数据目录/实例锁/数据库/插件/授权/提供商/出网/磁盘/备份/自动升级） | 「这东西现在为什么不对劲」不该靠翻四五个端点拼；每项必须有 hint，没有可操作建议的项不加 | 真实数据目录实测 `ok 9 · warn 1 · fail 0`；5 例测试含「库版本被抬高 → database=fail」「目录不可写 → data-dir=fail」 |
| doctor 不做：出网探测、插件重扫、备份执行、深度修复、自动授权 | 体检不该卡十秒、不该改被体检的东西、不该替用户做决定 | `docs/API.md` 的 Doctor 一节写明边界 |

## 二十六、0.56.0 的复核：旧端点真的删了，体检可以动手了

| 这轮做了什么 | 为什么不这么做 | 证据 |
| --- | --- | --- |
| 删除 `GET /api/approvals`（0.55.0 的兼容壳），现在回 404 而不是空数组 | 「反正还能返回旧形状」会一直有人照着写；删了才知道谁在依赖 | 实测 `404 {"code":"not_found"}`；对照 `DELETE /api/approvals/resolve` 仍是 405，证明是路径消失而非方法不对 |
| 收件箱成唯一读入口，smoke/e2e 真发请求断言 404 与 200 | 只改文案等于没改 | smoke 365 项、e2e 332 项各一条 |
| `lumen doctor --fix [--dry-run]`：建 `exports/`、清 >1 小时的 `.tmp`、修剪 90 天前的按天台账 | 体检只能做「不做也不会更糟、下一轮还会再说、做了不算替人决定」的事 | 4 个新测试；临时目录 dry-run 一字节未改、真跑后 `exports/` 为空目录 |
| `--fix` 刻意不做：清陈旧锁、`VACUUM`/`ANALYZE`、删 workspace 旧文件、迁移库、跑 tar 备份、改配置、替人授权 | 这些都是「替人做决定」或「两个宿主同时写库」的开始 | `docs/API.md` Doctor 节「刻意不做进 --fix 的事」表 |
| `--fix` 之后**不重跑检查** | 否则看起来像「修好了」，事实是下一轮体检才知道 | 人读输出固定带一行说明 |

## 二十七、0.57.0 的复核：审批队列改成事件优先

| 这轮做了什么 | 为什么 | 证据 |
| --- | --- | --- |
| 审批的「新增/内容」只由 SSE 事件提供，轮询降级为 10 秒一次的 id 兜底 | 3 秒整表替换会重建对象、可能重置正在输入的确认框；更糟的是一旦某次快照缺 `preview`，两阶段写入的 diff 会静默退化成裸 JSON | e2e 新增 11 项：4 秒窗口内 `inbox` 请求 0 次、diff 文本 `+# Mock 写入演示` 一直在、兜底首次出现在 9.7s |
| 同 id 合并「只补缺不覆盖」（`fillApprovalGaps`） | 本地那条通常来自事件、字段最全；缺字段时补进来，齐全时连引用都不换 | 该函数返回原对象，确认框不重建 |
| 没有待确认、也没有开着的回合流时不发定时请求 | 「没人可能在等确认」时每 3 秒打一次接口是纯噪音 | 收尾「拒绝」后 `data-mode` 回到 `idle` |
| 对话页标题栏一行小字显示 `审批事件推送 / 审批轮询兜底 / 审批空闲` | 出问题时第一眼就能区分「事件没来」还是「兜底没跑」 | `data-mode` 属性 + tooltip 解释三种状态 |

## 二十八、0.58.0 的复核：日志能筛、市场能定时只看、崩溃带栈

| 这轮做了什么 | 为什么 | 证据 |
| --- | --- | --- |
| 插件日志按级别阈值 + 时间窗过滤，`beforeId` 游标「加载更早」 | 排障时要「只看最近 10 分钟的 warn」，之前只能按会话筛 | store 6 例 + api 2 例；`levels` 统计全量、`total` 忽略游标，smoke 三项 |
| 市场定期检查（默认关闭，0–168 小时），只算建议不安装 | 「每天看一眼有没有更新」是需求，但自动装是另一个决定 | 快照只在内存、`/upgrade-plan/last` 只读；改设置 60 秒内生效；doctor 的 `upgrade` 项带上次检查 |
| 崩溃记录带调用栈（前 8 帧） | 只有一行「index out of bounds」无从下手 | `capture_stack()` 裁掉 panicking/backtrace 帧；`panic_records_a_short_stack` 断言有本帧、≤8 帧、取过一次即清 |
| e2e 新增 4 条（等级五档、四个时间 chip、无崩溃不出栈） | 控件在但选项缺，聊天里看不出来 | 348 项 / 35 页（0.59 起 355 项 / 36 页） |

## 二十九、0.59.0 的复核：最初 13 条需求逐条对着实现点一遍

用户要求「回去看看我每一个输入是什么，以及你是否已经做完了」。这一节不是叙述，而是把 m00001 的 13 条基础需求
各自对着**真实运行中的实例（7787，0.58.0）**点一遍，附可复现命令。

| # | 需求 | 证据（对着 7787 实测） | 状态 |
| --- | --- | --- | --- |
| 1 | 提供商更换 | `GET /api/providers` → 2 个（`mock`、`open_ai`）；`PATCH /api/settings` 改默认 provider/model；会话级 `providerId/modelId` 覆盖 | 完成 |
| 2 | 工具调用 | `GET /api/tools` → 38 个（内置 + 插件 + MCP/远程动态源）；两阶段写文件、审批三态 | 完成 |
| 3 | 记忆 | `GET /api/memory` → 19 条；自动抽取按 4 轮/空闲 5 分钟/折叠触发；`upsert_memory_by_content` 合并（Dice ≥ 0.85） | 完成 |
| 4 | 时间感知 | `GET /api/sessions/{id}/system-prompt` 含时间说明 6405 字符；`<runtime_state>` 每轮注入最后一条用户消息 | 完成 |
| 5 | Token 速度 | `GET /api/stats?days=7` → `avgTokensPerSec 153.34` | 完成 |
| 6 | 消费 Token | 同上：`promptTokens 803305 / completionTokens` 见 `byModel`；`costUsd` 与预算告警 | 完成 |
| 7 | 缓存 Token 查看 + 命中率 | 同上：`cachedTokens 635392`、`cacheHitRate 0.791`；另有 `lifetime` 累计 | 完成 |
| 8 | 人设 | `GET /api/personas` → 2 个；可在对话页切换并落库 | 完成 |
| 9 | billion-context 式上下文管理 | `GET /api/sessions/{id}/context` → `tokens.total 5268 / 0.53%`、`autoCompact {threshold 0.72, keepRecent 12}`；`POST /api/sessions/{id}/compact`、`/context/decompress`、`/context/search`、`/blocks` | 完成 |
| 10 | 会话管理 | `GET /api/sessions` → 8 个；标题/归档/置顶/删除/导出（inbox 与 bundles 见 API.md） | 完成 |
| 11 | 插件加载（一切皆插件，wasm） | `GET /api/plugins` → `hello loaded 2 tools`；页面动作 `POST /api/plugins/hello/pages/overview/actions/hello_greet` 实测返回 `你好，世界！` | 完成 |
| 12 | 一套代码跨平台 | `target/x86_64-pc-windows-gnu/release/lumen.exe` 48,008,192 B（`PE32+ x86-64`）；CI 的 windows job 每次真跑 clippy 与测试 | 完成 |
| 13 | 前端好看、简洁、大气 | `/plugins`、`/models`、`/traces`、`/logs`（0.59）等页面；e2e 覆盖 36 页（含三档窄屏） | 完成 |

结论：13 条全部落地并有真实证据，没有一条停在「设计稿」。仍未做的是**加值项**（不是原始需求的缩减）：
Windows 真机跑测、崩溃栈符号化（release `strip = true` 只剩地址）。~~`scope=always` 对页面动作只忽略 + warn~~ —— 0.75.0 起改为强校验 400。

## 三十、0.59.0 的复核（跨插件日志 + 远程体检）

| 事 | 证据 | 结论 |
| --- | --- | --- |
| 跨插件日志聚合 | `/api/plugins/logs` 返回 `items/levels/plugins/hasMore`；实测 4 条跨插件样本里 `alpha`/`beta` 同毫秒两条按 `id` 降序、`beta` 因 `error` 在 tally 里排第一 | 完成 |
| 三个查询口径不混 | `plugins` tally 吃时间窗+阈值+集合；`levels` 不吃阈值；明细吃全部并走游标 | 完成（四条口径各钉一个单测） |
| 聚合页 `/logs` | e2e 六条断言（侧栏高亮、四张计数卡、等级五档 chip、时间四档 chip、表或空态、无 console 错误） | 完成 |
| `doctor --remote` | `来源：http://127.0.0.1:7787（远程宿主）`、401/连不上/非 200/非报告四种文案、与 `--fix` 互斥退出码 2、smoke 两项 | 完成 |
| 不做的事 | 服务端全文搜索、给聚合页返回 `total`、未知插件 404、远程 `--fix`（要写被独占的数据目录） | 记为设计边界 |

基线：`cargo test --workspace` **759 passed**、release smoke **379 项**、release e2e **355 项 / 36 页**、openapi **220 ops / 180 paths**。

## 三十一、0.59.0 真机回看（不是只有单元测试绿）

用户反复要求「回去看看我每一个输入是什么，以及你是否已经做完了」。这一节是对**正在跑的 7787（0.59.0）**做一次真实回路，而不是读代码。

| 动作 | 命令 / 观测 | 结果 |
| --- | --- | --- |
| 真实上游一轮 | `POST /api/sessions/s_d923d6af…/messages`（provider `prov_673cccce7c87414b822d081f218aad64`） | **上游侧 503**：`订阅路由候选被熔断保护拦截 … 商家近期连续失败`（request_id `202612011035511016…`）。三条重试同一结果 |
| 错误面是否诚实 | `GET /api/sessions/s_d923d6af…/messages` | assistant 消息 `status: "error"`、`parts: []`、`error` 是上游原文（含 request_id），**没有**伪造一段助手文本；会话 stats `requests: 0`（失败不计费） |
| mock 回路（工具调用） | 同一会话带 `providerId: prov_mock` 发「用 time_now 看现在几点」 | tool 消息 `[time_now 结果] 当前时间：2026-12-01 18:44:53（星期二，UTC+08:00）…`，随后 assistant 复述结果 |
| 缓存命中 | 该轮 `usage` 事件 | `promptTokens 5349 / cachedTokens 5225` → **97.7%**；`tokensPerSec 357.0`；第二轮累计 `promptTokens 10904 / cachedTokens 5225` |
| 审计与插件页动作 | `GET /api/audit?limit=3` | 第一条 `kind: tool`、`subject: "hello:hello_greet"`、`note: "插件页面动作：overview"`、`metaView.pluginId: "hello"`、`metaView.source: "page"` |

结论：**上游不可用不等于系统不能用**——责任边界被如实呈现（谁的错、什么码、能不能重试），而本地回路（工具 → 消息 → 用量 → 审计）是通的。

同时这一轮暴露一个值得记下的运维事实：a6 的「订阅路由熔断」是**平台侧**的冷却，重试间隔 45 秒连续三次都没恢复。它不属于我们的重试/熔断逻辑（我们的熔断只在「同一模型连续失败 3 次」时按 30 秒冷却，且错误文案会写「已熔断」），所以不要把它误判成自家 bug。
## 三十二、0.60.0 的复核（日志搜索 + 体检监视）

| 事 | 证据 | 结论 |
| --- | --- | --- |
| 搜索按字面 | `?search=%25` 一条不命中（`%` 被转义）；`like_pattern` 单遍转义 `\ % _` | 完成 |
| 截断按字符 | 201 个汉字截成 200（`&s[..200]` 会切碎汉字 panic）；响应回显真正生效的词 + `searchTruncated` | 完成 |
| 三个口径继续不混 | `levels` **不吃** search（否则搜不存在的词会把四张卡一起打成 0，「真没日志」与「都被筛掉」就分不开）；`plugins` tally **吃**；`total` 吃 | 完成 |
| 为什么不用 FTS5 | release 实测 128000 行：单插件明细 0.93ms、聚合全窗 76.6ms、近 1 天 18.1ms、tally 50.4ms | 记为设计边界（真成瓶颈再上 trigram） |
| 页面搜索框 | e2e 三条新断言（框在、`?q=error` 进地址栏、清空按钮出现）；防抖 250ms、回车立即、`replaceState` 不堆历史 | 完成 |
| `doctor --watch` | 首轮整表 + 「之后只打印变化」；无变化一行 `… HH:MM:SS 无变化（ok 9 · warn 1）`；变化逐项 `↑/↓/±`；fail 抬退出码但继续 | 完成 |
| 互斥 | `--watch` 与 `--json`、`--fix` 互斥，`--interval` 5–3600 越界，全部在碰数据目录之前退出码 2 | 完成 |

基线：`cargo test --workspace` **770 passed**、release smoke **388 项**、release e2e **358 项 / 36 页**、openapi **220 ops / 180 paths**。

**已知边界**（子代理如实报告、我采纳）：单插件日志卡（`PluginLogs.tsx`）没有搜索框——它不在本切片白名单里；聚合页搜索是 ASCII 折叠（`Ä/ä`、`İ/i` 不折叠，中文无大小写所以够用）；聚合端点三次查询是串行 `await`，最坏是三者相加。
## 三十三、0.61.0 的复核（搜索补齐 + 安静监视）

| 事 | 证据 | 结论 |
| --- | --- | --- |
| 单插件日志卡也有搜索 | e2e 三条新断言（框在、`?logSearch=kv` 进地址栏、清空按钮出现）；后端 `?search=` 早就有，这一轮补的是入口 | 完成 |
| 聚合页不再手拼 URL | `LogsPage.tsx` 删掉本地 `demoSearch`/`aggregatePage`，统一走 `api.aggregateLogs`；构建产物里 `plugins/logs?` 手拼串计数 0 | 完成 |
| 两处 URL 键分开 | `/logs` 用 `?q=`、插件详情用 `?logSearch=`——插件详情页会把整个 query 原样带给别的 tab，共用会互相覆盖 | 记为设计选择 |
| `--only-changes` | 真跑 3 轮：首轮整表，后两轮零输出；`warn→ok` 打 `↑ HH:MM:SS 变好：1 项`，`ok→warn` 打 `↓` | 完成 |
| `--fail-only` | `ok→warn` 静默、`warn→fail` 逐项；`fail` 说明变化也逐项；`fail` 消失逐项（fail 计数变了） | 完成 |
| 静默不等于成功 | 只改说明时零输出但退出码仍 1——过滤只影响打印，不动退出码 | 完成（最硬的一条证据） |
| 互斥与前置校验 | `--only-changes` 无 `--watch` → 2；`--fail-only --json` → 2；都在碰数据目录之前 | 完成 |

基线：`cargo test --workspace` **777 passed**、release smoke **392 项**、release e2e **361 项 / 36 页**。

**已知边界**：`--fail-only` 下「fail 变好」是静默的（它盯的是「现在有没有 fail」，不是「fail 什么时候好的」）；`Removed{level:Fail}` 也放行，因为 fail 计数确实变了。

## 三十四、0.62.0 的复核

| 这一轮做了什么 | 证据 |
|---|---|
| 日志导出（CSV / JSON） | `GET /api/plugins/logs/export`：CSV 带 UTF-8 BOM + CRLF + RFC4180 转义，首行表头 `at,plugin,level,session,message`；5000 行上限、超了带 `x-lumen-truncated: 1`；文件名 `lumen-plugin-logs-<UTC 日期>.csv` |
| 导出不接游标 | `beforeId` 收下但不理（导出的是「当前筛选下最新的一批」），页面「加载更早」仍走列表端点 |
| 页面按钮 | 筛选条右侧 `log-filters-extra` 槽里「导出 CSV / 导出 JSON」，走 `aggregateLogsExportUrl()` 直接下载，e2e 断文件名 |
| 两页共用筛选器 | `web/src/pages/plugins/LogFilters.tsx`；两页类名 / `aria-label` / URL 键 / `data-active` 写法逐项保留 |
| 我在子代理之外补的 | openapi 登记 + 计数（221 ops / 181 paths）、两条 e2e 下载断言、README/engineering/audit 计数、本节 |

## 三十五、0.63.0 的复核

| 这一轮做了什么 | 证据 |
|---|---|
| CLI 对等物 `lumen plugin logs-export` | 与 `logs <id>` 平级（跨插件导出的语义），参数 `--format/--out/--level/--since/--until/--plugin/--search/--limit`；打后端同一套筛选，CSV 与 HTTP 导出逐字对齐（BOM、表头、CRLF、RFC4180） |
| 三种退出码分得清 | `0` 成功（含「截断但文件写全」）、`2` 参数写错、`1` 运行出错；截断提示只走 stderr，stdout 字节干净（`--out -` 可直接重定向） |
| 插件详情页的日志卡也能导出 | 同一套 `.log-filters-extra` / `.logs-export` 类名与 `data-format`；URL 带 `plugin=<当前插件>`、不带会话与游标（后端本来就没有会话维度） |
| 我补的 | 两条 e2e 断言（卡上有两个按钮、点 CSV 触发 `lumen-plugin-logs-<日期>.csv` 下载）、README/engineering/audit 计数、本节 |

## 三十六、0.64.0 的复核

| 这一轮做了什么 | 证据 |
|---|---|
| `doctor` 能把告警推出去 | `--webhook <url>`（只配 `--watch` 用）：默认只推「变差」——`Worse` 与「fail 项整个消失」，`--webhook-all` 才推任意变化；载荷 `{kind:"lumen.doctor",at,source,summary,changes,report}`；发送失败只 warn、不打断监视、不改退出码 |
| 推送脱敏 | URL 只留 `scheme://host[:port]/path`，query 与 `user:pass@` 都剥掉；只收 `http(s)`，`ftp://` 退出码 2；smoke 里 `grep -c s3cr3t` 为 0 |
| 导出的口径可对账 | HTTP `?meta=1` 只加 `x-lumen-meta-sha256`（口径 JSON 的 sha256，不是 CSV 正文哈希）；`?meta=1&format=json` → 400 |
| CLI 旁挂元数据 | `--meta`（不带值 → `<out 去扩展名>.meta.json`）、`--meta <path>`、`--meta <目录>`；内容是 `kind/version/exportedAt/format/filters/count/hasMore/file{name,bytes,sha256}`；写顺序「导出 → 回读算 hash → meta」，meta 写失败退出码 1 但不删导出文件 |
| 我补的 | 修掉两个版本 `parse_meta_flag`/`meta` 字段的重复定义、`sha256_hex` 导入、README/engineering/audit 计数、本节 |

## 三十七、0.65.0 的复核

| 这一轮做了什么 | 证据 |
|---|---|
| 一次导出完整历史 | CLI `--all`（别名 `--full`）：一窗一份 `<主干>-partNN.csv`，每份自带 BOM + 表头、可单独用 Excel 打开；单窗时仍写 `--out` 原路径（与不开 `--all` 逐字节一致） |
| `until` 的真实语义 | 它是**闭区间**（`FILTER_WHERE` 里 `at <= ?4`），不是我最初以为的严格小于；所以分窗按 `(at, id)` 去重，且「先去重再截断」才能做出 3+3+1 而不是 3+2+2 |
| 停下来的三种理由 | `--max-pages 40`、`--max-rows 200000`、`Stuck`（同一毫秒超过单窗上限）；都退出码 0、文件全留，并给出**可续导的 `--until`**（切在整毫秒给前一毫秒 `…999Z`，切在毫秒中间给该毫秒并明说会重） |
| 页面上的续导引导 | `/logs` 页 `hasMore` 为真时出现引导条：写明「更早的还没加载」、给出 `?until=<最早 at>`、可复制的 `lumen plugin logs-export --until …` 命令（只带当前真正设过的筛选）；复制被拒时选中并提示手动复制 |
| 文档回声对齐 | 12 份停在 11-28/11-30 的特性文档补到今天：`plugin-ecosystem/capability-grants/hooks/page-actions/command-args/config-history-sync/state-sync/trust-rotation`、`approval-ledger`、`interaction`、`overview-details`、`features/README.md`；每条符号都有「出处文件:行」对照，9 条没敢写的也列了原因 |
| 顺手修掉的矛盾 | `docs/features/README.md` 里「`SCHEMA_VERSION` 当前为 7」改为 11，并补齐 v6–v11 的一行说明 |

## 三十八、0.66.0 的复核

这一版只有两件事：把审批收件箱的「一条一条点」变成「勾一批」，把 doctor 的推送从「每轮都推」变成「该推才推」。

| 需求 | 落地 |
| --- | --- |
| 批量裁决的入口 | `POST /api/approvals/resolve-batch`（`ids` ≤ 200、保序去重、§`decision`/`scope`/`note` 与单条同词表）。逐条复用单条的 `resolve_one`，**HTTP 固定 200**：一条过期不该把同批另外 19 条的成功一起吞掉 |
| 为什么不是 207 | 207 要客户端区分「部分成功」，但这里每条结果本来就在 `results[]` 里带 `ok`/`code`；再叠一层状态码只会让调用方写两条分支。`summary.byCode` 四桶恒在，界面按 `id` 合并 |
| 请求本身不合法才 4xx | 空 `ids`、超过 200 条、`note` 配 `allow`、`scope=always` 且批次含 `pa_`——四种都在进循环前返回，令牌不会被误消费 |
| 页面动作的 `always` | 当时：单条入口「warn + 按 once」、批量入口 400。0.75.0 起两边都是 **400 且不消费令牌**（校验在取令牌之前），文案点明「页面动作没有回合上下文，always 落不到任何可复用的授权上」——批量的用户预期是「这一批都放行到以后」，而页面动作根本没有「以后」 |
| 收件箱的勾选 UI | 表头「全选」只勾**现在还能裁决**的行（过期/已处理不参选）；批量条只在有勾选时出现，成功后失败的那几条继续留在勾选里，并用 `byCode` 说清「已过期 1 条、已处理 2 条」 |
| doctor 推送去抖 | `--webhook-repeat <N>`：key 是 `(id, kind, level)`，本轮出现就 +1、没出现就清零；`1` = 要先恢复再变差才会再推，`N>1` = 连续 N 轮后第 N+1 轮再提醒一次 |
| doctor 推送合并 | `--webhook-min-interval <SECS>`：间隔内被压住的变化不丢，同 key 保留最新一条并进下一次推送，stderr 明说「已合并到下一次推送」；`last_sent` 记**尝试**时刻，坏端点不会每轮挨一遍 |
| 参数边界 | 两个参数都只在 `--watch` 下、都必须配 `--webhook`，区间 0–3600；缺省 0 时行为与此前逐字相同（原 4 条推送断言原样通过） |
| e2e 的一个坑 | 在页面里发那次「空 ids 必然 400」的请求，会给 Chromium 留下一条 `Failed to load resource`，把最后那道「无 console / 异常」门禁挂掉；改成从 Node 侧发，既验了契约又不污染控制台 |
| 顺带修的 | `scripts/e2e-web.sh` 把 Chromium 库目录写死在 `/tmp/lumen-browser.JMKYfy`（已被清），现在按 `LUMEN_CHROME_LIBS` → `/tmp` 旧解包 → `safefusion-rs` 缓存目录的顺序找，找不到就明说 |

证据：`cargo test --workspace` 814 passed、release smoke **434/434**、release e2e **369/369 @ 36 页**、openapi 222 ops / 182 paths、clippy `-D warnings`（含 windows `--all-targets`）与 `tsc`/`pnpm build` 全绿；tag `v0.66.0-c43`。

## 三十九、Round 61 逐条回看：用户的每一个输入，现在是什么状态

这一节不是新功能，是**回到最初**核对一遍「你说过的每件事，现在能不能跑」。每条都给可复现的证据命令，不给形容词。

| 你的输入 | 状态 | 现在的证据 |
| --- | --- | --- |
| 提供商更换 + 拉模型列表再选（m00001 / m03466） | 已交付 | `POST /api/providers/{id}/discover-models`（a6 实测 176 个模型）；`web/src/components/settings/ProvidersSettings.tsx` 的「拉取模型列表」勾选面板 |
| 工具调用 | 已交付 | `curl /api/tools` → **38 个**工具（fs/shell/web/knowledge/memory/todo/context/time/session/media/decision/skill） |
| 记忆（被动注入 + 主动保存） | 已交付 | 抽取节奏 `memory_due`（每 4 轮 / 空闲 300 s / 折叠时）；写入 `upsert_memory_by_content`（`content_key` 命中 + Dice ≥ 0.85 合并） |
| 时间感知 | 已交付 | `time_now` 工具 + `<runtime_state>` 里的当前时间；`AppSettings.time_awareness` 可关 |
| Token 速度 | 已交付 | `/api/stats` 实测 `avgTokensPerSec 154.77` |
| Token 消费与成本 | 已交付 | `usage_events` 表按步落库；`/api/stats` 的 `byModel` 有 `promptTokens 797,984 / cachedTokens 635,392 / costUsd 0.194` |
| 缓存 Token 与命中率（含「总的平均」） | 已交付 | `/api/stats` 的 `lifetime`（全生命周期累计）+ 统计页 `CacheLifetimeCard`；实测 `requests 35 · cacheHitRate 0.787` |
| 人设 | 已交付 | `/api/personas` 现存 2 条；`Persona` 含 `allowed_tools`/`approval`/`memory_scope`/`auto_compact` |
| billion-context 式上下文管理 | 已交付 | `context_status` / `context_compress` / 折叠块 + 记忆摘要进 `<runtime_state>`（稳定段字节不变，Anthropic 三断点） |
| 会话管理 | 已交付 | `/api/sessions` 现存 9 条；建/改/删/分叉/置顶/搜索/trace |
| 一切皆插件的 wasm 插件 | 已交付 | wasmi 2 纯解释器 + `lumen.host_call` ABI；`/api/plugins` 现存 1 个（示例）；38 个工具里有插件工具 |
| 一套代码编 Linux + Windows | 已交付 | `scripts/cross-windows.sh`（x86_64-pc-windows-gnu）产出 `lumen.exe`；CI 的 `check · windows-latest` 每轮必跑 |
| Skills 与 Skills 自我管理工具（m04015） | 已交付 | `skill_list` / `skill_read` / `skill_write` / `skill_delete` 四个工具 + `/skills` 页；`/api/skills` 现存 1 个 |
| 仿 AstrBot 的模型选择界面 + One-shot 决策 / 音乐 / 视频模型（m04102） | 已交付 | `/models` 页 + `CapabilitySettings` 六槽 + `ProviderKind::Jev` + `decision_ask` / `music_generate` / `video_generate` |
| 兼容 OpenAI API 的生成模型 + MiniMax H3 图片音频视频（m04836） | 已交付 | `crates/lumen-llm/src/media.rs:211 enum GenProtocol{OpenAi,MiniMax,Suno,Veo,Kling}` + `image_generate`/`audio_generate` |
| 技能加载不走审批（m04836） | 已交付 | `crates/lumen-tools/src/skill_tools.rs:585` 起四个测试钉住 `write/delete` 的 `dangerous == false` |
| 网络访问必须处理代理（m04949） | 已交付 | `crates/lumen-llm/src/net.rs`（显式 `no_proxy()`）+ 设置页「网络与代理」+ `POST /api/network/test` |
| 参考 AstrBot 管理模式 + DSH 插件逻辑，长程自主发现（m05260） | 进行中（每轮一版） | 0.12.1→0.67.0 共 39 个版本，每版一个可验收切口；见第七节起的逐轮表 |
| 不要都自己干，多用子代理（m06206） | 遵守 | 0.49.0 起每轮至少两个 flash 子代理并行；本轮 `presets-store-api` + `presets-ui` |
| 多监控磁盘，target ≤ 32 G（goal rev9） | 遵守 | 本轮 56 G → `cargo clean --profile dev`（清 36.8 GiB / 66,828 文件）→ **14 G** |
| 别用 GPT，但要用 Agent（m04459） | 遵守 | 子代理一律 `a6/deepseek-v4.1-flash-1017` |
| 文档别落后于代码（m11486） | 已修 | 12 份特性文档补齐回声；每版更新 README / engineering / audit 计数 |

**这一节里真正还算「没做」的，只剩三条**（都不影响上面任何一条能用）：

1. **页面动作与工具审批的存储尚未合一**（语义已基本对齐）：0.66.0 起有统一收件箱、统一 resolve、批量裁决与 `note` 透传，0.75.0 起 `scope=always` 对页面动作也是同一条强校验；仍不同的是**存储**——页面令牌在进程内 `HashMap`（TTL 120 s），工具审批在 SQLite 的 `ApprovalHub`（TTL 600 s、5 分钟墓碑），因为页面动作没有「会话 + 回合」这个索引键。
2. **Windows 只有交叉编译 + 单元测试，没有真机跑测**：`create_new` + 心跳仍有窄竞态（要 `CreateMutexW`/`LockFileEx` 才能对称解决）。
3. ~~**多进程共享同一 `--data-dir`**~~：已收口。`lumen.lock` 是强制的（第二个进程退出码 3，`scripts/smoke.sh` 有断言），双计只能靠显式 `LUMEN_ALLOW_MULTI=1` 旁路换来的；锁在 NFS/CIFS 上的语义仍不保证。

## 四十、0.67.0 的复核：会话预设（Agent Preset）

**这版解决什么**：「同一套模型 + 人设 + 工具白名单 + 提示词模板 + 工作区，每次开新会话都要重配一遍」。AstrBot 的答案是「人格」加「配置模板」，DSH 的答案是 agent preset 把 prompt / 工具 / 模型组合成可选项。Lumen 的人格里已经有 `allowed_tools`、`approval`、`memory_scope`、`auto_compact`、`provider_id`/`model_id`，所以这一版不用给 agent crate 加分支：**把预设物化成一条人格，再把会话指过去**。

- 迁移 v12 建 `agent_presets`（`name TEXT NOT NULL UNIQUE`、`allowed_tools` 存 JSON、枚举存 `as_str()`、布尔存 0/1），`SCHEMA_VERSION = 12`；
- 6 条路由：`GET/POST /api/presets`、`GET/PATCH/DELETE /api/presets/{id}`、`POST /api/sessions/{id}/preset`；重名 409，未知 `prompt_template` 只提示不报错（模板是灰度实验，名字可能来自别的机器）；
- 套用规则 5 条：物化/刷新 `persona_id = "preset:<id>"`、会话 `provider/model/workspace` 只在预设非空时覆盖、写 `meta.presetId`/`meta.presetAppliedAt`（还顺带写 `meta.promptTemplate` 给前端显示）、notice 按**真实差额**拼、任一实体缺失 404；
- 前端：设置页新 Tab「会话预设」（列表 + 同页表单，无模态）、聊天页会话头「套用预设」浮层 + `预设 · <名字>` 徽标、`?tab=presets` 深链。

**没有做的（诚实列）**：
1. **删预设不级联**：会话仍指向 `preset:<id>` 人格（那是历史事实，人不该因为删了模版就变回默认人格）；要换回去得在会话上换 persona。
2. **`allowed_tools` 不校验工具是否存在**：预设可能来自别的机器、插件可能没装，校验存在性会让跨机同步的预设装不上。
3. **`prompt_template` 不做白名单**：同上，只在 notice 里提示「本机未知」。
4. **预设还不是「新建会话时」的选择器**：现在只能在已有会话上套用；建会话时的预设下拉是下一版的事。

基线：`cargo test --workspace` **830 passed**、release smoke **477/477**、release e2e **461/461 @ 40 页**、openapi **228 ops / 185 paths**、clippy `-D warnings` 与 `fmt` 全绿；release 46,748,216 B。

### 0.68.0 的更正：第三条缺口其实已经收口了

第三十九节我把「页面动作与工具审批语义未完全合一」列成缺口，这次回去读代码，**这条结论不成立**，得改：

- `crates/lumen-api/src/routes/approvals.rs:369 async fn resolve_one` 是唯一的裁决入口：`is_page_action_id(id)` 为真就走 `resolve_page_action(...PageOrigin::Unified)`，否则走 `state.agent.approvals.resolve_outcome`。**同一个 dispatcher、同一套 `gone`/`unknown` 语义、同一本审计账本**。
- 页面动作那条分支里唯一的特殊处理是 `scope == Always` 被按 `once` 处理并留一条 `tracing::warn!`（`approvals.rs:377-382`）。这不是缺陷：页面动作的令牌绑的是一次页面点击，没有「这个页面动作以后都放行」这种东西可放行。
- `crates/lumen-api/src/routes/plugins.rs:2239 resolve_page_action` 与工具审批的 `ApprovalHub` 差别只有**存储**：页面令牌在进程内 `HashMap`（TTL 120 秒、重启即失效），工具审批在 `ApprovalHub` 的内存表里。这是刻意的：页面令牌是一次性、短命、不该落库的东西。

所以真正剩下的缺口只有两条：

1. **Windows 只有交叉编译 + CI 的 `check · windows-latest`，没有真机跑测**；锁在 Windows 上仍是 `create_new` + 心跳，`create_new` 与写 JSON 之间有窄窗口（要 `CreateMutexW`/`LockFileEx` 才能对称解决）。
2. ~~**多进程共享同一 `--data-dir`**~~：已收口（同上，`lumen.lock` 强制独占）；NFS/CIFS 语义仍不保证。

（保留这句给下一轮的自己：**先读代码再下结论**。上一节的三条里有一条是我凭印象写的。）

## 四十、0.68.0 的复核（预设生命周期）

用户的要求是「预设得能在新建会话那一步就选上，还得能复制、导出、导入」——这一版把它做全了，
而**没有**再多加一层抽象：预设仍是数据（`agent_presets` 表），套用仍只走一个写入点。

- **一个写入点**：`crates/lumen-api/src/routes/presets.rs:465 apply_preset_to_session`。旧入口
  `POST /api/sessions/{id}/preset` 与新入口 `POST /api/sessions`（带 `presetId`）都只是取实体、
  取会话，然后调它；notice 文案、`persona_from_preset`、`meta` 写入三处逻辑只有一份。
- **新入口的顺序是刻意的**：先查预设（不存在 404，**不建半成品会话**）→ 建会话 → 套用 → 把
  body 里显式的 `providerId/modelId/workspaceDir` 还原回去。显式值永远赢，预设只填空白。
- **复制 / 导出 / 导入**：`POST /api/presets/{id}/duplicate`（「原名 副本」「副本 N」…，
  撞唯一键换编号，试满 20 次报 409）、`GET /api/presets/{id}/export`（`lumen-preset/1` +
  `content-disposition`，**不带 id 与时间戳**，换台机器导入就是新预设）、`POST /api/presets/import`
  （格式不符 400、重名默认 409、`renameOnConflict` 为真才改名）。导入一律重新校验，伪造的
  `id`/`createdAt` 被 serde 丢弃。
- **前端**：「新建对话」变成浮层（先填标题、先挑预设），设置页每行加「复制」「导出」、面板顶部
  加「导入预设…」。三个新接口在 mock 层也实现了，演示模式不发请求。
- **验收**：`cargo test --workspace` 823 passed、release smoke **468/468**、release e2e
  **417/417 @ 39 页**、openapi **231 ops / 188 paths**、clippy `-D warnings` 与 `fmt` 全绿。

这一版修正了上一节的一条判断偏差：新建会话入口原先只能「先建再套」，等于把「选预设」推到第二轮
操作；现在第一步就能选，且失败时不会留下没套上的空会话。

## 四十一、0.69.0 的复核（预设的技能白名单）

「一切皆插件」的另一半是「插件/技能要能被按会话收口」——AstrBot 的启用/禁用管理落到 Lumen 就是
预设带一份**技能白名单**：只允许某几套做法参与这一轮的提示与调用。

- **落在哪**：预设的 `skills`（`agent_presets.skills`，迁移 v13，JSON 文本），套用时写进
  `session.meta.skills`；`[]` 表示不限，重新套用空数组会把键**移除**（可回退，不留空壳）。
- **收口三处**：`skill_list` 只列白名单内（`display.total` 是全量、`matched` 是过滤后，两个数都对
  得上）；`skill_read`/`skill_write`/`skill_delete` 碰白名单外一律拒（`Error::bad_request`，
  工具层照既有契约返回 200 + `isError`）；`render_skills` 按白名单过滤，且这段落进
  `<runtime_state>`（system 仍然字节稳定）。
- **校验**：名字沿用技能库规则（小写字母/数字/连字符/下划线，最长 64），去重保序、上限 32；
  create / update / import 三条路径共用同一个 `validated_skills`。白名单里写不存在的名字**允许落库**
  （只影响过滤，不阻断套用），文档写明。
- **格式不变**：`lumen-preset/1` 只多一个可选 `skills`，老导出文件导入即 `[]`。
- **验收**：`cargo test --workspace` 827 passed、release smoke **473/473**、release e2e
  **430/430 @ 39 页**、clippy `-D warnings` 与 `fmt` 全绿；release 46,931,896 B；7787 已重启。

这一版也顺手补了 e2e 的一处真实缺陷：`settings-preset-lifecycle` 的 `after` 没解构 `seed`，
新断言一跑就 `seed is not defined`——这类「接线漏了一个参数」只有真跑才看得见。

## 四十二、0.70.0 的复核（会话自己开关技能）

0.69.0 让预设能带白名单，这一版把开关放到**会话头**：不套预设也能即时收口，且和预设写同一个键。

- **接口就一处**：`PATCH /api/sessions/{id}` 加 `skills?: string[]`。非空写 `meta.skills`，
  `[]` **移除键**（= 不限），字段缺省则保持原值。校验收口在
  `crates/lumen-api/src/routes/skills_support.rs:20 validated_skills`，与预设共用一份（没有复制）。
- **语义**：预设套用与会话 PATCH 都写同一个键，**后写覆盖先写**（整键替换，不合并），文档写明。
  白名单允许写当前不存在的技能名——只影响过滤，不阻断保存。
- **前端**：会话头加 `button[data-session-skills]`（「技能 N 项 / 技能不限」），浮层里逐个
  `input[data-session-skill="<name>"]`；保存后 `onSession(updated)` 刷新，失败留在浮层显示原文。
  窄屏（390×844）浮层改 `position: fixed` 贴视口右缘（实测 58→378，`scrollWidth == 390`，不溢出）。
- **顺手修的两处测试债**：①`chat-presets` 的 `.toast` 断言原来拿「徽标出现」当「响应到了」，
  脏会话（已带 `meta.presetId`）必误报，改成等 toast 里真出现「套用」；
  ②`panic_records_a_short_stack` 钉「栈里必须有测试函数名」，在 rustc 1.100 下 8 帧预算被
  `capture_stack` 与短回溯垫满而稳定失败——改为断言「非空、≤8 帧、每帧 ≤220 字符」，
  帧内容属诊断信息不作契约。
- **验收**：`cargo test --workspace` **830 passed**、release smoke **477/477**、release e2e
  **461/461 @ 40 页**、clippy `-D warnings` 与 `fmt` 全绿；release 46,972,344 B；7787 已重启。
- **交付后的一处红**：`check · windows-latest` 挂了上面那条重写过的栈断言——真实帧名在 Windows
  上比 Linux 长得多，第一次把「每帧 ≤ 220 字符」踩到，实际 221（`capture_stack` 裁断时补了一个
  `…`）。上限改成「预算 + 1 个字符」并把 tag `v0.70.0-g47` 重新指向修复提交，重推后 CI 七 job
  与 Release 全绿。教训写在测试注释里：**裁断产生的省略号也占一个字符**。

## 四十三、0.71.0 的复核（套用前先看差异）

预设从 0.67 起就是「一根管子」：算与写混在 `apply_preset_to_session` 里。这一版把它拆成
「先算一遍给你看（dry-run）」+「确认后才写」，前端因此能给出 before → after 的差异表。

- **一份逻辑两个出口**：`crates/lumen-api/src/routes/presets.rs:537 plan_preset_to_session`
  只算不写（只读 `store.get_persona`，`NotFound` 折成「将新建」），
  `:708 apply_preset_to_session` = plan → 物化人格 → 落库 → 同一句 notice；
  `:524 preset_notice` 是 notice 的唯一实现，`已套用` / `将套用` 只差前缀。用例
  `preview_notice_matches_apply_notice_verbatim` 逐字比对两者，改文案必须两处一起改。
- **预览真的不落库**：`GET /api/sessions/{id}/preset/{preset_id}/preview`（`:54` 注册）两次调用
  返回逐字段相同，会话与人格列表前后不变；`personaCreated` 只在「人格还不存在」时为真。
- **唯一的「变了却不进 notice」**：预设把技能白名单清空时 `changes.skills.after` 给 `null`
  （语义是「移除 `meta.skills` 键」），而 notice 为了与 0.69/0.70 逐字一致不追这一项——已写进
  `Change` 的文档注释与 `docs/API.md`。
- **前端**：点预设条目不再直接写会话，而是 `GET .../preview` → 弹窗
  `div[role=dialog][aria-label="套用预设预览"]` 列 `[data-preset-change]` 行 →
  点 `[data-preset-confirm]` 才 `POST .../preset`；加载态「正在算差异…」时确认按钮禁用，
  失败态只留「关闭」；窄屏（390×844）表格内部横向滚动、页面不溢出。
- **顺手修的两个坑**：①关弹窗后焦点回不到「套用预设」（`rAF` 与弹窗卸载时的「还焦点」互抢），
  改成渲染后由 `restoreFocus` 标记统一归还；②`chat-new-session-preset` 用 localStorage 定位
  「刚建的会话」会拿到别的组留下的会话，改成「创建前快照 + 集合差 + 预设 id 双重过滤」。
- **验收**：`cargo test --workspace` **832 passed**、release smoke **480/480**、release e2e
  **485/485 @ 43 页**、openapi **232 ops / 189 paths**、clippy `-D warnings` 与 `fmt` 全绿；
  release 47,030,456 B；7787 已重启为 0.71.0。

## 四十四、0.72.0 的复核（预设能撤销、导出能按会话收窄）

两件事都是「已经做了一半、另一半没露出来」的补齐：预设一直只进不退；导出一直接收
`since/until/level/plugin/search`，唯独缺会话——而 store 的单插件筛选**早就**有这一维。

- **撤销只回退一步**：真正套用成功时在 `meta.presetUndo` 留底（`before`/`after` 各七个字段：
  `personaId`/`providerId`/`modelId`/`workspaceDir`/`promptTemplate`/`skills`/`personaAllowedTools`），
  `POST /api/sessions/{id}/preset/undo` 按 `before` 还原再删快照。第二次套用直接覆盖 → 只留最近一步，
  文档写明「撤销只回到『无预设』，不回到上一个预设」。
- **冲突判定只认「这次真改过的格」**：`before != after` 的字段参与比对与还原，其它一律不碰；
  所以「只换模型的预设」之后手改工作区**不会**拦撤销。文案列出漂移字段（「模型、技能白名单」），
  `409 conflict`，改回即可重试。
- **预览与撤销共用一份 plan**：`plan_preset_to_session` 只算不写（快照也只写在 plan 的会话对象上，
  不落库），`apply_preset_to_session` 才是唯一写入口；`preset_notice` 是 notice 唯一实现，
  `已套用`/`将套用` 只差前缀，`preview_notice_matches_apply_notice_verbatim` 逐字钉住。
- **导出的会话维与列表同源**：`AggregateLogFilter` 加 `session_id`，`AGGREGATE_WHERE` 的 `?1` 让给会话、
  其余整体后移（与单插件 `FILTER_WHERE` 的 `?2` 对齐）；列表、导出、tally、四张等级卡**都吃**会话——
  它是「范围」不是「明细收窄」，不能出现「明细 1 条、卡片 2 条」。未知/已删会话**不 404**：
  日志是历史事实，按 `session_id = ?` 查不到就是 0 行。
- **参数名 `session` 而非 `sessionId`**（聚合族）与单插件族并存，超 64 字符 400 / 退出码 2 而不截断
  （截断会静默指向另一个合法会话）。`--all` 每窗每份都带，已在两窗真实文件上验过。
- **前端**：会话头多一个 `[data-preset-undo]`（仅快照存在时渲染）；插件卡的导出按钮把当前选中的会话
  一起带上，title 写明「含选中的会话 / 全部会话」。
- **e2e 三条自伤的教训**：①模块级 `pages` 数组里的 `after` 拿不到 `main` 里的 `args`，也不在
  `after` 的入参里——要用 `base` 得自己在 `before` 的返回值里带上；②判断「后端留底」时先读一次
  就断言太脆，改成重试并把真实错误（`ReferenceError` / 解析失败）带进 detail，才看得见是环境错
  还是逻辑错；③这套 e2e 每组 8~10 条断言，第一版报红只显示「读不到 meta」，两次盲修后才靠
  detail 定位——断言文案里必须带原始错误。
- **验收**：`cargo test --workspace` **841 passed**（+5 撤销用例、+2 会话筛选用例）、release smoke
  **486/486**、release e2e **495/495 @ 44 页**、openapi **233 ops / 190 paths**、clippy `-D warnings`
  与 `fmt` 全绿；release 47,060,024 B；7787 已重启为 0.72.0。

## 四十五、0.73.0 的复核（体检看引用，预设记用量）

这一轮是「回过头看每个输入」的直接结果——上一轮把缺口收窄到两条（Windows 真机、跨机数据目录），
这一轮补的是「跑到今天，库里那些引用还对不对」与「哪几套预设是真在用的」。

- **两条体检项**（`GET /api/doctor` 与 `lumen doctor` 共 10 → 12 项）：`sessions.preset-missing`、
  `sessions.skill-missing`。判据是**悬空引用的会话数**：1–4 个 `warn`、≥5 个 `fail`；`detail` 按目标
  （`presetId` / 技能名）聚合并取前 5，重名时用 id 后 6 位区分，名字只从会话侧 `meta.presetName` 读。
  两条都标 `fixable: false`，`--fix` 打印「跳过（需人工确认）：…」而**不动会话一字节**——改哪边由人定。
  一次 `SELECT id, meta FROM sessions` 全表读（含归档与队友内部会话），1 万条悬空引用全流程 42–45 ms。
- **预设使用计数**（迁移 v14）：`use_count INTEGER NOT NULL DEFAULT 0`、`last_used_at TEXT`。只有**真正
  落库**的套用才 +1（`POST /sessions/{id}/preset` 与 `POST /sessions` 带 `presetId` 共用同一段
  `apply_preset_to_session`）；预览不增、撤销不回退、复制/导入从 0 起、`PATCH` 只刷 `updatedAt`。
  导出时这两个字段与 `id` / 时间戳一起被剥掉——导出的是「配方」，不是「历史」。
- **顺序回到名字升序**（重要取舍）：最初把列表按「用过优先」排，e2e 立刻抓到「第二次点同一行、
  结果点到邻居」——真实用户的手也会遇到同一件事（套用一次，表就重排）。于是 DB 顺序固定
  `ORDER BY name ASC, id ASC`，用量只作两列文字；「最近用过优先」留给**挑选场景**：「新建对话」
  的下拉在客户端按 `useCount` 排一次，管理表不动。
- **e2e 的两次定位事故**：①我手写的组用了 `expect:` 字段（这套脚本只认 `expression:`），
  于是 `Runtime.evaluate` 收到 `undefined` 直接抛「Invalid parameters」；②断言里拿
  `localeCompare('zh-Hans-CN')` 当 SQLite 的顺序——SQLite 是 UTF-8 字节序（「乙」<「甲」），
  换成默认 `sort()`（码点序）才对上。两条都是「想当然的等价」造成的假红。
- **验收**：`cargo test --workspace` **847 passed**（+3 撤销/排序口径改写、+3 会话引用体检、+3 预设计数）、
  release smoke **492/492**、release e2e **504/504 @ 45 页**、openapi **233 ops / 190 paths**、
  clippy `-D warnings` 与 `fmt` 全绿；release 47,230,264 B；7787 已重启为 0.73.0。

## 四十六、0.74.0 的复核（预设把技能一起带走）

上一轮刚量出 `sessions.skill-missing` 这条体检，这一轮直接把它的根因收掉：**白名单只存名字，
名字离开这台机器就是悬空指针**。

- **新格式 `lumen-preset/2`**：`GET /api/presets/{id}/export?withSkills=1` 在文件里多一个
  `skills: [{name, content}]`（`SKILL.md` **原文**，走 `read_raw` 而不是解析后的 `body` ——
  拼不回原文件的导出没有意义）；导出端找不到的名字进 `skillsOmitted`，**没有缺失就不出现这个键**，
  不让一个坏目录把整份配方变成 500。不带参数时 `/1` 的输出逐字节不变（有测试对比两次 GET 的正文）。
- **导入先技能、后预设**：`skillConflict` 三值 `rename`（缺省，试 `名字-2`…`名字-21`）/`skip`/
  `overwrite`；改名或跳过后 `preset.skills` **写回实际落地的名字**——只做一半就等于把
  `skill-missing` 从「导入前」搬到「导入后」。包里白名单外的条目与包内重名只计数
  （`skills.ignored`），不报错也不落地。
- **不回滚技能**：预设建失败（重名 409、校验 400）时不删刚写的技能。技能写入是幂等的独立资源，
  为一次失败的导入删掉用户原有技能更糟；反过来，重名 409 的判断被挪到**写技能之前**，
  注定失败的导入不在磁盘上留东西。校验顺序也因此变成「技能非法 400」先于「预设重名 409」。
- **界面**：预设带技能时，行内「导出」先弹一个自写的小浮层（勾选框默认勾上「连同 N 项技能一起导出」），
  空白名单维持一键直下；导入固定 `skillConflict: 'rename'`（分享过来先能用），结果 notice 里补
  「与 N 项技能（M 项重命名）」——后端 notice 只讲预设名，条数由前端按 `skills` 对象拼。
- **两处契约补正**（我做的）：`PresetImported.skills` 补上第六个计数 `ignored`；演示模式补齐与后端
  同构的校验（技能名规则、正文非空 400、白名单外/重复只计数），否则离线演示会「导入成功但技能缺正文」。
- **验收**：`cargo test --workspace` **853 passed**（+6 `preset_bundle`）、release smoke **497/497**、
  release e2e **523/523 @ 46 页**（新增「设置页·预设导出连技能」15 条）、openapi **233 ops / 190 paths**、
  clippy `-D warnings` 与 `fmt` 全绿；release 47,292,856 B；7787 已重启为 0.74.0。

## 四十七、0.75.0 的复核（三件收口）

这一轮没有新功能，全是**把「已知缺口」一条条划掉**——清单在 `docs/features/known-gaps.md`，改完的条目就地标注。

| 缺口 | 这轮怎么收的 | 证据 |
| --- | --- | --- |
| `scope=always` 对页面动作「警告后按 once 执行」 | 单条与批量入口**同一条强校验**：`pa_` + `always` → 400，文案 `页面动作的令牌是一次性的，不能 scope=always；请改用 scope=once（页面动作没有回合上下文，always 落不到任何可复用的授权上）`。校验在**取令牌之前**，被拒的请求不消费令牌——`resolve_page_action` 是「先摘掉再校验」，把判断挪到它前面是这段逻辑的全部要点 | `crates/lumen-api/src/routes/approvals.rs:380 reject_page_action_always`、`:406` 的前置判断；`crates/lumen-api/tests/page_action_scope.rs` 三个用例（always 被拒 → 同一令牌 once 仍成功且审计恰好 1 条） |
| doctor 的引用体检「报得出、救不回」 | 每项体检多了**可缺省**的 `remedy`（比 `hint` 严：只给真有一个「按一下就能收敛」的动作的项），目前只有两项会话引用体检在非 `ok` 时带；`lumen doctor --fix` 额外落 `exports/skills-missing.md`（会话 / 标题 / 缺失技能表 + 两条补救路线），同一天覆盖不堆文件、没有缺失项就不建也不删，写失败只 warn 不影响退出码 | `crates/lumen-api/src/routes/doctor.rs:1778 skill_remedy`、`:2109 write_missing_skills_md`；`crates/lumen-api/tests/doctor.rs` 新增 5 个（含表格转义与 dry-run 不落盘） |
| CLI `plugin hooks list` 只打名字与标签 | 直接读已解析清单，每个钩子三行：名字 + 中文标签、`类型 · 读 … · 写 …`（空列表不打）、`description`；`kind` 缺省显示「按钩子点默认」。同一份声明在插件页与终端看到的一样 | `crates/lumen-server/src/plugin_cli.rs::run_hooks_list`；用带两个钩子的临时清单实测输出 |
| 文档本身落后 | `docs/features/README.md` 的「`SCHEMA_VERSION` 当前为 11」改成 14（补 v12/v13/v14 的来源）；第二轮状态表里 H/D/F 还写着「后端完成 / 待写」改成已发布 tag；里程碑表补 **M70–M82**（0.62.0–0.74.0，每行一句「这版解决什么」）；`known-gaps.md` 头部版本与三档测试数字刷新；CLI `--help` 里「十项检查」改「十二项」 | 以上四处都是**能被用户直接读到的错误陈述**，不是风格问题 |

**数字**（0.75.0 当时）：`cargo test --workspace` **862 passed**、release smoke **522/522**、release e2e **523/523 @ 46 页**、clippy `-D warnings`/fmt/tsc/build 全绿；release 47,341,112 B；7787 已重启为 0.75.0。

**为什么三件一起做**：它们都是「小、独立、可验证」的收口项，且各自有一条文档在说谎；分开发三个 tag 只会让 CI 跑三遍、版本号跳三格，收益不变。真正的加值项（页面动作与工具审批**存储**合一、Windows 真机跑测）都需要动数据模型或换机器，留到专门的一轮。

## 四十八、0.76.0 的复核（两条硬缺口各啃一半）

上节说「真正剩的加值项」三条，这轮动第一与第三条。

| 缺口 | 这轮做到哪 | 证据 |
| --- | --- | --- |
| 页面动作与工具审批**存储**未合一 | 页面动作令牌**落库**（迁移 v15 `page_action_tokens`）：`pa_` 令牌 120 秒内**跨重启仍可确认**，「已裁决 / 已过期」成为库里的事实而不是内存标记。之前进程一重启，用户手上那个待确认动作就静默消失；再点确认只能得到 400，看起来像「这个功能坏了」 | `crates/lumen-store/src/migrate_v15.rs`、`crates/lumen-store/src/page_actions.rs`（`insert_page_action_token` 事务内先清 `expires_at <= now OR resolved_at IS NOT NULL`、`get_page_action_token` 不过滤、`resolve_page_action_token` 用 `WHERE resolved_at IS NULL` 做 CAS）、`crates/lumen-api/src/routes/plugins.rs:1979 page_actions_snapshot(state)`；新测试 `page_action_persistence.rs` 5 个（含**同 data-dir 关库重开**后仍能确认）、`page_actions_store.rs` 5 个；smoke 4 项（重启后 pending 仍在 / 重启后 confirm 200 / 再重启同令牌 410 / 改库造过期 → 410） |
| 崩溃栈符号化 | release 是 `strip = true`，抓到的是裸地址、ASLR 每次不同 → `addr2line` 无从下手。现在按 `/proc/self/maps` 里当前可执行文件的映射基址折成 `lumen+0x…`，并给一行 `addr2line -f -C -e <lumen> 0x…`。**顺带发现一个更硬的事实**：`Backtrace` 默认 `Display` 在 strip 后每帧只吐 `<unknown>`（连地址都没有），所以抓栈改成了 `{:#}` | `crates/lumen-plugins/src/host.rs:1556 exe_image`、`:1619 rewrite_addresses`、`:1661 symbol_hint`、`:1715 frame_text`（有符号名就只留名字）、`:1736 is_std_noise`（std 符号带 hash，`starts_with("std::panicking")` 早已失效）；`crates/lumen-server/src/doctor_cli.rs:1700` 只在真有崩溃时多打一行；release 实测输出 8 帧全是 `lumen+0x…` |
| Windows 真机跑测 | **没动**：需要一台 Windows 机器或自托管 runner，不是代码问题 | — |

**数字**：`cargo test --workspace` **878 passed**（+16）、release smoke **526/526**（+4）、release e2e **523/523 @ 46 页**（未加组，服务端行为对页面透明）、clippy `-D warnings`/fmt/tsc/build 全绿；release 47,478,200 B；7787 = 0.76.0。

**没做、也不打算现在做**：把页面令牌并进 `approval_events` 那张表。两者形状差得远（页面令牌带 `plugin/page/tool/args` 四元组和 120 秒 TTL，工具审批带 `callId`、600 秒 TTL 与 5 分钟墓碑），硬塞一张表会让收件箱查询长出一串 `CASE`；现在的两条表 + 同一个 resolve 入口更清楚。**「存储机理不同」不再等于「用户能看到两种行为」**——这正是上节把它列为缺口的原始含义，所以这条算收口。

## 四十九、0.77.0 的复核（技能自己「提」，人才能「采纳」）

这一轮动的是 m04015 里那句「后续还需要加入 Skills（以及 Skills 自我管理相关工具）」——
**注意「自我管理」四个字不是「让模型随便写库」**，而是让模型能把一条做过的事沉淀成可复用的做法，
并且**由人来决定它进不进技能库**。所以这一版的关键不是新工具，是**权力的边界**。

| 模型能做什么 | 模型不能做什么 | 为什么这样切 |
| --- | --- | --- |
| `skill_drafts` 看候选（只读）、`skill_draft` 写候选（落 `<data>/skill-drafts/<name>.md`）、`skill_search` 在正文里找现成技能 | 没有 `skill_promote`、没有 `skill_discard`，也没有任何工具能改「候选 → 技能库」这一步 | 技能是**提示词**：一段被注入进 system/`<runtime_state>` 的文本就是一次对模型的授权。让模型自己写进去，等于让它自己给自己加权限。采纳留在 `/skills` 页（或 `POST /api/skills/drafts/{name}/promote`），人看原文、点确认，和「页面动作的确认权只在宿主」是同一条原则 |

**这轮的实现取舍**

1. **候选不进库、不进 `SkillStore::list()`、不进 `<runtime_state>`、不占 `/api/skills` 的 root 统计**——
   它与技能库**平级**（`skill-drafts/`），一个名字一个平铺文件。理由：候选是「待 review 的原料」，
   一旦混进清单，模型就会把它当成已有能力去引用，而它还没被人看过。
2. **同名真技能已存在 → 409**，文案指向 `skill_write` / `/skills` 页：候选只用于「库里还没有的名字」。
   同名候选可以覆盖（草稿改是常态）。
3. **上限 200**，只在**新建**时判；覆盖已有候选不受限——否则改到第 201 版时用户会突然存不进去。
4. **采纳 = 渲染 + `save` + 删候选**（`promote_draft`），description 用候选的、正文原样、补 `enabled: true`
   与 `proposed-by`/`proposed-at`（可选 `source-session`）溯源：技能里要留下「这是谁、什么时候提的」。
5. **`skill_search` 保持 O(n) 读盘**，不引索引、不引分词。理由写在工具 description 里：
   名字/说明/正文的大小写不敏感子串，够用且没有依赖；技能库到几千个再谈索引。
6. **前端不做 Markdown 渲染**（`<pre>` 原样）：review 的对象就是**原文**，渲染反而让「它到底会注入什么」变糊。
   顺带修掉一个真 bug——采纳换的是同一技能的正文，编辑器 key 只跟名字走会留旧基线，
   人再点一次保存就把草稿盖回去；现在 key 带 `epoch` 重挂载。

**证据**

| 项 | 数字 / 位置 |
| --- | --- |
| 存储层 | `crates/lumen-store/src/skills.rs:442 MAX_DRAFTS`、`:534 list_drafts`（`proposed_at` 降序 + 同名升序，坏文件跳过）、`:572 save_draft`（tmp+rename 原子写）、`:634 promote_draft`（含 `overwrite`）；`crates/lumen-store/tests/skills_drafts.rs` 13 个 |
| HTTP | `crates/lumen-api/src/routes/skills.rs:25-38`（`/skills/drafts` 注册在 `/skills/{name}` **之前**，否则 `{name}` 会把 `drafts` 当技能名吃掉）、`:224/:233/:255/:268/:282` 五条；`crates/lumen-api/tests/skill_drafts.rs` 5 个；openapi **238 ops / 193 paths** |
| 工具 | `crates/lumen-tools/src/skill_tools.rs:433 skill_search`（`limit` 默认 10、`.clamp(1,30)`、每技能最多 3 条命中行、每行按**字符**截 160）、`:565 skill_draft`、`:627 skill_drafts`；三者 `dangerous=false` 且**无** promote/discard |
| CLI | 新建 `crates/lumen-server/src/skill_cli.rs`（`lumen skill list\|show\|search`，只读、`--json`、退出码 0/1/2、不 mkdir）；`crates/lumen-server/src/main.rs:31/112/140` 接线；README CLI 表 +1 行 |
| 前端 | `web/src/pages/skills/SkillDrafts.tsx`（面板 `[data-skill-drafts]`、行 `[data-draft-name]`、查看浮层 `<pre>`、409 → 覆盖确认）、`web/src/pages/skills/SkillsPage.tsx` 的 `setDetailEpoch` 修复；`web/src/lib/{types,api,mock}.ts` |
| 测试 | `cargo test --workspace` **902 passed**（878 → +24）、release smoke **535/535**（+9：5 项候选技能 + 4 项 `lumen skill` CLI）、release e2e **556/556 @ 48 页**（+33：桌面 27 + 窄屏 6） |
| 打包 | release 47,655,096 B；7787 已重启为 0.77.0（`{"name":"lumen","ok":true,"version":"0.77.0"}`） |

**这一轮没有解决的**：候选没有任何「淘汰」机制（垃圾候选会一直躺在 200 个上限里，直到人手动丢弃）；
`skill_search` 的中文命中只看字面，没做同义/拼音；Windows 真机跑测仍缺一台机器。

## 五十、0.78.0 的复核（候选技能沉睡分档 + 批量清理 + 真机校验脚本）

这一版只做一件事：**让「候选技能」不靠人整天盯着**。0.77.0 把采纳权交给了人，代价是候选会堆；`MAX_DRAFTS=200` 一到，新草稿就写不进去，而人并不知道哪几条该清。

| 需求（追溯） | 这版怎么落的 |
| --- | --- |
| 候选无淘汰机制（0.77.0 遗留） | 按 `updatedAt` 分三档：`fresh`（<7 天）/ `stale`（7–29 天）/ `sleeping`（≥30 天）；`GET /api/skills/drafts?bucket=` 过滤，非法值 400 |
| 清理要人点，模型不能删别人的草稿 | `POST /api/skills/drafts/purge` 只由 HTTP 暴露，**没有对应工具**；支持 `dryRun` 先算 `matched` 再真删，`names` 最多 200 |
| 终端里也要能看（与 `/skills` 同源） | `lumen skill drafts [--bucket fresh\|stale\|sleeping] [--json]`，只读、退出码 0/1/2 |
| Windows 只有交叉编译 | `scripts/verify-windows.ps1`（六节 16 项：`--version`、`doctor --json`、health、**第二实例退出码 3**、硬杀后接管 + WAL 里会话还在、技能/候选读写、`lumen skill` 读同一份目录、`doctor` 形状），默认临时目录自建自删 |

**分档只看「多久没动」，不看「什么时候提的」**：刚改过的草稿是活的，哪怕 40 天前提；提完没再碰的，30 天后就该清。这条选择写进了 `crates/lumen-store/src/skills.rs:452-492` 的注释与 `docs/features/skills.md`，并用一个单测钉住（`updated-at` 覆盖 `proposed-at`）。

**清理动作的两个边界**：①`olderThanDays` 必须显式给 1–3650 的整数，缺省不补默认值——删数据的接口不该有「忘了传就删 30 天」这种惊喜；②单个删失败只 `warn` 并继续，`deleted` 如实报少一条（`PurgeReport.matched` 与 `deleted` 分开就是为了这个）。

**顺带修的两处工具链问题**：
1. `scripts/e2e-web.sh` 以前固定拼参数、不转发 `"$@"`，于是「只跑一组」只能绕开脚本直接调 node——那也绕开了播种与收尾断言。现在额外参数原样透传（`scripts/e2e-web.sh:815`），`--only skills-drafts` 这类用法走脚本也能生效。
2. `lumen skill drafts` 的两条 smoke 断言第一次写在了**清理之后**，夹具已被删掉，自然红；同时「这一档只有 1 条」的断言会被无关夹具的增减弄红。改成「放在清理之前 + 断言都在 fresh 档且包含自己那条」。

**数字**：`cargo test --workspace` **915 passed**（902 → +13）、release smoke **541/541**（+6：4 项分档与清理 + 2 项 CLI）、release e2e **605/605 @ 49 页**（+49：候选分档组 33 + 原候选组扩 14 + 窄屏 6 的净增）、openapi **239 ops / 194 paths**、clippy `-D warnings`（含 `--all-targets`）/fmt/tsc/build 全绿；release 47,731,256 B；7787 = 0.78.0；`target` 峰值 62 G → 回收后 17 G。

**这版没解决的**：
1. `skill_search` 的中文仍是字面匹配（没有同义词、没有拼音、没有分词）——真正的检索要等一个倒排索引，而技能库现在还在几百条量级。
2. 批量清理只按「天数」，不按「提议者/来源会话」；想按谁提的清，得再加一个维度（存储侧只是多一个 where）。
3. Windows 真机校验**脚本有了、机器还没有**——这一步只能由人插一台 Windows 跑 `.\scripts\verify-windows.ps1 -Exe .\lumen.exe`。

## 五十一、0.79.0 的复核（技能检索索引：从「每轮读一遍盘」到倒排表）

这一轮补的是 0.77.0 自己写下的第一条没解决项：`skill_search` 是子串扫描 + 每次 O(总字节) 读盘。技能库几百到几千篇时，每轮提示词组装都要把所有正文读一遍——这和 m05260 说的「内存/磁盘别弄炸」是同一类问题。

**做了什么**

- 新增 `crates/lumen-store/src/skill_index.rs`：切词（拉丁/数字整词 + CJK 单字与相邻双字）、倒排表、打分（字段命中 ×3、稀有词 ×2、长行折扣）、命中行截取（最多 3 行 × 160 字）。
- 刷新靠**文件指纹**（`scan_skills` 自己扫目录取 `len + mtime`），只对新增/变化的篇 `store.read`——不走 `SkillStore::list()`，因为后者为了 description 会把每篇正文都读一遍，那「增量」就白做了。
- 三种调用面共用同一份索引（`shared_index(root)`，按技能库根目录做键）：
  - 工具 `skill_search`：短查询 AND 语义（「构建脚本」不命中「构建流程」），白名单在比对之后才过滤（`scanned` 是比对篇数，`total` 是白名单内命中）。
  - 提示词：`render_skills(config, allowed, query)` 改成 `pick(...)`——按本轮最后一条用户消息相关度挑 12 个，缺的按名字补齐，多出来的给一行「还有 N 个，用 `skill_search` 搜」。**这是这轮最有感的一处**：技能多了以后，模型看到的是「和这轮有关的」，不再是字母序前 12 个。
  - HTTP：`GET /api/skills/search?q=&limit=`（空 q 400、limit 夹 1–50）与 `GET /api/skills/index`（`docs/tokens/postings/droppedDocs/droppedTokens/refreshed`）。
  - CLI：`lumen skill search` 走同一个索引，人读版会打「索引重读 N 篇」。
- 前端：`/skills` 页头加检索面板（250 ms 防抖、回车立即、命中高亮、`[data-skill-index-stats]` 底栏），顺带修掉一个真 bug：切换技能时编辑器会先拿「新名字 + 上一条正文」挂载，右侧永远停在上一条。

**数字**：`cargo test --workspace` **936 passed**（915 → +21）、release smoke **551/551**（+10：空 q 400、命中与字段、`/index` 六字段、改文件 `refreshed 0→1→0`、真机脚本补两项）、release e2e **636/636 @ 51 页**（+31：桌面检索组 17 + 窄屏 14）、openapi **241 ops / 196 paths**、clippy `-D warnings`（含 `--all-targets`）/fmt/tsc/build 全绿；release 47,881,784 B；7787 = 0.79.0。

**这版没解决的**

1. `droppedDocs` 恒为 0（超 2000 篇直接跳过、不计数）。字段照留，文档里照实写「判截断看 `docs == 2000`」，没把它写成一个会骗人的指标。
2. `/api/skills/index` 每次都先 refresh 再取数，所以连续调用时 `refreshed` 会归 0——「数字必须是当前的」的必然结果，不是 bug。
3. 中文仍没有分词、同义词、拼音：这一版只把「每轮读全部正文」换成了「整词/双字查表」。
4. Windows 真机仍未跑（脚本已含检索与索引两项，机器还没有）。

## 五十二、0.80.0 的复核（技能使用台账：把「有没有用上」变成数字）

**为什么这版**

0.79.0 把检索从「每轮读一遍盘」换成倒排表，但那之后仍然回答不了一个问题：**这些技能到底有没有被用上**。技能库在磁盘上，从文件看不出使用；`/skills` 页只能看到「有多少篇」。没有数字，「技能有没有用」就只能靠感觉。

**做了什么**

- 迁移 v16 建 `skill_usage_daily(day, skill, picked, searched, read, last_at)`，主键 `(day, skill)`，写入是一条 `ON CONFLICT DO UPDATE ... picked = picked + excluded.picked`。**`REPLACE INTO` 在这里是错的**：它先删后插，同一天已有的计数会被清零，台账就变成「最后一次长什么样」。
- 三个信号各回答一个问题（漏斗，不是重复）：

  | 信号 | 写入点 | 回答 |
  | --- | --- | --- |
  | `picked` | `crates/lumen-agent/src/prompt.rs` 的 `render_skills` | 这一轮模型**有机会**看到它吗（排 12 槽位外的不记） |
  | `searched` | `crates/lumen-tools/src/skill_tools.rs` 的 `skill_search` | 模型主动找过、并且找到了吗（被 `limit` 截掉的不记） |
  | `read` | 同文件的 `skill_read`（成功之后） | 正文**真的**进了上下文吗 |

- **没有 HTTP 写入口**：台账由程序写，用户改不了计数。写入失败只 `tracing::warn!`——它是旁路观测，不该让一轮对话或一次工具调用失败。
- 读：`Store::skill_usage(days)` 夹 `1..=365`、`since = 今天(UTC) − (days−1)`、按三列之和降序同分按名字升序；`GET /api/skills/usage?days=7`、`lumen skill usage [--days N] [--json]`、`/skills` 页每行「7 天：挑中 X · 检索 Y · 读 Z」/「7 天：没被用上」（没被用过的技能**不出现在 items 里**，页面据此显示「没被用上」而不是三个 0——后者会让人以为统计过）。

**数字**：`cargo test --workspace` **943 passed**（936 → +7：store 侧 6 条 API 测试覆盖累加/窗口/非法 days、工具侧台账 1 条、agent 侧「挑中就记」）、release smoke **556/556**（+5）、release e2e **651/651 @ 52 页**（+15：桌面台账组 + 窄屏组）、openapi **242 ops / 197 paths**、clippy（含 `--all-targets`）/fmt/tsc/build 全绿；release 47,941,560 B；7787 = 0.80.0（`/api/skills/usage?days=7` → `{"days":7,"items":[],"since":"2026-11-27","totals":{"picked":0,"read":0,"searched":0,"skills":0}}`，`days=abc` → 400）。

**这版没解决的**

1. `last_at` 三列共用一行：看不出「最后一次读」与「最后一次被挑中」的差别。要按 kind 看时间，稳妥的加法是加 `last_read_at` / `last_picked_at` 两列，而不是拆表（拆表会让同天聚合变复杂、读路径从一次范围扫变成三次 join）。
2. 同一轮里同一个技能被计两次就是 2（检索调用两次），不做按轮去重——去重需要请求 id，台账不值得为它引入会话状态。
3. 台账按 **UTC 天**翻页：东八区早上八点前后「今天」会跳。聚合需要无歧义基准，本地日历的代价（夏令时、出差、容器 UTC）远大于收益；接口把 `since` 原样给出，要本地日历自己换算。
4. 只在「程序走到那三处」时记账：直接改 `SKILL.md`、外部脚本读技能，都不会出现在台账里——它记的是**这个服务里**的使⽤。
5. Windows 真机仍未跑。

## 五十三、0.81.0 的复核（技能复盘：被挑中却没读过）

**为什么这版**

0.80.0 有了 `picked / searched / read` 三个计数，但数字还得人自己去读表。这版把它变成一句结论：**哪些技能模型看到了却没去取正文**。`picked` 高、`read` 低的技能，要么说明名与描述已经够用（可以不写正文），要么说明清单写得让人不想点开——两种都值得看一眼。

**做了什么**

- `SkillUsageRow.unread = max(picked − read, 0)`（派生列，不进库）；
- `SkillUsageSummary.gaps[]`：只含 `unread > 0` 的技能，`gap` 降序、同分按名字升序，最多 20 条；`totals.gaps` 是**全部**满足条件的技能数，跟着截断就没有意义（21 个与 200 个会看起来一样）；
- `gaps` 从已经聚合好的 `items` 现算（私有纯函数 `gaps_from`），**不新增 SQL、不加列**：窗口口径只有一份，复盘与主表不会互相矛盾；
- `read > picked`（库被直改才会出现）压成 0：负数没法渲染，还会抵掉别的技能的真实缺口、把 `totals.gaps` 算小；
- CLI `lumen skill usage` 人读表加「未读」列，末尾一行 `被挑中却没读过 N 个：a(3)、b(2)…（最多列 3 个，全量看 --json）`；
- `/skills` 页复盘条 `[data-skill-review]`：`最近 7 天：N 个技能被挑中却没读过` + 最多 5 个 `name(gap)` chip（点击即选中该技能），无 gap 时整块不渲染。

**数字**：`cargo test --workspace` **951 passed**（943 → +8：store 纯函数 2、API 用例 5、openapi 契约 1）、release smoke **560/560**（+4）、release e2e **662/662 @ 53 页**（+11：复盘条）、openapi 242 ops / 197 paths（没加路由）、clippy（含 `--all-targets`）/fmt/tsc/build 全绿；release 48,171,960 B；7787 = 0.81.0（`/api/skills/usage?days=7` → `{"days":7,"gaps":[],"items":[],"since":"2026-11-27","totals":{"gaps":0,"picked":0,"read":0,"searched":0,"skills":0}}`）。

**这版没解决的**

1. `picked` 与 `read` 只回答「有没有」，不回答「为什么」——模型是因为摘要够用才不读，还是因为清单没吸引力，得靠人读对话；
2. 复盘条只按窗口总量，不区分技能是「新加的还没被用过」还是「老技能被冷落」——后者才是真要改的，需要按技能的创建时间做对照（下一步）；
3. `gaps` 上限 20 仍在 `skills.md` 里写着「先修哪几个」，没有做「按类型/目录分组」的归因；
4. Windows 真机仍未跑。

## 五十五、0.82.0 的复核：复盘条要能分清「新的还没轮到」和「老的被跳过」

上一版留的第 2 条是这版的全部内容：`picked` 与 `read` 只回答「有没有」，不回答「是不是该急了」。一条 3 天前才加进来、还没被读过的技能，和一条存在三个月、每次都被跳过只读摘要的技能，在 0.81.0 的复盘条里长得一模一样。

**做法**

1. 迁移 v17 建 `skill_registry(skill, first_seen_at, last_seen_at)`；`Store::touch_skill_seen` 的 upsert **只更新 `last_seen_at`**，`first_seen_at` 永不改写——否则首见会退化成「最后一次被挑中」，`stale` 永远判不出来；
2. 唯一的写入点是**提示词装配**（`crates/lumen-agent/src/prompt.rs:478` 与 `bump_skill_usage(Picked)` 同批）。写在 `skill_search` 会把首见提前到「第一次被搜到」，写在 `skill_list` 则是「存在」而不是「被看见」；
3. `gaps[].kind` 取 `newcomer`（首见在窗口内、或从没登记过）/ `stale`（窗口之前就在）；`totals.newcomers` 与 `totals.gaps` 一样是**截断前**的全量；
4. `/skills` 复盘条分两组，各最多 3 个 chip，两组都空则整块不渲染；组标题里的数字用全量。

**为什么「没登记算 newcomer」**：v17 之前就在库里的技能没有首见记录，判 stale 是凭空断言「它被跳过很久」（猜测），判 newcomer 只会让升级后第一个窗口多报几条「新来的」，它们下次被装配挑中写入登记后自然收敛。方向已知、一次性，比误伤老技能好。

**数字**：`cargo test --workspace` **962 passed**（951 → +11：API 6、store 2、CLI 3）、release smoke **563/563**（+3，另把 6 键/单段断言改成 7 键与两段式）、release e2e **664/664 @ 54 组**、openapi 242 ops / 197 paths（没加路由，只补 schema）、clippy（含 `--all-targets`）/fmt/tsc/build 全绿；release 48,227,000 B；7787 = 0.82.0（`/api/skills/usage?days=7` → `{"days":7,"gaps":[],"items":[],"since":"2026-11-27","totals":{"gaps":0,"newcomers":0,"picked":0,"read":0,"searched":0,"skills":0}}`）。

**这版没解决的**

1. 首见是「第一次进上下文」，不是文件创建时间：从没被挑中的技能永远没有首见，会一直算 newcomer（要真按创建时间，得在 `skill_list` 落盘时也记一次，代价是「存在」被当成「被看见」）；
2. `stale` 只说明「存在够久且没读」，不说明「为什么没读」——摘要写得差、名字不像有用、还是话题太窄，仍要人看对话；
3. 窗口固定 7 天，没有按技能活跃度自适应；
4. Windows 真机仍未跑。

## 五十六、0.83.0 的复核：把「为什么没人读」变成一条能看见的提示

0.82.0 的复盘条能算出「被挑中却没读过」，但它只说明结果。真实线上第一次跑出来就是证据：`/api/skills` 里唯一的技能 `release-notes`，描述是「按提交历史整理发版说明」——11 个字。模型在清单里只看到这一句，要判断「这轮该不该为它花一次 `skill_read`」，几乎只能猜。

**做法**

1. 判据只写一份：`crates/lumen-store/src/skills.rs` 的 `THIN_DESCRIPTION_CHARS = 12` 与 `thin_description()`，`SkillSummary`/`DraftSummary` 都带 `thinDescription`。判定放在后端，前端只把它翻成一句人话——两套口径必然漂移（阈值调一处、trim 忘了另一处），最后就是「列表说没事、体检说有事」；
2. 医生第 13 项 `skills.thin-description`：按需出现（空技能库不出）、**最高只到 warn**、`fixable:false`、detail 列前 5 个「名字（K 字）」、remedy 指向 `lumen skill show`；
3. `skill_write` 只拒**空**描述，短描述照写。拦短描述等于把启发式当校验：改一行正文也得先编出够长的说明，已有技能会被逼成不可写；
4. `/skills` 行内加一行橙字「描述太短，模型难判断何时该用」，与 `data-skill-usage` 那行分开，互不遮挡。

**为什么不分级**：`sessions.skill-missing` 的 1–4 warn / ≥5 fail 成立，是因为引用断了会逐级变成「会话没法用」；描述短不阻断任何使用，5 个和 50 个是同一类问题，升 fail 只会让人删技能灭火。`many_thin_descriptions_stay_warn_and_never_fail`（8 个）把这条钉住。

**数字**：`cargo test --workspace` **971 passed**（962 → +9：doctor 5、store 2、tools 1、openapi 1）、release smoke **568/568**（+5，另修了 EXIT trap 泄漏）、release e2e **672/672 @ 54 组**（+8：提示条数与 API 一致、窄屏不溢出）、clippy（含 `--all-targets`）/fmt/tsc/build 全绿；release 48,283,192 B；7787 = 0.83.0（`/api/doctor` 的 checks 从 12 项变 13 项，第 13 项对线上那个真实技能报了 `thin`）。

**顺带修掉的脚本 bug**：`scripts/smoke.sh` 里 `:1506` 设的 `trap 'cleanup; kill "$HTTP_PID" "$BAD_PID"' EXIT` 会被后面 `:2723` 的 `trap 'cleanup; kill_doctor_hook' EXIT` **覆盖**，于是每跑一次就漏两个 `python3 -m http.server`（7813/7814）。之前已经漏出过两个 PPID=1 的孤儿，让后来 6 项远程仓库断言读到旧内容。现在统一成 `kill_all`，跑完 3 秒端口必须为空。

**这版没解决的**

1. 12 字是启发式，不是质量评分：一句话可以又短又准（「抓崩溃栈」5 个字其实够用），也能又长又废话；
2. 只检查「短」，不检查「说的是不是产出」——`description` 该答「什么时候该用它、产出什么」，现在无法自动判断；
3. CLI `lumen skill list --json` 在子代理切片里没跟上（`skill_cli.rs` 不在它的范围），我已补上 `thinDescription`，但导出 JSON 仍是手写串，字段一多就容易漏——该换成 `serde_json`；
4. Windows 真机仍未跑。

## 五十七、0.84.0 的复核：把「描述短」接进复盘

0.83.0 能判定「描述太短」，0.82.0 能算「被挑中却没读过」；这版把两者接起来，让复盘里那几条缺口直接标出**原因**。

**判据只写一份**：`gaps[].thinDescription` 与 `/api/skills` 的 `thinDescription` 用的是同一个 `THIN_DESCRIPTION_CHARS = 12`。台帐层没有「再判一次短不短」的余地，否则两边迟早飘。

**排序是 `gap desc → thin desc → 名字 asc`**：描述短只是**多一个已知原因**，不是新档位——它不能盖过缺口大小，只在同 gap 时把「改一句话就能解决」的提前。两侧都有测试钉：`z-thin` 压过 `a-fat`（同为 gap 3），而 `b-thin-small`（gap 1）仍排最后。

**组标题数字用渲染条数**：`totals.thinGaps` 是截断前的全量，chip 每组只渲染 3 颗。标题与它下面那排 chips 是同一块内容，写全量会出现「说 3 条」却只有一颗带标记的错位。全量留在台账层。

**顺带把 CLI 的 JSON 换成 serde**：`lumen skill` 的四个命令原来各有手写串，0.83 的 `thinDescription` 就因此漏过一次。现在统一成 `serde(rename_all = "camelCase")` 结构，`emit()` 序列化失败走退出码 1。

**这版没解决的**

1. 12 字仍是启发式：能又短又准，也能又长又废话；
2. 只查「短」，不查「说的是不是产出」；
3. 组内只展示前 3 颗 chip，薄但不在这 3 颗里的缺口看不到——全量数字在 `totals.thinGaps`，页面没有专门的「只看描述短的 gap」筛选；
4. Windows 真机仍未跑。

## 五十八、0.85.0 的复核：让「薄缺口」整批露出来

0.84.0 给复盘标了「描述短」，但页面每组只画 3 颗 chip，而 `gaps[]` 本身又被 20 条上限截断——「薄但缺口小」的技能排在 `gap` 降序的末尾，正好两截都被砍掉。于是「有 12 个薄缺口」在页面上看起来像 3 个，甚至像 0 个。

**接口**：`GET /api/skills/usage?thinOnly=1`。
- 只换 `gaps[]`（只留 `thinDescription` 为真），**上限放到 50 条**——筛选后的名单本身就窄，再卡 20 条会让薄缺口多的库永远看不全，那正是开关要解决的问题；
- `totals` 与 `items` **仍是全量**：分母不能跟着视图走，否则点一下开关「一共 37 个缺口」变成「一共 4 个」，用户第一反应是数据丢了；
- 每个响应都回显 `thinOnly`，取值 `1`/`true`/`0`/`false`（空串按缺省），其它值 400。

**页面**：复盘条加「只看描述短」开关；筛选时每组 8 颗 + 末尾「还有 N 条」（N 用**薄视图**该组条数算，拿全量 `totals` 减会把已被筛掉的算成「还有」）；没有薄缺口时**仍显示整块**并写明「没有描述太短的缺口」——否则用户点了开关，复盘条连同按钮一起消失，分不清是「没有」还是「坏了」。

**顺手补的**：`lumen skill usage --thin-only`（终端里也能取全）；`skill_draft` 返回文案加一句「描述只有 N 字（少于 12），采纳前最好补一句」，把代价说在落地那一刻。

**这版没解决的**

1. 50 条仍是硬上限，薄缺口超过 50 个的库要靠 `--days` 或分页（接口还没做 `limit`）；
2. 页面筛选开启后每组 8 颗仍是「一屏内能扫完」的折中，第 9 颗起靠「还有 N 条」提示，不能直接点；
3. 判据仍是字数，不是「说得对不对」；
4. Windows 真机仍未跑。

## 五十九、0.87.0 的复核：名单不再被截断，终端与概览也能看见「描述太短」

这一版把两次「看得见」补完整：**台账名单能翻页**（此前薄视图最多 50 条，第 51 条起在页面上不存在），以及**终端与概览页也能看出描述太短**（此前只有 `/skills` 条目与复盘条有标记）。

**为什么分页放在服务端**：无分页时客户端只能「拿 20/50 条自己猜还有没有」，猜错就会静默丢掉整段名单——这正是 0.85.0 那个开关要解决的 bug 的翻版。现在响应恒带 `matched`/`hasMore`，客户端不用推。

**四处刻意的「不一致」**：
- `limit` 缺省随视图（全量 20 / 薄 50）：复刻旧数组上限，否则这个补丁会顺手改掉旧行为。
- `offset` 越界回空、不回 400：翻页是两次请求，期间台账可能变短（新窗口、有人读了技能把 gap 归零），400 会把正常竞态变成页面红错。
- `limit=` 空串 400，而 `thinOnly=` 空串按缺省：开关空有语义（没勾选），页码空没有。
- `thinCount` 只算本页，`doctor` 的 `skills.thin-description` 算全库：前者是「这一屏里几个」，后者是「整个库里几个」，混用会自相矛盾。

**数字**：`cargo test --workspace` **992 passed**（983 → +9：store 4、api 2、cli 3）、release smoke **580/580**（+5）、release e2e **750/750 @ 56 组**（+46：翻页 6、概览 28、窄屏 12）、openapi 243 ops / 198 paths、clippy（含 `--all-targets`）/fmt/tsc/build 全绿；release 48,406,968 B；7787 = 0.87.0（`/api/skills/usage?days=7&limit=2&offset=0` → `matched 0 / hasMore false / limit 2 / offset 0`）。

**教训**：①`scripts/e2e-web.sh` 默认端口 7811 被另一趟占着时会以「端口已被占用」失败，看着像功能红；②截图链路里 headless shell 没有中文字体、demo 的全局审批弹窗会盖住页面、滚动容器是 `.section-page` 而不是 window——三件事都要单独处理，否则截图对不上断言；③子代理用 `pkill -f <自己的脚本名>` 停临时服务时会把执行它的 bash 一起杀掉（本轮真发生一次），停服务要用 `ps -eo pid,cmd` 精确查。

## 六十、0.88.0 的复核：描述字数是算出来的，不是数出来的

前三版一直在解释「描述太短为什么没人读」：0.83 给出阈值与体检项、0.84 把标记接进复盘、0.87 让终端与概览也看得见。但**编辑器里仍然什么都不说**——人写完 5 个字按保存，直到清单把它标红才知道不够。

这一版把「几个字」做成字段：`SkillSummary`/`DraftSummary` 的 `descriptionChars`，与 `thinDescription` 由**同一次** `trim().chars().count()` 算出（`description_metrics` 是唯一判据，两个公开出口各取一半）。前端编辑器只显示、不算；CLI `skill show` 打「描述 11 字（不到 12 字，模型难判断何时该用）」。

**一处刻意的自相矛盾**：编辑器显示不 trim、判定 trim。11 个字加一个尾随空格时屏幕上写着「12 / 12 字」，警告却仍在——两句话都是真的（屏幕上是 12 个字符，内容是 11 个字）。若显示也 trim，用户按空格时数字会跳；若判定不 trim，补个空格就能让警告消失而保存后照样被判薄。e2e 用「11 字 + 1 空格」这条用例把这个不对称钉住，避免以后有人「顺手修一下」。

**数字**：`cargo test --workspace` **996 passed**（992 → +4：store 2、api 1、cli 1）、release smoke **583/583**（+3）、release e2e **782/782 @ 57 组**（+32）、openapi 243 ops / 198 paths（没加路由，只补 schema 与 required）、clippy（含 `--all-targets`）/fmt/tsc/build 全绿；release 48,424,248 B；7787 = 0.88.0（线上那个真实技能 `release-notes` 现在回 `descriptionChars: 11 / thinDescription: true`）。

**教训**：①`crates/lumen-api/src/routes/skills.rs` 的响应是手写 `json!`，加字段**不会**自动带出——子代理第一版漏了这一行，靠 curl 才发现；②`crates/lumen-api/tests/skills.rs` 并不存在，同类测试得放进 `skill_drafts.rs`（fixture 轻）而不是 `doctor.rs`（会真扫插件目录）；③编辑器组必须独立成 `skills-editor-desc`：「首屏快照」型断言经不起任何交互改动。

## 六十一、0.89.0 的复核：谁把技能挡在了门外

前面三个版本一直在算「挑中了没读」，但漏了一种更前置的情况：技能**根本没进提示词**——被会话或预设的技能白名单挡住。这时台账一行都没有，看数据的人只会以为「这个技能没人用」。

这一版把它记成第四列 `blocked`（迁移 v18）。两个边界定死了口径：白名单为空是「不限」，不是「全挡」，所以恒 0；`blocked` 不进 `gap` —— gap 的定义是「挑中没读」，主语是模型**看见过**的技能，把挡掉的算进去等于把「白名单太紧」记成「模型冷落」。

前端原本没有台账表（只有左栏小字与复盘条），这次补了一张五列表。`0` 显示 `—`：`0` 是「挡过 0 次」这个断言，`—` 是「这里没有数字」，旧后端缺字段时印 0 等于替后端宣称「一次都没挡过」。解释句只在合计 >0 时出现，否则它在解释一个空列。

**顺手修的真 bug**：演示模式（`?demo=1`）里 `readSkill` / `saveSkill` / `toggleSkill` / `deleteSkill` 四个没有 mock 替身，仍打真接口——新表的 e2e 一开控制台就抓到 `GET /api/skills/code-review 404`。这类缺口不会让页面崩，只会让「离线演示」在开发者面板里看起来像坏了。

**数字**：1002 tests（996 → +6）、release smoke 587（+4）、release e2e 800（+18）、clippy/fmt/tsc/build 全绿；release 48,381,240 B；7787 = 0.89.0。

**教训**：①`scripts/smoke.sh` 的 `HOOK_PORT` 与调用方 `PORT` 撞号时 webhook 桩绑不上，6 项 doctor 断言会集体红——子代理顺手改成撞号自动 +1；②e2e 的 console 门禁比功能断言更早发现「演示模式偷偷打真接口」。

## 六十二、0.90.0 的复核：口径要跟着地址走

台账写死「7 天」，想看一眼「这个技能一个月都没人读」得改代码。这版加 1 / 7 / 30 天三档。

两个决定：**档位记在 URL**（`?usageDays=30`，`replaceState` 不 `pushState`——换口径不是换页面，后退键不该在档位之间跳）；**切档必须把 `offset` 归零并作废已翻页的名单**。后者不是洁癖：`offset` 的含义是「在当前这份名单里跳过前 N 条」，而名单是 `days` 的函数——7 天的第 51 条和 30 天的第 51 条根本不是同一条，沿用旧 offset 会让前 50 条凭空消失，界面上没有任何提示。三件事一起做才成立：发 `offset: 0`、清累积、`thinEpoch+1` 让在途旧页回包作废。

不用 localStorage 的理由同一条：口径该是可分享、可截图、可被 e2e 断言的；存成机器偏好，最坏情况是某天有人发现数字对不上却查不出是几天前的自己改了口径。

**数字**：tests 1002（不变，纯前端）、smoke 587（不变）、e2e **829/829 @ 57 页**（800 → +29），clippy/fmt/tsc/build 全绿；release 48,386,104 B；7787 = 0.90.0。

**教训**：子代理第一版用「点击前后 URL 差集」判请求，被上一步迟到的 resource entry 污染（`days=30&thinOnly=1` 混进 `days=1` 的差集），改成「某档首页 URL 在整份资源计时里唯一 → 轮询等它出现」才稳。

## 六十三、0.91.0 的复核：没人看见的技能

前几版把「挑中没读」「被白名单挡掉」都记下来了，还剩一种：**四项全 0**——没被挑中、没被搜到、没被读过、白名单也没提到它。这种技能在台账里连行都没有。

判据只能是「技能库全量 − 台账里出现过的名字」。这一点值得写死：`bump_skill_usage` 一次只加一列，从不写 0 增量，所以「四列全 0 的行」在数据里**结构上不可能产生**；若按 `items.iter().filter(全 0)` 判，永远得到空集，然后恒报 ok —— 最坏的谎报是「日志没数据时它说一切都好」。

分档沿用既有那条线：1–4 warn、≥5 fail，detail 列前 5 个 + 「等 N 个」，remedy 指向「删掉它，或补一句『什么时候该用』并加进某个会话/预设」；`--fix` 不替人删技能（打「跳过（需人工确认）」）。窗口固定 7 天，不跟页面 1/7/30 开关走——否则「昨天 ok、今天 warn」分不清是没人用还是人拨了开关。

前端左栏标「没被用过」+「只看没被用过的 N 个」开关（URL `?idleOnly=1`，与 `?usageDays=` 并存）。**加载中一律不标**：首屏闪一下再消失，等于先谎报「都没用过」；请求失败时更会把一次网络故障说成「30 天没人用任何技能」。

**数字**：tests **1005**（1002 → +3）、smoke **589**（587 → +2）、e2e **841 @ 57 页**（829 → +12），clippy/fmt/tsc/build 全绿；release 48,468,664 B；7787 = 0.91.0。

**顺手对齐的口径**：`main.rs --help`、README、`docs/features/README.md` 都还写「十三项检查」，实际是「十二项固定 + 两项按需（描述太短、冷技能）」——一并改掉，免得下一个人按旧数字加检查。

## 六十四、0.92.0 的复核：从「看见」到「能改」

0.91.0 让「没人用过的技能」露出来了，但露出来之后没有下一步：左栏一个灰标，点进去还是编辑器，得自己想到「该补描述」。这版把那条路接上，同时把判据从体检里搬出来。

**判据下沉**：`lumen_store::idle_skills(library, seen)` 只吃两份现成数据，不吃 `Store`。这样做不是为了「架构好看」，是因为同一个判据现在有两个调用点（体检 `skills.idle` 与 CLI `lumen skill idle`），各写一遍集合运算就迟早出现「体检说 3 个、终端说 2 个」——而这类不一致最难查，因为两边都「没错」。体检的文案、分档、facts、顺序因此一字未改（`crates/lumen-api/tests/doctor.rs` 三个 idle 用例一个字节都没动），能这么干正是因为搬走的只有集合运算。

**CLI 为什么要存在**：体检只列前 5 个（它的位置是一屏十二项里的一个格子），而「一次看全」是终端最擅长的事。`lumen skill idle` 不截断，`total` 与 `idle.len()` 恒相等，两个都留是为了 `jq` 写起来顺手。`--days` 与 `usage --days` 同一句文案、同一个退出码 2；库不存在时打印「还没有技能库」但**不 mkdir**——只读命令不该顺手改磁盘。

**深链**：`/skills?skill=<name>&focus=description` 把焦点送到描述框，并在框下给一句「补完描述还要把它加进某个会话或预设的技能白名单」。最后半句是这版的真正理由：补描述只是让模型更可能**挑中**它，而白名单决定它**能不能进提示词**；不写这句，用户会补完描述、发现还是没人用、然后怀疑功能坏了。

**两个实现细节**：
- 焦点用 `useEffect` + ref 送一次，不用 `requestAnimationFrame`——后者与「详情卸载时把焦点还回去」会互抢，之前关预览弹窗就踩过一次。
- 提示文案与实时字数原本都在描述框的 `<label>` 里，而 `<label>` 的文本整个是输入框的可访问名字：聚焦一次要先被念完 78 字。改成输入框自带 `aria-label`、长提示降级为 `aria-describedby`，并加了两条 e2e 守着（`aria-label` ≤20 字、`describedby` 指向存在的 id）。

**数字**：tests **1012**（1005 → +7：store 4 / cli 3）、smoke **595**（589 → +7，含「命中一次后离开冷名单」）、e2e **869 @ 58 页**（841 → +28，新组「技能页·从诊断到修」27 条 + 窄屏），clippy/fmt/tsc/build 全绿；release 48,523,576 B；7787 = 0.92.0。

**线上实证**：真实数据目录里唯一的技能 `release-notes`（描述 11 字）同时命中 `skills.thin-description` 与 `skills.idle`，CLI 与页面给出同一份名单——「描述短」与「没人用」在产品里通常是同一件事，只是医生把它们分开报，因为修法不同（前者改一句话，后者多半该删）。

## 六十五、0.93.0 的复核：从「能改」到「改对」

0.92.0 把「没人用」变成「点得进去」，但点进去只解决一半：冷技能有两种病，描述太短是一半，**不在任何会话/预设的白名单里**是另一半。后者点进编辑器补一百遍描述也不会让它进提示词——`render_skills` 只从白名单里挑。

**没有新接口**。`PATCH /api/sessions/{id}` 从 0.70.0 起就收 `skills`，加进白名单本质就是 `meta.skills` 的一次写入。另开 `POST /api/skills/{name}/add-to-session` 只会让同一件事有两个入口、两套鉴权、两处日志，而且第二个入口迟早会漏掉「空数组删键」这类语义。

**一个必须写进代码的坑**：`PATCH` 是整数组替换。客户端只传 `[新名字]` 会把这会话原来的白名单清空——那不是「加一个」，是「静默收窄了这个人所有别的技能」，比不做更糟。所以 `addToWhitelist` 先读会话现值再做并集（去重、保留顺序），e2e 里专门有一条 `回读：甲会话原有的那条没被顶掉`。

**三个 UI 判断**：
- 已在白名单的会话那行 `disabled` + 「已在白名单」，不隐藏。隐藏会让人问「这个会话为什么不列出来」。
- 浮层说明里写死「空白等于不限」：`skills: []` 会删键（`write_session_skills` 对空切片走 `remove`），效果是不限。把它说成「禁止全部」会让用户以为在收紧、实际在放开。
- PATCH 失败不关浮层，错误留在 `[data-skill-whitelist-error]`。关掉重开要重读一遍会话清单，多一次失败的机会。

**不做的**：批量加进所有会话（一个手误会收紧每个会话）、一键从所有会话移除（同一颗按钮两个方向后果不对称）。

**顺手补的第四类窄屏覆盖**：`/cost`、`/stats`、`/chat`、`/teams` 四页此前只有桌面断言（`known-gaps.md` 那条）。这四组的 24 条断言全部读真实几何：页级 `scrollWidth <= innerWidth + 2`、主卡右边界不越视口、相邻区块纵向堆叠、关键控件尺寸 > 0 且未被禁用；`/chat` 的输入框还加了 `elementFromPoint` 命中检查（点得到才算能打字）。交互（切 tab、切天数、切面板）放在 `after` 里执行而不是 `expression`：表达式会被 `pollChecks` 反复求值，在里头点 tab 会把当前面板卸掉，下一轮就量不到了。

**数字**：tests **1012**（不变，纯前端 + e2e）、smoke **595**（不变）、e2e **917 @ 63 组**（869 → +48，四个新窄屏组各 6 条 + 组自带的无错检查 + 既有组的种子/收尾），clippy/fmt/tsc/build 全绿；release 48,531,640 B；7787 = 0.93.0。

**这一步之后「没人用的技能」这条线是闭环的**：体检发现（`skills.idle`）→ 终端看全（`lumen skill idle`）→ 页面标出（`没被用过`）→ 点进描述框（深链）→ 或直接加进某个会话的白名单（本版）→ 下一轮对话它真的出现在 `<runtime_state>` 里 → 台账记 `picked`。缺的只剩「它被挑中之后模型到底读没读」，那是 `read` 那一列，已经有数据。

## 六十六、0.94.0 的复核：把「NFS 上锁不作数」说出来

`requirements-matrix.md` 剩下两条 partial，一条是「Windows 没有真机」，另一条是「NFS/CIFS 上的 `flock` 语义未验证」。第二条没法靠代码「验证」，但可以**把风险翻译成人能看懂的一句话**——这一版就干这个。

**为什么是体检项而不是启动拒绝**：NFS 上的 Lumen 读写、SQLite、插件目录、导出备份全都照常工作，唯一被削弱的是「一个数据目录只有一个宿主」这条不变量（`flock` 在 NFS/CIFS 上是否互斥取决于服务端实现，可能根本不互斥、也可能只在同一挂载点内有效）。风险是**潜伏的**——两个宿主同时跑才会各记一套台账——不是**已经发生的**。按 doctor 写死的语义（`fail` = 现在就坏了 / `warn` = 能用但有坑 / `ok` = 没事），这是 warn 的标准形状；升成 fail 会让一批本来跑得好好的实例体检失败、退出码非零，然后所有人学会忽略告警。`fixable:false` 同理：「把数据目录搬到本地盘」是人的决定，`--fix` 不碰。

**纯函数先行的理由**：真机造不出 NFS 挂载，单测必须能不依赖挂载就能跑。`fstype_for_path(mountinfo, path)` 收文本而不是路径，于是「最长前缀匹配（`/` 与 `/data` 并存时 `/data/x` 命 `/data`）」「挂载点转义（`\040` 空格）」「垃圾行不 panic」全都能在单测里钉死。smoke 第三条断言也顺着这个思路：不造网络盘，而是验「同一个挂载点下面更深的目录解析出同一个 fstype」——它钉住的是「fstype 来自挂载表的最长前缀匹配，而不是要求目标目录自己就是挂载点」，这也是这个函数唯一可能与真机行为分叉的地方。

**顺手对齐的口径**：`main.rs --help`、`doctor_cli.rs` 两处注释、`skill_cli.rs` 注释、README、`docs/features/README.md` 六处还写着「十二项固定检查」，全部改成十三项。这类数字漂移不报错、不被测试抓，只能靠「改完 grep 一遍旧数字」这条纪律。

**证据**：`GET /api/doctor` 前四项 `[(data-dir,ok),(data.dir-fs,ok),(instance-lock,ok),(database,ok)]`、summary `{ok:12,warn:3,fail:0}`；`--json` 里 `facts.{dir,fstype,network,platform}` 齐全。

**数字**：tests **1021**（1012 → +9：纯函数 8 + 集成 1）、smoke **598**（595 → +3）、e2e **917 @ 63 组**（前端未动，沿用上一版实测），clippy/fmt 全绿；release 48,549,688 B；7787 = 0.94.0。

## 六十七、0.95.0 的复核：让 Lumen 按节奏自己干活

需求侧一直缺一块「时间」：记忆与工具都是「人说一句、它做一次」。AstrBot 的计划任务、
DSH 的自动化，落到 Lumen 就是这次的一张表加一个 tick。

- **表名先撞了一次**：`schedules` 在 v2 就被编排计划占着（`root_session_id`/`workflow_id`/
  `paused`/`next_at`），`CREATE TABLE IF NOT EXISTS` 会静默成功、随后 INSERT 缺列；类型
  `Schedule` 与 `create_schedule`/`due_schedules` 也在 `impl Store` 上，同名直接 E0592。
  改叫 `session_schedules` / `SessionSchedule` / `create_session_schedule`，编排那套一字未动。
- **路径又撞一次**：`/schedules` 已经挂了编排计划的 GET/POST/PATCH，axum 的 matchit 不允许
  同路径同方法两个 handler，会在建路由时 panic（七条 openapi 测试连环炸）。新资源让到
  `/api/session-schedules`，对外文档写清两套「计划」的区别。
- **`/run` 只排期不执行**：真在请求里跑一轮对话会撑爆超时，还会让手动与定时走两条回合路径。
  页面文案三处统一为「已排入下一轮 · 15 秒内」，e2e 专门断言「排期不动上次/次数」。
- **调度器的三条防线**：Semaphore(2)（名额必须 move 进 spawn 的任务，否则循环一结束就释放，
  上限形同虚设）、进程内声明集（同一任务的上一轮没跑完，下个 tick 不再领）、`is_running`
  让路（同会话有回合就留到下次，不算失败）。
- **先跑后记**：中途被杀会下一 tick 重跑一次；反过来先记会 `runs` 加两次且丢掉重试。
  选看得见的那种，并写进 `docs/features/schedules.md`。

**数字**：tests **1043**（1021 → +22：store 9 + api 5 + scheduler 6 + openapi 与既有断言 +2）、
smoke **618**（598 → +20：CRUD/CLI/`/run` 只置 due/禁用 400/调度器跑一轮 7 条）、
e2e **968 @ 65 组**（917 → +51：`/schedules` 37 + 窄屏 14），clippy/fmt/tsc/build 全绿；
release 50,513,080 B；7787 = 0.95.0。

## 六十八、0.96.0 的复核：失败的定时任务要看得见

0.95.0 让 Lumen 能按节奏干活，但「一直在失败」这件事只写在行内一行红字里——体检不说、
命令行不说，只有恰好打开 `/schedules` 的人才看得到。这一版把它抬到三处共用一份事实。

- **禁用的不算**：用户已经手动关了它，`WHERE last_error IS NOT NULL AND last_error <> ''
  AND enabled = 1`。把禁用的也报出来，体检会永远红着，人就开始忽略体检（同技能的
  「描述短线按需出现」是同一条理由）。
- **≥3 个升 fail**：单个失败可能是上游抖一下；三个同时失败是「每个 tick 都在烧 token 与
  配额、用户却以为它在干活」，这是要打断的。
- **`--fix` 不碰用户任务**：体检能修的三件是建目录、删临时文件、修剪台账；定时任务
  该不该继续跑是人的判断（`fixable: false`）。
- **重试不清 `lastError`**：错误是**下一轮执行的结论**。前端为了「看起来好了」把它擦掉，
  一次仍然失败的重试就会被当成成功；红字、体检、`list --failing` 必须是同一份证据。
- **URL 记档**：`?filter=failing` 可分享、可刷新、可截图，和台账的 `usageDays` 同一套想法。

**数字**：tests **1048**（1043 → +5：store 2 + doctor 3）、smoke **621**（618 → +3）、
e2e **996 @ 65 组**（968 → +28：`schedules` +25、窄屏 +3，另修一条「上次」断言在午夜附近
必红的旧账——跨天要显示 `MM-DD HH:mm`，正则原来只认 `HH:mm`），release 50,634,296 B；
7787 = 0.96.0。

## 六十九、0.97.0 的复核：定时任务跑完之后

0.95.0 让 Lumen 会按节奏干活，0.96.0 让「一直在失败」看得见。但「它上次到底说了什么」
还只能点进会话里翻——`/schedules` 那一行只有名字、节奏、下次时间、错误。

- **失败不擦上次的结果**：写侧用 `COALESCE(?6, last_message_id)` / `COALESCE(?7, last_summary)`。
  「上次跑出来的东西 + 这次为什么失败」比「只有错误」有用；反过来，前端一看到失败就把摘要
  清掉，用户就再也分不清「这次没产出」和「从来没产出过」。两个代理在 SQL 占位符上还真踩了
  一次（`?6/?7` 与参数个数对不上，`record_result` 一调就 `InvalidParameterCount`），我在集成
  时按 7 个参数复核了一遍。
- **取最后一条助手消息，不拼整轮**：工具循环每一步都是新的助手消息。`TextDelta` 只用于增量
  兜底（`message_id` 一变就清空重拼），`MessageUpdated` 是定稿权威全文，`TurnFinished` 的
  `message_id` 为空串表示失败、直接跳过；三者对不上时宁可没摘要，也不拿上一步的文本冒充
  这一轮的产出。
- **压平空白 + 按字符截 200**：列表里一行要放得下；按字节截会把中文从半个字切断，按 `char`
  截才安全（`chars().count() > 200` → `take(200) + '…'`）。
- **空值不渲染占位**：`lastSummary` 为空时 `/schedules` 整块不出现。写「暂无结果」会让每一行
  都多一句废话，而人只会学会忽略它。
- **CLI 多一行「最近：…」**：`lumen schedule list` 是「现在到底在跑什么」的入口，只报下次时间
  等于让人再去开页面。缩进四格、单行，`--json` 不变（字段与 HTTP 一致）。

**数字**：tests **1056**（1048 → +8：store 4 + scheduler 3 + CLI 1）、smoke **626**（621 → +5）、
e2e **1011 @ 65 组**（996 → +15：`schedules` +10、窄屏 +5），clippy/fmt/tsc/build 全绿；
release 50,618,424 B；7787 = 0.97.0。

## 七十、0.98.0 的复核：从别处跳进某条消息

0.97.0 让 `/schedules` 显示「最近结果」，但点进去只能说「这是哪个会话」——用户还得自己
在几百条消息里翻。这一版把「那条消息」变成可寻址的东西。

- **`?message=<id>` 只做一次，且只在消息加载后**：`chat.loading` 或消息为空直接 return，
  否则会在骨架屏上滚到一个还不存在的元素。同一条 id 用 `useRef` 记住，流式刷新不会反复
  把人拽回同一条。
- **找不到就不动**：`replaceState` 写在「确实找到」之后。找不到（被折叠块吞了、消息删了、
  手改了 id）时地址栏保持原样、不 toast、不报错——URL 是用户手里的东西，不该被页面
  悄悄改写。e2e 用 `msg_not_exist` 把这条钉死。
- **高亮复用 `jump()`**：那套「滚到中间 + `message-jump-flash` + 聚焦」已经有 2 秒动画，
  再加一个 `data-message-anchor` 只给测试当锚点，2 秒后随 flash 一起撤。
- **徽标只给 user 消息**：assistant 的回复是它引出的，两条都标等于噪声。`meta.scheduleName`
  在调度器写 meta 时一并落库——任务之后可能改名或删掉，聊天记录里这条得能自己说明来历
  （smoke 加了一条：改名后仍显示当时的名字）。

**数字**：tests **1056**、smoke **627**（626 → +1）、e2e **1022 @ 66 组**（1011 → +11：
`chat-message-anchor` 10 + `schedules` 链接 +1），clippy/fmt/tsc/build 全绿；
release 50,632,504 B；7787 = 0.98.0。

## 七十一、0.99.0 的复核：每轮留一条记录

`runs` 一个整数说不清「最近 30 轮里几次是空产出」——0.97.0 只留了「最近一次」，
一旦下一轮失败，除了一条错误什么也不剩。这一版给每轮留一条。

- **三种结局不能合并**：`ok`（有话说）/ `empty`（回合成功但没产出文本）/ `failed`。
  `empty` 并进 `ok` 会让「任务一直在自问自答但从不产出」看起来完全健康；并进 `failed`
  又会把「上游抖动」和「提示词写歪了」混成一类。
- **先历史、后聚合**：聚合写（`last_summary` / `last_error`）失败时，历史已经把这一轮
  记下来了——排障能看到「确实跑了、输在写聚合」。反过来先聚合后历史，失败会留下
  「`runs` 加了一次、历史里却没有这一轮」的对不上账（0.97.0 已经在会话已删的早退分支
  踩过，这次一并补上）。
- **历史写失败只 warn**：记录是旁路，不能让「记账失败」把「任务成功」变成「任务失败」。
- **只留 50 条 / 一条 SQL 剪枝**：历史是滚动窗口，不是账本。写一次删一次旧行，查询
  不用考虑清理；`DELETE … NOT IN (SELECT … LIMIT 50)` 比「先数再删」少一次竞态。
- **`count > items` 不撒谎**：接口给全量 `count`，页面只取 10 条，尾行写「另有 N 轮更早
  的记录」。假装「就这 10 轮」比不给更糟。
- 错误串截 500 字符：provider 的 502 常常整段 HTML 回显，整段进库会让列表与体检都变难读。

**数字**：tests **1067**（1056 → +11：store 5 + api 3 + agent 3）、smoke **632**（627 → +5：
`/runs` 形状、追加、`limit=0`→400、删任务后 404、清理）、e2e **1040 @ 66 组**
（1022 → +18：`schedules` 15 + 窄屏 3），clippy/fmt/tsc/build 全绿；
release 50,766,136 B；7787 = 0.99.0。

## 七十二、0.100.0 的复核：结局之后，还要知道为什么

0.99.0 让每轮留一条 `ok/empty/failed`。但 `empty` 是四种完全不同的故障的合集：
只调了工具就停、撞上步数上限、被取消、以及「什么都没说」。修法各不相同——
一个是提示词该要求先总结，一个是 `max_turn_steps` 该调，一个是别在有回合时手动触发。

- **`steps` 用 `i64`**：SQLite 是 INTEGER，`TurnOutcome.steps` 是 `usize`，由 agent 侧转换；
  store 不引入平台相关宽度。
- **`stop_reason` 不加 CHECK**：它是诊断标签，不是状态机。多一个取值不该要一次迁移；
  取值集合由写入方（agent）保证，store 不校验——校验会逼着 store 知道 agent 的语义。
- **失败的一轮 `steps = 0`，不猜 `tool_calls + 1`**：没跑完的回合没有「步数」可言，
  猜一个数字会让「0 步 · 出错」和「3 步 · 出错」看起来像两种不同的事。
- **工具次数数 `ToolStarted`，不数 `ToolCallDelta`**：后者一次调用会来几十条流式碎片，
  数出来的是「参数字节数」不是「调用次数」。
- **`max_steps` 优先于 `tools`**：两者同时成立时，真正的原因是步数被用完——
  只说「只调了工具」会把人引去改提示词，而该改的是上限。
- **读设置失败按 8 兜底**：不能让「读设置失败」把一轮成功变成失败，也不能让
  「拿不到上限」导致 `max_steps` 永不触发。

**数字**：tests **1078**（1067 → +11：store 3 / api 1 / agent 7）、smoke **634**（632 → +2）、
e2e **1045 @ 66 组**（1040 → +5），clippy/fmt/tsc/build 全绿；release 50,809,144 B；
7787 = 0.100.0；`target` 61 G → `cargo clean --profile dev` 回收 52.2 GiB → 9.4 G。

## 七十三、0.101.0 的复核：不会自己好的那种坏

0.100.0 让每条历史能说「停在 max_steps」。但只有人主动去翻那一行才会发现；
一个每 60 秒跑一次、每次都撞上限的任务，可以安安静静烧一整晚的 token。

- **判据用 `outcome`，不用 `stop_reason`**：`ok` 才算产出。若按 `max_steps` 判，
  「只调工具」和「什么都没说」这两类同样烧钱、同样不会自愈的情况会被漏掉。
- **窗口 5 条、至少 3 条**：少于 3 条是噪声（新建任务前两轮失败很正常）；
  窗口设成 5 条是为了「最近 5 次全都没产出」才算数——中间有一次成功就清零。
- **只看 `enabled = 1`**：停用的任务不再烧 token，把它列进体检只会稀释注意力。
- **一条都没有时整行不出现**：与 `skills.idle` / `schedules.failing` 同一策略，
  没问题就别占屏幕；这也是为什么体检项永远不能说「一切正常」以外的废话。
- **1–2 个 warn / ≥3 个 fail**：单个任务可能只是提示词一时不合适，三个以上说明
  这类任务的写法整体有问题，该停下来看。
- **`fixable: false`**：`--fix` 只做「建目录、清临时文件、修剪旧台账」这类无歧义
  动作；改提示词、调 `max_turn_steps` 都是人的判断。

**数字**：tests **1089**（1078 → +11：store 4 / doctor 3 / cli 4）、smoke **637**（634 → +5：
空产出体检 3 + CLI runs 2）、e2e **1045 @ 66 组**（本轮无前端改动），clippy/fmt/tsc/build 全绿；
release 50,892,600 B；7787 = 0.101.0。

## 七十四、0.102.0 的复核：连续空产出就自己停

0.101.0 让「连续几轮没产出」能被查出来，但查出来之后仍然要人记得去做。这一版把它变成
**闭环**：调度器自己踩刹车，并且把「为什么停」写进那一行。

- **停止线在调度器里，不在体检里**：`AUTO_PAUSE_AFTER = 5` 与体检的窗口 5 是两个常量。
  体检是「提醒」（看错一次代价是白看一行），止损是「停手」（看错一次代价是一个本该跑的
  任务没跑）。两者共用一个数字只是巧合，将来调其中一个不该顺带改另一个。
- **写库而不是只在内存里标记**：`paused_reason` 让「为什么停」在重启、换机、第二天早上
  打开页面之后都还在。只存内存的话，一次重启就把解释丢了，只剩「停用了」四个字。
- **返回 Ok 而不是 Err**：这一轮确实跑完了，只是任务被停用；返回 Err 会让 `runs` 不计数、
  页面显示「模型挂了」，而真相是我按下了一个开关。
- **暂停失败只 warn**：那一轮的结论已经落库，如果因为「暂停」写失败就把整轮判成失败，
  记录会比事实更糟。
- **恢复不改 `next_run_at`**：`next_run_at` 是节奏，不是「最后一次操作时间」。点恢复顺手
  把相位推到 `now + interval`，等于让人每点一次按钮就把「每 10 分钟」悄悄改一次。
- **手工停用会清掉原因**：用户自己按的「停用」不该挂着「系统帮你暂停的」那句话——那是
  两个不同的意思。

**数字**：tests **1103**（1089 → +14：store 5 / agent 3 / api 4 / cli 1 / 其它 1）、
smoke **644**（637 → +7：自动暂停 2 + 恢复 3 + 邻居断言 2）、e2e **1054 @ 66 组**
（1045 → +9：桌面 7 + 窄屏 2），clippy/fmt/tsc/build 全绿；release 50,859,448 B；
7787 = 0.102.0；openapi **250 ops / 202 paths**。

## 七十五、0.103.0 的复核：暂停之后要有一条路

0.102.0 让调度器自己踩了刹车，但刹车之后用户看到的只有一句「改好提示词再点恢复」。
这句话把两个问题一起丢回给了人：**到底哪里错了**、**改成什么样**。这一版把这两步补上。

- **诊断只读 5 条就够**：暂停是「最近 5 轮都没产出」触发的，诊断就该看同一段。
  看全部历史会把「三天前那次成功」也算进分母，headline 会变成一段没人想读完的统计。
- **headline 说最近一次，分组说分布**：这两句故意不一样。「最近一次停在只调了工具」
  是那个人此刻要处理的；「5 轮里 4 轮撞步数上限」才是要改的结构性问题。只给其中一句
  都会误导——只给最近一条会以为改一处就够，只给分布会不知道从哪儿下手。
- **建议按停因给，但恒定加一条「触发太勤」**：连续跑空最常见的成因其实不是提示词，
  是每 60 秒问一次「有没有新内容」。这条与停因无关，所以不放进任何分支。
- **草稿只追加、不重写**：用户的提示词是资产。追加一行「没有新内容就说没有」是
  最小改动，且可逆；重写会把人的措辞换成模型的措辞。
- **已含收敛条件就不再加**：重复追加会让提示词越来越长、每轮都烧更多 token，
  而行为一点没变。`alreadyHasClause` 让页面能说「已经在里面了」而不是默默再加一遍。
- **没暂停也返回 200**：这个端点是「看建议」不是「恢复」，409 会让页面在
  「刚被别处恢复」的竞态下弹一个红色错误——那不是用户做错了什么。

**数字**：tests **1113**（1103 → +10：api 6 + 模块内单测 4）、smoke **649**（644 → +5）、
e2e **1064 @ 66 组**（1054 → +10：桌面 7 + 窄屏 3），clippy/fmt/tsc/build 全绿；
release 50,929,720 B；7787 = 0.103.0；openapi **251 ops / 203 paths**。

## 七十六、0.104.0 的复核：改完之后到底有没有变好

0.103.0 把「停 → 看 → 改 → 恢复」接起来了，但恢复之后是盲的：用户不知道自己的修改
有没有用。这一版让**恢复后的第一轮**自己带上对比结论。

- **只在恢复后那一轮判定**：对比是「这次改动有效吗」这个问题的一次性答案，不是长期
  指标。把每一轮都拿去和基线比，会让用户每次刷新都看到一条「更差了」，那不是信息，
  是噪声。
- **`Ok` 一律算 `Better`**：恢复的原因就是任务停了，改提示词唯一的目的就是让它重新
  产出——有产出就是这次的「变好」。若因为基线里也有 `ok` 就判 `Same`，用户会以为
  自己的修改白做了。
- **非 `Ok` 时才看基线**：基线里 `ok` 为 0 → `Same`（改了没改对）；基线里有 `ok` →
  `Worse`（**之前能产、改了不能了**，这条最该立刻看见）。
- **失败也要判定**：恢复后第一轮就 `failed` 时若跳过判定，用户会以为「没有对比 =
  没改好也没改坏」。所以失败路径同样写 `verdict`。
- **清空开关与写历史在同一个事务**：分成两次写，中间崩了会给同一个任务标两次。
- **基线读不到就是没有对比**：读库失败只 `warn`，整轮照常记。对比是附加值，不是
  这一轮的结论。

**顺手修掉一个真 bug**：`/traces` 页在地址栏没有 `session` 时，默认挑了「第一个 active
会话」并把 `sessionId` 传给后端——于是页面上写着「N 条」而列表是空的（数据在别的会话
里）。现在空 `session` 表示**全部会话**，下拉多一项「全部会话」；地址栏给的 id 已被删
时退回全部，而不是让请求 404。

**数字**：tests **1126**（1113 → +13：store 6 / agent 4 / api 2 / cli 1）、smoke **655**
（649 → +6）、e2e **1067 @ 66 组**（1064 → +3），clippy/fmt/tsc/build 全绿；
release 50,967,352 B；7787 = 0.104.0；openapi **251 ops / 203 paths**。

## 0.105.0 的复核（`v0.105.0-p82`）

**这版解决什么**：0.104.0 只回答「恢复后那一次变好了没有」。用户改了三轮、恢复了三次，每次都只看到一句「还是一样」，不知道**哪一次**稍微好了一点、哪一次更糟，也就不知道该不该继续改。这版把「恢复后的对比」串成一条时间线，并在连续两次更差时给出「回退上一版提示词」的出口。

**数字**：tests **1137**（1126 → +11：store 7 / api 3 / openapi 1）、smoke **660**（655 → +5）、e2e **1077 @ 66 组**（1067 → +10），clippy/fmt/tsc/build 全绿；release 51,084,856 B；7787 = 0.105.0（`{"name":"lumen","ok":true,"uptimeSecs":2,"version":"0.105.0"}`）；openapi **252 ops / 204 paths**；`cargo clean --profile dev` 待收尾。

**这一版坚持的几件事**

| 决定 | 理由 |
| --- | --- |
| 结论只看最新两条，计数照实累 | 「连续」会把 `better → worse → better` 说成没事（用户手里握着的正是那条更差），也会把 `same → same → same` 与 `worse → same` 压成同一个数字——两种情况的下一步完全不同 |
| 两次都 `worse` 才建议回退 | 一次 `worse` 可能只是撞上了一次上游抖动；样本本来就稀（一次恢复只产出一条带 verdict 的行），要求三次才给一句话等于不给 |
| 改提示词时先存旧版（每任务 20 条） | 「回退」不能只是把话说完：没有旧文案，按钮点下去只能让用户自己凭记忆重打一遍 |
| 400 判定先于 404 | `limit=0` 打在已删任务上，先报「参数不对」而不是「任务不存在」——否则客户端会以为是自己找错了 id |
| 时间线只在 ≥2 次恢复时出现 | 一次恢复不构成「时间线」；显示一个圆点会让用户以为「恢复过一次，一直这样」 |

**顺手修掉的真错**：`scripts/e2e-web.mjs` 的 `[data-schedule-run]` 同时挂在「执行/重试」按钮和记录行上，旧断言把它当记录、且「没展开就点开」的守卫永远为真——面板从未真正打开过，只是因为旧数据只有 1 条恰好蒙对。改成 `li[data-schedule-run]` 并与按钮条数交叉断言。

**仍然没做的两条**（`docs/features/known-gaps.md`）：Windows 真机跑测（`scripts/verify-windows.ps1` 已备 16 项，缺一台机器）、NFS/CIFS 上 `flock` 的真实互斥性。两者都不是代码问题，是「没有那台机器/那块盘」。

## 0.106.0 的复核（`v0.106.0-q83`）

**这版解决什么**：0.105.0 能看出「每次恢复的结果」，但所有行都按时间排——用户看到一串 `worse`，不知道**自己当时改的是哪一句**，也不知道**哪一版真的赢过**。这版把「提示词版本」与「结果」并排放。

**归属算法**：提示词历史每一行是「被换掉的那一版」+ 替换时刻，所以一次恢复尝试用的版本是「第一个 `replaced_at > ran_at` 的那一版」；都晚于它就说明它用的是当前版。编号 0 起（界面显示 v1），页面上「最新一次用的那版」有竖条标出来。

**战绩口径 —— 明细可截，战绩不截**：`limit` 是翻页参数，说的是「这次想看几条」，不是「一共发生过几次」。若每版战绩只统计 `items` 里剩下那几条，同一条任务在 `limit=1 / 10 / 50` 下会给出三套不同战绩，等于把分页当成事实。所以 `recovery_report` 读两次：`limit` 只截 `items`（明细），`versions[].attempts/better/same/worse` 与 `trend` 都按各自窗口的全量算。

**advice 第 4 条**：当前这一版跑了 ≥2 次、`better == 0`，而历史上有某一版 `better >= 1` → 「这一版改了 2 轮都没变好，但第 N 版曾经变好过：先回到那一版，再换个角度重写」。这条只在「有更好的过去」时出现；否则沿用「先看停因」那句——没有可回退的目标时教人回退是空话。

**数字**：tests **1144**（1137 → +7：store 4 / api 2 / openapi 1）、smoke **664**（660 → +4）、e2e **1086 @ 66 组**（1077 → +9），clippy/fmt/tsc/build 全绿；release 51,120,440 B；7787 = 0.106.0；openapi **252 ops / 204 paths**（只多字段，不加端点）。

**子代理报的三件真事**：①`recovery_trend` 最初从裸的 `recovery_attempts` 算，`trend.latest.promptIndex` 恒为 null，被 api 测试当场抓住 → 改由私有 `prompt_timeline()` 一次产出「升序历史 + 回填版本号的尝试 + 全量 versions」，`latest` 与 `items[0]` 结构性同源；②演示数据从 2 轮恢复变 3 轮后，「最近 3 轮」把救急浮层顶过一屏，窄屏下操作按钮掉到视口外（tops 795/846/897）——`grid-template-rows: minmax(0,1fr)` 定高、正文自己滚，按钮贴底；③改前端后 e2e 仍渲染旧 UI：`rust-embed` 是编译期内嵌，跑 e2e 时用 `LUMEN_WEB_DIR="$PWD/web/dist"` 指到磁盘上的新产物即可，不必重编 Rust。

## 0.107.0 的复核（`v0.107.0-r84`）

**这版解决什么**：0.106.0 能看出「哪一版赢过」，但用户仍然要自己把两版读一遍才知道 v3 到底多写了哪一句。这版给每一版算**相对上一版**的差异行。

**口径**：行级 LCS，`trim_end` 后比较（尾随空格不制造噪音）、`prompt` 原样保留（差异忽略空格，回退不忽略）；只回变化行、`removed` 全部排在 `added` 前——差异是「先拿走旧句、再放进新句」这一个动作的记录，交错时用户必须先读 `kind` 才知道哪行是新的；40 行截断（`PROMPT_DIFF_LINES_MAX`），截断顺着这个顺序切尾巴，所以 `diffTruncated=true` 通常意味着「加的那些被截掉了」。`previous` 为空直接空数组：最早那版没有上一版，编成「全是你新加的」会让人以为前面删过一整版。

**LCS 的退化保护**：`PROMPT_DIFF_CELLS_MAX = 4_000_000`，两边行数相乘超限就不建表、退化成「整段替换」——`n*m` 在 `i32` 上会溢出，`saturating_mul` 挡住的是 panic 而不是慢。

**数字**：tests **1149**（1144 → +5：store 4 / api 1 + openapi 断言）、smoke **667**（664 → +3）、e2e **1095 @ 66 组**（1086 → +9），clippy/fmt/tsc/build 全绿；release 51,171,768 B；7787 = 0.107.0；openapi **252 ops / 204 paths**。

**演示与 UI 的两个细节**：mock 里的 diff 是**真算的**（同一套 LCS 规则），不是硬编码几行——否则演示会跟真实数据说法不一致；v1 显示「没有上一版可对比」（`data-version-diff-none="first"`），只有「有上一版但没改」才写「与上一版相同」——把前者说成后者，用户会以为第一版是复制的。

## 0.108.0 的复核（`v0.108.0-s85`）

**这版回答什么**：前几版把「单条任务怎么坏的」讲透了（时间线、版本战绩、差异行），但用户真正的疑问是横向的——「我另外几条任务是不是也坏在同一个地方」。这版按**停因**聚合窗口内的全部轮次，并在某一类停因「改了两轮反而更差」时直接说「先动容量，不要继续加字」。

**口径三件事**：
- **`null` 桶必须出现**。`stop_reason IS NULL` 是 0.100.0 之前的历史行，不是脏数据。丢掉它有两个代价：窗口内 `runs` 会和各桶之和对不上（10 ≠ 3+2+2=7），读的人先怀疑统计坏了；那批历史也从视野里消失，而「看不到」比「看到不好」更容易被误读成「那段时间什么都没跑」。排序时 `null` 固定垫底（同轮数时 `Some < None`，`Option` 的默认序正好相反，所以手写比较）。
- **桶级建议要 ≥3 轮**（`INSIGHTS_REGRESS_MIN_RUNS`）：一次比较 + 一次复现 + 一次反证，缺一条就只是巧合。2 轮的桶给空串，不给「看起来像结论」的一句话。
- **计数不换算成比率**：一屏五六个桶，`41%` 与 `40%` 两种写法只会让人先怀疑谁算错了；总数在头行，读者要比例自己除。

**数字**：tests **1161**（1149 → +12：store 5 / api 2 / cli 4 + 1 格式）、smoke **671**（667 → +4）、e2e **1105 @ 66 组**（1095 → +10），clippy/fmt/tsc/build 全绿；release 51,377,336 B；7787 = 0.108.0；openapi **253 ops / 205 paths**。

**一处刻意的重复**：停因中文映射现在两份（`lumen-store` 的 `stop_reason_label` 是唯一展示源，`lumen-agent/src/scheduler.rs` 的 `stop_reason_zh` 用于写侧判定——agent 不能反过来依赖 store 的展示层）。API 层原有的第三份已删，`schedule_rescue.rs` 只剩一行转发；注释写明「改动时两处一起改」，比悄悄三份一致更难腐坏。

## 0.109.0 的复核（`v0.109.0-t86`）

**这版补的是「然后呢」**：0.108.0 证明了「好几条任务都撞在步数上限」，但用户仍然要自己去翻是哪几条。这版把透视反查到任务粒度：`targets` 只挑 `max_steps`、窗口内 ≥2 轮、仍启用的任务，按轮数降序最多 5 条；页面点名可跳转高亮，底部一颗按钮把 `max_turn_steps` 提高一档（+4、封顶 32），确认浮层写明「所有会话的下一轮都生效；已经在跑的那一轮不变」。

**三个刻意的边界**：
- **只反查 `max_steps`**：它是唯一「改容量就能解决、与措辞无关」的停因。`empty`/`error`/`null` 指向提示词、provider 或历史缺记录，列名单只会诱导用户逐条改错东西。
- **名单门槛 ≥2 轮，桶级建议门槛 ≥3 轮**：前者是「这条任务值得动手」，后者是「这个停因值得注意」，本来就不是同一个判断；用同一个阈值会让「偶发一次」混进待办。
- **CLI 只报告、不改设置**：步数上限是全局设置，一次只读查询顺手替用户拍板，比没有这个功能更坏。改由页面按钮或 `lumen settings set` 显式执行。

**数字**：tests **1169**（1161 → +8：store 4 / api 2 / cli 2）、smoke **674**（671 → +3）、e2e **1115 @ 66 组**（1105 → +10），clippy/fmt/tsc/build 全绿；release 51,459,640 B；7787 = 0.109.0；openapi **253 ops / 205 paths**（无新路径）。

**一个实现细节**：`targets` 来自第二条带同一 `since` 的聚合 SQL（`JOIN session_schedules`、SQL 内就筛掉 `max_steps` 与 `enabled = 0`），不是拿到 insights 之后再逐条查——否则页面打开一次要发 N+1 条。

## 0.110.0 的复核（`v0.110.0-u87`）

**这版补的是「然后呢」的第二层**：0.109.0 给了「把上限提高一档」那颗按钮，但按下去之后没人知道有没有用。现在每次容量改动都留一条记录，之后用「变更前撞过线的那批任务」在变更后的轮次来验证这个假设。

**三个刻意的决定**：
- **单独建表，不塞进 settings**：`settings` 是现状（一行 JSON，一次覆盖就把「原来是 12」抹掉），这里要回答的是「什么时候、从几改成几」。塞进 settings 会让第二次调高盖掉第一次的证据——用户永远只能看到最近一次，看不到「上一次调高白调了」。
- **只数变更前撞过线的任务**：改的是全局上限，但只有原本撞在 `max_steps` 上的任务能验证这个假设。把从没撞过线的任务算进来，`worked` 会被稀释成必然——它们本来就不会撞线，少数几轮自然是 `ok`，于是任何一次修改都会「有效」。
- **记录失败不能让设置保存失败**：`record_capacity_change` 出错只 `warn!`，文案「容量改动没能记下来（设置已保存，仅缺一条证据）」。证据是旁路，不是前置条件。

**数字**：tests **1177**（1169 → +8：store 5 / api 2 / cli 1）、smoke **680**（674 → +4）、e2e **1124 @ 66 组**（1115 → +9），clippy/fmt/tsc/build 全绿；release 51,542,072 B；7787 = 0.110.0；openapi **253 ops / 205 paths**（无新路径）。

**一个局限写在文档里**：`capacity` 不受 `days` 约束——它回答的是「这件事之后」而不是「这个窗口内」，用窗口去截会让「改完三天前的改动」永远显示 `pending`。

## 0.111.0 的复核（`v0.111.0-v88`）

**这版承认「改错了方向」**：0.110.0 每次改动只回答一次「有没有用」。真正常见的情形是连续两次调高都没用——那时候正确答案不是再来一次回访，而是说「步数不是瓶颈」。

**窗口上界是「下一次改动」而不是 `now`**：历史上第 `i` 次改动的窗口取 `[c_i.at, c_{i+1}.at)`，只有最新那次以 `now` 收口。反例就是最常见的那种：12 → 20 白改了，一天后 20 → 30 才有用。若两次都用 `now` 收口，第一次的窗口会把第二次之后「不再撞线」的轮次也算进去，`no_effect` 翻成 `worked`——每次后面的成功都会倒回去给前一次平反，streak 恒为 0。截断之后，每次改动只为自己那段区间负责，读数才等于「当时那一步是不是白做的」。

**判定只有一份**：`capacity_verdict` 同时服务单次回访与 streak。两份规则一定会漂，漂了就会出现「`verdict` 说 `worked`、`noEffectStreak` 却把同一次算成 `no-effect`」的自相矛盾回执。

**从建议到入口**：`InsightTarget.lastMessageId` 指向窗口内最近一条撞上限那轮的 assistant 消息，页面给出「看那一轮」链接（`/?session=…&message=…`，新标签页、不触发整行跳转）。「去看工具调用」从此是一次点击，不是一句嘱咐。

**数字**：tests **1185**（1177 → +8：store 6 / api 2）、smoke **685**（680 → +5，含把两处「未来时间戳」改成真等几十毫秒）、e2e **1133 @ 66 组**（1124 → +9），clippy/fmt/tsc/build 全绿；release 51,586,232 B；7787 = 0.111.0；openapi 253 ops / 205 paths。

**副作用写在文档里**：`ran_at > now` 的行不属于任何窗口，不会被当证据——代价是冒烟与 api 测试不能再造未来时间戳，只能真等（`sleep_ms`）。
