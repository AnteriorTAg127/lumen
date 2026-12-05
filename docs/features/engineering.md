# 里程碑 G：工程化护城河

> 目标：让"能跑"变成"可验证、可回归、可发布"。不新增用户功能，但让后面每一个功能都更便宜。

## 1. 为什么现在做

前四个里程碑（Web 版、桌面 + MCP、编排 + 知识库、成本与可靠性）把功能面铺开之后，问题从"缺功能"变成"改一处不知道会不会碰坏别处"：

- `fmt` / `clippy` 在 CI 里是 `continue-on-error`，代码风格只能靠自觉；
- 没有端到端事件的快照，SSE 事件顺序改坏了只有肉眼能发现；
- 没有性能基线，上下文统计从 3 ms 变成 30 ms 也没人报警；
- 没有统一的"实例健康"视图，排查要靠 `/api/meta` + 数据库 + 猜。

## 2. 四件事

### 2.1 门禁变硬

| 检查 | 之前 | 之后 |
| --- | --- | --- |
| `cargo fmt --check` | 允许失败 | **必须通过** |
| `cargo clippy --all-targets -D warnings` | 允许失败 | **必须通过** |
| `cargo test --workspace` | 必须通过 | 必须通过（基线 1089 用例） |
| `tsc --noEmit` | 只在本机跑 | CI 独立 job，**必须通过** |
| `scripts/smoke.sh` | 只在本机跑 | CI 独立 job（685 项断言），**必须通过** |
| `scripts/e2e-web.sh` | 只在本机跑（需 chromium） | 真实浏览器（CDP + headless Chromium）断言 66 组（独立插件页 `/plugins` 与其依赖关系图、插件页的页面动作桥（iframe 内点按钮 → 宿主代调只读工具）、插件页的加载警告、聊天页 `/`、`/skills`、`/models`、`/traces`、`/audit`、`/stats`、`/knowledge` 与设置页的提供商 / 人设 / 通用 / 插件 / 插件页面桥 / 插件市场 / 插件市场升级 / 插件市场能力徽标与网络确认层 / 远程插件市场（http 地址） / 插件市场签名 / 插件市场依赖 / 插件依赖详情 / Prompt 模板 / 关于 / 插件页窄屏（390×844） / 技能页窄屏（390×844） / 插件页运行时证据（台账 · 按天台账 · 钩子调用记录） / 模型页窄屏 / 协作页窄屏 / 设置页窄屏（390×844） / 插件页「导出全部」报告 / 插件日志聚合页 `/logs`（含导出 CSV 下载） / 设置页·会话预设 / 聊天页·套用预设 / 聊天页·新建会话选预设 / 设置页·预设生命周期（含技能白名单） / 聊天页·会话技能白名单 / 聊天页·套用预设预览 / 聊天页·撤销上次套用 / 设置页·会话预设用量 / 设置页·预设导出连技能 / 技能页·候选技能（采纳/丢弃/覆盖确认） / 技能页·候选技能沉睡与清理（分档 · 批量清理）/ 技能页·候选技能窄屏 / 技能页·检索索引（检索面板 · 索引统计 · 窄屏） / 技能页·使用台账（挑中 · 检索 · 读）与窄屏 / 技能页·复盘条（被挑中却没读过）分「新来的」与「一直被跳过的」两组 / 技能页·描述过短提示（行内提示 + 复盘条里的「描述短」标记） / 技能页·台账名单翻页（「还有 N 条」按钮 · 累积 · 关筛选清零）/ 技能页·概览页「N 个描述太短」统计与窄屏 / 技能页·编辑器描述实时字数（`data-skill-desc-count`，含 emoji 码点与 11+1 空格的不对称） / 技能页·台账「挡掉」列（五列表 · `—` 与正数 · 合计与解释句）与演示模式下的技能详情/保存/开关/删除替身 / 技能页·台账时间窗 1/7/30 天（URL 记档 · 切档归零 offset）/ 技能页·冷技能（「没被用过」标记 · 只看冷的开关 · URL `idleOnly`） / 技能页·从诊断到修（点冷标记或台账入口 → `?skill=&focus=description` 深链，焦点落到描述框 · 白名单提示 · 缺失名字面板 · 窄屏） / 技能页·加进会话白名单（浮层 · 已在白名单灰行 · 并集不顶掉旧项 · toast 与回读）/ 成本页窄屏（390×844） / 统计页窄屏（390×844） / 聊天页窄屏（390×844） / 编排页窄屏（390×844） / 定时任务页与其窄屏（390×844） / 定时任务页·自动暂停（「已自动暂停」状态 · 原因块 · 「恢复运行」· 刷新回种子） / 定时任务页·救急面板（诊断头 · 停因分布 · 最近 5 轮 · 建议纯文本 · 草稿追加收敛条件 · 只恢复与用草稿恢复 · 窄屏） / 定时任务页·恢复后的对比（运行历史里「变好了/还是一样/更差了」chip 与基线 tooltip） / 定时任务页·恢复尝试时间线（两颗以上圆点 · 更差建议 · 回退上一版提示词浮层 · 每版提示词战绩与「回到这一版」· 每版差异行展开 · 跨任务停因透视 · 反查到具体任务并可提高步数上限 · 改动后回访 · 连续两次没用直说瓶颈不在步数） / 定时任务页「最近结果」（展开/收起 · 跳转入口 · 失败行同屏）与窄屏 / 聊天页·按消息锚点定位（`?message=` · 定时来源徽标 · 找不到时 URL 不动） / 定时任务页·运行历史（懒加载展开 · 三种结局 chip · 跳消息 · 更早记录补白 · 窄屏） / 定时任务页·步数与停因（`N 步 · 正常回答/只调了工具/撞到步数上限/出错`）与窄屏）共 1133 项并截图，不进 CI |
| wasm 插件构建 | 允许失败 | **必须通过** |
| 覆盖率 | 无 | 生成 `lcov`，报告进 PR summary（阈值暂不强制） |
| 基准 | 无 | 每次 push 跑一次轻量基准，产物可下载（不比较阈值） |

