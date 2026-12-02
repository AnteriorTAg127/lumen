# 使用细节与 FAQ（README 的详细版）

> 这份文件收纳从 README 搬出来的「细节」：架构图与 crate 职责、命令行与环境变量、内置工具清单、
> 插件清单与 ABI、上下文折叠与提示词缓存、生成协议接法、出网代理、常见问题、截图索引。
> 每个主题的**设计取舍与实现细节**各自有专文，这里只做「用得上、查得到」的速查；冲突时以专文为准。

---

## 架构与 crate 职责

```mermaid
flowchart TB
  subgraph Browser["浏览器"]
    UI["web/ · React SPA（构建后内嵌进二进制）"]
  end

  SRV["lumen-server<br/>CLI · 日志 · 生命周期"]
  API["lumen-api<br/>REST + SSE + Bearer 鉴权"]
  AG["lumen-agent<br/>回合编排 · 工具循环 · 折叠 · 记忆"]
  LLM["lumen-llm<br/>OpenAI 兼容 / Anthropic / Gemini / MiniMax / Mock"]
  TOOLS["lumen-tools<br/>工具注册表 + 内置工具"]
  PLG["lumen-plugins<br/>wasmi WASM 宿主"]
  MCP["lumen-mcp<br/>MCP 客户端（stdio / HTTP）"]
  STORE["lumen-store<br/>SQLite：会话 / 消息 / 块 / 记忆 / 用量 / 审计"]
  CORE["lumen-core<br/>模型 · 配置 · 时区 · token 估算"]
  WEBUI["lumen-webui<br/>rust-embed 内嵌 web/dist"]

  UI -->|HTTP / SSE| API
  SRV --> API
  SRV --> WEBUI
  WEBUI -.静态资源.-> UI
  API --> AG
  AG --> LLM
  AG --> TOOLS
  AG --> PLG
  AG --> MCP
  AG --> STORE
  TOOLS --> STORE
  PLG --> STORE
  LLM --> EXT[("模型供应商")]
  PLG --> W[("plugins/*.wasm")]
  MCP --> MS[("MCP servers")]
  STORE --> DB[("lumen.db")]
  CORE -.被所有 crate 复用.-> API
```

| crate / 目录 | 职责 |
| --- | --- |
| `lumen-core` | 领域模型（Provider / Message / Persona / ContextBlock / MemoryEntry / Usage）、配置解析、时区与 token 估算；不依赖数据库、HTTP 或具体供应商，被所有层复用 |
| `lumen-store` | SQLite 存储层（`rusqlite` bundled）：会话、消息、上下文块、记忆、用量事件、审批账本、设置 |
| `lumen-llm` | 提供商适配：OpenAI 兼容、Anthropic Messages、Gemini generateContent、MiniMax、本地 Mock，统一成一套流式事件 |
| `lumen-tools` | 统一工具注册表 `ToolRegistry` 与内置工具：`fs_*`、`shell`、`web_fetch`、`time_now`、`memory_*`、`context_*`、`session_search`、`todo_*`、`skill_*` |
| `lumen-mcp` | MCP 客户端：JSON-RPC（stdio / Streamable HTTP）、协议版本降级、工具发现与刷新、`mcp__server__tool` 映射、服务器级审批策略 |
| `lumen-plugins` | WASM 插件宿主：清单解析与校验、能力（permissions）检查、wasmi 执行、钩子/指令/页面/日志、把插件工具适配进工具注册表 |
| `lumen-agent` | 回合编排：提示词组装、工具循环、审批、自动折叠、记忆抽取、多智能体编排 |
| `lumen-api` | axum HTTP 层：REST + SSE、鉴权中间件、静态资源回退到前端 |
| `lumen-webui` | `rust-embed` 在编译期内嵌 `web/dist`，产物是 `lumen` 这一个文件 |
| `lumen-server` | 可执行入口：clap CLI、tracing 初始化、优雅退出 |
| `sdk/lumen-plugin-sdk` | 插件作者 SDK，编译到 `wasm32-unknown-unknown` |
| `plugins/*` | 独立于主 workspace 的插件 crate（根 `Cargo.toml` 中 `exclude = ["plugins/*"]`），示例：`plugins/hello` |

