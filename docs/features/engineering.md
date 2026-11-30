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
| `cargo test --workspace` | 必须通过 | 必须通过（基线 617 用例） |
| `tsc --noEmit` | 只在本机跑 | CI 独立 job，**必须通过** |
| `scripts/smoke.sh` | 只在本机跑 | CI 独立 job（354 项断言），**必须通过** |
| `scripts/e2e-web.sh` | 只在本机跑（需 chromium） | 真实浏览器（CDP + headless Chromium）断言 28 页（独立插件页 `/plugins` 与其依赖关系图、插件页的页面动作桥（iframe 内点按钮 → 宿主代调只读工具）、插件页的加载警告、聊天页 `/`、`/skills`、`/models`、`/traces`、`/audit`、`/stats`、`/knowledge` 与设置页的提供商 / 人设 / 通用 / 插件 / 插件页面桥 / 插件市场 / 插件市场升级 / 插件市场能力徽标与网络确认层 / 远程插件市场（http 地址） / 插件市场签名 / 插件市场依赖 / 插件依赖详情 / Prompt 模板 / 关于 / 插件页窄屏（390×844） / 技能页窄屏（390×844） / 插件页运行时证据（台账 · 按天台账 · 钩子调用记录））共 234 项并截图，不进 CI |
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
- `scripts/smoke.sh` 通过（≥ 354 项）；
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
