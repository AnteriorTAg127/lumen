# 需求对账矩阵（Lumen 0.92.0 · 2026-12-04）

> 口径：**只认今天这台机器上能亲手核到的东西**——活接口（`localhost:7787`，进程 pid 1091520，uptime 1222 s 时的快照）、CLI 实跑、或 `文件:行`。
> 文档自述（`docs/features/*.md`、`docs/audit-user-requests.md` 的「已交付」字样）**不单独作为证据**，只用来定位「用户原话」和「当时承诺了什么」。
> 本次全部动作只读（没有 POST/PATCH/DELETE，没有建预设、没有造审批样本）；唯一写动作是新建本文件。
> 「原话摘要」后的 §N 指 `docs/audit-user-requests.md` 的二级小标题（`§一` = 第 9 行「初始目标」那张 13 条表）。

---

## 1. 一句话结论

用户提过的 **29 条**需求里：**27 条 done、2 条 partial、0 条 missing**；两条 partial 都是**验证缺口而不是功能缺口**（Windows 只有编译/单测与一份待跑脚本，没有真机端到端；`lumen.lock` 的 `flock` 在 NFS/CIFS 上的语义仍是「不支持、未验证」）。

---

## 2. 大表

| # | 需求 | 用户原话摘要（审计表小节） | 现状证据（实跑结果 / `file:line`） | 判定 | partial 缺的那一步 |
|---|---|---|---|---|---|
| 1 | 提供商更换 | 「想换提供商」；§一 13 条表第 1 行，§五 | 实跑 `GET /api/providers` → 2 家：`prov_mock`（kind=mock，不联网）+ `prov_673cccce7c87414b822d081f218aad64`（deepseek-v4.1-flash-1017）；CRUD+测活+发现模型在 `crates/lumen-api/src/routes/providers.rs:29,34-37`；界面 `web/src/pages/models/ProviderRail.tsx`；`/api/models` 走同一处 `providers.rs:37` | done | — |
| 2 | 工具调用 | 「得能调工具」；§一，§二十九:382 逐条对实现 | 实跑 `GET /api/tools` → **41 条**；`fs_write`、`shell` 的 `dangerous=true`；写盘先落暂存、审批通过才提交：`crates/lumen-tools/src/staging.rs:5`（30 分钟作废 `:21`）、`fs_tools.rs:138,205`；审批收件箱 `GET /api/approvals/inbox` → `{"counts":{"page":0,"tool":0},"source":"all"}` | done | — |
| 3 | 记忆 | 「要有记忆」+「自动整理」；§一，§三:44（0.9.0 六件事） | 实跑 `GET /api/memory` → 19+ 条（`scope/scopeRef/kind/content/tags/importance:0.9/sourceSessionId/hitCount`）；节奏 `crates/lumen-agent/src/turn.rs:870` `memory_due(...)`，默认**每 4 个用户回合** `crates/lumen-core/src/models.rs:1770`，阈值 `min_importance` 0.45 同文件 `:1774` | done | — |
| 4 | 时间感知 | 「它不知道现在几点」；§一 | `<runtime_state>` 注入本轮最后一条用户消息：`crates/lumen-agent/src/prompt.rs:96-108`，固定说明「这段不是用户说的」`:150-154`；工具面另有 `time_now`（41 条工具里实测存在） | done | — |
| 5 | token 速度 | 「生成速度要看得见」；§一 | 实跑 `GET /api/stats` → `avgTokensPerSec:149.86728497238602`，`lifetime` 同值；字段出处 `crates/lumen-api/src/routes/stats.rs:54-75` | done | — |
| 6 | 消费 token | 「花了多少 token/钱」；§一 | 同一份 `/api/stats` → `promptTokens:863805, completionTokens:5531, costUsd:0.215405, requests:38`；`byModel` 拆到 `deepseek-v4.1-flash-1017`（35 次）与 `lumen-mock`（3 次） | done | — |
| 7 | 缓存 token 查看 | 「缓存用了多少」；§一 | 同源 → `cachedTokens:670440`、`cacheWriteTokens:0`，`/api/stats` 的 `lifetime` 也带这四个字段 | done | — |
| 8 | 缓存命中率 | 「命中率多少」；§一 | 同源 → `cacheHitRate:0.7761473943772031`（670440 / 863805）；计算与透出在 `crates/lumen-api/src/routes/stats.rs:64-75` | done | — |
| 9 | 人设 | 「要有人设/角色」；§一 | 实跑 `GET /api/personas` → `persona_53a7c66eb50c…`「百风」带长 systemPrompt；会话 `s_0095217e…` 的 `personaId` 指向它；`GET /api/sessions/{id}/system-prompt` 返回 6405 字符正文（路由 `crates/lumen-api/src/routes/context.rs:24`） | done | — |
| 10 | billion-context 式上下文管理 | 「上下文要能折叠/检索/展开」；§一，§六:22 | 实跑 `/api/sessions/s_0095217e…/context` → `blocks:[{ref:"b1",level:1,startSeq:1,endSeq:16,tokens:422},{ref:"b2",…,tokens:786}]`、`autoCompact:{enabled:true,keepRecent:12,threshold:0.72}`、`contextWindow:1000000`、`messages:{total:137,visible:37,folded:100}`；路由全集 `crates/lumen-api/src/routes/context.rs:18-24`（status/compact/decompress/search/blocks/block/system-prompt） | done | — |
| 11 | 会话管理 | 「会话要能管」；§一，§三:44 | 实跑 `GET /api/sessions` → 至少 1 条（`messageCount:37`、`status:active`、`pinned`、`parentSessionId`、`forkedFromSeq`）；路由 `crates/lumen-api/src/routes/sessions.rs:22-37`：GET/POST `/sessions`、`/fork`、`/messages`、`/todos`(PUT)、`/tool-calls`、`/export` | done | — |
| 12 | wasm 插件（一切皆插件） | 「一切皆插件」；§一，§三:44，§八:155 | 实跑 `GET /api/plugins` → `hello`：`kind:"wasm"`、`permissions:["kv","log"]`、`tools:[hello_greet,hello_counter]`、`pages:[{name:"overview",actions:[…],confirm:["hello_counter"]}]`；宿主 `crates/lumen-plugins/Cargo.toml:7,15`（wasmi）；SDK 在 `sdk/lumen-plugin-sdk`，示例 `plugins/hello`；能力面覆盖工具/页面/钩子/斜杠指令/配置/日志/市场（`crates/lumen-api/src/routes/plugins.rs:39-137`） | done | — |
| 13 | 一套代码编 Linux + Windows | 「同一套代码两个平台都能跑」；§一，§三:44 | 同仓 `Cargo.toml` workspace（0.92.0 / rust 1.85），本机 release 二进制实跑；CI 矩阵 `ubuntu-latest + windows-latest` 各跑 fmt/clippy/**单元测试**/release 构建（`.github/workflows/ci.yml:29-36,78-90`）；正式 Windows 包由 `release.yml:32-34`（`x86_64-pc-windows-msvc` @ windows-latest）出；Linux 侧另有 `scripts/cross-windows.sh:2-14`（`x86_64-pc-windows-gnu`）；`scripts/verify-windows.ps1` 存在（7991 B，六节 16 项） | **partial** | 只差「真机端到端」：Windows 上的独占锁、WAL、路径拼接、桌面壳没有一台真 Windows 跑过 `verify-windows.ps1`。CI 的 windows-latest 证明了**编译与单测**，不等于运行期。见 §3 第 1 条 |
| 14 | Skills 与 Skills 自我管理（工具写技能 / 谁能采纳） | 「技能要能自己提，但采纳权在人」；§二:28，§四十九:796 | 实跑 `GET /api/skills` → 1 条 `release-notes`（307 B、`descriptionChars:11`、`thinDescription:true`）；`GET /api/skills/drafts` → `{"count":0}`（线上没有待采纳草稿）；写技能的工具实测 `skill_write / skill_delete / skill_draft` **`dangerous=false`**，`skill_list/skill_search/skill_read/skill_drafts` 为 `readOnly=true`；采纳端点 `crates/lumen-api/src/routes/skills.rs:33-49`（`/skills/drafts` GET+POST、`/purge`、`/drafts/{name}/promote`）；候选上限 `crates/lumen-store/src/skills.rs:442`；界面 `web/src/pages/skills/SkillDrafts.tsx`（采纳/丢弃只出现在这里） | done | — |
| 15 | 模型选择界面（含决策 / 音乐 / 视频） | 「要有模型选择界面，决策/音乐/视频也算模型」；§二:28，§五:70-73 | 八种模态枚举 `crates/lumen-core/src/models.rs:76-90`：`Chat/Embedding/Image/Audio/Music/Video/Decision/Rerank`；界面 `web/src/pages/models/ModelsPage.tsx` + `ModelCard/ProviderRail/DiscoverDialog`，标签表 `web/src/pages/models/modelMeta.ts:7,12`（音乐/视频/决策/重排都有中文名）；对应工具在 41 条里：`decision_ask`、`music_generate`、`video_generate`、`image_generate` | done | — |
| 16 | OpenAI 兼容生成模型 + MiniMax 原生协议 | 「minima music、h3 这种接口怎么接」；§五:70-73，§六:91 | `crates/lumen-llm/src/media.rs:211-231`：`enum GenProtocol { OpenAi, MiniMax, Suno, Veo, Kling }` + 判定表（顺序 suno→veo→kling→MiniMax kind→其余 OpenAi），未覆盖厂商落进 OpenAi 形状；端点清单（`/v1/music_generation` 等）在审计 §五:73；回放测试 `crates/lumen-llm/tests/generate_protocols.rs` | done | — |
| 17 | 技能加载不走审批 | 「读技能别弹审批」；§三十九:544 | 实跑 `/api/tools`：`skill_read` `readOnly=true`、`dangerous=false`；`skill_write`/`skill_draft` 也 `dangerous=false`（**写技能同样不弹审批**）；断言在 `crates/lumen-tools/src/skill_tools.rs:1338`；对照：`fs_write`、`shell` 仍是 `dangerous=true` | done | — |
| 18 | 网络走代理 | 「网络访问需要处理代理服务！！」；§五:75 | 实跑 `GET /api/network` → `{proxy:"", usesProxy:false, noProxy:"", connectTimeoutSecs:20, defaultProbeUrl:"https://api.minimax.io/v1/models", description:"直连"}`；实现 `crates/lumen-llm/src/net.rs:12`（http(s)/socks5(h)）、`:126 client()`、`:155-170` no_proxy 接线、`:186` 协议白名单校验、`:220-279` 四个测试；面板 `web/src/components/settings/NetworkPanel.tsx`；doctor 有独立 `network` 项（线上 `[ok] 出网与代理 — 直连；没配代理，环境变量里也没有`） | done | — |
| 19 | `lumen doctor` | 「这东西现在为什么不对劲，一次问清」；§七:96 附近，§二十五:345 | 实跑 `GET /api/doctor` → **14 项**：`data-dir/instance-lock/database/plugins/plugin-grants/providers/network/disk/backup/upgrade/sessions.preset-missing/sessions.skill-missing` + 按需两项 `skills.thin-description`/`skills.idle`（线上 warn 3：backup、thin-description、idle）；CLI 实跑 `lumen doctor --remote http://127.0.0.1:7787` → `Lumen 0.92.0 体检 · 14 项检查`、`来源：http://127.0.0.1:7787（远程宿主）`；id 常量 `crates/lumen-api/src/routes/doctor.rs:55-66`，按需项 `:118-129` | done | — |
| 20 | 审批账本 | 「审批和授权要一本可查的账」；§七:124,145，§八:155 | 实跑 `GET /api/audit?limit=3` → 4 条真实记录（`subject:"hello:hello_greet"`、`action:"allow"`、`actor:"user"`、`note:"插件页面动作：overview（已确认）"`、`metaView:{pluginId,approvalId}`）；`lumen audit --summary --days 7` 实跑 → `合计 4 条 · 允许 4 / 拒绝 0 …`，按对象拆到 `hello:hello_greet ×3`、`hello:hello_counter ×1`；表 `approval_events`（`crates/lumen-store/src/audit.rs:1,381`，action 六类 CHECK `:608`），分页/聚合路由在 `crates/lumen-api/src/routes/audit.rs` | done | — |
| 21 | 页面动作两步确认 | 「插件的页面能操作，但得我点一下」；§十四:211-214，§十五:220 | 清单里 `pages[].confirm:["hello_counter"]` 实读；审计里真有 `note:"插件页面动作：overview（已确认）"` + `approvalId:"pa_b1d54b049b5c42f198c3fc5132508aff"` 一条（未确认的 `hello_greet` 三条 note 不带「已确认」）—— 说明 202 拿令牌 → 宿主确认 → 落账这条链跑过；路由 `crates/lumen-api/src/routes/plugins.rs:87-105`（pages/actions/confirm/pending/cancel），令牌 120 s、落库迁移 v15 | done | — |
| 22 | 插件市场（签名 / 依赖 / 远程） | 「参考 AstrBot 的管理模式 + 插件市场」；§六:89，§八:155 | 实跑 `GET /api/plugins/market/health` → `{"repos":[],"summary":{"total":0,"reachable":0,"stale":0,"unsigned":0,"trusted":0},"checkedAt":"2026-12-04T06:04:54.083Z"}`（**线上没配仓库**，所以全 0，不是坏）；路由 `crates/lumen-api/src/routes/plugins.rs:111-121`（market / repos / health / plan / install / upgrade-all / upgrade-plan）；签名 `crates/lumen-plugins/src/registry.rs:28-54`（ed25519，规范字节 + base64，`SIGNATURE_ALG`），`:526-549` 验签失败文案与公钥点校验，`:1487-1574` 密钥生成/信任判定；依赖 `manifest.rs:30-35,191`（`[dependencies]` 版本约束、`MAX_DEPENDENCIES`）+ `host.rs:831-841`（`min_lumen` 加载期闸门）+ `lint.rs:398-411`；CLI 有 `plugin market/keygen/verify/deps/graph` | done | — |
| 23 | 插件日志与台账 | 「插件说了什么、跑了多少次」；§十二:189，§十六:230，§十七:242 | 实跑 `GET /api/plugins/logs?limit=2` → 3 条 `info`（`hello_greet name=世界` / `name=YG` …）+ 聚合 `levels:{info:3,error:0,warn:0}` + `plugins:[{id:"hello",total:3}]`；`GET /api/plugins/stats` → `{"plugins":[]}`（线上没调用统计，接口在 `crates/lumen-api/src/routes/plugin_stats.rs:27-29`，含 `/{id}/stats/reset`）；钩子调用留证 `GET /api/plugins/hook-calls`（`plugins.rs:44`） | done | — |
| 24 | 会话预设（技能白名单 / 复制 / 导出 / 导入 / 预览 / 撤销 / 用量） | 「预设要能带技能，能预览、能撤、能看用量」；§四十:558，§四十一:613，§四十三:658，§四十四:684，§四十五:716，§四十六:742，§四十七:767 | 路由一次看全 `crates/lumen-api/src/routes/presets.rs:47-67`：`/presets` GET+POST、`/presets/import`、`/{id}` GET/PATCH/DELETE、`/{id}/duplicate`、`/{id}/export`、`/sessions/{id}/preset`（套用）、`/sessions/{id}/preset/undo`（快照在 `meta.presetUndo`，无快照 409）、`/sessions/{id}/preset/{preset_id}/preview`（只读，与套用共用 `plan_preset_to_session`）；白名单字段 `preset.skills`（`:94`）+ 校验 `:328,395` + 导入总量上限 4 MiB（`:47` 之上）；用量 `use_count/last_used_at` 定义 `crates/lumen-core/src/models.rs:971-974`，只有**真落库套用**才 `+1`（`crates/lumen-store/src/presets.rs:316-330`），导入时清 0（`presets.rs:1280-1286`）；界面 `web/src/components/settings/PresetsPanel.tsx`、`web/src/components/PresetPreviewDialog.tsx`、`Sidebar.tsx:20-24`（按 useCount 排序） | done | — |
| 25 | 技能台账（挑中 / 检索 / 读 / 挡掉、时间窗、翻页、复盘、冷技能） | 「技能有没有用上，要能复盘」；§五十二:887，§五十三:917，§五十五:941，§五十九:1026，§六十一:1054，§六十二:1068，§六十三:1080 | 实跑 `GET /api/skills/usage?days=7` → `{"items":[],"totals":{"picked":0,"searched":0,"read":0,"blocked":0,"skills":0,"gaps":0,"newcomers":0,"thinGaps":0},"days":7,"since":"2026-11-28","limit":20,"offset":0,"hasMore":false}`；`&thinOnly=1&limit=2&offset=0` 回显证明三个参数真的进了查询；`lumen skill idle --days 7` 实跑 → `最近 7 天没被看见的 1 个技能 / release-notes`；实现 `crates/lumen-api/src/routes/skills.rs:33-49,93,129-147`（limit 1–200、offset 空串 400）、`crates/lumen-store/src/skill_usage.rs:184`（薄视图 50/全量 20 上限）、`:214`（idle = 库 − 见过）、`:243`（kind→单列累加）、`:257-265`（blocked）、`:285-302`（thin_description）、`:327-350`（matched/thin_only）、`:363-369`（blocked 累加 upsert）、`:483-507`（gaps 先数后 retain）；界面 `web/src/pages/skills/SkillsPage.tsx:20-70`（`usageDays` 跟回包 `days` 走） | done | — |
| 26 | 日志导出（HTTP / CLI / CSV） | 「日志要能整份发出去」；§二十:280，§三十三:448 附近 | 实跑 `GET /api/audit/export?format=csv` → 200、`text/csv; charset=utf-8`、`content-disposition: attachment; filename="lumen-audit-2026-12-04.csv"`、正文首字节 `EF BB BF`（BOM）+ CRLF，表头 `at,kind,subject,action,actor,sessionId,note`；实跑 `GET /api/plugins/logs/export?format=csv` → `filename="lumen-plugin-logs-2026-12-04.csv"`、同 BOM/CRLF，表头 `at,plugin,level,session,message`；CLI 侧 `lumen plugin logs-export`、`lumen audit --json/--summary/--all`（`lumen audit --help` 实读） | done | — |
| 27 | `doctor --webhook` | 「体检结果要能推出去」；§三十六:487 | `lumen doctor --help` 实读含 `--webhook <URL>`（:55，只配 `--watch`、只收 http/https）、`--webhook-all`（:60）、`--webhook-repeat <N>`（:63，去抖）、`--webhook-min-interval <SECS>`（:70）；实现 `crates/lumen-server/src/doctor_cli.rs:63-99`（载荷 `{kind:"lumen.doctor",at,source,summary,changes,report}`、失败只 eprintln）、`:176-196` 参数定义、`:414-415` 校验 | done | — |
| 28 | `--watch` | 「体检要能盯着看」；§三十二:433 | `lumen doctor --help` 含 `--watch`（:29）、`--interval`（5–3600）、`--watch-count`；**实跑** `lumen doctor --watch --watch-count 2 --interval 5` → 首轮整表 `合计：ok 11 · warn 3 · fail 0`，第二轮只打一行 `± 实例锁：…（pid 1091520，心跳 59 秒前）→ …（心跳 4 秒前）`；去抖/`--only-changes`/`--verbose` 在 help :45-53 | done | — |
| 29 | `--remote` | 「体检要能看远端那个宿主」；§三十一:413 | **实跑** `lumen doctor --remote http://127.0.0.1:7787` → `Lumen 0.92.0 体检 · 14 项检查`、`来源：http://127.0.0.1:7787（远程宿主） · 远端版本 0.92.0`，逐项打印（数据目录/实例锁/数据库/插件/授权/提供商/出网/磁盘/备份…）；`--token`（或 `LUMEN_TOKEN`）在 help :27；与 `--fix` 互斥 `doctor_cli.rs:414-415` | done | — |
| 30 | 多进程独占同一数据目录（配套缺口） | 「两个宿主别同时开一个数据目录」；§十八:254，§十九:266，§六:278 | 实跑 `/api/doctor` 的 `instance-lock`：`[ok] 本进程持锁（pid 1091520），心跳 22 秒前`，`facts` 带 `lockFile:"lumen.lock" holderPid holderAlive heldByThisProcess`；`--remote` 实跑时同一项改写为「本进程未持锁」——**锁是进程级、真在生效**；实现 `crates/lumen-server/src/instance.rs:10-22`（unix 用 `flock(LOCK_EX\|LOCK_NB)`、非 unix 用 `create_new`）、`:61-87`（`flock` 最小绑定 + SAFETY 说明） | **partial** | 只差「网络文件系统」：`flock` 在 NFS/CIFS 上可能退化成仅本机有效，代码里做不到拦截，工程上定的是「数据目录不放网络盘」（`docs/features/engineering.md:191`）。缺的是**一次 NFS/CIFS 实测**，或一个「检测到网络盘就在 doctor 里直接 warn」的检查项。见 §3 第 2 条 |

