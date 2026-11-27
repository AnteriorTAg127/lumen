# 里程碑 A：桌面工作台 + MCP 客户端

> 状态：待确认
> 目标版本：v0.2.0
> 依赖：无（可与 B/C/E 并行，但 MCP 的工具命名与注册表改造会与 B 的子代理工具集选择产生交集，先落地 A 的注册表改动）

## 1. 背景与目标

现在 Lumen 是一个「浏览器里的本地服务」：终端起进程、浏览器开页面、工具只能碰 `LUMEN_WORKSPACE` 沙箱里的文件、生态里已有的 MCP 工具（文件系统、GitHub、Playwright、数据库…）一个都用不上。这带来三个具体问题：

1. 随手用不了。要聊天先找终端，切窗口、记端口；合上笔记本再打开，会话在但那一步操作没了。
2. 工具面太窄。20 个内置工具覆盖不了真实工作；而 MCP 已经是事实标准，dsh / Claude Desktop / Cursor 的 server 生态可以直接复用。
3. 改动不透明。`fs_write` / `fs_edit` 直接落盘，用户只能在事后看结果；没有「先看 diff 再决定」，不敢让它动真实代码库。

成功判据：

- 安装后**双击图标即可用**，无需终端；冷启动到可输入 < 1.5 s（内嵌 sidecar，非远程）。
- 全局快捷键在任意应用上层唤起窗口，Esc 收起；再次唤起保留上次会话与滚动位置。
- 支持接入 **stdio 与 Streamable HTTP 两类 MCP server**；`tools/list` 发现的工具与内置工具在同一张注册表、同一套审批里，前端无须区分实现来源。
- 一次 `tools/call` 的额外开销（相对内置工具）< 50 ms（不含 MCP server 自身耗时）。
- 写文件类操作在 `ask` / `read_only` 模式下**先出 diff**，用户确认后才落盘；`auto` 模式也保留 diff 记录可回溯。
- 桌面壳与浏览器访问**共用同一套前端产物**，无第二套 UI 代码。

## 2. 用户故事

1. 我在写代码时按 `Ctrl+Alt+Space`，浮窗里问「这个仓库的 CI 为什么红了」，Lumen 用 GitHub MCP 工具查到失败 job 并给出结论，Esc 收起后回到编辑器。
2. 我让它「把 `src/api.ts` 里的 fetch 换成新的 client，并跑 lint」，它先给我一份 diff（红绿行），我点「应用」后才写盘，然后自己跑 `pnpm lint` 报告结果。
3. 我在设置里粘贴一段 `mcp.json`（和 Claude Desktop 同格式），点「连接」，工具列表里立刻多出 `mcp__github__search_issues` 之类的工具，无需重启。
4. 长任务跑到一半我关掉窗口，托盘图标显示进度；跑完弹出系统通知，点通知回到那条会话。
5. 我把 `lumen://session/s_abc` 链接发给同事（同一台机器），点开直达该会话。

## 3. 范围与非目标

**做**：Tauri 2 桌面壳（Linux/Windows）、托盘、全局快捷键、单实例、开机自启、通知、深链；MCP 客户端（stdio + Streamable HTTP）、工具发现与调用、配置编辑、健康状态与重连；写文件的 diff 预览/暂存/提交与冲突检测。

**不做**：MCP 的 `resources` / `prompts` / `sampling` 能力（v1 只做 tools，接口留好）；macOS 打包签名与公证（后续）；桌面端自动更新服务器（只留 Tauri updater 配置位）；把 MCP server 放进 wasm 沙箱（MCP server 是外部进程，不做沙箱隔离，改为权限提示 + 审批）。

## 4. 架构

### 4.1 进程模型

```
┌────────────────────────────┐        ┌──────────────────────────────┐
│ Tauri 壳 (desktop/)        │        │ lumen (sidecar, 现有二进制)   │
│  · 窗口 / 托盘 / 快捷键     │  HTTP  │  · axum REST + SSE            │
│  · 读取启动参数与 token     │◀──────▶│  · SQLite / 工具 / 插件       │
│  · webview 直接载入 URL     │  SSE   │  · 新增 MCP 客户端            │
└────────────────────────────┘        └───────────┬──────────────────┘
                                                  │ stdio / HTTP
                                        ┌─────────▼──────────┐
                                        │ 外部 MCP servers    │
                                        └────────────────────┘
```