接口契约见 [docs/API.md](../API.md)，构建与发布见 [docs/BUILD.md](../BUILD.md)。

---

## 命令行参数与环境变量

命令行参数**优先于**同名环境变量。

| 参数 | 默认值 | 说明 |
| --- | --- | --- |
| `--host <HOST>` | `127.0.0.1` | 监听地址；改成 `0.0.0.0` 可局域网访问（请同时设置 `--token`） |
| `--port <PORT>` | `7787` | 监听端口 |
| `--data-dir <DIR>` | 系统数据目录下的 `lumen/` | SQLite、会话、文件、插件都在这 |
| `--workspace <DIR>` | `<数据目录>/workspace` | 工具可读写的根目录，文件工具无法越界 |
| `--plugins-dir <DIR>` | `<数据目录>/plugins` | WASM 插件安装目录 |
| `--token <TOKEN>` | 空（不鉴权） | 设置后，除 `GET /api/health` 外所有请求都要 `Authorization: Bearer <TOKEN>` |
| `--log <FILTER>` | `lumen=info,tower_http=warn` | 日志过滤，语法同 `RUST_LOG`；环境里已有 `RUST_LOG` 时以它为准 |
| `--web-dir <DIR>` | 空（用编译期内嵌的前端） | 从磁盘读前端资源，改前端不必重编二进制；`/settings` 等前端路由照样回退 `index.html` |
| `--open` | 关闭 | 启动后打开默认浏览器 |

| 环境变量 | 默认值 | 说明 |
| --- | --- | --- |
| `LUMEN_HOST` | `127.0.0.1` | 监听地址 |
| `LUMEN_PORT` | `7787` | 监听端口 |
| `LUMEN_DATA_DIR` | `dirs::data_dir()/lumen` | 数据根目录。Linux 通常 `~/.local/share/lumen`，macOS `~/Library/Application Support/lumen`，Windows `%APPDATA%\lumen`；解析不到时回退到当前目录的 `.lumen/` |
| `LUMEN_WORKSPACE` | `<数据目录>/workspace` | 工作区根目录 |
| `LUMEN_PLUGINS_DIR` | `<数据目录>/plugins` | 插件目录 |
| `LUMEN_OPEN` | 未设置（不打开） | 设成 `1` / `true` 等真值时，启动后打开浏览器；`--open` 等价 |
| `LUMEN_TOKEN` | 空 | 访问 token；为空时仅靠「只监听回环地址」提供保护 |
| `LUMEN_LOG` | `lumen=info,tower_http=warn` | 日志过滤；`--log` 优先于它 |
| `LUMEN_WEB_DIR` | 空（用内嵌前端） | 同 `--web-dir` |
| `LUMEN_MCP_CONFIG` | `<数据目录>/mcp.json` | MCP 服务配置路径 |

`lumen --help` 可查看完整参数列表。数据目录里的东西：`lumen.db`、`sessions/`、`files/`、`workspace/`、
`plugins/`、`plugin-config/history/<plugin-id>/`、`skills/`、`staging/`。

---

## 首次使用与接入提供商

**零密钥体验。** 第一次启动会自动写入一个内置 **Mock** 提供商与默认人设「Lumen」：不需要任何 API Key
就能完整体验流式输出、工具调用、审批弹窗、上下文折叠和统计面板。Mock 按固定节奏吐字，它的 token 数、
缓存命中率与 tok/s 都是本地估算的（多轮对话会模拟约 60% 前缀缓存命中）；换成真实提供商后这些数字
全部来自服务端 `usage`。

**接入真实模型。** 「设置 → 提供商 → 新建」，按类型填写 Base URL 与 API Key：

| 提供商类型 | Base URL 示例 | 常见模型 |
| --- | --- | --- |
| OpenAI 兼容 | `https://api.openai.com/v1` | `gpt-4o`、`o4-mini` |
| OpenAI 兼容（DeepSeek） | `https://api.deepseek.com/v1` | `deepseek-chat`、`deepseek-reasoner` |
| OpenAI 兼容（本地 Ollama） | `http://127.0.0.1:11434/v1` | 按 `ollama list` 填 |
| Anthropic | `https://api.anthropic.com` | `claude-sonnet-4.5` |
| Google Gemini | `https://generativelanguage.googleapis.com` | `gemini-2.5-pro` |
| MiniMax | `https://api.minimax.io/v1`（国内 `https://api.minimaxi.com/v1`） | 见下文「生成：MiniMax 接入」 |
| Jev 决策 API | `https://jevapi.net/api/v1` | `typesafe/jev-1.13` |