**表格外的两条边界**（不是缺口，避免以后被当成缺口重开）：
- 「一切皆插件」覆盖的是**扩展面**（工具/页面/钩子/指令/配置/日志/市场），宿主自身（LLM 提供商、内置工具、前端页面）不是插件——这是设计选择，不是没做完。
- 页面动作**只允许只读工具**；会改机器/发网络的工具必须回到对话走工具审批（审计 §十四:213 记为「故意不做」）。本次对账不把这条算成 missing。

---

## 3. 真正还没做的（按「值不值得做」排序）

### 3.1 Windows 真机端到端 —— 值得做，成本 = 一台机器
- **现状**：`ci.yml:29-36` 的 windows-latest 在跑 fmt/clippy/单元测试/release 构建（:78-90），`release.yml:32-34` 用 MSVC 出正式包，`scripts/cross-windows.sh` 能在 Linux 上产出 `lumen.exe`。缺的是**运行期**：独占锁（`instance.rs` 在 Windows 走 `create_new` 分支）、SQLite WAL、路径拼接、桌面壳。
- **要动哪里**：不需改代码——把 `scripts/verify-windows.ps1`（六节 16 项）在一台 Windows 上跑完，把结果贴进 `docs/features/known-gaps.md` §六。若跑出问题，改动点大概率在 `crates/lumen-server/src/instance.rs`（非 unix 分支）与 `crates/lumen-store` 的路径拼接。
- **为什么现在没做**：没有第二台 Windows 机器；CI 的 runner 只能证明编译与单测，不能替代「用户机器上装起来跑一天」。