关键决策：**webview 直接加载 sidecar 的 `http://127.0.0.1:<port>/`**，而不是 Tauri 的 `tauri://localhost` + 自定义 `invoke` 桥。理由：前端零改动、浏览器与桌面行为一致、SSE 与相对路径资源都照旧；代价是无法用 Tauri 原生 IPC（桌面能力全部由壳自己在其 Rust 侧完成，通过 HTTP 端点与 sidecar 协作，例如窗口状态、通知偏好写进 `/api/settings`）。

### 4.2 启动握手

1. 壳生成 32 字节随机 token（hex），选一个空闲端口（先试 7787，占用则 `bind(0)` 取临时端口后释放）。
2. 壳以 `--port <port> --token <token>` 启动 sidecar，并设 `LUMEN_OPEN=0`（现有 `crates/lumen-core/src/config.rs:51` 默认会开浏览器，桌面模式必须关掉）。
3. 壳轮询 `GET /api/health`（最多 5 s，50 ms 间隔），成功后把 webview 导航到 `http://127.0.0.1:<port>/?token=<token>`。
4. sidecar 退出时壳展示错误面板（最近 200 行 stderr），提供「重启服务」。

新增 `--print-port` 不需要：端口由壳决定，健康检查用于确认。

### 4.3 壳的能力清单

| 能力 | 实现 | 说明 |
| --- | --- | --- |
| 托盘 | `tauri-plugin-tray` | 菜单：显示/隐藏、新建对话（`POST /api/sessions` + 切页）、打开设置、重启服务、退出 |
| 全局快捷键 | `tauri-plugin-global-shortcut` | 默认 `Ctrl+Alt+Space`，可在设置页改（存 `settings.desktop.shortcut`） |
| 单实例 | `tauri-plugin-single-instance` | 第二次启动只唤起窗口；带 `lumen://` 参数时转发深链 |
| 开机自启 | `tauri-plugin-autostart` | 设置页开关，默认关 |
| 通知 | `tauri-plugin-notification` | 回合结束且窗口未聚焦时通知，点击跳到会话 |
| 深链 | `tauri-plugin-deep-link` | `lumen://session/{id}`、`lumen://new` |
| 窗口状态 | `tauri-plugin-window-state` | 位置/尺寸/最大化记忆 |

### 4.4 打包

- `desktop/` 为独立 Cargo 工程（**不进 workspace members**，避免 `cargo build --workspace` 拉起 webkit 依赖）。
- sidecar 用 Tauri `bundle.externalBin = ["binaries/lumen"]`，构建脚本把 `target/release/lumen`（或 `lumen.exe`）拷到 `desktop/src-tauri/binaries/lumen-<target-triple>[.exe]`。
- Linux 产物：`.deb` + `.AppImage`（依赖 `libwebkit2gtk-4.1-0`、`libgtk-3-0`，README 写明）；Windows：`.msi` + 便携 zip。
- 与 `scripts/build.sh` 串联：新增 `scripts/build-desktop.sh`（先 `pnpm --dir web build`，再 `cargo build --release -p lumen-server`，最后 `cargo tauri build`）。

## 5. MCP 客户端

### 5.1 新 crate

`crates/lumen-mcp/`（workspace member）。理由：MCP 涉及子进程生命周期、长连接、协议版本协商与重连，放进 `lumen-tools` 会让工具 crate 承担传输层职责；且它要同时被 `lumen-server`（启动）和 `lumen-api`（配置/状态端点）使用。

```
crates/lumen-mcp/src/
  lib.rs        // McpManager, McpServerHandle, 公开 API
  protocol.rs   // JSON-RPC 2.0 消息、initialize/tools 的类型
  stdio.rs      // 子进程传输
  http.rs       // Streamable HTTP 传输（POST + SSE）
  tool.rs       // McpTool -> lumen_tools::Tool / DynamicTools
  config.rs     // ~/.lumen/mcp.json 读写与校验
```

依赖：`tokio`（process/io/sync/time）、`reqwest`（已用于 llm）、`serde`/`serde_json`、`thiserror`、`tracing`、`async-trait`。不引入新的重依赖。

### 5.2 协议要点