每个模型条目可以单独设置上下文窗口、最大输出、单价（美元 / 百万 token）、是否支持工具 / 视觉 / 缓存 /
推理。统计面板的**成本估算**与**上下文占用比例**都基于这些字段，填准了数字才可信。

API Key 保存在本地 `lumen.db`（明文，单机自用足够）。如果把端口暴露到局域网或公网，请务必设置 `--token`；
`GET` 请求还可以把令牌放进查询参数（`?token=<TOKEN>`），方便 `EventSource` 这类没法自定义请求头的客户端，
写操作仍必须走 `Authorization` 头。

---

## 内置工具与审批

工具对模型来说只是「函数」，但 `read_only` / `dangerous` 标记决定了审批强度。

| 分组 | 工具 | 说明 |
| --- | --- | --- |
| 文件 | `fs_read` `fs_write` `fs_edit` `fs_list` `fs_glob` `fs_grep` | 只能在工作区内操作，路径越界直接拒绝；写类工具默认两阶段（暂存 → 审批 → 提交） |
| 暂存 | `fs_commit_stage` `fs_discard_stage` | 提交或丢弃待审批的写入（通常由 agent 自动调用，也可手动补刀） |
| 执行 | `shell` | 执行命令并回传 stdout/stderr，属于危险工具 |
| 网络 | `web_fetch` | 抓取网页并转成可读文本 |
| 时间 | `time_now` | 当前时间、星期、UTC 偏移、时区、时间戳 |
| 记忆 | `memory_save` `memory_search` `memory_list` `memory_delete` | 长期记忆的增删查 |
| 记忆关联 | `memory_link` `memory_neighbors` | 建立记忆关系、按一跳/二跳补召回（`memory_link` 是写操作，走审批） |
| 知识库 | `knowledge_search` `doc_read` `doc_list` | 混合检索（向量 + 字面）、按分片读正文、列文档；命中带 `[doc:<id>#<序>]` 引用 |
| 上下文 | `context_status` `context_compress` `context_decompress` `context_search` | 查看占用、手动折叠、还原块、检索已折叠历史 |
| 检索 | `session_search` | 跨会话搜索历史消息 |
| 待办 | `todo_write` `todo_read` | 会话内的任务清单 |
| 技能 | `skill_list` `skill_read` `skill_write` `skill_delete` | 磁盘技能库的读写（写/删走审批，见 [skills.md](skills.md)） |
| 决策 | `decision_ask` | 用绑定好的决策模型（如 Jev）做一次结构化判断，不占对话上下文 |
| 生成 | `image_generate` `audio_generate` `music_generate` `video_generate` | 按能力槽位分派，见 [models.md](models.md) |

审批模式（会话 / 人设级）：

- **Auto** — 读写工具都不询问（只在你完全信任的场景用）
- **Ask** — 只读工具自动执行，写入 / 执行类工具弹窗确认（默认人设用这个）
- **ReadOnly** — 只允许只读工具

### 写文件为什么先给 diff

`fs_write` / `fs_edit` 在 `Ask` 模式下不会直接落盘：

1. 工具把新内容写进 `<数据目录>/staging/<stageId>.json`，并生成 unified diff；
2. `ApprovalRequired` 事件里带 `preview`（路径、增删行数、diff、`baseHash`、过期时间），前端显示红绿行；
3. 点允许后 agent 调 `fs_commit_stage`：先比对磁盘当前内容的哈希，和暂存时的 `baseHash` 不一致就返回
   `conflict`（不会覆盖别人刚改的东西）；
4. 点拒绝，暂存被丢弃，目标文件一个字节都没动。

`Auto` 模式跳过审批但仍然走暂存 + 哈希校验。运行时实参：暂存 **30 分钟**过期、单文件上限 **8 MiB**、
diff 超过 **200k** 字符会截断（文件本身照写）。设计稿与 API 见 [desktop-mcp.md §6](desktop-mcp.md)。