`web/dist` 仍是编译期依赖，所有 cargo 步骤排在"构建前端"之后。

### 2.2 SSE / 事件契约快照

`crates/lumen-api/tests/turn_events.rs`：用 Mock 提供商跑一个完整回合，把事件序列（`type` + 关键字段）与 `tests/snapshots/mock_turn.events.json` 逐条比对。

- 允许变化的部分：`turnId`、`messageId`、`sessionId`、时间戳、token 数字、`traceId` —— 比较时归一化成 `<id>` / `<n>`；
- 不允许静默变化的部分：事件**种类与顺序**、工具调用 id 与名字、`messageCreated` 的 role 序列、`turnFinished.status`；
- 更新快照的唯一方式：`UPDATE_SNAPSHOTS=1 cargo test -p lumen-api --test turn_events`，diff 必须人工看一眼再提交。

这样"顺序改了"会变成一条失败断言，而不是上线后前端少渲染一块。

### 2.3 性能基线

`scripts/bench.sh`：一条命令产出 Markdown 表格（`docs/bench.md`）。

| 测点 | 手段 |
| --- | --- |
| 冷启动 | 起进程到 `GET /api/health` 200 的毫秒数 |
| 首 token 延迟 | SSE 首个 `textDelta` 与请求发起的差值 |
| 生成速度 | `usage.tokensPerSec` |
| 会话列表 | 500 会话下取 200 条 |
| 记忆检索 | 500 条记忆的中文查询 |
| 知识库检索 | 200 分片混合检索 topK=10 |
| 上下文状态 | 200 消息会话的 token 统计 |
| 诊断端点 | 全表计数 + 目录体积 |
| 体积 | 二进制、数据库、RSS、线程数 |

每个测点跑 `ROUNDS` 轮，报中位数与 p95。用途是**抓回归**，不是对外承诺。

### 2.4 诊断端点

`GET /api/diagnostics`（需要令牌）一次返回：

- `counts`：`sessions` / `messages` / `context_blocks` / `memories` / `documents` / `chunks` / `embeddings` / `plugins` / `traces` / `tracesRunning` / `attemptsOpen` / `jobsPending` / `healthOpen` / `schemaVersion`；
- `storage`：数据目录、`lumen.db` / `-wal` / `-shm` 体积、目录总占用；
- `integrations`：工具数、插件数与启用数、MCP 服务器数与已连接数、挂起审批数；
- `process`：RSS、线程数（Linux 读 `/proc`，其它平台返回 `null`）。

健康判据写成明规则，供 smoke 与运维共用：

| 信号 | 正常 | 异常含义 |
| --- | --- | --- |
| `tracesRunning` | 0（进程存活期间会有 1） | 长期 >0 说明回合卡住，跑 `POST /api/maintenance/recover` |
| `attemptsOpen` | 0 | 有未结算尝试，同上 |
| `jobsPending` | 长时间不降 | 知识库 worker 卡住，看 `documents.status` |
| `healthOpen` | 0 或短暂 >0 | 提供商被熔断，等冷却或手动恢复 |
| `storage.dbBytes` | 稳定增长 | 突然翻倍通常是 trace/attempts 没清理 |