- JSON-RPC 2.0，`id` 用自增 u64；stdio 传输按**行分隔**（每行一个 JSON 对象，禁止多行美化），HTTP 传输 `POST <url>`，`Accept: application/json, text/event-stream`，响应可能是 SSE 流。
- 握手：`initialize {protocolVersion:"2025-06-18", capabilities:{}, clientInfo:{name:"lumen", version:env!("CARGO_PKG_VERSION")}}` → 校验返回的 `protocolVersion`（不认识就降级到 `2024-11-05` 重试一次）→ `notifications/initialized`。
- 工具发现：`tools/list`（处理 `nextCursor` 分页，上限 500 个工具），缓存到内存；`notifications/tools/list_changed` 触发刷新。
- 调用：`tools/call {name, arguments}`，超时 120 s（可被工具自身声明的超时覆盖）；`isError: true` 映射成 `ToolOutput::err`；`content` 数组里的 `text` 拼接为文本，`image` 落盘到 `<data>/files/` 并作为 `display` 附件的引用，`resource` 暂只取 `text`。
- 结果大小上限 512 KiB（与插件宿主一致），超出截断并标注。

### 5.3 配置格式

`<data-dir>/mcp.json`，**与 Claude Desktop 兼容**，便于用户直接迁移：

```json
{
  "mcpServers": {
    "github": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-github"],
      "env": { "GITHUB_PERSONAL_ACCESS_TOKEN": "ghp_xxx" },
      "enabled": true,
      "approval": "ask"
    },
    "playwright": {
      "command": "npx",
      "args": ["-y", "@playwright/mcp@latest"],
      "cwd": "/home/me/projects"
    },
    "internal-api": {
      "url": "http://127.0.0.1:3001/mcp",
      "headers": { "Authorization": "Bearer xxx" },
      "enabled": true
    }
  }
}
```

`command` 与 `url` 二选一；`enabled` 缺省 true；`approval` ∈ `inherit|auto|ask|read_only`，缺省 inherit（跟随会话设置）。写文件前先由 API 校验：命令存在、URL 可解析、不允许 `env` 里出现 `LUMEN_TOKEN` 覆盖。

### 5.4 注册表接入

现有 `ToolRegistry` 只支持**一个**动态源（`crates/lumen-tools/src/lib.rs` 的 `set_dynamic`），MCP 与 wasm 插件要并存，改成多源：

```rust
pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
    order: Vec<String>,
    dynamic: Vec<Arc<dyn DynamicTools>>,   // 原 Option<Arc<dyn DynamicTools>>
}

impl ToolRegistry {
    pub fn add_dynamic(&mut self, source: Arc<dyn DynamicTools>);
    // has()/names()/specs()/call() 依次查询静态表与每个动态源，静态优先、按名去重
}
```

`PluginHost` 与 `McpManager` 各实现一次 `DynamicTools`，`crates/lumen-server/src/main.rs` 里改为两次 `add_dynamic`。

工具命名：`mcp__{server}__{tool}`，`server`/`tool` 仅保留 `[a-zA-Z0-9_]`，其余替换为 `_`；冲突时追加 `_2`。`ToolSpec.source` 新增变体：

```rust
pub enum ToolSource {
    Builtin,
    Plugin { plugin_id: String },
    Mcp { server: String, tool: String },   // 新增
}
```

`ToolSpec.read_only` 由 MCP 的 `annotations.readOnlyHint` 决定，`dangerous` 由 `annotations.destructiveHint` 决定，缺省 `dangerous = true`（保守）。审批策略沿用现有 `ApprovalMode`，`read_only` 的 server 在 `ask` 模式下免审批。

### 5.5 生命周期与健康

- 启动时加载 `mcp.json`，逐个连接，**失败不阻塞启动**（其它 server 与服务照常起来），状态记在内存。
- stdio server 退出（EOF / 非零退出）→ 指数退避重启（1s、2s、4s…上限 60s，最多 5 次），状态转 `failed` 并在 UI 显示最近 stderr 20 行。
- HTTP server 失败按请求重试 1 次（幂等 `tools/list` 可重试，`tools/call` 不自动重试）。
- 每个 server 一个 `tokio::task` 持有传输，`McpServerHandle` 用 `mpsc` 发请求、`oneshot` 收响应；取消时 `kill_on_drop`。
- Windows 下 stdio 子进程加 `CREATE_NO_WINDOW`（`std::os::windows::process::CommandExt::creation_flags(0x0800_0000)`），避免黑框。