---

## 插件清单与 ABI

插件就是一个目录：`plugin.toml` 清单 + 一个 `wasm32-unknown-unknown` 的 `.wasm` 文件。

```toml
# plugins/hello/plugin.toml（仓库里的真实示例，节选）
id = "hello"                       # [A-Za-z0-9_-]{1,64}，同时是安装目录名与工具名前缀
name = "Hello 插件"
version = "0.1.0"                  # 必须是合法 semver
wasm = "hello.wasm"                # 相对 plugin.toml 的文件名，禁止绝对路径与 ..
permissions = ["kv", "log"]        # 只认 kv / time / http / log

[[tools]]
name = "hello_greet"
description = "向指定名字打招呼"
read_only = true
dangerous = false
parameters = { type = "object", properties = { name = { type = "string" } }, required = ["name"] }
```

| 字段 | 必填 | 说明 |
| --- | --- | --- |
| `id` | ✅ | 插件标识，`[A-Za-z0-9_-]`，最长 64 |
| `name` | ✅ | 展示名 |
| `version` | ✅ | 合法 semver，加载时校验 |
| `wasm` | ✅ | 相对 `plugin.toml` 的 wasm 文件名；绝对路径与 `..` 会被拒绝 |
| `description` / `author` / `homepage` / `repository` / `license` | ❌ | 展示信息（后两个须是 http(s) 地址） |
| `min_lumen` | ❌ | 宿主最低版本；不满足时插件 `status = error` |
| `permissions` | ❌ | 能力白名单，默认 `[]`；未声明就调用对应 host 能力会直接失败（授权语义见 [plugin-capability-grants.md](plugin-capability-grants.md)） |
| `[[tools]]` | ❌ | 每个工具需要 `name`、`description`、`read_only`、`dangerous`、`parameters`（JSON Schema） |
| `[[hooks]]` | ❌ | `tool.before` / `tool.after` / `turn.before` / `turn.after`，契约见 [plugin-hook-contract.md](plugin-hook-contract.md) |
| `[[commands]]` | ❌ | 斜杠指令（`/hello 世界` 直接跑插件工具），参数模板见 [plugin-command-args.md](plugin-command-args.md) |
| `[[pages]]` | ❌ | 自带页面（sandbox iframe + postMessage 桥），动作见 [plugin-page-actions.md](plugin-page-actions.md) |
| `[[config]]` | ❌ | 配置项声明（11 种 kind），见 [plugin-management.md](plugin-management.md) |
| `[dependencies]` | ❌ | 插件依赖（`*` / `>=1.2.3` / `=1.2.3`，≤16 条） |

能力与宿主接口的对应关系：

| 能力 | 允许的 host op |
| --- | --- |
| `kv` | `kv_get` `kv_set` `kv_delete` `kv_list` |
| `time` | `now` |
| `http` | `http_request`（`body` 上限 1 MB） |
| `log` | `log` |
| （总是可用） | `random_hex` |

### ABI

插件与宿主之间只传 UTF-8 JSON：

| 方向 | 符号 | 约定 |
| --- | --- | --- |
| guest 导出 | `memory` | wasm 线性内存 |
| guest 导出 | `lumen_alloc(len: i32) -> i32` | 分配 `len` 字节，返回指针 |
| guest 导出 | `lumen_invoke(op_ptr, op_len, args_ptr, args_len) -> i64` | 执行一个工具；返回 `i64`：**高 32 位 = 结果指针，低 32 位 = 结果长度**，内容是 UTF-8 JSON |
| guest 导入 | `lumen.host_call(op_ptr, op_len, args_ptr, args_len, out_ptr, out_cap) -> i32` | 调用宿主能力。`>= 0` 表示写入 `out_ptr` 的字节数；`-1` 表示出错（错误文本同样写进 `out_ptr`，按首个 NUL 截断）；`<= -2` 表示容量不足，绝对值就是需要的容量，SDK 会自动扩容重试（最多 4 次） |

沙箱的资源上限（都是硬限制，超了直接报错而不是静默截断）：

