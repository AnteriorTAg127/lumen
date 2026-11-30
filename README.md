# Lumen

**本地优先的 AI 对话与工作服务。一个二进制、内嵌前端、数据只留在你自己的机器上。**

Lumen 把「对话」「工具调用」「上下文管理」「长期记忆」做进同一个本地服务：Rust 后端自带 REST + SSE 接口，前端由 `rust-embed` 编译进可执行文件。运行时不依赖 Node、不需要单独的数据库服务或任何账号体系——拿到二进制、启动、打开浏览器就能用。

![License](https://img.shields.io/badge/license-MIT-blue.svg)
![Rust](https://img.shields.io/badge/rust-1.85%2B-orange.svg)
![Platforms](https://img.shields.io/badge/platform-linux%20%7C%20windows-lightgrey.svg)

![Lumen 主界面 · 浅色](docs/screenshot.png)

浅色是默认外观；深色在右上角切换，也可以选择「跟随系统」。界面只用了很少的鼠尾草绿做点缀，其余是暖白纸面与低饱和石墨。

| 深色 | 手机 |
| --- | --- |
| ![Lumen 深色主题](docs/screenshot-dark.png) | ![Lumen 手机布局](docs/screenshot-mobile.png) |

![用量统计](docs/screenshot-stats.png)

统计页把 Token、成本、缓存命中率与生成速度分开呈现；每条回复下面也会标出本次的 token 数、首字延迟、tok/s 与缓存命中率。

---

## 特性

| 能力 | 说明 |
| --- | --- |
| **提供商自由切换** | OpenAI 兼容（OpenAI / DeepSeek / Moonshot / Groq / OpenRouter / Ollama / vLLM…）、Anthropic、Google Gemini，外加零密钥的内置 **Mock**；每个会话可独立选提供商与模型 |
| **真流式** | SSE 逐字推送正文与思维链，工具调用参数同样流式拼接；生成中可随时中断 |
| **工具调用与审批** | 内置、WASM 插件与 MCP 工具走同一张注册表；`Auto` / `Ask` / `ReadOnly` 三档审批，写文件、跑命令前先问你 |
| **MCP 客户端** | 直接接社区 MCP server（stdio 子进程或 Streamable HTTP），工具自动命名成 `mcp__server__tool`；服务器级 `approval` 只能收紧、不能放宽你的审批模式 |
| **写文件两阶段** | `fs_write` / `fs_edit` 先暂存并给出 unified diff，审批通过才落盘；提交前校验 `baseHash`，别人改过就报冲突而不是覆盖 |
| **上下文折叠** | 占用超过阈值时把旧消息折成 `b1`、`b2`… 摘要块，支持检索与还原；提示词前缀保持稳定，缓存持续命中 |
| **长期记忆** | `global` / `session` 两种作用域，`fact` / `preference` / `decision` / `insight` / `task` 五类，可自动抽取、按相关度注入 |
| **时间感知** | 内置 IANA 时区（默认 `Asia/Shanghai`），`time_now` 给出本地时间、星期、UTC 偏移与时间戳 |
| **Token 与缓存统计** | 输入 / 输出 / 缓存读 / 缓存写 / 推理 token、首 token 延迟、tokens/s、成本、缓存命中率，按会话与模型汇总 |
| **人设** | 系统提示、默认模型、温度、审批模式、记忆作用域、工具白名单，一套人设一套配置 |
| **WASM 插件** | 插件跑在 wasmi 沙箱里，`kv` / `time` / `http` / `log` 能力需在清单中显式声明 |
| **单二进制跨平台** | 前端内嵌；Linux（glibc / musl）与 Windows（MSVC）各一个可执行文件。rustls 不依赖 OpenSSL，rusqlite `bundled` 自带 SQLite |
| **多智能体编排** | 工作流 + 任务板 + 队友子会话：任务按依赖与写范围分轮调度，预算按回合预占结算，支持取消与运行事件回放 |
| **知识库与语义记忆** | 文档（pdf / md / txt / docx）入库 → 分片 → 向量化 → 混合检索，检索结果带 `[doc:id#序]` 引用；记忆之间可建关联并按邻居补召回 |
| **计划调度** | 五段 cron + IANA 时区，到期自动建运行；`(scheduleId, scheduledAt)` 唯一，重启不漏跑也不重复跑 |
| **成本与可靠性** | 路由规则 + 候选回退、结构化错误重试与熔断、日/月/会话预算水位、Prompt 模板版本与灰度、每回合 Trace（span 白名单，不记录提示词） |
| **协作与远程** | 两台机器用 6 位配对码互信；会话以 AES-256-GCM 同步包跨机搬运（新建或按 seq 合并、冲突逐条裁决）；对端只读工具以 `remote__device__tool` 挂进本机工具表，HMAC 票据 + 逐次审批 |
| **桌面应用（可选）** | Linux / Windows 的 Tauri 壳，提供托盘、全局快捷键与后台回合完成通知 |

---

## 快速开始

### 前置依赖

- **Rust 1.85+**（`rustup toolchain install stable`）
- **Node.js 20+** 与 **pnpm 9+**（仅"从源码构建前端"时需要）
- Linux 需要 C 工具链（`build-essential` 或 `gcc`，`rusqlite` 的 bundled SQLite 要编译 C）
- Windows 需要 **MSVC Build Tools**（Visual Studio Build Tools 里的 "C++ 生成工具"）

### 从源码运行

```bash
# 1) 先构建前端：lumen-webui 通过 rust-embed 在【编译期】读取 web/dist
pnpm --dir web install
pnpm --dir web build

# 2) 启动服务（release 模式，wasmi 与 SQLite 在 debug 下会明显变慢）
cargo run -p lumen-server --release
```

默认监听 `http://127.0.0.1:7787`，浏览器打开即可。也可以直接用脚本一键跑：

```bash
scripts/dev.sh            # Linux / macOS
.\scripts\dev.ps1         # Windows PowerShell
```

### 直接运行二进制

```bash
./lumen --open                # Linux
.\lumen.exe --open            # Windows PowerShell
```

`--open` 是**显式开关**：不传它、也没有设置 `LUMEN_OPEN` 时，程序不会自动拉起浏览器（适合服务器部署）。

### 命令行参数

命令行参数**优先于**同名环境变量：

| 参数 | 默认值 | 说明 |
| --- | --- | --- |
| `--host <HOST>` | `127.0.0.1` | 监听地址；改成 `0.0.0.0` 可局域网访问（请同时设置 `--token`） |
| `--port <PORT>` | `7787` | 监听端口 |
| `--data-dir <DIR>` | 系统数据目录下的 `lumen/` | SQLite、会话、文件、插件都在这 |
| `--workspace <DIR>` | `<数据目录>/workspace` | 工具可读写的根目录，文件工具无法越界 |
| `--plugins-dir <DIR>` | `<数据目录>/plugins` | WASM 插件安装目录 |
| `--token <TOKEN>` | 空（不鉴权） | 设置后，除 `GET /api/health` 外所有请求都要 `Authorization: Bearer <TOKEN>` |
| `--log <FILTER>` | `lumen=info,tower_http=warn` | 日志过滤，语法同 `RUST_LOG`（如 `--log lumen=debug,tower_http=warn`）；环境里已有 `RUST_LOG` 时以它为准 |
| `--web-dir <DIR>` | 空（用编译期内嵌的前端） | 从磁盘读前端资源，改前端不必重编二进制；`/settings` 等前端路由照样回退 `index.html` |
| `--open` | 关闭 | 启动后打开默认浏览器 |

`lumen --help` 可查看完整参数列表。

### 环境变量

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `LUMEN_HOST` | `127.0.0.1` | 监听地址 |
| `LUMEN_PORT` | `7787` | 监听端口 |
| `LUMEN_DATA_DIR` | `dirs::data_dir()/lumen` | 数据根目录。Linux 通常是 `~/.local/share/lumen`，macOS `~/Library/Application Support/lumen`，Windows `%APPDATA%\lumen`；解析不到时回退到当前目录的 `.lumen/` |
| `LUMEN_WORKSPACE` | `<数据目录>/workspace` | 工作区根目录 |
| `LUMEN_PLUGINS_DIR` | `<数据目录>/plugins` | 插件目录 |
| `LUMEN_OPEN` | 未设置（不打开） | 设成 `1` / `true` 等真值时，启动后打开浏览器；`--open` 等价 |
| `LUMEN_TOKEN` | 空 | 访问 token；为空时仅靠"只监听回环地址"提供保护 |
| `LUMEN_LOG` | `lumen=info,tower_http=warn` | 日志过滤；`--log` 优先于它 |
| `LUMEN_WEB_DIR` | 空（用内嵌前端） | 同 `--web-dir` |
| `LUMEN_MCP_CONFIG` | `<数据目录>/mcp.json` | MCP 服务配置路径 |

### 首次使用

**零密钥体验。** 第一次启动会自动写入一个内置 **Mock** 提供商与默认人设「Lumen」：不需要任何 API Key 就能完整体验流式输出、工具调用、审批弹窗、上下文折叠和统计面板。Mock 按固定节奏吐字，用来验证前后端链路是否通畅；它的 token 数、缓存命中率与 tok/s 都是本地估算的（多轮对话会模拟约 60% 前缀缓存命中），换成真实提供商后这些数字全部来自服务端 `usage`。

**接入真实模型。** 打开「设置 → 提供商 → 新建」，按类型填写 Base URL 与 API Key：

| 提供商类型 | Base URL 示例 | 常见模型 |
| --- | --- | --- |
| OpenAI 兼容 | `https://api.openai.com/v1` | `gpt-4o`、`o4-mini` |
| OpenAI 兼容（DeepSeek） | `https://api.deepseek.com/v1` | `deepseek-chat`、`deepseek-reasoner` |
| OpenAI 兼容（本地 Ollama） | `http://127.0.0.1:11434/v1` | 按 `ollama list` 填 |
| Anthropic | `https://api.anthropic.com` | `claude-sonnet-4.5` |
| Google Gemini | `https://generativelanguage.googleapis.com` | `gemini-2.5-pro` |

每个模型条目可以单独设置上下文窗口、最大输出、单价（美元 / 百万 token）、是否支持工具 / 视觉 / 缓存 / 推理。统计面板的**成本估算**与**上下文占用比例**都基于这些字段，填准了数字才可信。

API Key 保存在本地 `lumen.db`（明文，单机自用足够）。如果把端口暴露到局域网或公网，请务必设置 `--token`。

---

## 架构

```mermaid
flowchart TB
  subgraph Browser["浏览器"]
    UI["web/ · React SPA（构建后内嵌进二进制）"]
  end

  SRV["lumen-server<br/>CLI · 日志 · 生命周期"]
  API["lumen-api<br/>REST + SSE + Bearer 鉴权"]
  AG["lumen-agent<br/>回合编排 · 工具循环 · 折叠 · 记忆"]
  LLM["lumen-llm<br/>OpenAI 兼容 / Anthropic / Gemini / Mock"]
  TOOLS["lumen-tools<br/>工具注册表 + 内置工具"]
  PLG["lumen-plugins<br/>wasmi WASM 宿主"]
  MCP["lumen-mcp<br/>MCP 客户端（stdio / HTTP）"]
  STORE["lumen-store<br/>SQLite：会话 / 消息 / 块 / 记忆 / 用量"]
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

### crate 职责

| crate / 目录 | 职责 |
| --- | --- |
| `lumen-core` | 领域模型（Provider / Message / Persona / ContextBlock / MemoryEntry / Usage）、配置解析、时区与 token 估算；不依赖数据库、HTTP 或具体供应商，被所有层复用 |
| `lumen-store` | SQLite 存储层（`rusqlite` bundled）：会话、消息、上下文块、记忆、用量事件、设置 |
| `lumen-llm` | 提供商适配：OpenAI 兼容、Anthropic Messages、Gemini generateContent、本地 Mock，统一成一套流式事件 |
| `lumen-tools` | 统一工具注册表 `ToolRegistry` 与内置工具：`fs_*`、`shell`、`web_fetch`、`time_now`、`memory_*`、`context_*`、`session_search`、`todo_*` |
| `lumen-mcp` | MCP 客户端：JSON-RPC（stdio / Streamable HTTP）、协议版本降级、工具发现与刷新、`mcp__server__tool` 映射、服务器级审批策略 |
| `lumen-plugins` | WASM 插件宿主：清单解析与校验、能力（permissions）检查、wasmi 执行、把插件工具适配进工具注册表 |
| `lumen-agent` | 回合编排：提示词组装、工具循环、审批、自动折叠、记忆抽取 |
| `lumen-api` | axum HTTP 层：REST + SSE、鉴权中间件、静态资源回退到前端 |
| `lumen-webui` | `rust-embed` 在编译期内嵌 `web/dist`，产物是 `lumen` 这一个文件 |
| `lumen-server` | 可执行入口：clap CLI、tracing 初始化、优雅退出 |
| `sdk/lumen-plugin-sdk` | 插件作者 SDK，编译到 `wasm32-unknown-unknown` |
| `plugins/*` | 独立于主 workspace 的插件 crate（根 `Cargo.toml` 中 `exclude = ["plugins/*"]`），示例：`plugins/hello` |

接口细节（REST 路由、SSE 事件、TypeScript 类型、前端集成方式）见 **[docs/API.md](docs/API.md)**；构建与发布见 **[docs/BUILD.md](docs/BUILD.md)**；迭代中的功能设计（桌面壳 / MCP / 多智能体 / 记忆语义化 / 成本治理）见 **[docs/features/](docs/features/README.md)**。

---

## 内置工具

工具对模型来说只是"函数"，但 `read_only` / `dangerous` 标记决定了审批强度：

| 分组 | 工具 | 说明 |
| --- | --- | --- |
| 文件 | `fs_read` `fs_write` `fs_edit` `fs_list` `fs_glob` `fs_grep` | 只能在工作区内操作，路径越界直接拒绝；写类工具默认两阶段（暂存 → 审批 → 提交） |
| 暂存 | `fs_commit_stage` `fs_discard_stage` | 提交或丢弃待审批的写入（通常由 agent 自动调用，也可手动补刀） |
| 执行 | `shell` | 执行命令并回传 stdout/stderr，属于危险工具 |
| 网络 | `web_fetch` | 抓取网页并转成可读文本 |
| 时间 | `time_now` | 当前时间、星期、UTC 偏移、时区、时间戳 |
| 记忆 | `memory_save` `memory_search` `memory_list` `memory_delete` | 长期记忆的增删查 |
| 记忆关联 | `memory_link` `memory_neighbors` | 建立记忆之间的关系、按一跳/二跳补召回（`memory_link` 是写操作，走审批） |
| 知识库 | `knowledge_search` `doc_read` `doc_list` | 混合检索（向量 + 字面）、按分片读正文、列文档；命中带 `[doc:<id>#<序>]` 引用 |
| 上下文 | `context_status` `context_compress` `context_decompress` `context_search` | 查看占用、手动折叠、还原块、检索已折叠历史 |
| 检索 | `session_search` | 跨会话搜索历史消息 |
| 待办 | `todo_write` `todo_read` | 会话内的任务清单 |
| 决策 | `decision_ask` | 用绑定好的决策模型（如 Jev）做一次结构化判断，不占对话上下文 |

审批模式：

- **Auto** — 读写工具都不询问（只在你完全信任的场景用）
- **Ask** — 只读工具自动执行，写入 / 执行类工具弹窗确认（默认人设用这个）
- **ReadOnly** — 只允许只读工具

### 写文件为什么先给 diff

`fs_write` / `fs_edit` 在 `Ask` 模式下不会直接落盘：

1. 工具把新内容写进 `<数据目录>/staging/<stageId>.json`，并生成 unified diff；
2. `ApprovalRequired` 事件里带 `preview`（路径、增删行数、diff、`baseHash`、过期时间），前端显示红绿行；
3. 你点允许，agent 调 `fs_commit_stage`：先比对磁盘当前内容的哈希，和暂存时的 `baseHash` 不一致就返回 `conflict`（不会覆盖别人刚改的东西）；
4. 你点拒绝，暂存被丢弃，目标文件一个字节都没动。

`Auto` 模式跳过审批但仍然走暂存 + 哈希校验；暂存 30 分钟过期，单文件上限 8 MiB，diff 超过 200k 字符会截断（文件本身照写）。

---

## WASM 插件开发

插件就是一个目录：`plugin.toml` 清单 + 一个 `wasm32-unknown-unknown` 的 `.wasm` 文件。

### plugin.toml

```toml
# plugins/hello/plugin.toml（仓库里的真实示例）
id = "hello"                       # [A-Za-z0-9_-]{1,64}，同时是安装目录名与工具名前缀
name = "Hello 插件"
version = "0.1.0"                  # 必须是合法 semver
description = "示例插件：打招呼、KV 计数器"
author = "Lumen"
homepage = ""
wasm = "hello.wasm"                # 相对 plugin.toml 的文件名，禁止绝对路径与 ..
permissions = ["kv", "log"]        # 只认 kv / time / http / log

[[tools]]
name = "hello_greet"
description = "向指定名字打招呼"
read_only = true
dangerous = false
parameters = { type = "object", properties = { name = { type = "string", description = "名字" } }, required = ["name"] }

[[tools]]
name = "hello_counter"
description = "把插件私有 KV 里的计数器加一并返回次数"
read_only = false
dangerous = false
parameters = { type = "object", properties = {}, required = [] }
```

| 字段 | 必填 | 说明 |
| --- | --- | --- |
| `id` | ✅ | 插件标识，`[A-Za-z0-9_-]`，最长 64 |
| `name` | ✅ | 展示名 |
| `version` | ✅ | 合法 semver，加载时校验 |
| `wasm` | ✅ | 相对 `plugin.toml` 的 wasm 文件名；绝对路径与 `..` 会被拒绝 |
| `description` / `author` / `homepage` | ❌ | 展示信息 |
| `permissions` | ❌ | 能力白名单，默认 `[]`；未声明就调用对应 host 能力会直接失败 |
| `[[tools]]` | ❌ | 每个工具需要 `name`、`description`、`read_only`、`dangerous`、`parameters`（JSON Schema） |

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

### SDK 用法

SDK 只做三件事：把处理器接进 `lumen_invoke`、管理内存、封装 `host_call`。处理器签名固定为 `fn(&str, Value) -> Result<Value, String>`，返回 `Err` 会被包成 `{"error": "..."}` 交给宿主，最终变成一次工具调用失败。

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

SDK 还提供便捷函数：`host_call(op, args)`、`kv_get` / `kv_set` / `kv_delete` / `kv_list`、`log(level, msg)`、`now(timezone)`、`random_hex(n)`、`http_request(method, url, headers, body)`，并重导出 `Value` 与 `json!`——插件只依赖 SDK，不必直接依赖 `serde_json`。

### 构建与安装

```bash
# 构建全部插件（脚本内部会 rustup target add wasm32-unknown-unknown）
scripts/build-plugins.sh

# 只构建一个
scripts/build-plugins.sh hello
#   -> plugins/hello/hello.wasm（约 127 KB，文件名取自 plugin.toml 的 wasm 字段）
```

脚本把中间产物统一收在 `target/plugins-wasm/`（不会污染各插件自己的 `target/`），再按清单拷回插件目录。手动等价操作：

```bash
rustup target add wasm32-unknown-unknown
cd plugins/hello
cargo build --release --target wasm32-unknown-unknown --target-dir ../../target/plugins-wasm
# 产物：target/plugins-wasm/wasm32-unknown-unknown/release/lumen_plugin_hello.wasm
cp ../../target/plugins-wasm/wasm32-unknown-unknown/release/lumen_plugin_hello.wasm hello.wasm
```

安装：把整个插件目录放到 `<数据目录>/plugins/<id>/`（`plugin.toml` 与 wasm 文件同级），重启 Lumen 后在「设置 → 插件」里确认状态并启用。仓库自带的 `plugins/hello` 本身就是合法插件目录，开发时可以直接 `./lumen --plugins-dir ./plugins` 指向它。

注意：`plugins/**/*.wasm` 被 `.gitignore` 忽略，所以全新 clone 后需要先跑一次构建脚本。

注意事项：

- 插件工具与内置工具重名时，插件侧工具名会自动加前缀 `{plugin_id}__`
- 单次调用 8 秒软超时 / 8.5 秒硬超时，单次返回值上限 512 KiB，单次入参上限 1 MiB；重活请拆成多次调用
- 每次调用重置 2 亿燃料，死循环会被抓成 trap；插件 wasm 最大 32 MiB，guest 内存上限 64 MiB
- 插件加载失败时 `last_error` 会给出原因（清单不合法、wasm 路径越界、semver 错误、缺少导入等），也可以 `LUMEN_LOG=lumen=debug` 看详细日志

### 插件钩子

插件除了暴露工具，还能在**工具调用前后、回合前后**被宿主回调，其中 `tool.before` 有权拒绝这次调用——
借鉴 AstrBot 的事件模型，钩子点收敛到四个（理由与取舍见 [`docs/features/plugin-hooks.md`](docs/features/plugin-hooks.md)）。
在 `plugin.toml` 里声明订阅：

```toml
# plugins/guard/plugin.toml
[[hooks]]
name = "tool.before"                            # 白名单：tool.before / tool.after / turn.before / turn.after
description = "工作目录外的写入一律拒绝"          # 可选，≤200 字符，市场与插件页直接展示
kind = "gate"                                   # 可选：gate（会拦）/ notify（只通知）；缺省按钩子点推导
reads = ["tool.name", "tool.args", "session.id"] # 可选：声明能读到什么
writes = []                                     # 可选：声明能改什么（目前只有 turn.before 能写 note）
```

| 字段 | 类型 | 校验 | 说明 |
| --- | --- | --- | --- |
| `name` | string | 四个钩子点之一，最多 4 条、不可重名 | 不合法直接报错 |
| `description` | string? | ≤200 字符（按 `char` 计） | 超长报错；人读的一句话，市场和插件页直接展示 |
| `kind` | `gate` \| `notify`? | 白名单 | 非法值报错；**只是声明**，能不能拦由钩子点决定 |
| `reads` | string[] | `tool.name` / `tool.args` / `tool.result` / `turn.text` / `turn.note` / `session.id` / `plugin.config` / `plugin.kv` | 未知字段是 **Error**；合法但该点读不到 → warning |
| `writes` | string[] | 同上 | 未知字段是 **Error**；合法但该点写不了 → warning |

0.40 起 **声明即边界**：写了非空 `reads`，宿主只把声明过的字段交给钩子（`hook` / `sessionId`
不用声明也永远可见，没写 `reads` 的老清单照旧收全量）；`turn.before` 的 `note` 只有声明了
`writes = ["turn.note"]` 才会被采用，否则丢弃并 warn。`kind` 与实际能力不符仍只是 warning
（那是语义，不是约束）。裁剪不是沙箱：给了字段就是整份内容，真正的能力边界仍是 `permissions`。
完整契约（每个钩子点的真实 payload、裁剪规则、和「试跑」的关系）见
[`docs/features/plugin-hook-contract.md`](docs/features/plugin-hook-contract.md)。

宿主用现成的 `lumen_invoke` 回调，`op = "hook"`，入参是 `{"hook","tool","arguments","sessionId"}`
（`tool.after` 再多一段 `result:{isError,preview}`）。插件返回 `{"action":"allow"}` 或
`{"action":"deny","reason":"…"}`；`deny` 让这次工具调用直接失败，工具结果里是
`被插件 guard 拒绝：…`，模型看得见。手写 WAT 也能玩（真实插件用 SDK，这里只演示形状）：

```wat
(module
  (memory (export "memory") 2)
  ;; {"action":"deny","reason":"guard"}
  (data (i32.const 2048) "{\"action\":\"deny\",\"reason\":\"guard\"}")
  (func (export "lumen_alloc") (param i32) (result i32) (i32.const 4096))
  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64)
    (i64.or (i64.shl (i64.const 2048) (i64.const 32))
            (i64.extend_i32_u (i32.const 34)))))
```

顺序按插件 id 字典序，遇到第一个 `deny` 立即停；返回非法 JSON、超过 5 秒、插件报错一律
**视为放行并记 warn**——插件崩了不该卡住用户的操作。`tool.after` 只是通知：返回值忽略、
`tokio::spawn` 后台执行，不拖慢回合。钩子读不到会话正文、记忆、密钥，它只有「放行」或
「拒绝并给理由」这一项权力。`GET /api/plugins` 的每项带 `hooks: [name...]`（老契约）与
`hookDetails: [{name,title,kind,description,reads,writes,enforced}]`，界面靠后者标出「工具调用前（拦截）· 读：工具名 / 参数」，
声明了 `reads`/`writes` 的钩子再多一个「受约束」标签（`enforced: true`，悬浮说明「只会收到声明过的字段」）。

调试时不用真的聊天：`lumen plugin hooks list <id>` 每行列出 `tool.before  工具调用前`，
`lumen plugin hooks try <id> tool.before` 调一次钩子，打印载荷来源、载荷预览、`allow` / `deny: 理由` /
`error: …` 与耗时毫秒（一次性临时库跑 wasm，不执行真实工具，也不写审计）。载荷三种来源互斥：
`--payload '<json>'`（手填，最高优先级）、`--from-session <会话 id> [--tool <工具名>]`
（重放该会话最近一次真实调用，参数是消息里的原文）、`--from-audit <审计 id>`（重放一条工具审批记录的参数）；
都不给就走默认载荷。试跑能重放真实载荷，但仍然只验证钩子对这份载荷的反应——
它不执行工具、不写审计，也代替不了真跑一次回合。
接口等价于 `GET /api/plugins/{id}/hooks` 与 `POST /api/plugins/{id}/hooks/{point}/try`
（body 可选 `payload` / `fromAuditId` / `fromSessionId` + `toolName`，返回 `allowed / deniedBy / reason /
latencyMs / raw` 加 `source / payloadPreview / payloadNote`，`raw` 与预览都截断 2000 字符、预览按
`sk-` / `key=` / `token=` 脱敏）。

### 插件指令

钩子改的是**工具调用**，指令改的是**整轮**：用户发 `/hello 世界`，宿主直接跑插件工具，
一个模型请求都不发。这是 AstrBot「Star 注册命令」的对等物，适合「查一下状态」「记一笔」
这类答案确定的活——省一次 prompt、省一份上下文，也不会被模型改写。

```toml
# plugins/hello/plugin.toml
[[tools]]
name = "hello_greet"
description = "向指定名字打招呼"

[[commands]]
name = "hello"              # 用户打 `/hello 世界`
description = "打个招呼"     # composer 下拉里显示在名字后面
tool = "hello_greet"        # 必须是本插件已声明过的工具
```

`name` 要匹配 `^[a-z][a-z0-9_-]{0,31}$`（一条 32 字符、小写开头），一个插件最多 16 条。
指令名在宿主侧**全局唯一**：两个插件都注册 `hello` 时按插件 id 字典序先到先得，后者被跳过并
记一条 warn——装插件不该让整机起不来。

参数不猜语义，原样交给插件：工具入参是

```json
{ "text": "世界 你好", "args": ["世界", "你好"] }
```

`text` 是 `/hello` 之后那段的原文（保留内部空白），`args` 是按空白切开的词。想支持
`/remind 10m 喝水` 就自己解析 `args`，想整段当自然语言就只读 `text`。

不想自己解析就声明参数模板：`args = ["env", "replicas"]` 之后，`/deploy staging 2` 的工具入参是
`{"env":"staging","replicas":"2","args":["staging","2"],"raw":"staging 2"}`——按位置映射、一律字符串，
类型转换留给插件；给少了**不调工具**、助手直接回 `用法：/deploy <env> <replicas>`，多给的词仍进
`args`（不报错）。参数名要匹配 `^[a-z][a-z0-9_]{0,23}$`、最多 8 个且不能重复；没声明 `args` 的指令
保持上面的 `{text,args}` 形状不变，旧插件不用改。

命中时的事件序列与
普通回合一致（`turn_started` → 用户/助手 `message_created` → 文本 → `message_updated` →
`usage` → `context_updated` → `turn_finished`），只是 `usage` 全是 0、`provider`/`model` 记成
`plugin-command`，所以统计与轨迹里看得见这一轮、但不会虚增 token；记忆抽取与折叠跳过
（没有模型输入可抽），`turn.after` 钩子照发。

没命中就退回普通消息：`/foo 你好` 里没有叫 `foo` 的指令时，整句原样进模型——不报错、不吞字，
用户打错一个斜杠不该换来一句红字。补全在 composer 里：输入框以 `/` 开头且还没打空格时，
浮出一个小下拉列出匹配的 `name — description`，点一下填成 `/hello `，`Escape` 收起。
`GET /api/commands` 返回 `{"items":[{name,description,plugin,tool,args}],"pluginAvailable":true}`
（没声明参数模板的指令 `args` 是 `[]`），
`lumen plugin commands [--json]` 用同一套只读目录扫描在终端里列（不建库、不启动服务）。

### 插件日志

插件写的日志留得下来。`log(level, message)`（底层是 `host_call("log", …)`）除了照旧进 `tracing`，
宿主还会把它落进 `plugin_logs` 表：

- **等级归一**：只认 `debug` / `info` / `warn` / `error`，`warning`、`fatal`、`trace` 之类一律记成 `info`
  ——各家 SDK 的等级语义不统一，入库前先收成四档，筛选才可靠；
- **每插件最多 2000 条**：写入与裁剪在同一个事务里，超出就删最旧的；单条消息截到 2000 字符；
- **会话归属**：工具调用触发的那一轮会话 id（`ToolContext.session_id`）会一路透到 wasm 宿主，
  落进 `session_id`；加载期、hook、命令这类没有回合的调用仍是 `NULL`。插件自己在 `log` 参数里带的
  `session_id` 不作数——以宿主为准；
- **写库失败不影响插件**：落库出错只记一条 `tracing::warn!`，插件的 `log` 调用照样返回成功——
  日志是诊断手段，不该反过来把插件调用弄挂。

三个端点：`GET /api/plugins/{id}/logs?limit=&sessionId=`（新 → 旧，`limit` 默认 200、夹到 1–500，
`total` 是当前筛选下的条数，`sessions` 列出该插件出现过的会话）、`DELETE /api/plugins/{id}/logs`
（清空，返回删掉的条数）、`GET /api/plugins/log-counts?sessionId=`（每个插件的条数，可按会话筛）。
CLI 是 `lumen plugin logs <id> [--limit N] [--json] [--session ID]`，加 `--clear` 清空：

```console
$ lumen plugin logs hello --limit 2 --session s_demo1234567890
hello 的日志（显示 2 / 共 2 条，新 → 旧）
会话筛选：s_demo123456（完整 id：s_demo1234567890）
时间                       会话          等级   插件：消息
2026-11-30T08:01:02.123Z  探索 Lumen    warn   hello：kv 写入被拒：value 超过 64 KB 上限
2026-11-30T08:00:41.008Z  探索 Lumen    info   hello：插件已加载：1 个工具
```

插件详情页的「日志」卡把这些行按 全部 / 警告 / 错误 筛出来，顶上还能按会话筛（选项来自接口的
`sessions`），每行末尾显示会话标题或短 id（悬停看完整 id）；最多 200 行，「清空」会二次确认。
设计细节见 [`docs/features/plugin-logs.md`](docs/features/plugin-logs.md)。

---

## MCP 服务

Lumen 自己就是 MCP 客户端：外部 MCP server 的工具会以 `mcp__{server}__{tool}` 的名字出现在同一张工具表里，模型可以直接调用。

配置文件默认 `<数据目录>/mcp.json`（`LUMEN_MCP_CONFIG` 可改），格式兼容 Claude Desktop：

```json
{
  "mcpServers": {
    "echo": {
      "command": "python3",
      "args": ["crates/lumen-mcp/tests/fixtures/mcp_echo.py"],
      "env": {},
      "approval": "inherit"
    },
    "internal": {
      "url": "http://127.0.0.1:3001/mcp",
      "headers": { "Authorization": "Bearer <token>" },
      "approval": "ask"
    }
  }
}
```

| 字段 | 说明 |
| --- | --- |
| `command` / `args` / `env` / `cwd` | stdio 传输：Lumen 起一个子进程，用换行分隔的 JSON-RPC 通信 |
| `url` / `headers` | Streamable HTTP 传输：POST 收 SSE 响应，带 `Mcp-Session-Id` |
| `enabled` | `false` 时保留配置但不连接 |
| `approval` | `inherit`（跟随会话，默认）/ `auto` / `ask` / `read_only`；**只能收紧**：会话是 `read_only` 时配 `auto` 也不会放宽 |

行为与边界：

- 连接失败会按 1s → 60s 退避重连；`POST /api/mcp/servers/{name}/reload` 可手动重试。
- 协议版本自动降级（先发最新版，server 不接受就退到它声明的版本），工具列表分页拉全，`notifications/tools/list_changed` 会触发刷新。
- 网络类 MCP server 的进程由 Lumen 管理，但**不是安全沙箱**：它能做你账号权限内的任何事，只接可信 server。
- Windows 下 stdio 子进程分支目前只在 Linux 实测过。

界面里：**设置 → MCP 服务** 可增删改、启停、重连、查看工具、直接编辑 `mcp.json` 原文；检查器「工具」Tab 会给 MCP 工具打 `mcp · <server>` 徽标，并能单条试运行。

![MCP 服务管理](docs/screenshot-mcp.png)

```bash
# 用仓库自带的假 server 试一把（不需要任何外部依赖）
curl -sS -X PUT localhost:7787/api/mcp/config -H 'content-type: text/plain' \
  --data '{"mcpServers":{"echo":{"command":"python3","args":["crates/lumen-mcp/tests/fixtures/mcp_echo.py"]}}}'
curl -sS localhost:7787/api/mcp/servers
curl -sS -X POST localhost:7787/api/tools/mcp__echo__ping/call -H 'content-type: application/json' -d '{"arguments":{}}'
```

---

## 上下文管理与记忆

### 消息序号与折叠块

每条消息在会话内有一个单调递增的 `seq`，界面上显示为 `m00012`；被折叠起来的消息区间变成**上下文块**，显示为 `b1`、`b2`…（界面里点块就能看到它覆盖了哪些消息）。

### 折叠什么时候发生

- 上下文占用超过 `auto_compact_threshold`（默认 `0.72` × 模型上下文窗口）
- 折叠时保留最近 `compact_keep_recent` 条消息原文（默认 12 条）
- 单轮最多 `max_turn_steps` 个工具步骤（默认 12），防止工具循环失控

### 块里有什么

| 字段 | 含义 |
| --- | --- |
| `level` | `1` = 原始消息摘要；`2` = 摘要的摘要（更早的历史） |
| `startSeq` / `endSeq` | 覆盖的消息区间（闭区间） |
| `summary` | 摘要正文，进提示词的就是它 |
| `tokenEstimate` | 块的 token 估算，参与上下文占用计算 |
| `origin` | `auto`（自动折叠）/ `manual`（手动 `context_compress`） |
| `parentBlock` | 二级块的上游块 ID |

### 可还原，不丢信息

折叠不是删除：原文一直在 SQLite 里。

- `context_decompress` 传入 `b3`，就能把这个块的原文取回来
- `context_search` 在已折叠的历史里按关键词检索细节
- `context_status` 看当前占用了多少 token、有多少块

### 提示词结构与缓存命中率

命中率的敌人是"前缀每轮都在变"。所以 system 里**只放字节稳定的内容**：

```
L0  system     人设 + 能力/工具说明 + 回答风格 + 运行时状态的使用说明   ← 永不变
L1  messages   历史消息（只追加，不重写；折叠只在尾部替换成块摘要）
L2  最后一条   本轮用户输入，开头附一段 <runtime_state>：时间/记忆/折叠块/待办/工作区
```

时间、记忆、待办这些每轮都会变的动态信息，全部塞进**本轮用户消息的头部**——它天然位于前缀末尾，改它不会伤到前面的缓存。Anthropic 侧再打三个 `cache_control` 断点：稳定 system 末尾、最后一个 tool 定义、倒数第二条消息尾部（滚动断点），于是"上一轮已经读过的全部内容"都能被复用。

实测（DeepSeek/OpenAI 兼容真实上游，同一会话三轮）：

| 轮次 | promptTokens | cachedTokens | 命中率 |
| --- | --- | --- | --- |
| 第 1 轮 | 7,418 | 2,816 | 38.0% |
| 第 2 轮 | 7,475 | 7,168 | **95.9%** |
| 第 3 轮 | 7,507 | 7,168 | **95.5%** |

改造前同样的对话是 15%–38%（system 里混入时间与记忆，前缀每轮变化）。统计页顶部新增「总平均缓存命中率」大卡，是全生命周期累计，不受时间区间筛选影响；`/api/stats` 的 `lifetime` 字段提供同一份数字。

写文件类工具的产物、折叠块摘要、记忆列表都按**固定槽位 + 稳定排序**渲染（记忆按 `importance` 降序、`id` 升序取前 6 条），避免浮点分数抖动导致字节变化。

### 记忆

记忆条目有 `scope`（`global` / `session`）与 `kind`（`fact` / `preference` / `decision` / `insight` / `task`），还带 `importance` 与标签。

- **抽取节奏**：不是每轮都抽。默认每 4 轮（`memoryExtractEvery`）、或距上一轮超过 5 分钟（用户离开又回来）、或刚发生上下文折叠时，才用一次模型调用整理增量消息；`memorySeq` 记录已消化的位置，不会重复阅读
- **重要度门槛**：`memoryMinImportance`（默认 0.45）以下的碎片直接丢弃；抽取提示词明确禁止记录"目录为空""命令输出""查询结果"这类一次性观察
- **写入合并**：手动 `memory_save` 与自动抽取都走同一条合并路径——先按规范化内容（`content_key`）精确命中，再在最近 300 条里按字符 bigram 的 Dice 相似度（≥0.85）找近邻，命中就合并标签/重要度/作用域，而不是再插一条
- **注入**：下一轮按相关度召回，固定槽位取 6 条写进 `<runtime_state>`，不进 system

工具侧对应 `memory_save` / `memory_search` / `memory_list` / `memory_delete`。

---

## 多智能体编排

编排不是"再开几个聊天窗口"，而是**把计划、任务、预算和证据都落到库里**，模型只负责执行。

| 浅色 | 深色 |
| --- | --- |
| ![编排页 · 浅色](docs/screenshot-teams-light.png) | ![编排页 · 深色](docs/screenshot-teams-dark.png) |

### 三个层次

| 层次 | 表 | 作用 |
| --- | --- | --- |
| 工作流 | `workflows` | 一份可版本化的源码快照（当前只存储与展示，不解释执行 JS） |
| 运行 | `runs` | 一次执行：`queued → running → completed / failed / cancelled`，带轮次上限与预算三列（`budgetMicrousd` / `spentMicrousd` / `reservedMicrousd`） |
| 任务板 | `team_tasks` + `task_dependencies` + `task_events` | 可认领、可依赖、可审计的任务；每次状态变更写一条事件 |

### 一轮里发生什么

1. 取 `pending` 且依赖已满足的任务，跳过写范围冲突的任务；
2. 每个任务给一个 **teammate**（独立的内部会话，不出现在普通会话列表里）；
3. teammate 用完整的 Agent 能力跑一个回合（工具、审批、折叠、记忆都在）；
4. 任务状态用 `expectedRevision` 做 CAS 更新，失败重读重试（最多 3 次）；
5. 回合前按保守上界预占预算，回合后按真实用量结算；预算不够就把运行置为 `failed / budget_exhausted`，不会悄悄继续烧钱；
6. 写运行事件（`run_started`、`task_claimed`、`task_completed`、`round_finished`、`run_finished`），前端可增量拉取，也能用 SSE 看实时帧。

### 接口与开关

```bash
# 建根会话（编排的 workspace 也在这里定）
curl -X POST localhost:7787/api/teams/roots -H 'content-type: application/json' \
  -d '{"title":"论文调研","workspaceDir":"/tmp/ws"}'

# 工作流 → 任务 → 运行 → 开跑（SSE）
curl -X POST localhost:7787/api/workflows -H 'content-type: application/json' \
  -d '{"rootSessionId":"s_...","name":"资料整理","source":"export default async () => {}"}'
curl -X POST localhost:7787/api/teams/runs/f9ede772.../start
```

设置里的 `teams`（`maxParallel`、`defaultMaxRounds`、`defaultBudgetUsd`、`requireReport`、`allowWriteTools`）是新建运行的默认值；`allowWriteTools=false` 时会显式把写文件工具从工具白名单里剔掉。

### 计划调度

`POST /api/schedules` 用**五段 cron + 时区**（例如 `0 9 * * 1-5` + `Asia/Shanghai`）。服务启动后每 30 秒检查一次到期计划：建运行、推进 `nextAt`、后台驱动；`(scheduleId, scheduledAt)` 唯一约束保证同一时间点只跑一次，进程重启后补跑错过的最近一次，不会补跑一堆积压的历史。

---

## 知识库与语义记忆

记忆解决"记住你"，知识库解决"记住资料"。两者共用一套检索打分。

| 浅色 | 深色 | 手机 |
| --- | --- | --- |
| ![知识库 · 浅色](docs/screenshot-kb-light.png) | ![知识库 · 深色](docs/screenshot-kb-dark.png) | ![知识库 · 手机](docs/screenshot-kb-mobile.png) |

### 入库链路

`POST /api/documents`（multipart，`file` 或 `text` + `title` + `format`）→ 写 `documents` → 解析（`pulldown-cmark` / `lopdf` / `zip` + `quick-xml`，TXT 直接读）→ 分片（默认 600 字，80 字重叠，带页码/段落坐标）→ 向量化 → 可检索。

- 小于 2000 字的纯文本/Markdown **同步**完成，直接返回 `ready`；
- 大文件走 `knowledge_jobs` 队列，前端轮询 `GET /api/documents/{id}` 看 `status` / `indexedChunks` / `totalChunks`；
- 同一 `(sessionId, contentHash, parserVersion)` 只存一份；换解析器版本会重建分片与向量，旧分片立即失效。

### 向量：远程优先，离线兜底

| 模式 | 触发条件 | 维度 |
| --- | --- | --- |
| 远程 | 设置里 `knowledge.remoteEmbed=true` 且配了 `embedProviderId` / `embedModelId`（OpenAI 兼容 / Gemini） | 由模型决定 |
| 本地 | 默认；或远程失败/未配置 | 固定 768（字符 2/3-gram + FNV-1a 哈希） |

**隐私默认关闭远程**：不开 `remoteEmbed`，文档正文一个字都不会离开本机。

### 检索怎么打分

字面分 `L = 0.65 × 整句命中 + 0.35 × 词覆盖率`；向量分是余弦相似度（远程门槛 0.40，本地 0.24）。融合：

```
score = wV·V + wK·K + 0.10·I + 0.05·F      R(rank) = 21 / (20 + rank)
```

权重按"有没有向量"切换：远程 `.55/.30`、本地 `.35/.50`、无向量 `0/.85`。命中结果带 `documentId`、`ordinal`、页码与 `score`，工具输出里是 `[doc:<id>#<序>]`，模型引用可回溯。

### 记忆关联

新记忆落库后可以找 1~3 条最相近的旧记忆写 `memory_links`（`related`），召回时按 `0.5 × 种子分 × 边权` 补一跳邻居——这样"偏好 Rust"和"希望预占预算"能互相关联，而不是各自孤岛。`memory_neighbors` 正是看这个关系网。

---

## 成本与可靠性

模型会换、会限流、会失败，钱也会花超。这一层把"用哪个模型""失败了怎么办""还剩多少额度""这次为什么慢"都变成可配置、可观测的东西。

| 浅色 | 深色 | 手机 |
| --- | --- | --- |
| ![成本与可靠性 · 浅色](docs/screenshot-cost-light.png) | ![成本与可靠性 · 深色](docs/screenshot-cost-dark.png) | ![成本与可靠性 · 手机](docs/screenshot-cost-mobile.png) |

### 路由：先定候选链，再谈回退

`routing_rules` 决定一次请求的首选模型与备选顺序。规则按 `priority DESC → 会话指定 → 人设指定 → 标签命中数多 → 输入 token 区间窄 → id` 排序，第一条命中即生效。

- 每条规则给出 `strategy.primary` 与 `fallbacks[]`，可在候选上覆盖 `maxTokens` / `temperature` / `reasoningEffort` / 工具开关；
- 会话或单次请求可以选 `fixed`（锁死当前模型，不自动切换）或 `auto`（按规则切）；
- 切换发生时 SSE 会推 `routeChanged`，正文旁标注"已从 X 切到 Y，原因：限流"。

### 重试、熔断与降级

| 情况 | 默认行为 |
| --- | --- |
| 429 / 5xx / 网络 / 超时 / 流中断 | 同模型再试 2 次（退避 250ms、500ms，带抖动），失败后再换候选 |
| 401 / 402（鉴权、余额） | 不重试，直接换候选，并跳过同提供商其它模型 |
| 400 / 404 / 协议错误 | 不重试也不切换，把原始信息交回给你 |
| 同一提供商连续 3 次可重试失败（间隔 ≤60 秒） | 冷却 30 秒，期间只放行 1 个探测请求 |
| 每步最多远程尝试 | 5 次；整步最多 180 秒；连接与响应头 20 秒；首事件 20 秒；事件间隔 30 秒 |

所有回退都写进 `llm_attempts` 账本（`reserved` → `settled`），并映射成 `attemptFailed` 事件，前端直接显示"第 2 次尝试，限流，700ms 后重试"。

### 预算：三道闸

`budgets` 支持 `day` / `month` / `session` 三个作用域，同时管金额（micro-USD）与 token，取两者中更高比例作为水位。

- 默认阈值：日 `$5 / 50 万`、月 `$50 / 500 万`、单会话 `$2 / 20 万`，到 80% 推一次 `budgetWarning`；
- 超限动作默认 `warn`（只提示不拦），可改成 `block`（拒绝新尝试并提示换模型）；
- 准入在**同一个 IMMEDIATE 事务**里完成"熔断检查 → 预算评估 → 预占记账"，并发请求不会一起穿透；
- 结算按真实 usage 回填，多退少补，`usedMicrousd` 只增不减。

### Prompt 模板：版本、灰度与绑定

模板正文用 `{{变量}}` 占位，可用变量包括用户声明变量与四个系统键 `session_id` / `persona_name` / `today` / `timezone`（用户变量撞系统键会被拒绝）。

- 每个模板有递增版本，`enabled` 后才可用于发布；
- 发布指针 `stableVersion` + `canaryVersion` + `canaryPercent` 由 `expectedRevision` 做 CAS，冲突返回 409；
- 灰度桶 = `SHA256("lumen-prompt-v1" | name | session)[0..8] % 10000`，同一会话始终落在同一侧；
- 绑定优先级：会话绑定 > 人设绑定 > 人设正文；绑定到模板后，system prompt 里那段人设文字被渲染结果替换，其余章节边界保持不变；
- 模板缺失或渲染失败时**退回原文**并记一条 warn，不会让一次对话直接失败（除非是模板语法错误这类本身就该报的错）。

### Trace：慢在哪，一眼看到

每个回合一条 `traces`，下挂白名单 span：`route` / `admit` / `backoff` / `dispatch` / `first_token` / `stream` / `settle` / `tool` / `compact` / `memory`。

- span 属性只有 `provider` / `model` / `step` / `attempt` / `status` / `retryInMs` / `tokensIn` / `tokensOut` / `cacheRead` / `costMicrousd` / `tool` / `reason`——**不记录提示词与正文**；
- 最多 512 个 span/条、保留 30 天、总量超 10 万条先删最旧的；进程异常退出后 `POST /api/maintenance/recover` 会把悬挂的 trace 与尝试账本收尾；
- 界面在右侧检查器「追踪」标签里：按耗时倒序列出，点开看阶段瀑布与每次尝试的用量。

### 相关端点

| 分组 | 端点 |
| --- | --- |
| 路由 | `GET/POST /api/routing-rules`、`GET/PATCH/DELETE /api/routing-rules/{id}`、`POST /api/routing-rules/resolve` |
| 预算 | `GET /api/budgets`、`PUT /api/budgets/{scope}` |
| 健康 | `GET /api/provider-health`、`POST /api/provider-health/{providerId}/recover` |
| 尝试 | `GET /api/attempts`、`GET /api/attempts/{id}` |
| 模板 | `GET/POST /api/prompt-templates`、`GET/PATCH /api/prompt-templates/{name}/{version}`、`PUT /api/prompt-templates/{name}/release`、`GET /api/prompt-templates/{name}/diff`、`POST /api/prompt-templates/preview`、`GET /api/prompt-bindings`、`PUT/DELETE /api/prompt-bindings/{scope}/{id}` |
| 观测 | `GET /api/traces`、`GET /api/traces/{id}`、`GET /api/stats/reliability`、`POST /api/maintenance/{purge,recover}` |

---

## 插件仓库与 CLI

插件目录可以组成一个"仓库"：仓库根放一份 `index.json`，里面登记每个插件的 id、版本、权限、工具与 **wasm 的 sha256**。安装时先校验摘要，再装进数据目录。

```bash
# 生成索引（扫描仓库里含插件清单直接子目录）
lumen plugin index plugins

# 只校验不安装：清单、wasm 大小、摘要、权限中文说明、工具列表
lumen plugin verify plugins/hello

# 签名链：生成钥匙 → 签索引 → 验签（详见「插件签名」）
lumen plugin keygen --out keys
lumen plugin index plugins --sign keys/signing.key
lumen plugin verify plugins/index.json --pub keys/signing.pub

# 从仓库安装（target 是仓库里的插件 id）
lumen plugin install hello --repo plugins

# 直接装本地目录
lumen plugin install ./plugins/hello --yes

# 日常管理
lumen plugin list            # 表格：ID / 版本 / 状态 / 启用 / 工具数 / 权限
lumen plugin list --json     # 给脚本用
lumen plugin info hello
lumen plugin disable hello
lumen plugin enable hello
lumen plugin remove hello --yes
```

| 子命令 | 作用 | 关键参数 |
| --- | --- | --- |
| `list` | 列出已安装插件 | `--json` |
| `info <id>` | 清单、路径、权限、工具、上次错误 | — |
| `install <target>` | 从仓库 id 或本地目录安装 | `--repo DIR`、`--yes`、`--force`、`--allow-hash-mismatch` |
| `remove <id>` | 卸载并清理它自己的 KV | `--yes` |
| `enable` / `disable <id>` | 启停（重启或界面「重载插件」后生效） | — |
| `verify <dir>` | 只校验不安装 | — |
| `verify <index.json>` | 验签 + 逐条复核 `sha256` | `--pub KEY_FILE`（不给就只做结构检查） |
| `index <dir>` | 生成 `index.json` | `--out FILE`、`--name NAME`、`--sign KEY_FILE` |
| `keygen` | 生成 ed25519 密钥对（`signing.key` 权限 600） | `--out DIR`、`--force` |

`index.json` 长这样（`plugins/index.json` 是仓库里的真实产物）：

```json
{
  "schema": 1,
  "format": "lumen-index/1",
  "name": "plugins",
  "generatedAt": "2026-11-28T03:11:55.947Z",
  "keyId": "9825d929f6d65bd6",
  "signature": "kO3n…（base64，64 字节 ed25519 签名；没签名时两个字段都不写）",
  "plugins": [
    {
      "id": "hello",
      "name": "Hello 插件",
      "version": "0.1.0",
      "permissions": ["kv", "log"],
      "tools": ["hello_greet", "hello_counter"],
      "sha256": "ff43881f10f2d2eafaa4f2bf7127eccc782ab9fc0bff3a054e79eb2b1da06ab8",
      "path": "hello"
    }
  ]
}
```

安装时的三道检查：

1. **摘要**：`sha256` 必须与仓库索引一致，否则拒绝（`--allow-hash-mismatch` 可强制，仅在确认来源可信时用）；
2. **版本**：同 id 已装时新版本必须更高，降级/覆盖要显式 `--force`；`minLumen` 高于当前版本直接拒绝；
3. **权限**：安装前把 `kv` / `http` / `log` / `time` 逐条翻译成中文说明并要求确认（非交互环境加 `--yes`）。

索引文件可以入库，也可以由发布流水线生成；CLI 与服务共用同一套插件表，所以可以在服务运行时安装，再点界面上的「重载插件」让工具立刻可用。

### 插件签名

`sha256` 只保证「wasm 与索引一致」，防不了「索引本身被改」——索引里换掉 `sha256` 与 `path`，摘要校验照样通过。仓库可以再加一条 **ed25519 签名链**：作者用私钥签索引，安装方用公钥验。

```bash
# 1) 生成一对钥匙：signing.key（32 字节私钥 hex，权限 600）+ signing.pub（公钥 hex）
#    已存在会拒绝覆盖，确认换钥匙再加 --force（旧索引从此再也验不过）
lumen plugin keygen --out keys

# 2) 生成并签名索引：keyId 取公钥 hex 的前 16 位，写进 index.json
lumen plugin index plugins --sign keys/signing.key

# 3) 验签，并逐条复核 wasm 的 sha256
lumen plugin verify plugins/index.json --pub keys/signing.pub
# ✓ 签名有效（keyId 9825d929f6d65bd6，1 个插件）
#   ✓ hello 0.1.0 sha256 ff43881f10f2…
```

**签名对象是规范化字节**：把 `signature` 置成空串 `""`（其余字段、包括 `keyId` 原样保留），按 `#[derive(Serialize)]` 的声明顺序——`schema → format → name → generatedAt → keyId → signature → plugins`——用 `serde_json::to_vec` 序列化成紧凑 JSON。字段顺序是协议的一部分：换语言重写签名工具时不能依赖 map 迭代顺序，要照着这份序列手写；写盘时的缩进/换行不参与签名，验签方重新序列化就能得到同一份字节。`keyId` 留在签名里，是为了密钥轮换后还能认出这版索引是哪把钥匙签的。

**信任策略**在设置的「插件 → 信任的插件仓库公钥」里（`AppSettings.plugins.trustedKeys`，一行一个 32 字节公钥 hex）：

- 默认空 = **不强制签名**，老仓库照常能装（向后兼容）；
- 填了公钥之后，**没签名的仓库拒装**，**keyId 不在列表里的仓库也拒装**，报错会指出该加哪把钥匙；
- 市场面板会显示签名胶囊（`已签名 · keyId abc…（可信）` / `未签名` / `签名不可信`），未通过信任策略时安装按钮直接禁用。

**换钥匙不能把老包一起废掉**，所以信任列表分两段：`trustedKeys`（当前密钥，新包必须命中）和 `retiredKeys`（已退役密钥，只用于放过旧包）。轮换三步：

1. `lumen plugin keygen --out keys2` 生成新钥匙；
2. 设置里把新公钥加进「当前密钥」，旧公钥挪到「已退役密钥」——新包只认新钥匙，旧包还能装；
3. 用新钥匙 `lumen plugin index plugins --sign keys2/signing.key` 重新索引、重签旧插件。市场里旧签名条目显示灰色「旧密钥」胶囊、安装响应带 `signatureWarning`；旧包都换完就把退役公钥删掉。

验旧索引可以显式给退役钥匙：`lumen plugin verify plugins/index.json --pub keys2/signing.pub --retired keys/signing.pub`。`trustedKeys` 为空时仍然不强制签名——退役列表只负责打标，不会把「不强制」悄悄变成「强制」。

改索引里任何一个字节、或换一份 `index.json`，`lumen plugin verify` 都会以退出码 1 结束，并打印「签名与索引内容不匹配」。

### 插件依赖

插件可以在清单里声明「我需要谁」：

```toml
[dependencies]
base-tools = ">=0.2.0"
text-kit = "*"
```

版本约束只接受三种写法：`*`（任意）、`>=1.2.3`、`=1.2.3`；键必须是合法插件 id，不能依赖自己，最多 16 条。宿主据此做三件事：

- **算顺序**：`lumen plugin deps <id>` 打依赖树（遇到环标 `↻` 并停止展开）；`POST /api/plugins/install-order` 预览「按什么顺序装」，同层按 id 字典序排，保证同样的仓库每次给出同一份顺序；
- **拦缺失**：依赖没装或版本不够，插件照旧出现在列表里，但 `status` 是 `error`、`lastError` 写明「缺少依赖 `base-tools >=0.2.0`（当前未安装）」——不静默降级，也不阻塞其它插件；
- **找环**：`GET /api/plugins/graph` 与 `lumen plugin graph` 给出同一张图——节点、边、拓扑序、**所有环**（`cycles` 里是一条条闭环路径，如 `a → b → a`，自依赖是 `a → a`）与缺失清单；环上的插件不加载（`status` 是 `error`，`lastError` 为「检测到依赖环：a → b → a」），`lumen plugin graph` 此时退出码 1；
- **拒半装**：`lumen plugin install` 若装完发现依赖不满足，会把刚落的目录回滚删掉再报错，不留一个永远加载不起来的插件。

设置页的插件详情会逐条显示依赖是 `✓` 还是 `✗ 未安装`；市场里依赖没满足的条目给「缺依赖」标并禁用安装按钮。插件页的「依赖关系」卡片把整张图画出来：按拓扑序分层的方块 + 箭头，环上的节点与边用危险色标红并列出闭环路径，缺依赖列在卡片底部。

---

## 协作与远程

![协作与远程（浅色）](docs/screenshot-collab-light.png)

两台（或多台）Lumen 可以互相配对，然后做三件事：**同步会话**、**互调只读工具**、**留审计**。所有跨机流量都是显式的——默认什么都不开放。

### 配对

```bash
# 机器 A：生成 6 位一次性配对码（10 分钟有效）
lumen pair code
# 配对码：772395

# 机器 B：用配对码加入 A；--base-url 是告诉 A「怎么回连我」
lumen pair join http://192.168.1.20:7787 --code 772395 --base-url http://192.168.1.30:7787

lumen device list          # 两台机器上都能看到对方
```

也可以完全在界面里做：侧栏「协作与远程」→「配对」页，左边出码、右边填码。配对协商出一个 48 位共享密钥，双方各存一份（对端只存 `sha256`）；配对码一次性、错 5 次作废、`admin` 能力不会随配对下发。

### 同步会话

```bash
curl -X POST localhost:7787/api/sync/export -H 'content-type: application/json' \
  -d '{"sessionId":"s_9f0c…"}'                       # 得到 bundleId + sha256
curl -OJ localhost:7787/api/sync/bundles/<bundleId>/download   # 下载 .lumen 包
```

包体是 `LMNSYNC1 | nonce | AES-256-GCM(密文)`，密钥由共享密钥经 `HKDF-SHA256(…,"lumen-sync-v1")` 派生，明文包含会话、消息、上下文块、记忆与附件元数据（文件只带名字/大小/已提取文本，**不带本地绝对路径**）。

导入有两条路：

- **新建会话**（不传 `mergeInto`）：保留源会话标题与 `parentSessionId`，适合把另一台机器的会话搬过来；
- **合并**（传 `mergeInto`）：按 `seq` 对齐，完全相同的消息跳过；同 `seq` 内容不同的写一条冲突记录，在「协作 → 冲突」里逐条选「用本地 / 用远端 / 忽略」。裁决过的冲突默认保留 30 天，可在协作页点「清理已裁决」（或 `lumen plugin sync prune --days 30`）清历史，待处理的冲突永远保留；`lumen plugin sync stats` 可看待裁决/已裁决计数。

### 远程工具

配对设备默认获得 `fs_read / fs_list / fs_glob / fs_grep / time_now` 这几个只读能力（可在「设备」卡片里增删）。对端工具会以 `remote__{deviceId}__{tool}` 的形式出现在本机工具表里，调用时：

1. 走审批（每次都要点允许，或对该工具选「总是允许」）；
2. 带 `x-lumen-device` / `x-lumen-timestamp` / `x-lumen-signature`（`HMAC-SHA256(共享密钥, "{ts}\n{body}")`）票据，5 分钟时间窗；
3. 被调方再次校验：设备未撤销、有 `remote_tools` 能力、工具在 allowlist 内，否则 401 并写 `denied` 审计。

写类工具（`fs_write`、`shell` 等）不在默认 allowlist 里；要让对端能写，得两边都显式放开——这是故意留的摩擦。

### 撤销

```bash
lumen device revoke dev_ca51d12f80ee4c62bef8935416b10645 --yes
```

撤销后对端立即失去同步与远程调用能力（已导出的 `.lumen` 包不受影响，重新配对即可恢复）。所有配对、同步、远程调用、撤销都会落到 `device_events`，界面上「设备」页底部可以直接看到最近 20 条。

<p align="center">
  <img src="docs/screenshot-collab-dark.png" alt="协作与远程（深色）" width="49%">
  <img src="docs/screenshot-collab-mobile.png" alt="配对页（手机）" width="24%">
</p>

---

---

### 插件状态的导出与导入

设置 → 插件右上角有「导出状态 / 导入状态」，命令行是 `lumen plugin export <file>` 与
`lumen plugin import <file> [--dry-run]`。导出的是一份可复核的声明，不是整机打包：

```json
{
  "format": "lumen-plugins/1",
  "exportedAt": "2026-11-29T02:40:00Z",
  "lumen": "0.15.0",
  "plugins": [
    { "id": "hello", "version": "0.1.0", "enabled": true,
      "minLumen": null, "config": { "mode": "fast" }, "redacted": ["api_key"] }
  ]
}
```

三条约束都写在导入路径上：

1. **只对齐已安装的插件**：本机没有的 id 直接跳过并说明原因，不会顺手装一个新插件；
2. **版本必须一致**：bundle 里 `0.1.0`、本机 `0.2.0` → 跳过（避免把旧配置塞进新清单）；
3. **密钥默认不导出**：清单里 `secret = true` 的字段从 `config` 里挖掉、只留 id 在 `redacted` 里，
   导入时这些键保留本机原值（要连密钥一起搬，用 `--secrets` / `?secrets=true` 显式要求）。

`--dry-run`（或 `{"dryRun":true}`）只报告「会改哪些插件的哪些键」，不落盘。
配置合并语义是**按键覆盖**：bundle 里提到的键覆盖本机值，没提到的保持不动，未知键交给清单校验拒绝。

需要把配置历史也搬走时，同步包用 `includeHistory`（API）或 `--history`（CLI）：
`lumen plugin sync export --out sync.b64 --history` / `import sync.b64 --history`。
历史最多每插件 20 条，按 `capturedAt` 合并、同名快照跳过；历史里的 `secret` 字段**始终**掩码，
导入后回填目标机当前值，`dryRun` 不写历史文件。详见
[插件配置历史随同步包](docs/features/plugin-config-history-sync.md)。

### 插件页面

插件可以在清单里声明自带页面（AstrBot 的 plugin pages 等价物）：

```toml
[[pages]]
name = "overview"        # 页面标识，也是 URL 最后一段
title = "总览"
entry = "page.html"      # 相对 plugin.toml，必须以 .html 结尾，不许 ../ 或绝对路径
```

宿主用 **`sandbox="allow-scripts"` 的 iframe** 打开它，并给这份 html 加上
`Content-Security-Policy: sandbox allow-scripts; default-src 'none'` 响应头：页面跑在不透明源里，
**拿不到宿主的 DOM、Cookie、localStorage 和接口**。它要数据只能 `postMessage` 求宿主代取，
宿主只回答五个键：

| key | 返回 |
| --- | --- |
| `self` | `{id, name, version, kind, status}` |
| `tools` | 该插件的工具清单（`name` / `description` / `readOnly` / `dangerous`） |
| `config` | 配置项的**结构**（`key` / `kind` / `label` / `hasValue`），不含任何取值 |
| `sessions` | 最近 10 条会话的元数据 `{id, title, messageCount, updatedAt, pinned, archived}`——没有消息内容，也没有 `meta` |
| `stats` | 全局累计 `{requests, promptTokens, cachedTokens, completionTokens, costUsd, cacheHitRate, avgTokensPerSec}`（取自 `api.stats` 的 `lifetime`） |

白名单之外的键回 `{ok:false, error:'不支持的 key: X；可用 self / tools / config / sessions / stats'}`（`data` 仍带同一段文本，兼容旧页面）。
协议是 `{type:'lumen:request', requestId, key}` → `{type:'lumen:data', requestId, ok, data}`，
宿主只在 `event.source === iframe.contentWindow` 时回复。接口：
`GET /api/plugins/{id}/pages`（清单）与 `GET /api/plugins/{id}/pages/{name}`（html，带 CSP）。
`plugins/hello/page.html` 是可跑的示例：它把 `self` / `tools` / `sessions` / `stats` 渲染成四张卡片。

**只读边界**：页面还能「做事」，但只限本插件自己声明的只读工具。清单里给页面写
`actions = ["hello_greet"]`（最多 8 个），它就能用
`{type:'lumen:action', requestId, tool, args}` 求宿主执行，宿主回
`{type:'lumen:action-result', requestId, ok, content, isError}`——`content` 是工具返回值文本，
`requestId` 用来配对，按钮等结果不会串号。硬约束有三层：清单校验只收 `read_only = true` 的工具
（写可写工具直接报「不存在或不是只读工具」）；桥对没声明的动作直接回 `ok:false`，不发请求；
`POST /api/plugins/{id}/pages/{name}/actions/{tool}` 在宿主侧再查一遍页面动作表与只读标记。
所以**页面拿不到任何会改动磁盘/网络的工具**，除非那个工具本身声明为只读；成功动作写一条
`kind=tool` 的审计（`subject=<plugin>:<tool>`、`note=插件页面动作：<page>`、`meta.source=page`），
不弹审批（只读工具本来就不弹）。详见 [插件页面动作](docs/features/plugin-page-actions.md)。

没有浏览器或要打包存档时，命令行也能取页面：

```bash
lumen plugin page list hello                        # 名字 / 标题 / 入口 / 文件大小
lumen plugin page export hello overview --out page.html
lumen plugin page export hello overview --out -     # `-` 表示打到标准输出
```

插件详情（设置 → 插件 → 插件详情）会显示清单里声明的钩子：`tool.before` 有权拒绝这次工具调用，`tool.after` 只做通知、不影响结果。

### 插件市场

插件市场就是一个含 `index.json` 的目录（`lumen plugin index <dir>` 生成）。索引里记着每个插件的
wasm SHA-256、权限、工具与 `min_lumen`，安装前逐项核对：

条目把 `permissions`（能力）、`pages`（界面名）、`hooks`（钩子）、`tools`（工具数）与 `dependencies`
一起摊开，面板用徽标标出**可访问网络**（红）/ 可写本地键值 / 写日志 / 读时间。
申请了 `http` 的条目还多一行警示：「安装后它可以请求任意 http(s) 地址，包括 127.0.0.1 和内网。」
点「安装 / 升级」时先弹一层「该插件会访问网络」确认（列出能力与页面数，按钮「仍要安装」/「取消」）；
没申请网络的插件照旧一步装完。

```
插件 → 市场：选插件源（或「+ 添加仓库」）→ 自动读取索引 → 点「安装」
```

接口是 `GET /api/plugins/market?repo=<dir>`（返回条目 + `installed` + `compatible`）与
`POST /api/plugins/market/install`（`{repo, id, allowHashMismatch?, upgrade?, withDependencies?}`）。三条拒绝路径都有明确文案：
索引里没有该 id → 404（并列出可用 id）、摘要不匹配 → 400、`min_lumen` 高于当前版本 → 400。

设置项 `plugins.marketRepos` 可以收藏最多 12 个插件源（本地目录或 http(s) 地址），市场面板顶部下拉直接切换，
选中即自动读取索引；坏源只标红并给出原因，不影响其它源。收藏与可达性也走接口
`GET /api/plugins/market/repos`（最多 4 个并发探测，远程单源 20 秒超时），命令行是
`lumen plugin market repos|add|remove`。收藏变多后可以用市场面板的「巡检全部」一次体检：
`GET /api/plugins/market/health`（或 `lumen plugin market health [--json]`）给出每个源的可达性、
签名档位、索引是否超过 7 天没更新、以及有多少条插件要求更高的 Lumen 版本，坏源单独一行说明原因。

装了依赖的插件不必自己一个个补：条目声明了 `dependencies` 的，点「安装」会先请求
`GET /api/plugins/market/plan?repo=&id=` 算一次账，弹一层「需要先安装依赖」列出装谁、什么版本、谁已满足；
确认后安装口按依赖顺序连带装（`withDependencies: true`），缺依赖或版本不满足时只报原因、不擅自动你的版本。
CLI 是同一套：`lumen plugin install <id> --repo <dir|http> --with-deps`，加 `--dry-run` 只看计划。

升级语义（同一个接口，靠版本比较决定动作）：

1. 条目多两个字段：`installedVersion`（本机已装版本，没装是 `null`）与 `hasUpdate`（已装版本**低于**仓库版本，
   按 semver 比较，和 `min_lumen` 同一套解析）。
2. 前端按状态出三种按钮：`安装`（没装）/ `升级到 0.2.0`（`hasUpdate`）/ `重新安装`（同版本）；
   已装版本显示成 `v0.1.0 → v0.2.0`。
3. `upgrade=true` 才允许用仓库里的**更高**版本覆盖本机版本，响应带 `upgradedFrom`；本机版本**更高**时无论
   `upgrade` 都 400「已装版本 0.3.0 高于仓库 0.2.0，不降级」。装完/卸载后面板自动重读索引。
加载阶段还会再拦一次：`min_lumen` 不满足的插件状态是 `error`，错误显示「需要 Lumen ≥ x，当前是 y」。

`repo` 也接受 **http(s) 地址**：这时索引（`<repo>/index.json`）和插件文件（`<repo>/<path>/plugin.toml`、
wasm、页面）都从网上取，落盘前先用索引里的 `sha256` 校验 wasm 摘要，对不上直接 400
（`allowHashMismatch` 可显式越过）。下载走同一套出网客户端，所以「设置 → 网络与代理」里的代理对它同样生效；
临时目录装完即删。

命令行同一条路径：`lumen plugin install hello --repo https://example.com/plugins`（`--repo` 既收本地目录也收 URL）。

```bash
curl -sS 'localhost:7787/api/plugins/market?repo=https://example.com/plugins'
curl -sS -X POST localhost:7787/api/plugins/market/install \
  -H 'content-type: application/json' \
  -d '{"repo":"https://example.com/plugins","id":"hello"}'
```

清单另外接受 `repository` / `license` 两个字段（来源与许可证，市场条目据此展示），
`validate()` 会检查它们必须是 http(s) 地址、`min_lumen` 必须是合法 semver。

插件配置在命令行也能读写（服务器上没有浏览器时用得上）：

```bash
lumen plugin config-get hello                 # 列出声明的键、类型、当前值；secret 显示 ••••
lumen plugin config-set hello mode=thorough   # 可一次给多个 key=value
lumen plugin config-set hello retries=5       # number 会转成数字，boolean 认 true/false/1/0/yes/no
```

写入走和 HTTP 接口同一条校验路径：未知键会列出可选项、`select` 只接受声明的候选值。

插件状态的设备同步包也能在命令行里搬（等价于协作页的同步）：

```bash
lumen plugin sync export --out state.b64         # 默认抹掉 secret 字段
lumen plugin sync export --out state.b64 --secrets
lumen plugin sync import state.b64 --dry-run     # 只看会改什么
lumen plugin sync import state.b64
```

包是 base64 文本，解出来是 `LMNSYNC2` 魔数 + nonce + AES-256-GCM 密文，明文里带 `kind: "plugin-state"`。

清单里的 `[[config]]` 既认 `kind`，也认 AstrBot 的 `type`。

### 插件配置

插件在 `plugin.toml` 里用 `[[config]]` 声明配置项（`kind` 支持 string/text/number/int/float/boolean/select/json/dict/list/file，
`secret = true` 不回显），宿主按声明校验并落盘，接口是 `GET/PUT /api/plugins/{id}/config`；设置页「插件」里
每个插件下面就有这张表单（密钥只显示「已保存」，不回显）。十一种 kind 的校验/默认值/控件/上限
（外加 AstrBot 的 `dict`/`list` 两个受限别名）：

| kind | 值 | 校验 | 默认值 | 控件 | 上限 |
| --- | --- | --- | --- | --- | --- |
| `string` | 字符串 | 是字符串 | `""` | 单行输入 | — |
| `text` | 多行字符串 | 字符数 ≤ `max_chars` | `""` | 6 行 textarea + 字数 | 8000 / 硬顶 20000 |
| `number` | JSON number | 是数字 | `0` | number | — |
| `int` | `i64`（`1.0` 不算） | 整数 + `min`/`max` | `0`（或 `min`） | number，step 1 | — |
| `float` | `f64` | 数字 + `min`/`max` | `0`（或 `min`） | number，step any | — |
| `boolean` | 布尔 | 是布尔 | `false` | checkbox | — |
| `select` | 字符串 | 必须在 `options` 里 | `options[0]` | 下拉 | — |
| `json` | 对象或数组 | 顶层 object/array + 序列化 ≤ `max_bytes` | `{}` | 等宽 textarea + 实时校验 | 16 KiB / 硬顶 64 KiB |
| `dict` | **AstrBot 兼容别名**，只收对象 | 同 `json`，顶层限 object | `{}`（`default` 不合形态在声明期报错） | 同 `json`，占位 `{"key":"value"}` | 同 `json` |
| `list` | **AstrBot 兼容别名**，只收数组 | 同 `json`，顶层限 array | `[]`（`default` 不合形态在声明期报错） | 同 `json`，占位 `["a","b"]` | 同 `json` |
| `file` | 相对插件目录的路径 | 存在、是文件、不越出插件目录、≤ 2 MiB | `""`（未选） | 文本输入 + 候选 | 2 MiB |

`text` 的换行会原样保留（不再是单行 `string`），`json` 在界面上写坏了会红框并禁用保存，`file` 的
存在性在 `PUT` 时按插件目录检查（`save_values_in`），不是只存一个字符串。
`dict` / `list` 是从 AstrBot `_conf_schema.json` 直接抄清单时会写的名字，宿主收下但当**受限别名**处理：
`dict` 只收 JSON 对象、`list` 只收 JSON 数组（`json` 两种都收），默认值 `{}` / `[]`，
`max_bytes` 照旧生效，`kind` 原样回传（界面显示「dict（AstrBot 兼容写法）」而不是 `json`），
lint 会提示新清单直接写 `json`。

插件在 wasm 里调 `host_call("config_get", {})` 能读到自己那份配置（缺省值已补齐）——声明、渲染、校验、注入四步闭环。设计与 AstrBot/DSH 的对照见
[`docs/features/plugin-management.md`](docs/features/plugin-management.md)；用户需求逐条核对见
[`docs/audit-user-requests.md`](docs/audit-user-requests.md)。

**历史**：每次保存只要写进去的值和上一版不同，宿主就在 `<data>/plugin-config/history/<plugin-id>/` 留一份快照
（`20261129T201430123Z-a1b2c3.json`，权限 600），最多留 20 份，超出删最旧的。快照文件名按时间单调递增，
列表接口直接按文件名倒序就是「新 → 旧」，同毫秒内连续保存也不会乱序。留档挂在 `save_values` 里面，
所以接口保存、CLI `plugin config-set`、导入、同步 import 走的是同一条路径，都自动有历史。四个只读端点：
`GET /api/plugins/{id}/config/history`（每版的时间与「变化了哪些键」）、`GET .../history/{file}`（某版的完整取值）、
`GET .../history/{file}/diff`（逐键差异，见下）、`POST .../config/rollback`（body `{"file": "..."}`）。它们响应里的 `secret` 字段一律掩码成 `••••`，
密钥只在磁盘上保留原值——回滚需要它，界面永远看不到它；快照文件名只接受 `[A-Za-z0-9._-]` 且必须在列表里出现过，
`../x.json` 这类路径穿越直接 400。

**回滚**：`POST .../config/rollback` 的顺序是「读旧值 → 按当前清单逐键校验 → 写回 → 再记一条快照」，
所以回滚本身也是一次保存：退回去之后还能再退回来，插件升级后旧快照里过不了校验的值（比如废弃的枚举）
宁可 400 也不写进去。设置页「插件」的表单下方有可折叠的「历史版本」：每行是「时间 · 变化键（最多 3 个，
多了写『等 N 个』）」，「查看」弹只读键值表，「恢复这一版」二次确认后写回并刷新表单（提示「已恢复到 <时间>」）。

**差异**：光看「变了哪几个键」不够，还得知道「从什么变成什么」。`GET .../config/history/{file}/diff?against=current|<file>`
逐键给出 `{key, before, after, secret}`（`before` 恒取较早的一侧、`after` 恒取较晚的一侧，缺一侧就是新增/删除），
两侧一样的键只落进 `unchanged`。命令行走 `lumen plugin config-history <id> --diff <文件> [--against current|<文件>]`，
输出 `mode: fast → thorough` 这种一行一改的写法。历史列表每行因此多了「对比当前」「与上一版对比」两个按钮，
点开后就在该行下面展开差异表（新增绿、删除红、改值金），密钥两侧都只显示 `••••`——读路径永远拿不到明文。

### 插件清单体检

装之前先看一眼：`lumen plugin validate <dir>` 只读目录，不安装、不写库、不碰数据库。
它把「清单写得对不对」（`from_dir` 那层：语法、必填、命名冲突、路径越界）和
「装了到底能不能跑」分开——后者只有看目录才知道：

```text
✓ hello 0.1.0 · 2 工具 / 1 页面 / 3 配置项
⚠ 页面 `docs` 的 entry `docs.html` 不存在
⚠ 配置项 `api_key` 是密钥但没有 description（用户不知道该去哪里取）
⚠ 工具 `shout` 没有 description（模型靠它决定用不用）
```

三条最常撞上的规则（完整清单见 [`docs/features/plugin-management.md`](docs/features/plugin-management.md)）：

| 规则 | 级别 | 为什么 |
| --- | --- | --- |
| wasm 缺失或 0 字节 | 警告 | 多半是打包漏了，装上只会 `加载失败` |
| `[[pages]]` 的 entry 不存在 | 警告 | 界面里会多一个点开就 404 的入口 |
| `min_lumen` 高于当前宿主 | 警告 | 装了也不会加载 |
| `text` 没声明 `max_chars` | 警告 | 默认 8000，长提示词可能在界面上被截断 |
| `file` 的默认值指向不存在的文件 | 警告 | 装完第一次打开表单就是坏路径 |
| `json` 的默认值不是对象/数组 | 警告 | 会被当成 `{}`，声明的默认值其实没生效 |
| 声明了用不上的 `min`/`max`/`max_chars`/`max_bytes` | 警告 | 只在 `int`/`float`/`text`/`json` 上生效，其余 kind 一律忽略 |

有 Error 级问题时退出码 1（目前只来自「wasm 超过 32 MiB」「页面 html 超过 512 KiB」这种
宿主会直接拒绝的文件），只有警告则退出码 0——体检不阻断发布。`--json` 打印机器可读的
`{ok,id,version,toolCount,pageCount,configCount,issues:[{level,field,message}]}`，
设置页「插件」卡片里的「体检」按钮与接口同一套规则：

```bash
lumen plugin validate plugins/hello
lumen plugin validate plugins/hello --json
curl -sS -X POST http://127.0.0.1:7787/api/plugins/validate \
  -H 'content-type: application/json' -d '{"dir":"plugins/hello"}'
```

`dir` 支持绝对路径；相对路径以数据目录为基准。目录不存在返回 400，有 Error 时仍返回 200
但 `ok:false`——前端要的是一次把问题列全，而不是一个 4xx。

### 插件能力授权

清单里的 `permissions` 现在不只是「声明」，还要过宿主的一道闸门：能力分两级，
**风险能力默认不授予**，装进来也不会生效；常规能力默认授予，老插件升级后照样能用。

| 能力 | 级别 | 默认 | 没了它 | 什么时候需要你点一下 |
| --- | --- | --- | --- | --- |
| `http` | 风险 | **不授予** | `status = blocked`，工具与页面都不生效 | 每次新装 / 每次新声明：这是唯一能出网的能力 |
| `kv` | 常规 | 授予（首次加载记一条 `auto`） | 同上，只在被显式撤销后 | 你主动撤销过，又想放回来时 |
| `log` | 常规 | 授予 | 同上 | 同上 |
| `time` | 常规 | 授予 | 同上 | 同上 |

判定发生在**加载/启用期**，不是安装期——所以本地目录安装、`lumen plugin install`、
装完直接改磁盘上的 `plugin.toml` 再重载，都要过同一道闸门。声明了 `http` 但没授权时，
插件仍然扫得出来、仍然在列表里，只是长这样：

```text
netdemo 0.1.0（blocked）
  ✗ http   待授权              对外发起 HTTP 请求（受宿主超时与体积限制）
  ✓ kv     已授权（默认授予）    读写本插件自己的键值空间（plugin_kv）
  待授权 http：授权后才会加载（`lumen plugin grant netdemo http`）
```

页面上的 `last_error` 写的是同一件事：

```text
需要授权：http（在「插件」页的能力授权里勾选，或用 `lumen plugin grant netdemo http` 授权）
```

三种授权方式，效果一样：**授权 = 立即重载该插件**，不用重启 `lumen`；撤销同理（正在跑的
那一次工具调用不打断，下一次调用就会被 `check_permission` 拦住）。

```bash
# CLI
lumen plugin grants netdemo              # 看声明 / 已授权 / 待授权
lumen plugin grant netdemo http --json   # 授予（写库 + 重载该插件）
lumen plugin revoke netdemo http         # 撤销
```

```bash
# 接口：全部插件的能力视图（pending 非空 = blocked）
curl -sS http://127.0.0.1:7787/api/plugins/grants
# 授权一项能力，返回最新 PluginInfo + 该插件的授权视图
curl -sS -X POST http://127.0.0.1:7787/api/plugins/netdemo/grants \
  -H 'content-type: application/json' -d '{"capability":"http","grant":true}'
# 谁在什么时候授权/撤销了什么（最近 50 条，含首次加载的 auto）
curl -sS http://127.0.0.1:7787/api/plugins/netdemo/grants/events
```

只给「清单里声明过的能力」授权：给没声明的能力（`log` 没写在清单里）或不认识的能力
（`fs`）授权都是 400——授权表不能凭空造出插件没申请的权力。插件页详情的「能力授权」
卡片就是这几个接口的界面版；页面里 `blocked` 用危险色状态点 + 「待授权」，
`GET /api/plugins/{id}/pages` 返回 409（插件在，只是没授权）。

设计取舍、失败模式与「为什么不放在安装期」：[`docs/features/plugin-capability-grants.md`](docs/features/plugin-capability-grants.md)。

### 审批日志

工具审批过去只活在内存里：弹窗点完就没了，重启之后谁也说不清「昨天那个 `shell` 是谁批的」。
0.33.0 起，工具审批与插件能力授权写进同一本只追加的账本 `approval_events`，
一个页面、一个 CLI、一个接口就能一起查。

| 类型 | 对象 | 动作 |
| --- | --- | --- |
| 工具审批 | 工具名，例如 `shell` | `allow`（允许一次）/ `always`（总是允许）/ `deny`（拒绝，含超时与停止） |
| 插件授权 | `<pluginId>:<capability>`，例如 `netdemo:http` | `grant` / `revoke` / `auto`（常规能力首次加载） |

```bash
lumen audit                     # 最近 50 条（会话 + 摘要两列）
lumen audit --kind tool --json  # 只看工具审批，给脚本消费
lumen audit --all               # 按 100 条一页翻到底，末尾报「共 N 条（M 页）」
lumen audit --total --kind tool # 只数条数；--cursor 接着上一页（表格末尾会给这行）
lumen audit --summary           # 聚合：合计 + 前 10 个对象
lumen audit --summary --days 7 --json
```

`--cursor` / `--all` / `--total` 与网页 `/audit` 的分页同源（`Store::list_audit_page`）：
`--all` 与 `--limit` 互斥，同时给是用法错误（退出码 2）。细节见
[`docs/features/approval-ledger.md`](docs/features/approval-ledger.md#cli)。

```bash
# 倒序、只读；kind 只接受 tool/plugin，limit 默认 100、上限 500
curl -sS http://127.0.0.1:7787/api/audit?kind=plugin&limit=20
curl -sS "http://127.0.0.1:7787/api/audit?sessionId=$SID"
# 时间下界：RFC3339 或 YYYY-MM-DD；与 days 同时给时以 since 为准
curl -sS "http://127.0.0.1:7787/api/audit?since=2026-11-30&limit=20"
# 导出：csv 带 UTF-8 BOM（Excel 中文不乱码），超过 5000 条带 x-lumen-truncated: 1
curl -sS "http://127.0.0.1:7787/api/audit/export?format=csv&since=2026-11-30" -o audit.csv
# 聚合视图：按对象 / 按天（默认 14 天，1–90）/ 合计
curl -sS "http://127.0.0.1:7787/api/audit/summary?kind=plugin&days=7"
```

页面在侧栏「回合轨迹」之后的**审批日志**：顶部是概览（总数与动作 KPI、14 天柱状、
按对象表格，点表格行按该对象过滤），下面是列表，可按类型与会话筛选，行内是时间、动作徽标
（允许绿 / 拒绝红 / 总是允许蓝 / 授权、撤销、默认授予灰）、对象与备注。
时间范围有「最近 1 小时 / 24 小时 / 7 天 / 全部」四个预设，写进 `?since=`，可直接分享
`/audit?since=…`；「导出」菜单给 JSON / CSV（CSV 带 BOM，文件名 `lumen-audit-日期.csv`）；
插件对象链到 `/plugins?plugin=<pluginId>`，工具有会话时链到 `/?session=<sessionId>` 继续对话。
列表走真游标分页（`GET /api/audit/page`，显示「已加载 N / 共 M 条」），会话列显示标题，
展开一行会读成「工具 `shell` · 参数 `{…}`」并保留原始 `meta` 供核对。
账本只保留最近 **5000** 条，写入后按 id 裁旧；没有删除或修改接口——审计不可改。

字段与写入点：[`docs/features/approval-ledger.md`](docs/features/approval-ledger.md)。

还差什么、为什么先不补：见 [`docs/features/known-gaps.md`](docs/features/known-gaps.md)（按插件 / 审计 / 构建 / 生成 / 同步 / 测试六类，每条写清现状、原因与要动的位置）。

## 技能（Skills）

工具告诉模型「能做什么」，技能告诉它「该怎么做」：一段可被 `git diff`、能被用户直接编辑的
提示词流程，放在磁盘上，不进数据库。

```
<data_dir>/skills/release-notes/SKILL.md
---
name: "release-notes"
description: "按提交历史整理发版说明"
enabled: true
allowed-tools: "fs_read, shell"
---
## 何时用
准备发版时。
## 步骤
1. `git log --oneline` 看这一段提交。
2. 按 feat/fix/docs 归类，先写用户能感知的变化。
```

- **清单每轮注入，全文按需读取**。`<runtime_state>` 里只有 `- name：description`（按名字升序、
  最多 12 条），全文靠 `skill_read` 取。所以增删技能不会改动 system 前缀，缓存命中率不受影响。
- **自我管理**：`skill_list` / `skill_read` / `skill_write` / `skill_delete` 四个内置工具让模型
  自己维护技能库；写与删标了 `dangerous`，走审批弹窗，删除还要求显式 `confirm: true`。
- **页面**：侧栏「技能」→ 左列表右编辑器，名字即时校验（`^[a-z0-9][a-z0-9_-]{0,63}$`）、
  字符数与 256 KiB 上限、启用开关即时生效（`PATCH` 只改 `enabled`，正文与其它 frontmatter 键原样保留）、
  `Ctrl/⌘+S` 保存、`frontmatter` 折叠区可查、三个模板一键起稿。
- **原子写**：同目录 `.tmp` + `rename`（Windows 下退化为「先删再换」并重试一次），不会出现半个文件。
- **边界**：技能只是提示词，不能绕过工具审批，也不会执行目录里的脚本；要真正的代码用一个 wasm 插件。

## 生成能力（图像 / 音乐 / 语音 / 视频）

非对话的活按「能力模型」分派，工具只认槽位、不认提供商：

| 工具 | 槽位 | OpenAI 兼容协议 | MiniMax 原生协议 |
| --- | --- | --- | --- |
| `image_generate` | `capabilities.image` | `POST {base}/images/generations`，读 `data[].b64_json` / `data[].url` | `POST {base}/images/generations`（`size: "auto"`、`aspect_ratio`、`response_format: "url"`） |
| `audio_generate` | `capabilities.audio` | `POST {base}/audio/speech`，直接回二进制音频 | `POST {base}/t2a_v2`，回 `data.audio` 的 hex，解码后落盘 |
| `music_generate` | `capabilities.music` | `POST {base}/music/generations`，一次返回或 `id + status` 轮询 | `POST {base}/music_generation`，`output_format: "hex"` |
| `video_generate` | `capabilities.video` | `POST {base}/videos/generations` + 轮询 | `POST {base}/video_generation` → `GET {base}/query/video_generation/{task_id}` |

协议由提供商**类别**决定：`open_ai`（以及所有兼容网关）走左边那列，`minimax` 走右边那列。新增厂商只需在适配器里加一层字段映射，工具与页面不动。

- 上游只回 base64 / hex 时，文件落到 `workspace/generated/<YYYYmmdd-HHMMSS>-<8位哈希>.<ext>` 并返回路径；只回外链时直接返回 URL（外链会过期，要留档就让上游回 base64）。
- 没绑定槽位时工具会明确说「到「设置 → 能力模型 → 图像模型」里选一个」，而不是静默失败。
- 参数会做一次本地兜底，避免到上游才 400：`duration` 按厂商区间 clamp（MiniMax 视频 4–15 秒）、`resolution` 归到 `480P/768P/2K`、纯文生视频不允许 `adaptive` 画幅、`count` 上限 4。
- MiniMax 的图像生成是非幂等的：重试会重复计费，所以工具失败后由模型决定是否重来，不会自动重试。

### MiniMax 怎么接

1. 「设置 → 提供商」新建，类别选 **MiniMax**（`baseUrl` 默认 `https://api.minimax.io/v1`，国内可用 `https://api.minimaxi.com/v1`），填 API Key；
2. 点「拉取模型列表」——MiniMax 没有完整模型目录接口，Lumen 会先试 `/models`，再用内置表补齐 H3 家族（`MiniMax-H3`、`-Lite`、`-Max`、`-Max-Turbo`、`-MG`、`-NC`、`-Highspeed`）、`MiniMax-H3-Image`、`speech-2.8-hd`、`music-3.0` 等；
3. 「设置 → 能力模型」把图像/语音/音乐/视频分别绑到对应模型；
4. 对话也可以直接用 MiniMax：它的 OpenAI 兼容入口就是 `{base}/chat/completions`，模型 `MiniMax-M3.1-Flash` 等。

> 旧的 `POST /v1/music_generation` 付费接口自 2026-08-20 起对新用户关闭，免费档 `music-3.0-free` 也已下线；要生成音乐得先有可用额度，或按官方指南自托管。

## 出网与代理

所有出网请求（对话、模型列表、生成、决策、MCP、插件下载、知识库远程嵌入）都走同一个客户端，客户端由「设置 → 通用 → 网络与代理」决定：

| 字段 | 说明 |
| --- | --- |
| `network.proxy` | `http://`、`https://`、`socks5://`、`socks5h://` 之一；留空 = 跟随 `HTTPS_PROXY`/`ALL_PROXY` 等环境变量；`direct` / `none` = 强制直连 |
| `network.noProxy` | 逗号或空格分隔的直连名单，支持 `localhost`、`127.0.0.1`、`*.internal` |
| `network.connectTimeoutSecs` | 建连超时，默认 20 秒（与首字节 20 秒、整步 180 秒的上限分开） |

- 保存后**立刻生效**，不用重启：`PATCH /api/settings` 会重建客户端；启动时也会按库里的设置先建好，再开始插件扫描等远程动作。
- 代理地址非法会直接 400（例如写成 `ftp://…` 或缺 scheme），不会存进库。
- 「测一次」按钮（`POST /api/network/test`）用**当前生效的客户端**真发一个请求，回状态码与耗时；401/403 也算通——它只验证链路，不验证密钥。
- 直连与代理是互斥的：关了代理不会偷偷回落到环境变量（除非你把值清空），避免「明明填了 direct 还在走代理」这种玄学问题。

## 模型与能力

一个提供商可以挂很多模型，不是每个模型都能对话：`embedding`、`image`、`music`、`video`、`decision`、`rerank`、`audio` 各管一摊。Lumen 把它们分成两层——**对话路由**只挑 `chat` 模态的模型，**能力绑定**把非对话的活分派给专门的模型。

### 模态：模型自己带标签

每个 `ModelSpec` 有一个 `modality` 字段（`chat` 是默认值，旧配置反序列化时自动补上）。新建提供商、拉远程模型列表时，Lumen 会按模型 id 猜一次：

| 模态 | 关键词（猜的时候看这些） |
| --- | --- |
| `embedding` | `text-embedding`、`bge-`、`gte-`、`e5-`、`nomic` |
| `music` | `suno`、`udio`、`ace-step`、`song` |
| `video` | `veo`、`sora`、`kling`、`runway`、`pika`、`hailuo`、`seedance`、`wan2`、`minimax-h3`、`h3-` |
| `image` | `dall-e`、`dalle`、`flux`、`sdxl`、`stable-diffusion`、`imagen`、`seedream`、`gpt-image` |
| `audio` | `tts`、`whisper`、`speech`、`voice`、`asr` |
| `rerank` | `rerank` |
| `decision` | `decision`、`judge`、`jev-` |
| `chat` | 其它全部 |

猜错可以手改——「模型与能力」页（`/models`）能按模态筛选、搜索、拉取远程清单、设为默认、移除；卡片上的徽标就是模态。

### 能力绑定：把活分派出去

`AppSettings.capabilities` 保存七个槽位的绑定（`decision`、`image`、`audio`、`music`、`video`、`embedding`、`rerank`），每项是 `{providerId, modelId}` 或 `null`。设置里「能力模型」一节就是这张表：

- 有对应模态的模型时优先列出（标注数量），没有就列别的模型兜底，方便你先用对话模型顶上；
- 空槽 = 不启用该能力；
- 能力模型**不参与对话回合选路**，只影响对应工具与后台任务。

### 决策模型：一次判断，不占上下文

「一次性判断」跟聊天是两件事：给定状态快照，问几道结构化的题，拿回答案就走。Jev 的决策 API 就按这个形状设计（`POST {base}/decisions`，Bearer 鉴权，响应 `{code,message,data}`，`code==0` 成功，单次 1–40 问、≤96 KB、5 并发 / 60 次每分钟）。

配法：

1. 「设置 → 提供商」新建一个提供商，类别选 **Jev 决策 API**，`baseUrl` 填 `https://jevapi.net/api/v1`，填 API Key；
2. 模型 id 手填（如 `typesafe/jev-1.13`）；
3. 「设置 → 能力模型 → 决策模型」绑上它。

然后用 `decision_ask` 工具：

```json
{"state": {"title": "导出 CSV 时表头丢了", "logs": "…"},
 "questions": {
   "is_bug":  {"type": "noul",   "instructions": "这是不是一个缺陷？"},
   "team":    {"type": "choice", "instructions": "该由谁处理？", "criteria": ["billing", "infra"]},
   "urgency": {"type": "score",  "instructions": "有多急？", "criteria": ["Low", "Medium", "High"]}}}
```

四种题型：`noul`（是非）、`choice`（单选，要 `criteria`）、`score`（1–5 打分，要 `criteria`）、`text`（自由文本）。工具把 `data` 原样回灌给模型，并带一行业务摘要；它只读、不写库，也没有副作用。没绑决策模型时会给一条明确的指引而不是静默失败。

> 决策模型不产出对话流：把一个 Jev 提供商当 chat 模型用，会直接报「Jev 决策 API 不提供对话流」。音乐、视频、图像生成同理——它们各自需要对应的工具来实现（本轮先把模态、绑定与决策链路打通）。

---

## 跨平台构建

| 目标三元组 | 平台 | 产物 | 说明 |
| --- | --- | --- | --- |
| `x86_64-unknown-linux-gnu` | Linux (glibc) | `lumen-<版本>-x86_64-linux.tar.gz` | CI 在 `ubuntu-latest` 上构建，最低 glibc 版本跟着 runner 走 |
| `x86_64-unknown-linux-musl` | Linux (静态) | `lumen-<版本>-x86_64-linux-musl.tar.gz` | 实验性；需要 `musl-gcc`（或 `cross` / `cargo zigbuild`），可在 Alpine 与老发行版直接跑 |
| `x86_64-pc-windows-msvc` | Windows | `lumen-<版本>-x86_64-windows.zip` | 需要 MSVC Build Tools；默认动态链接 CRT，目标机需装 VC++ 运行库 |
| `x86_64-pc-windows-gnu` | Windows（Linux 上交叉编译） | `lumen.exe` | `sudo apt install mingw-w64` 后跑 `scripts/cross-windows.sh`；只依赖系统 DLL，可拷贝即跑，适合临时验证 |
| 本机 Linux GNU / Windows MSVC | **桌面应用（Tauri）** | `.deb` / `.AppImage`；`.msi` / NSIS `.exe` | 本机分别构建，见[桌面构建说明](docs/BUILD.md#桌面应用tauri) |

桌面壳只是包了一层，工作台功能与浏览器版完全一致；不用安装桌面壳，也可以继续直接启动 `lumen` 并从浏览器使用。

几个关键点：

- **rustls**：HTTP/TLS 走 rustls，不依赖 OpenSSL，交叉编译不用折腾系统 TLS 库
- **rusqlite bundled**：SQLite C 源码随 crate 编译进来，运行时不依赖 `libsqlite3`，但编译时必须有 C 编译器
- **wasmi**：纯 Rust 解释器，无 JIT、无平台相关依赖
- **前端必须先构建**：`rust-embed` 在编译期读 `web/dist`，目录缺失时 `cargo build` 会直接报错；CI 与脚本都保证了这个顺序

Linux 上产出的 Windows 交叉编译产物已经实测：`PE32+ executable for MS Windows 5.02 (console), x86-64`，release 40 MB，动态依赖只有 `KERNEL32` / `WS2_32` / `bcrypt` / `crypt32` / `ntdll` / `msvcrt` 等系统 DLL（不需要 `libgcc_s_seh-1.dll`、`libwinpthread-1.dll`），内嵌前端与 wasm 插件加载都已打包进同一个 `.exe`。

完整的构建 / 交叉编译 / 排错说明见 **[docs/BUILD.md](docs/BUILD.md)**。发布只需打 tag：

```bash
scripts/release.sh 0.2.0      # 创建本地 tag v0.2.0，提示 push
git push origin v0.2.0        # 推送后 .github/workflows/release.yml 自动出产物
```

---

## 开发

```bash
# 一次性：生成 web/dist（rust-embed 编译期需要）
pnpm --dir web build

# 终端 A：后端
cargo run -p lumen-server

# 终端 B：前端热更新（Vite 把 /api 代理到 http://127.0.0.1:7787）
pnpm --dir web dev
```

质量门禁：

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 插件宿主与 SDK（含 1 个需要真 wasm 的端到端用例，默认 ignore）
cargo test -p lumen-plugins -p lumen-plugin-sdk
cargo test -p lumen-plugins --test host -- --ignored
```

脚本：

| 脚本 | 作用 |
| --- | --- |
| `scripts/dev.sh` / `scripts/dev.ps1` | 缺 `web/dist` 时先构建前端，然后 `cargo run -p lumen-server`；`--no-web` 跳过前端 |
| `scripts/build.sh` / `scripts/build.ps1` | 前端产物 + `cargo build --release`，打印二进制路径与体积；支持 `--target` |
| `scripts/release.sh` / `scripts/release.ps1` | 校验版本号、创建本地 tag、提示 push（不会真的 push） |
| `scripts/build-plugins.sh` | 构建 `plugins/*` 到 `wasm32-unknown-unknown`；可传插件名只构建一个，中间产物收在 `target/plugins-wasm/` 并按清单拷回插件目录 |
| `scripts/smoke.sh` | 端到端冒烟：临时数据目录起服务，跑 **347 项**断言（会话、SSE、工具、审批、插件、MCP、上下文折叠、记忆、编排、知识库、路由、预算、模板、Trace、维护、诊断、图片、插件 CLI、插件钩子试跑、协作与远程、缓存与记忆节奏、模型模态与能力绑定、生成工具与技能库、出网代理、插件页面与状态同步、插件页面动作、配置字段类型与审计游标、依赖安装计划、配置差异、插件日志与会话归属与时间范围、钩子声明约束、多仓库收藏、市场健康巡检、一键升级），`BIN=target/release/lumen PORT=7810 bash scripts/smoke.sh` |
| `scripts/e2e-web.sh` | 真实浏览器端到端：临时实例（端口 7811）+ headless Chromium 走 26 页（独立插件页 `/plugins` 与其依赖关系图、插件页的页面动作桥（iframe 内点按钮 → 宿主代调只读工具）、插件页的加载警告、聊天页 `/`、`/skills`、`/models`、`/traces`、`/audit`、`/stats`、`/knowledge`，以及设置页的提供商 / 人设 / 通用 / 插件 / 插件页面桥 / 插件市场 / 插件市场升级 / 插件市场能力徽标与网络确认层 / **远程插件市场（http 地址）** / 插件市场签名 / 插件市场依赖 / 插件依赖详情 / Prompt 模板 / 关于 / 插件页窄屏（390×844））做 **214 项** DOM 断言并截图，需本机有 chromium（`CHROME_BIN` 可指定），默认不联网 |
| `scripts/target-budget.sh` | 构建目录守卫：报告 `target` 总量与 debug/release/incremental/build 分项，`--enforce` 时按「测试二进制副本 → incremental → `cargo clean --profile dev`」回收；`target/release` 永不删。退出码 0 在预算内 / 1 超预算只报告 / 2 回收后仍超 |
| `scripts/bench.sh` | 性能基线：冷启动、首 token、生成速度、500 会话列表、记忆/知识检索、上下文状态、诊断与 RSS，产出 Markdown 表（`OUT=docs/bench.md`） |
| `scripts/cross-windows.sh` | 在 Linux 上交叉编译 Windows 可执行文件（mingw-w64 + `x86_64-pc-windows-gnu`） |

CI（`.github/workflows/ci.yml`）六个 job：

| job | 内容 | 是否阻断 |
| --- | --- | --- |
| `check` | ubuntu + windows 双矩阵：前端构建 → `fmt` → `clippy -D warnings` → `test` → release 构建 | 是（`fmt`/`clippy` 已从"允许失败"转为硬门禁） |
| `web` | `tsc --noEmit` + `pnpm build` | 是 |
| `smoke` | release 构建后跑 `scripts/smoke.sh`（347 项） | 是 |
| `wasm` | 构建 `plugins/hello` 到 `wasm32-unknown-unknown` | 是 |
| `bench` | 跑 `scripts/bench.sh`，表格作为产物保留 | 否（只抓趋势） |
| `coverage` | `cargo llvm-cov` 生成 lcov 并写入 job summary | 否（先积累基线） |

### 诊断与基准

- `GET /api/diagnostics`：一次看清表规模、悬挂任务、存储体积、集成状态与进程资源；字段与健康判据见 [docs/API.md](docs/API.md#运行诊断diagnostics) 与 [docs/features/engineering.md](docs/features/engineering.md)。
- `docs/bench.md`：本机实测量级（release 构建）：冷启动 32 ms、首 token 26 ms、生成 ~448 token/s、200 条会话列表 36 ms、500 条记忆检索 31 ms、200 分片知识检索 52 ms、RSS 28 MB。数字用于抓回归，不是对外承诺。
- `crates/lumen-api/tests/turn_events.rs`：SSE 事件序列快照，改动顺序会立刻失败；`UPDATE_SNAPSHOTS=1` 才更新快照。

---

## 常见问题

**端口被占用（`Address already in use`）**
换端口：`LUMEN_PORT=8088 ./lumen` 或 `./lumen --port 8088`。`lsof -i :7787`（Windows：`netstat -ano | findstr 7787`）可以查占用进程。

**数据到底存在哪？想重置怎么办？**
默认在系统数据目录下的 `lumen/`（Linux `~/.local/share/lumen`，Windows `%APPDATA%\lumen`），里面有 `lumen.db`、`sessions/`、`files/`、`workspace/`、`plugins/`。想彻底重置就停掉进程、删掉整个目录（或只删 `lumen.db` 保留工作区文件）。用 `--data-dir ./data` 可以把数据放到当前目录，方便便携使用。

**开了 `--token` 之后前端/接口 401**
除 `GET /api/health` 外所有请求都要带 `Authorization: Bearer <TOKEN>`，例如：

```bash
curl -H "Authorization: Bearer $LUMEN_TOKEN" http://127.0.0.1:7787/api/sessions
```

`GET` 请求还可以把令牌放进查询参数（`?token=<TOKEN>`），方便 `EventSource` 这类没法自定义请求头的客户端；写操作仍必须走 `Authorization` 头。

**插件加载失败**
先看「设置 → 插件」里的 `last_error`，再 `LUMEN_LOG=lumen=debug ./lumen` 看日志。常见原因：`version` 不是合法 semver、`wasm` 字段指向了目录外的文件、wasm 不是 `wasm32-unknown-unknown` 目标产物、调用了未在 `permissions` 里声明的能力。另外 `plugins/**/*.wasm` 不入库，全新 clone 后先跑 `scripts/build-plugins.sh`。

**插件调用报“返回值超过 512 KiB”或“燃料耗尽”**
沙箱是硬限制：单次返回值 512 KiB、单次入参 1 MiB、每次调用 2 亿燃料、8 秒软超时（8.5 秒硬超时）、插件 wasm 32 MiB、guest 内存 64 MiB。把重活拆成多次调用即可，完整上限表见上文「WASM 插件开发 → ABI」。

**`cargo build` 报找不到 `web/dist`**
`lumen-webui` 用 `rust-embed` 在编译期内嵌前端，先执行 `pnpm --dir web build`（或直接用 `scripts/build.sh`）。

**Windows 上双击 `lumen.exe` 提示缺少 `VCRUNTIME140.dll`**
安装 VC++ 运行库（Microsoft Visual C++ Redistributable），或自行用静态 CRT（`+crt-static`）重新构建。

**改了前端但界面没变**
二进制里的前端是编译期快照：改完 `web/` 需要重新 `pnpm --dir web build` 再 `cargo build`。开发期请用 `pnpm --dir web dev` 走 Vite 热更新。

---

## License

[MIT](LICENSE) © Lumen Contributors

第三方依赖各自遵循其许可证；分发二进制时请一并保留依赖的许可声明。