## 6. 写文件的 diff 预览与暂存

现状：`fs_write` / `fs_edit` 直接落盘（`crates/lumen-tools/src/fs_tools.rs`）。改为两阶段：

1. **暂存**：`fs_write` / `fs_edit` 新增可选参数 `staged: bool`（默认 `true` 在非 auto 模式下由 agent 注入）。暂存写入 `<data>/staging/<stage_id>`，同时在返回值 `display` 里带结构：

```json
{
  "kind": "diff",
  "stageId": "stg_01H...",
  "path": "src/api.ts",
  "added": 12,
  "removed": 3,
  "diff": "@@ -1,4 +1,13 @@\n-import fetch from 'node-fetch'\n+import { client } from './client'\n...",
  "baseHash": "sha256:9f2c...",
  "expiresAt": "2026-11-28T02:00:00Z"
}
```

2. **提交**：新工具 `fs_commit_stage { stageId }` 与 `fs_discard_stage { stageId }`。提交前比对磁盘当前内容的 `baseHash`，不一致返回 `ToolOutput::err("文件已被修改，请重新读取后再改：src/api.ts（当前 hash ab12…）")`。
3. `auto` 模式为了不改用户体验，仍直接落盘，但同样计算 diff 并发进 SSE 的 `ToolFinished.display`，前端在工具卡片里展示「已应用」+ diff 折叠。
4. 暂存文件 24 h 清理（服务启动时扫一次 + 每小时一次）。

approval 交互：`ask` 模式下，审批请求体新增 `diff` 字段（`ApprovalRequest.preview: Option<FileDiff>`），前端审批弹窗直接渲染红绿 diff；「允许」即提交暂存，「拒绝」即丢弃。

## 7. API 设计

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| GET | `/api/mcp/servers` | 列出配置的 server 与运行状态（`{name, transport, enabled, status:"connected|connecting|failed|disabled", toolCount, lastError, stderrTail?}`） |
| POST | `/api/mcp/servers` | 新增/更新一个 server（body 同 `mcp.json` 单条结构 + `name`），写盘后热连接 |
| DELETE | `/api/mcp/servers/{name}` | 移除（先断开再删配置） |
| POST | `/api/mcp/servers/{name}/reload` | 断开重连并刷新工具列表 |
| GET | `/api/mcp/servers/{name}/tools` | 该 server 的工具清单（含 JSON Schema 原文） |
| GET | `/api/mcp/config` | 返回 `mcp.json` 原文（脱敏 `env` 值：键名保留、值打码） |
| PUT | `/api/mcp/config` | 整体替换配置（校验后落盘、重建连接） |
| POST | `/api/files/stages` | 列出待应用的暂存（调试用） |
| DELETE | `/api/files/stages/{stage_id}` | 丢弃暂存 |

新增 `GlobalEvent` 变体（`crates/lumen-core/src/events.rs`，字段 camelCase）：

```rust
McpServerChanged { name: String, status: String, tool_count: u32, error: Option<String> }
StageCreated { stage_id: String, path: String, added: u32, removed: u32 }
```

以上端点全部登记进 `crates/lumen-api/src/openapi.rs`，并同步 `docs/API.md`。

## 8. 前端设计

- **设置页新增「MCP 服务」分区**（`web/src/components/settings/McpSettings.tsx`）：卡片列出 server（状态点、工具数、重连/删除按钮），右侧「高级」抽屉里是可编辑的 JSON 文本域（带校验错误行内提示），底部「从剪贴板导入」。
- **工具面板**（`web/src/components/inspector/ToolsPanel.tsx`）：按来源分组「内置 / 插件 / MCP」，MCP 工具显示 `server` 徽章与 `read_only` 标记；点击可看 JSON Schema 与最近 5 次调用记录。
- **diff 卡片**（`web/src/components/chat/DiffCard.tsx`）：等宽字体、行级红绿、折叠超过 40 行；底部「应用」「丢弃」按钮只在 `staged` 时出现；已应用状态显示灰底勾。
- **托盘/快捷键不产生新 UI**：新建对话直接调 `POST /api/sessions` 后 `navigate('/chat/:id')`。

## 9. 配置与开关

`AppSettings.desktop: DesktopSettings`（新字段，`#[serde(default)]`）：