| 限制项 | 上限 |
| --- | --- |
| 单次返回值（JSON） | 512 KiB |
| 单次入参 | 1 MiB |
| 工具名 | 512 B |
| 插件 wasm 文件 | 32 MiB |
| guest 线性内存 | 64 MiB |
| 每次调用的燃料 | 2 亿（死循环会被 trap） |
| 单次调用耗时 | 8 秒软超时（deadline）+ 8.5 秒硬超时（线程被弃置） |
| HTTP 请求 | 10 秒超时，响应体 1 MiB |
| KV | 键 256 B，值 256 KiB |

宿主 op：

| op | 参数 | 返回 |
| --- | --- | --- |
| `log` | `{ level, message }` | 空 |
| `kv_get` / `kv_set` / `kv_delete` / `kv_list` | `{ key }` / `{ key, value }` / `{ key }` / `{}` | 值 / 空 / 空 / 键数组 |
| `http_request` | `{ method, url, headers?, body? 或 body_base64? }` | `{ status, headers, body }` |
| `now` | `{ timezone? }` | 时间信息 JSON |
| `random_hex` | `{ bytes? }` | 十六进制随机串 |
| `config_get` | `{}` | 该插件当前配置（缺省值已补齐） |

### SDK 用法

SDK 只做三件事：把处理器接进 `lumen_invoke`、管理内存、封装 `host_call`。处理器签名固定为
`fn(&str, Value) -> Result<Value, String>`，返回 `Err` 会被包成 `{"error": "..."}` 交给宿主，
最终变成一次工具调用失败。

```rust
// plugins/hello/src/lib.rs（真实示例，节选）
use lumen_plugin_sdk as sdk;

fn handle(op: &str, args: sdk::Value) -> Result<sdk::Value, String> {
    match op {
        "hello_greet" => {
            let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("世界");
            sdk::log("info", &format!("hello_greet name={name}"))?;   // 需要 log 权限
            Ok(sdk::json!({ "message": format!("你好，{name}！") }))
        }
        "hello_counter" => {
            let prev = sdk::kv_get("counter")?                          // 需要 kv 权限
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(0);
            let count = prev + 1;
            sdk::kv_set("counter", &count.to_string())?;
            Ok(sdk::json!({ "count": count, "previous": prev }))
        }
        other => Err(format!("未知工具: {other}")),
    }
}

sdk::lumen_plugin!(handle);   // 展开 memory / lumen_alloc / lumen_invoke
```

```toml
# plugins/hello/Cargo.toml
[package]
name = "lumen-plugin-hello"
version = "0.1.0"
edition = "2021"

[lib]
crate-type = ["cdylib"]

[workspace]        # 插件 crate 独立于主 workspace

[dependencies]
lumen-plugin-sdk = { path = "../../sdk/lumen-plugin-sdk" }
```

SDK 还提供便捷函数：`host_call(op, args)`、`kv_get` / `kv_set` / `kv_delete` / `kv_list`、
`log(level, msg)`、`now(timezone)`、`random_hex(n)`、`http_request(method, url, headers, body)`，
并重导出 `Value` 与 `json!`——插件只依赖 SDK，不必直接依赖 `serde_json`。

### 构建与安装

```bash
# 构建全部插件（脚本内部会 rustup target add wasm32-unknown-unknown）
scripts/build-plugins.sh

# 只构建一个
scripts/build-plugins.sh hello
#   -> plugins/hello/hello.wasm（约 127 KB，文件名取自 plugin.toml 的 wasm 字段）
```

脚本把中间产物统一收在 `target/plugins-wasm/`（不会污染各插件自己的 `target/`），再按清单拷回插件目录。
手动等价操作与更多构建说明见 [docs/BUILD.md](../BUILD.md)。

安装：把整个插件目录放到 `<数据目录>/plugins/<id>/`（`plugin.toml` 与 wasm 文件同级），重启 Lumen 后
在「设置 → 插件」里确认状态并启用；开发时可以直接 `./lumen --plugins-dir ./plugins` 指向仓库自带的
`plugins/hello`。注意 `plugins/**/*.wasm` 被 `.gitignore` 忽略，全新 clone 后需要先跑一次构建脚本。

注意事项：