## 3. 落地清单

| 项 | 文件 |
| --- | --- |
| 诊断计数 | `crates/lumen-store/src/diagnostics.rs` |
| 诊断端点 | `crates/lumen-api/src/routes/health.rs`（`/diagnostics`） |
| 事件快照测试 | `crates/lumen-api/tests/turn_events.rs` + `tests/snapshots/mock_turn.events.json` |
| 基准脚本 | `scripts/bench.sh` → `docs/bench.md` |
| CI 门禁 | `.github/workflows/ci.yml`（`web` / `check` / `smoke` / `bench` / `coverage` / `wasm` 六个 job） |
| smoke 扩展 | `scripts/smoke.sh`（诊断端点 + 健康判据） |

## 4. 验收

- `cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings` 通过；
- `cargo test --workspace` 全绿，含事件快照；
- `pnpm exec tsc --noEmit` 与 `pnpm build` 通过；
- `scripts/smoke.sh` 通过（≥ 621 项）；
- 新克隆先跑一次 `git config core.hooksPath .githooks`，否则 `pre-commit` 的密钥扫描不会执行；
- `scripts/bench.sh` 能产出表格，`docs/bench.md` 入库；
- CI 六个 job 全绿（其中 `bench` 与 `coverage` 允许慢，但不允许红）。

## 5. 构建目录预算

`target/` 常驻不超过 **32 GiB**（本机 `cargo-target-gc` 与人工检查都按这条线）：

```bash
du -sh target                       # 先看总量
cargo target-gc scan                # 看哪些能回收（默认只报 reclaimable）
rm -rf target/debug/incremental     # 首选：只丢增量缓存，约 -8 GiB，代价是下次编译稍慢
cargo target-gc clean --profile-cache --confirm   # 再不够时丢 profile 缓存（会明显变慢）
```

顺序固定：先 incremental，再 profile cache，最后才 `cargo clean -p <crate>`。
本机还见过一个不常见的胖子：**cargo 1.100 把集成测试的可执行文件放进 `target/debug/build/<pkg>/<unit-hash>/out/`**，每换一次 unit hash 就多一份（`lumen-api` 一度 8.5 GiB、整个 debug 36 GiB）。这些是可删的副本，清掉不影响源码与下次构建（只是对应测试目标要重编一次）：

```bash
du -sh target/debug/build/* | sort -h | tail -5
find target/debug/build -maxdepth 5 -path "*/lumen-*/out/*" -type f -size +10M -delete
```

### 5.1 守卫脚本

上面这套顺序已经脚本化，免得每次靠记忆：

```bash
scripts/target-budget.sh                # 只报告：总量、debug/release/incremental/build 分项、build/out 最大的 5 个
scripts/target-budget.sh --enforce      # 超预算才动手，顺序固定：测试二进制副本 → incremental → cargo clean --profile dev
BUDGET_GIB=24 scripts/target-budget.sh  # 临时改线
```

- 退出码：`0` 在预算内，`1` 超预算但只报告（未加 `--enforce`），`2` 回收后仍超。
- **永远不删 `target/release`**：那是给用户直接跑的产物，重建要几十秒到几分钟且需要联网拉依赖。
- 为什么第一刀是 `build/<pkg>/out` 而不是 `incremental`：集成测试的可执行文件是**整份复制**（单个 455 MB），删了只让对应测试目标重编；`incremental` 删了会让接下来每次编译都退回全量，代价更大。脚本里 `find` 只匹配 `*/lumen-*/out/*`，不会碰第三方构建脚本的输出（`wasmi`、`lopdf` 那些 ffi/rlib 在别的路径下）。

任何时候都不在 `pnpm build` 进行中跑 Rust 测试——`rust-embed` 会在编译期抓到空 `web/dist`，`tests::index_is_embedded` 会红。

## 6. 数据目录独占

同一个 `--data-dir` 只允许一个宿主进程。这不是防 SQLite 写坏（WAL 兜得住），而是防三件只活在进程内存里的东西错位：插件运行时台账被两个 flush 循环各记一遍、「页面动作待确认令牌」两边各看各的、插件目录扫描互相覆盖 `index.json`。所以 `lumen` 在 `AppConfig::resolve` 之后、`Store::open` 之前先抢 `<data-dir>/lumen.lock`。

锁文件是一个小 JSON（单行，键按字母序输出）：

```json
{"exe":"lumen 0.48.0","heartbeatAt":"2026-12-01T01:02:45.113Z","instance":"9f3c1a70b2d4","pid":1234,"startedAt":"2026-12-01T00:57:45.120Z"}
```