```rust
pub struct DesktopSettings {
    pub shortcut: String,        // 默认 "Ctrl+Alt+Space"
    pub autostart: bool,         // 默认 false
    pub close_to_tray: bool,     // 默认 true
    pub notify_on_finish: bool,  // 默认 true
    pub float_window: bool,      // 默认 true：快捷键唤起为浮窗置顶
}
```

env：`LUMEN_MCP_CONFIG`（覆盖 mcp.json 路径，测试用）、`LUMEN_DESKTOP=1`（壳启动 sidecar 时设置，前端据此隐藏「打开浏览器」类提示）。

## 10. 实施拆解

1. `refactor(tools): 工具注册表支持多动态源` —— 改 `ToolRegistry`、`PluginHost` 接入点、server 启动；`cargo test -p lumen-tools -p lumen-server` 绿。
2. `feat(mcp): 协议与 stdio 传输` —— 新 crate 骨架 + initialize/tools/list/tools/call + 单测（用 `python3 -c` 假 server 或 `tests/fixtures/echo_server.rs`）。
3. `feat(mcp): HTTP 传输与分页` —— 假 HTTP server（tokio TcpListener）测 SSE 响应与 `nextCursor`。
4. `feat(mcp): 注册表接入与审批映射` —— `DynamicTools` 实现、工具命名、annotations → read_only/dangerous；工具列表进 `/api/tools`。
5. `feat(mcp): 配置与状态端点` —— `mcp.json` 读写、脱敏、热重连、`GlobalEvent::McpServerChanged`；前端设置页分区。
6. `feat(tools): 写文件改为暂存 + diff 提交` —— 两阶段工具、`baseHash` 冲突、暂存清理、审批弹窗 diff。
7. `feat(desktop): Tauri 壳与 sidecar 编排` —— `desktop/` 工程、health 轮询、单实例、托盘、窗口状态。
8. `feat(desktop): 快捷键、通知、深链、自启` + `scripts/build-desktop.sh` + README/`docs/BUILD.md` 桌面章节。
9. `test(smoke): MCP 与暂存断言` + 截图 + 打 tag `v0.2.0-m1`。

每步结束：`cargo fmt --all && cargo clippy --workspace --all-targets && cargo test --workspace && pnpm --dir web exec tsc --noEmit`，然后单独提交。

## 11. 测试计划

单测/集成：

- `mcp::stdio::tests::handshake_and_list_tools` —— 假 server 回 `initialize` 与两个工具，断言工具名规范化与 schema 透传。
- `mcp::stdio::tests::call_tool_maps_is_error` —— `isError:true` 映射为 `ToolOutput::err`。
- `mcp::http::tests::streamable_http_sse_response` —— 响应为 SSE 帧时能拼出完整 JSON-RPC 结果。
- `mcp::config::tests::rejects_unknown_transport` / `masks_env_values`。
- `tools::registry_supports_multiple_dynamic_sources` —— 插件 + MCP 同名工具时静态优先、其余追加后缀。
- `fs::staged_write_requires_commit` / `commit_detects_hash_conflict` / `discard_removes_stage`。
- `desktop`（壳内 Rust 单测）：端口选择、token 生成、深链解析。

`scripts/smoke.sh` 新增断言（约 8 项）：

1. 起一个 `python3 tests/fixtures/mcp_echo.py` 假 MCP server，写 `mcp.json` 指向它；
2. `GET /api/mcp/servers` 含该 server 且 `status=connected`、`toolCount>=1`；
3. `GET /api/tools` 含 `mcp__echo__ping`，`source.type == "mcp"`；
4. `POST /api/tools/mcp__echo__ping/call` 返回 `pong`；
5. `fs_write` 暂存后文件未变，返回 `display.kind=="diff"`；
6. `fs_commit_stage` 后文件内容正确；
7. 重新暂存、手改磁盘文件、提交 → 返回冲突错误；
8. `DELETE /api/mcp/servers/{name}` 后 `/api/tools` 不再含该工具。

手工验收：双击安装包启动 → 快捷键唤起 → 接一个真实 MCP server（如 `@playwright/mcp`）→ 让它打开页面截图 → 托盘通知 → 关窗后托盘恢复。

## 12. 风险与开放问题