- 插件工具与内置工具重名时，插件侧工具名会自动加前缀 `{plugin_id}__`；
- 单次调用 8 秒软超时 / 8.5 秒硬超时，单次返回值上限 512 KiB、入参上限 1 MiB，重活请拆成多次调用；
- 每次调用重置 2 亿燃料，死循环会被抓成 trap；插件 wasm 最大 32 MiB，guest 内存上限 64 MiB；
- 插件加载失败时 `last_error` 会给出原因（清单不合法、wasm 路径越界、semver 错误、缺少导入等），
  也可以 `LUMEN_LOG=lumen=debug` 看详细日志。

---

## 上下文折叠与提示词缓存

### 消息序号与折叠块

每条消息在会话内有一个单调递增的 `seq`，界面上显示为 `m00012`；被折叠起来的消息区间变成**上下文块**，
显示为 `b1`、`b2`…（界面里点块就能看到它覆盖了哪些消息）。

折叠什么时候发生：

- 上下文占用超过 `auto_compact_threshold`（默认 `0.72` × 模型上下文窗口）；
- 折叠时保留最近 `compact_keep_recent` 条消息原文（默认 12 条）；
- 单轮最多 `max_turn_steps` 个工具步骤（默认 12），防止工具循环失控。

块里有什么：

| 字段 | 含义 |
| --- | --- |
| `level` | `1` = 原始消息摘要；`2` = 摘要的摘要（更早的历史） |
| `startSeq` / `endSeq` | 覆盖的消息区间（闭区间） |
| `summary` | 摘要正文，进提示词的就是它 |
| `tokenEstimate` | 块的 token 估算，参与上下文占用计算 |
| `origin` | `auto`（自动折叠）/ `manual`（手动 `context_compress`） |
| `parentBlock` | 二级块的上游块 ID |

折叠不是删除：原文一直在 SQLite 里。`context_decompress` 传 `b3` 就能取回该块原文，`context_search`
在已折叠历史里按关键词检索细节，`context_status` 看当前占用与块数量。字段形状以 [../API.md](../API.md) 为准。

### 提示词结构与缓存命中率

命中率的敌人是「前缀每轮都在变」。所以 system 里**只放字节稳定的内容**：

```text
L0  system     人设 + 能力/工具说明 + 回答风格 + 运行时状态的使用说明   ← 永不变
L1  messages   历史消息（只追加，不重写；折叠只在尾部替换成块摘要）
L2  最后一条   本轮用户输入，开头附一段 <runtime_state>：时间/记忆/折叠块/待办/工作区
```

时间、记忆、待办这些每轮都会变的动态信息，全部塞进**本轮用户消息的头部**——它天然位于前缀末尾，改它
不会伤到前面的缓存。Anthropic 侧再打三个 `cache_control` 断点：稳定 system 末尾、最后一个 tool 定义、
倒数第二条消息尾部（滚动断点），于是「上一轮已经读过的全部内容」都能被复用。

实测（DeepSeek / OpenAI 兼容真实上游，同一会话三轮）：

| 轮次 | promptTokens | cachedTokens | 命中率 |
| --- | --- | --- | --- |
| 第 1 轮 | 7,418 | 2,816 | 38.0% |
| 第 2 轮 | 7,475 | 7,168 | **95.9%** |
| 第 3 轮 | 7,507 | 7,168 | **95.5%** |

改造前同样的对话是 15%–38%（system 里混入时间与记忆，前缀每轮变化）。统计页顶部新增「总平均缓存命中率」
大卡，是全生命周期累计，不受时间区间筛选影响；`/api/stats` 的 `lifetime` 字段提供同一份数字。

写文件类工具的产物、折叠块摘要、记忆列表都按**固定槽位 + 稳定排序**渲染（记忆按 `importance` 降序、
`id` 升序取前 6 条），避免浮点分数抖动导致字节变化。技能清单同理：`<runtime_state>` 里只有
`- name：description`（按名字升序、最多 12 条），全文靠 `skill_read` 取。

---

## 记忆抽取与注入（速查）

记忆条目有 `scope`（`global` / `session`）与 `kind`（`fact` / `preference` / `decision` / `insight` /
`task`），还带 `importance` 与标签。