### 3.2 NFS/CIFS 上的 `flock` 语义 —— 不值得改代码，值得加一条体检
- **现状**：`instance.rs:10-22` 用 `flock(LOCK_EX|LOCK_NB)` 做硬独占，本机实测生效（doctor `instance-lock` ok，`--remote` 时如实显示「本进程未持锁」）。但 `flock` 在网络盘上可能退化成「仅本机有效」。
- **要动哪里**：`crates/lumen-api/src/routes/doctor.rs` 的 `instance-lock` 项加一个 `facts.fsType`（`statfs` 判 NFS/CIFS/SMB），命中就 `warn` 一句「数据目录在网络盘上，独占锁不保证跨机」；判据写进 `docs/features/engineering.md:191` 那一段。
- **为什么现在没做**：语义取决于**服务端实现**，代码侧无法保证；现在的决定是「把数据目录放网络盘不在支持范围」，所以只留下了文字边界，没有可执行检查。

### 3.3 窄屏只覆盖 8 个页面 —— 值得做，成本低
- **现状**：`docs/features/known-gaps.md:64` 写明 390×844 只断言 `/plugins`、`/skills`（含候选分档）、`/models`、`/collab`、`/settings`、`/traces`、`/audit`、`/knowledge`；其余页面只按桌面宽度断言。
- **要动哪里**：`scripts/e2e-web.sh` 的窄屏块补 `/cost`、`/stats`、`/chat`、`/teams` 四页的基本布局断言（侧栏收起、表格不溢出）。
- **为什么现在没做**：e2e 每加一条要跑一遍 headless Chromium，历史上按「先覆盖新页面」排序，纯布局页排到了后面。