- `pid`：持有者进程号；`instance`：随机 12 位 hex，用来区分 pid 复用；`startedAt` / `heartbeatAt`：RFC3339；`exe`：二进制版本。
- **排他权在 unix 上是 `flock(2)`**：打开 `lumen.lock` 后打一把 `LOCK_EX | LOCK_NB`。非阻塞是必须的——启动路径上不能挂住等人。`create_new` 退化成「这个文件是不是我刚建的」探针，只用来决定首次启动时要不要等内容落盘，不再是抢锁手段。
- 顺序是「先拿 `flock`，再读内容、判活、覆盖/接管」。能走到「读出来是一条陈旧记录」这一步，锁一定在自己手里，写不写由自己说了算——原来那条「两个进程都读到陈旧、各自覆盖、最后一个写的赢、两个都起来」的死角就堵在这里。
- 拿不到 `flock` 但内容看着陈旧（空文件、半截 JSON、pid 已死）→ 说明另一个进程正在接管这把锁：读 10 次 × 30ms 再看，仍拿不到就按 Busy 退出（退出码 3），**全程不写文件**。
- 非 unix 没有 `flock`，`Contended` 只表示「文件已经存在」，所以判陈旧的接管走「删掉 → `create_new`」：两个进程同时判陈旧时只有一个能重建成功，另一个回到等待。这条路径是 `kill -9` 之后 Windows 还能起来的唯一保证。
- 心跳复用台账 flush 的 60 秒循环（`spawn_stats_flush` 里顺手 `touch`），不额外起定时器。unix 上心跳是**原地覆写持锁 fd**（一次 `pwrite`，`heartbeatAt` 定宽所以长度不变），读者看到的是完整旧行或完整新行，锁文件在持锁期间始终可 `cat`；非 unix 仍写临时文件再 `rename`。
- 退出走 `Drop`：正常返回、panic 展开、SIGINT/SIGTERM 的优雅关闭都会经过，**先删锁文件、再关 fd**（关 fd 才真的放 `flock`）。顺序反过来会出问题：先放锁再删，另一个进程立刻 `flock` 成功，紧接着文件被 unlink，它锁住的就成了一个没有名字的旧 inode，第三个进程建新文件又能拿到锁——两个都起来。反方向是安全的，因为接管方拿到锁之后还会复核 inode（`st_dev` + `st_ino` 与路径当前指向的一致），不一致就重开、重试。`kill -9` 时内核自动放锁，锁文件内容留着，由下一次启动判活接管。

抢锁与判活的判定表：

| 环节 | unix | 非 unix（Windows） |
| --- | --- | --- |
| 谁保证排他 | `flock(LOCK_EX \| LOCK_NB)` 钉在 `lumen.lock` 的 inode 上 | `OpenOptions::create_new(true)` 抢创建；判陈旧时「删掉再 `create_new`」接管 |
| 判活（决定「接管还是报忙」） | `/proc/<pid>` 是否存在；没有 `/proc` 的 unix（macOS）退回心跳 | `heartbeatAt` 是否在 5 分钟内 |
| `kill -9` 之后 | 内核放锁；锁文件残留，下次启动看 pid 判陈旧 | 没有对等物，只能等心跳超时（默认 5 分钟） |
| 心跳落盘 | 原地覆写持锁 fd（长度不变） | 临时文件 + `rename` |
| 构造出的窄竞态 | 已堵住 | **仍在**，见「已知边界」 |

JSON 解析失败、字段缺失、pid 为 0 都按陈旧锁处理；本次 `create_new` 刚建出来的空文件不等，直接写。接管时打一行 `接管了 pid 1234 留下的陈旧锁（心跳停在 …）`。

第二个进程抢不到锁时打印三行并以退出码 **3** 退出，两种现场：

| 现场 | 判据 | 第三行 |
| --- | --- | --- |
| 持有者还活着 | 撞上别人的 `flock` 且读到的 pid 还在（或自己拿到了 `flock`、但记录里的 pid 还活着——那是不 `flock` 的旧版本） | 确实要并行跑（比如只读排查），设 `LUMEN_ALLOW_MULTI=1` 再启动——但两个进程会各自记账，台账数字会偏大。 |
| 正在被接管 | `flock` 在别人手里，但文件内容陈旧/读不全 | 另一个进程正在接管这把锁，稍后重试；确实要并行跑就设 `LUMEN_ALLOW_MULTI=1` 再启动（两个进程会各自记账，台账数字会偏大）。 |

第一种现场的三行：

```text
数据目录已有宿主在跑（pid 1234，启动于 …，最后心跳 …）
数据目录：/home/…/.local/share/lumen
确实要并行跑（比如只读排查），设 LUMEN_ALLOW_MULTI=1 再启动——但两个进程会各自记账，台账数字会偏大。
```