- **抽取节奏**：不是每轮都抽。默认每 4 轮（`memoryExtractEvery`）、或距上一轮超过 5 分钟、或刚发生上下文
  折叠时，才用一次模型调用整理增量消息；`memorySeq` 记录已消化的位置，不会重复阅读；
- **重要度门槛**：`memoryMinImportance`（默认 0.45）以下的碎片直接丢弃，抽取提示词明确禁止记录「目录为空」
  「命令输出」「查询结果」这类一次性观察；
- **写入合并**：手动 `memory_save` 与自动抽取走同一条合并路径（`content_key` 精确命中 + 近似内容合并）；
- **注入**：下一轮按相关度召回，固定槽位取 6 条写进 `<runtime_state>`，不进 system。

字段与合并算法见 [docs/API.md](../API.md)，召回打分与记忆图谱见 [memory-knowledge.md](memory-knowledge.md)。

---

## 生成：MiniMax 接入

生成工具只认槽位、不认提供商，协议由提供商**类别**决定：`open_ai`（以及所有兼容网关）走 OpenAI 兼容
那列，`minimax` 走 MiniMax 原生那列；新增厂商只需在适配器里加一层字段映射。协议五形状、参数兜底
（`duration` clamp、`resolution` 归一、纯文生视频不允许 `adaptive`、`count ≤ 4`）与「非幂等不自动重试」
的取舍见 [models.md](models.md)。

生成结果落到 `workspace/generated/<YYYYmmdd-HHMMSS>-<8位哈希>.<ext>` 并返回路径；上游只回外链时直接返回
URL（外链会过期，要留档就让上游回 base64）。没绑定槽位时工具会明确说「到「设置 → 能力模型 → 图像模型」
里选一个」，而不是静默失败。

MiniMax 接法：

1. 「设置 → 提供商」新建，类别选 **MiniMax**（`baseUrl` 默认 `https://api.minimax.io/v1`，国内可用
   `https://api.minimaxi.com/v1`），填 API Key；
2. 点「拉取模型列表」——MiniMax 没有完整模型目录接口，Lumen 会先试 `/models`，再用内置表补齐 H3 家族
   （`MiniMax-H3`、`-Lite`、`-Max`、`-Max-Turbo`、`-MG`、`-NC`、`-Highspeed`）、`MiniMax-H3-Image`、
   `speech-2.8-hd`、`music-3.0` 等；
3. 「设置 → 能力模型」把图像 / 语音 / 音乐 / 视频分别绑到对应模型；
4. 对话也可以直接用 MiniMax：它的 OpenAI 兼容入口就是 `{base}/chat/completions`，模型
   `MiniMax-M3.1-Flash` 等。

> 旧的 `POST /v1/music_generation` 付费接口自 2026-08-20 起对新用户关闭，免费档 `music-3.0-free` 也已下线；
> 要生成音乐得先有可用额度，或按官方指南自托管。

---

## 出网代理

所有出网请求（对话、模型列表、生成、决策、MCP、插件下载、知识库远程嵌入）都走同一个客户端，客户端由
「设置 → 通用 → 网络与代理」决定：

| 字段 | 说明 |
| --- | --- |
| `network.proxy` | `http://`、`https://`、`socks5://`、`socks5h://` 之一；留空 = 跟随 `HTTPS_PROXY` / `ALL_PROXY` 等环境变量；`direct` / `none` = 强制直连 |
| `network.noProxy` | 逗号或空格分隔的直连名单，支持 `localhost`、`127.0.0.1`、`*.internal` |
| `network.connectTimeoutSecs` | 建连超时，默认 20 秒（与首字节 20 秒、整步 180 秒的上限分开） |

- 保存后**立刻生效**，不用重启：`PATCH /api/settings` 会重建客户端；启动时也会按库里的设置先建好，
  再开始插件扫描等远程动作。
- 代理地址非法会直接 400（例如写成 `ftp://…` 或缺 scheme），不会存进库。
- 「测一次」按钮（`POST /api/network/test`）用**当前生效的客户端**真发一个请求，回状态码与耗时；
  401/403 也算通——它只验证链路，不验证密钥。
- 直连与代理是互斥的：关了代理不会偷偷回落到环境变量（除非你把值清空），避免「明明填了 direct 还在走代理」。

接口形状见 [API.md 出网与代理](../API.md)。