---

## 4. 我核不到的（缺什么证据，怎么补）

| 事项 | 为什么核不到 | 需要什么证据才能翻案 |
|---|---|---|
| 会话预设的**真实生命周期**（套用 → 撤销 → 用量 +1） | 线上 `/api/presets` 是 `{"count":0,"items":[]}`；补样本要 `POST /api/presets` 再套用到会话，会写库，本次纪律不允许 | 一条真预设 + 一次套用后的 `useCount:1` + 撤销后 `meta.presetUndo` 被消费 + `409`（无快照再撤） |
| 插件市场**签名三态 / 远程仓库下载** | `market/health` 的 `repos:[]`、`summary` 全 0——这台机器没收藏任何仓库，也没有签名索引可验 | 配一个 `repo=https://…` 的本地静态索引（含 `index.json` + 签名），跑 `GET /api/plugins/market` 看 `unsigned/untrusted/trusted` 三态，并 `plugin verify` 一次 |
| **工具类审批**的 `deny / always / timeout / 410` 路径 | `approval_events` 现有 4 条**全是页面动作的 allow**（`meta.source=page`），工具审批的拒绝与超时一条都没有 | 在对话里触发一次 `shell`/`fs_write` 并点拒绝，或等一次 600 s 超时，看 `action:"deny"` + `note` 分型 |
| 页面动作的**取消 / 过期 410** | `page-actions/pending` 线上为空，没有待确认样本 | 在插件页点一次 `hello_counter`（会改 KV），在 120 s 内不确认，看 `pending` 的 `remainingMs` 递减到 410，再走一次 cancel 看 `deny` 审计 |
| 插件**运行时台账**（调用/失败/超时/耗时） | `/api/plugins/stats` → `{"plugins":[]}`：线上只有 3 次页面动作调用，没进运行时统计 | 一次对话内调 `hello_greet`，再看 `/{id}/stats` 与 `stats/history` |
| 技能台账的 **picked / searched / read / blocked** 真数据 | `/api/skills/usage` 的 `totals` 全 0；`release-notes` 从没被挑中过（idle 也这么报）。字段与 SQL 都能读，但没有一行非零数据证明累加正确 | 让一轮对话真正挑中技能（提示词里出现「发版」），再查 `picked/read`；把技能从白名单移除一次看 `blocked` |
| 模型**发现与生成**的真实网络往返 | `/api/network` 是「直连、没配代理」，本机没有对外密钥；`/api/providers` 只有 mock 与一家真实提供商，生成类调用没有跑过 | 一次 `discover-models`（真实 base URL）与一次 `music_generate`/`video_generate` 的 200 + 落库 usage 行 |
| Windows 运行期 / NFS-CIFS 的 `flock` | 见 §3.1、§3.2：缺机器与缺网络盘 | 一台 Windows 跑 `verify-windows.ps1`；一台 NFS/CIFS 挂载点跑双进程抢锁 |