1. **MCP server 是不可信外部进程**：我们能限制的只有「不自动批准危险工具」。缓解：默认 `ask`、显示 server 命令行与来源、README 明确警告；不承诺进程级沙箱。
2. **工具数量爆炸导致前缀膨胀**：接 3 个 server 可能多出 100+ 工具，`tools` 段会显著增加 prompt token 并破坏缓存。缓解：工具清单按 `ToolSpec` 稳定排序（BTreeMap 已有）、只注入当前 server 的 `read_only` 摘要 + 按需 `tools/list`；M3 再做「工具检索/两阶段工具调用」。
3. **Linux 打包依赖 webkit2gtk**：部分发行版需手动装 `libwebkit2gtk-4.1-0`。缓解：README 给出 apt/dnf 命令；提供 AppImage 自带运行时；文档明确「浏览器模式永远可用」。
4. **stdio server 泄漏**：父进程崩溃后子进程可能残留。缓解：`kill_on_drop` + 启动时按 mcp.json 记录 pid 清理（写 `<data>/mcp.pids`）。
5. **diff 暂存与并发回合**：同一文件两个回合同时暂存会互相覆盖。缓解：暂存以 `stage_id` 隔离、提交时 `baseHash` 校验；文档建议长任务串行写同一文件。
6. **待定**：MCP 工具命名是否改用 `/` 分隔（`mcp/github/search_issues`）？倾向 `__`，因为多数模型对下划线分词更稳，且避免与路径混淆。
7. **待定**：桌面壳是否需要「多窗口」（每个会话一窗）？倾向 v1 单窗口 + 标签，多窗口留到用户明确要求。
## 13. 实现注记（落地时相对设计的偏差，2026-11-28）

写实现时发现几处设计不够细，按下面这些落地，文档与代码以本节为准：

1. **动态源的审批覆盖不用 `ToolSpec` 新字段**。设计里想让 MCP 服务器配置的 `approval` 参与审批，但 `ToolSpec` 有 55 处字面量构造，加字段会污染所有内置工具。改为给 `DynamicTools` 加带默认实现的方法：
   ```rust
   fn approval_for(&self, _name: &str) -> Option<lumen_core::models::ApprovalMode> { None }
   ```
   `ToolRegistry::required_approval(name)` 按动态源顺序取第一个拥有该工具的源给出的值。agent 把它与会话模式取**更严**的一个（`ReadOnly > Ask > Auto`），因此 MCP 只能收紧、不能放宽用户的只读/询问设置。`approval: "auto"` 返回 `None`（跟随会话），不要返回 `Some(Auto)`。
2. **`ToolFinished` 增加 `display`**：设计只写了 `Display`，但事件里原本不转发，前端拿不到 diff。现在 `ChatEvent::ToolFinished` 带 `display?: Value`，写文件类工具提交后是 `{kind:"committed", stageId, path, added, removed, diff, baseHash}`。
3. **`ToolStarted` 的时序**：写文件类工具先暂存（发 `ToolStarted`）→ `ApprovalRequired`（带 preview）→ `ApprovalResolved` → `ToolFinished`；其它危险工具仍是 `ApprovalRequired` → `ApprovalResolved` → `ToolStarted`。前端不能假设固定顺序（UI 上表现为「工具卡片先出现、随后弹出审批」）。
4. **`baseHash` 用 FNV-1a 而不是 SHA-256**：只为检测「提交前有别人改过」，不需要密码学强度，这样 lumen-tools 不引入 `sha2`，跨平台交叉编译少一个纯 Rust 依赖之外的东西。
5. **暂存位置与过期**：`<data>/staging/<stageId>.json`（内含完整新内容），TTL 30 分钟，`stage()` 时顺带清理过期文件；提交成功或拒绝后删除。
6. **`--web-dir` 是新增的开发便利**：`lumen --web-dir web/dist` 直接从磁盘读前端（`LUMEN_WEB_DIR` 同义），改前端不必重编二进制；不带该参数时仍用 `rust-embed` 内嵌产物。MCP/桌面联调、截图都用它。
7. **Mock 提供商加了写文件演示**：发「帮我写个文件 notes/smoke.md」会走 `fs_write` 两阶段（Ask 模式下先出 diff 再审批），用于 smoke 与视觉验收，不需要真实模型。
8. **`scripts/smoke.sh`** 增加两阶段写入断言：`preview` 存在、含 `stageId` 与 `+` 行、审批后文件落到 `<data>/workspace/notes/smoke.md`、工具结果 `kind=committed`、暂存目录清空。