---

## 常见问题

**端口被占用（`Address already in use`）**
换端口：`LUMEN_PORT=8088 ./lumen` 或 `./lumen --port 8088`。`lsof -i :7787`（Windows：
`netstat -ano | findstr 7787`）可以查占用进程。

**数据到底存在哪？想重置怎么办？**
默认在系统数据目录下的 `lumen/`（Linux `~/.local/share/lumen`，Windows `%APPDATA%\lumen`），里面有
`lumen.db`、`sessions/`、`files/`、`workspace/`、`plugins/`。想彻底重置就停掉进程、删掉整个目录
（或只删 `lumen.db` 保留工作区文件）。用 `--data-dir ./data` 可以把数据放到当前目录，方便便携使用。

**开了 `--token` 之后前端 / 接口 401**
除 `GET /api/health` 外所有请求都要带 `Authorization: Bearer <TOKEN>`：

```bash
curl -H "Authorization: Bearer $LUMEN_TOKEN" http://127.0.0.1:7787/api/sessions
```

`GET` 请求还可以把令牌放进查询参数（`?token=<TOKEN>`），方便 `EventSource` 这类没法自定义请求头的客户端；
写操作仍必须走 `Authorization` 头。

**插件加载失败**
先看「设置 → 插件」里的 `last_error`，再 `LUMEN_LOG=lumen=debug ./lumen` 看日志。常见原因：`version` 不是
合法 semver、`wasm` 字段指向了目录外的文件、wasm 不是 `wasm32-unknown-unknown` 目标产物、调用了未在
`permissions` 里声明的能力（或 `http` 还没授权）。另外 `plugins/**/*.wasm` 不入库，全新 clone 后先跑
`scripts/build-plugins.sh`。

**插件调用报「返回值超过 512 KiB」或「燃料耗尽」**
沙箱是硬限制：单次返回值 512 KiB、入参 1 MiB、每次调用 2 亿燃料、8 秒软超时（8.5 秒硬超时）、插件
wasm 32 MiB、guest 内存 64 MiB。把重活拆成多次调用即可，完整上限表见上文「插件清单与 ABI」。

**`cargo build` 报找不到 `web/dist`**
`lumen-webui` 用 `rust-embed` 在编译期内嵌前端，先执行 `pnpm --dir web build`（或直接用
`scripts/build.sh`）。

**Windows 上双击 `lumen.exe` 提示缺少 `VCRUNTIME140.dll`**
安装 VC++ 运行库（Microsoft Visual C++ Redistributable），或自行用静态 CRT（`+crt-static`）重新构建。

**改了前端但界面没变**
二进制里的前端是编译期快照：改完 `web/` 需要重新 `pnpm --dir web build` 再 `cargo build`。开发期请用
`pnpm --dir web dev` 走 Vite 热更新，或启动时加 `--web-dir web/dist` 从磁盘读前端。

**0.36 到 0.64 这一段主要补了什么？**
一句话：把「插件能装」补成「插件能管」。起点是授权闸门从安装期挪到加载期（v8 `plugin_grants`：
没授予 `http` 就不实例化、工具不注册、页面 409），接着是运行时台账与钩子调用记录（后者只记形状）、
签名信任的三档与退役轮换、配置历史的 20 版与随包跨机、页面动作的两步确认；收尾是「一处裁决」——
工具审批与页面动作合进 `POST /api/approvals/resolve`，历史落 v9 `approval_events`，再长成 `/audit`
页与 `lumen audit`。界面同期的两条线是窄屏九组页组从「看得见」到「点得通」，以及聊天区的粘底状态机。
细节都在各专题文档里，这里只给路线；每条的实现边界以对应文档的「边界 / 不做的事」为准。

---

## 相关文档

- [docs/API.md](../API.md) — REST / SSE / TypeScript 类型 / 已知差异
- [docs/BUILD.md](../BUILD.md) — 构建、交叉编译、发布、桌面壳
- [engineering.md](engineering.md) — CI 门禁、SSE 契约快照、性能基线、诊断端点
- [interaction.md](interaction.md) — 命令面板、快捷键、图片输入、语音
- [known-gaps.md](known-gaps.md) — 已知缺口与「故意没做」的边界