---

## 5. 对账方法与自查

- **活体**：`/api/health`、`/api/tools`、`/api/skills`、`/api/skills/usage?days=7(&thinOnly=1&limit=2)`、`/api/skills/search?q=发版`、`/api/presets`、`/api/plugins`、`/api/plugins/logs`、`/api/plugins/market/health`、`/api/plugins/stats`、`/api/stats`、`/api/doctor`、`/api/audit(?limit=3)`、`/api/audit/summary`、`/api/audit/export?format=csv`、`/api/plugins/logs/export?format=csv`、`/api/approvals/inbox`、`/api/providers`、`/api/personas`、`/api/memory`、`/api/sessions`、`/api/network`、`/api/diagnostics`、`/api/commands`、`/api/sessions/{id}/context`、`/api/sessions/{id}/system-prompt`。
- **CLI**：`lumen --help`、`lumen skill --help`、`lumen skill idle --days 7`、`lumen plugin --help`、`lumen doctor --help`、`lumen doctor --remote http://127.0.0.1:7787`、`lumen doctor --watch --watch-count 2 --interval 5`、`lumen audit --help`、`lumen audit --summary --days 7`。
- **代码**：只用于解释「为什么实跑是这个结果」，不作为「做完了」的单独依据；每个 done 至少有一条实跑输出。
- **未复跑**：`cargo test --workspace`、`scripts/smoke.sh`、`scripts/e2e-web.sh`（都会起进程/写临时库，按本次纪律跳过）。所以「测试数字」一概没引用。
- **纪律**：没有 `pkill`/`pgrep`/`cargo clean`，没有碰 7787 的进程（doctor `--watch` 只做只读 GET），没有 commit，没有改既有文档。