`LUMEN_ALLOW_MULTI=1`（也接受 `true` / `yes` / `on`）时第二个进程不退出：打一行 warn，自己的锁另存为 `lumen.lock.<pid>`，退出时只删这一份，主锁留给原来的宿主；这份旁路锁不参与 `flock`。

已知边界：

- **Windows 上仍是窄竞态**：`create_new` 只有一个能成功，但从建成空文件到 JSON 写完之间有微秒级窗口，另一个进程此时 `create_new` 失败、读到的内容可能不完整；判陈旧的接管要「删掉再建」，两个进程同时判陈旧时都可能删掉重建（单测 `concurrent_acquire_only_one_wins` 因此只钉在 unix 上）。靠「pid 二次校验」也缓解不了——Windows 上没有可靠的 pid 存活查询，判活只能看心跳。要对称解决得用命名互斥体（`CreateMutexW`）或 `LockFileEx`，这次没做，也没假装做了。
- unix 上 `flock` 的语义是「同一个打开文件描述」：同一进程内两次 `acquire` 也互斥（单测就靠这一点断言「第二个得到 Busy」）。`std` 打开的 `File` 带 `O_CLOEXEC`，`Command` 拉起的子进程不继承这把锁；但自己 `fork()` 且不 `exec` 的子进程会继承同一个打开文件描述，父退出后锁还捏在子进程手里——不会双开，只是后来者会看到 Busy 而不是接管。
- 「陈旧」的判据仍是 PID 和心跳，天然有 TOCTOU：读完 pid 到覆盖之间对方可能刚起或刚死。它不再影响正确性（覆盖只发生在持锁状态下），只影响体验——极端情况（对方接管很慢、或接管方被 `SIGSTOP` 卡住）会让本该接管的一方多等 10 × 30ms 后报 Busy，退出码 3，重跑一次就好。
- pid 复用仍会误判：unix 上只看 `/proc/<pid>` 在不在，pid 被别的进程复用时会把陈旧锁当活锁。容器里 `/proc` 是各自命名空间，跨容器看不到对方 pid（各自的 `--data-dir` 本来就该分开）。
- 非 unix 靠心跳，`LUMEN_STATS_FLUSH_SECS=0` 关掉 flush 时就没有心跳了，5 分钟后会被下一个进程当成陈旧锁；Windows 上不建议关 flush。unix 不受这条影响（判活看 `/proc`）。
- 接管那一刻新内容可能比旧内容长：先写后截尾，中间一瞬非持锁读者可能读到尾部残留。我们自己的读取按「内容不完整」重试 10 × 20ms；`cat` 类读者（`scripts/smoke.sh`）发生在稳态，不受影响。
- 混跑旧版本二进制（≤0.47，无 `flock`）仍是未被支持的组合：它只做 `create_new` 与「临时文件 + rename」心跳。新版先读到它那条活记录会照常报 Busy；但它一次心跳 `rename` 就把 `lumen.lock` 换成新 inode，新版手里那把 `flock` 立刻失去意义（锁还在，但锁的不是这个路径了），`Drop` 时还会把对方那份删掉。升级期间别让新旧版本同时指向一个数据目录。
- `flock` 在网络文件系统（NFS/CIFS）上的语义取决于服务端实现，可能退化成「仅本机有效」；数据目录放网络盘不在支持范围。体检的 `data.dir-fs`（0.94.0，`crates/lumen-api/src/routes/fs_type.rs::fstype_for_path` 读 `/proc/self/mountinfo` 按最长前缀求挂载点 fstype）只做**提醒**：命中 `nfs`/`nfs4`/`cifs`/`smb3`/`smbfs`/`9p`/`fuse.*` 报 `warn` 且 `fixable:false`，因为这类盘上 Lumen 本身照常能跑，变弱的只有「一个数据目录一个宿主」这一条（体检表因此是**十三项固定 + 两项按需**：按需的两项是 `skills.thin-description` / `skills.idle`，技能库为空时连行都不占；清单在 `docs/API.md` 的「体检（Doctor）」一节）。
- 有人在宿主运行期间 `rm` 掉 `lumen.lock`（清理脚本、手动排查）时保护就断了：老宿主那把 `flock` 还绑在已经被 unlink 的 inode 上，新进程会建一个新文件、成功拿到锁，两个宿主同时跑。文件锁没有「不许删」这个档位，代码里做不到；别在外面脚本里删这个文件（`scripts/target-budget.sh` 只碰 `target/`，不碰数据目录）。
