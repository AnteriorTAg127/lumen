# 插件钩子：只做两个点（tool.before / tool.after）

插件除了「暴露工具给模型」，还能**在工具调用前后被宿主回调**，并且有权拒绝这次调用。
参照 AstrBot 的事件模型，但只砍下两个点：`tool.before` 与 `tool.after`。

## 一、借鉴什么，不借什么

AstrBot 的插件是一份常驻 Python 进程里的 `Star` 实例，用装饰器往事件总线上挂监听
（`@filter.on_llm_request`、`@filter.on_decorating_result` 之类），一个事件有多个处理器、
还能按优先级排序、处理器之间互相改 payload。它之所以能这么富，是因为**插件一直在内存里**。

Lumen 的插件是 wasm：每次调用是一次「把 JSON 写进 guest 线性内存 → 调 `lumen_invoke` → 读回来」，
实例之间不共享状态、不共享控制流，也没有进程内事件总线可挂。照搬 AstrBot 的整套事件模型意味着
先造一条总线 + 一套订阅协议 + 一套 payload 改写规则，收益却不清楚。所以只做两个点：

| 取舍 | 理由 |
| --- | --- |
| **只做 `tool.before` / `tool.after`** | 覆盖了绝大多数真实诉求：拦危险写、审计留痕、脱敏、按会话做限流 |
| **before 同步、after 异步** | before 的结论必须影响这次调用，只能等；after 只是通知，等它就是让插件拖慢回合 |
| **不复用新 ABI** | 直接用现成的 `lumen_invoke(op, args)`，`op = "hook"`，插件侧零改动即可接 |
| **钩子不能改参数、不能改结果** | 只认 `action` / `reason`。要「改」就得让宿主信任插件产出的 payload，那等于把工具语义交给插件 |
| **不做消息级钩子 / LLM 请求改写 / 处理器优先级** | 这些要么需要宿主深度介入提示词装配，要么需要更复杂的排序协议，留到有真实需求再说 |

## 二、契约

清单（`plugin.toml`）里声明订阅：

```toml
[[hooks]]
name = "tool.before"     # 白名单：tool.before / tool.after
```

- `PluginHookDecl { name }`，`PluginManifest.hooks: Vec<PluginHookDecl>`（`#[serde(default)]`）
- 名字必须在白名单内、同一插件内不得重复、每个插件最多 `MAX_HOOKS = 4` 条
- **同名钩子可以在多个插件间声明**（多个订阅者，宿主按 id 字典序依次问）
- 未知名字报错：`不支持的钩子 `xxx`；可用 tool.before / tool.after`

宿主回调仍走现有 guest 导出 `lumen_invoke(op, args)`，`op = "hook"`：

```json
{"hook":"tool.before","tool":"fs_write","arguments":{...},"sessionId":"s_…"}
```

插件用同一套 out 缓冲返回 JSON：

```json
{"action":"allow"}
{"action":"deny","reason":"不许写这个目录"}
```

`tool.after` 的入参多一段结果摘要，返回值**被忽略**（宿主只记日志）：

```json
{"hook":"tool.after","tool":"fs_write","arguments":{...},"sessionId":"s_…",
 "result":{"isError":false,"preview":"前 200 字符"}}
```

`deny` 只对 `tool.before` 生效：这次工具调用直接失败，错误文案是

```
被插件 <id> 拒绝：<reason>
```

`reason` 为空时退化为 `被插件 <id> 拒绝`。拒绝**不产生**工具结果消息以外的副作用
（写工具的暂存会在拒绝时被丢弃）。

## 三、失败即放行：这是选择，不是疏忽

| 情况 | 处理 |
| --- | --- |
| 返回不是合法 JSON | 视为 allow，`warn` |
| 返回合法 JSON 但没有 `action` / `action` 不认识 | 视为 allow，`warn` |
| 超过 5 秒（`HOOK_TIMEOUT`） | 视为 allow，`warn`，后台任务被丢掉 |
| 插件本身报错（`{"error": ...}` / trap / 燃料耗尽） | 视为 allow，`warn` |

理由只有一条：**钩子是插件的能力，不是宿主正确性的前提**。插件是第三方代码，会崩、会卡、
会返回垃圾；如果这些都能阻断工具调用，那么「装了一个坏插件」的后果就是整个产品不可用。
而 `deny` 属性完全不同——它是插件的**显式意图**，必须被尊重。

代价也要写清楚：一个坏掉的 deny 钩子会**静默失效**，只能靠 `LUMEN_LOG=lumen=warn` 里的
`插件钩子调用失败，按放行处理` 发现。这是「不阻断用户操作」换来的，不是没考虑到。

## 四、顺序与短路

- 订阅者来自 `PluginHost` 的 `BTreeMap<String, Arc<LoadedPlugin>>`，天然按插件 id 字典序；
  同一份插件集合每次的执行顺序都一致（可复现）。
- 遇到第一个 `deny` **立即返回**：后续钩子不再被调用。既省一次 wasm 调用，也避免
  「后面的钩子能不能推翻前面的决定」这种没人想得清的语义。
- 每个订阅者之间不传值：钩子只看得到这次调用的工具名 / 参数 / 会话 id。

## 五、安全边界：钩子读不到宿主数据

钩子能拿到的全部信息就是那三个字段（工具名、参数、会话 id）加一个结果摘要；
它读不到会话正文、记忆、知识库、密钥、其他插件的状态——**宿主不会把数据塞进 args**。
插件要别的东西只能走自己的能力（kv / http / log / config），和白名单里的权限一致。

于是钩子的权力只有一句话：**放行，或拒绝并给出理由**。它不能改参数、不能伪造结果、
不能把工具调用重定向到别处。这也是为什么 `deny` 值得给——一个只能「举手说不行」的插件，
比一个能改 payload 的插件安全得多。

## 六、落地

| 层 | 文件 | 内容 |
| --- | --- | --- |
| 声明与校验 | `crates/lumen-plugins/src/manifest.rs` | `PluginHookDecl`、`hooks` 字段、`MAX_HOOKS`、白名单/重复/数量校验、`hook_subscribed` |
| 钩子点与裁决 | `crates/lumen-plugins/src/hooks.rs` | `HookPoint`、`HookOutcome`、`run_tool_before`（192）、`run_tool_after`（263）、`verdict`（303）、`invoke`（341）——5 秒超时用 `tokio::time::timeout` 包 `spawn_blocking` |
| 桩到现有 wasm 路径 | `crates/lumen-plugins/src/host.rs` | `PluginHost::call_hook`（210）→ `HostInner::call_hook`，最终复用到 `HostInner::invoke_on_thread`（604）：原来给 `call_tool` 用的那条「spawn 一个 `lumen-plugin-{id}` 线程 + `recv_timeout`」硬超时通道，只是把 op 从工具名换成 `hook` |
| 回合接线 | `crates/lumen-agent/src/turn.rs` | `tool_before_hook`（1041）/ `spawn_tool_after_hook`（1051）；调用点：审批判定之后（976），after 在收尾（1029） |
| 列表接口 | `crates/lumen-api/src/routes/plugins.rs` | `GET /api/plugins` 每项补压平后的 `hooks: [name...]`（`declared_hooks`，80）；详情端点形状不变 |
| 测试 | `crates/lumen-plugins/tests/hooks.rs` | 17 例：deny / allow / 非法 JSON / 未知 action / 缺 reason / 顺序与短路 / after 不 gate / after 错误被吞 / 未声明钩子报错 / args 契约（preview 200 字符）/ 清单三条拒绝路径 |

`turn.rs` 里只加了两处，且都在原来「审批通过之后、真正 `registry.call` 之前」空出来的位置上：

```text
exec_tool()
  ├─ 暂存写入（写工具，审批前就要能看 diff）       ← 不变
  ├─ needs_approval / 用户点拒绝                    ← 不变
  ├─ ★ tool.before（deny → discard 暂存 → ToolOutput::err → 直接返回）
  ├─ registry.call(...) 或暂存提交                  ← 不变
  └─ ★ tool.after（tokio::spawn，不等）
```

`after` 用 `tokio::spawn` 送进后台，回合不等它；钩子慢、钩子 panic 都只留在日志里。

## 七、拒绝时消息历史里长什么样

`deny` 走的是**和工具失败完全同一条路径**，所以模型看得见、前端是普通错误工具卡片：

```text
role=tool  name=time_now
[time_now 结果]
被插件 hookdemo 拒绝：冒烟钩子拒绝
```

同一轮里的 `toolFinished` 事件是 `{name:"time_now", isError:true, content:"被插件 hookdemo 拒绝：…"}`，
`message.status = complete`、`tool_call_id` 照常回填——没有新增消息类型，也没有跳过历史。

## 八、实测

`BIN=target/debug/lumen PORT=7887 bash scripts/smoke.sh`（fixture 插件 `hookdemo`，WAT 里就是一句固定的 deny）：

```text
▸ 插件钩子
  ✓ 插件列表每项带 hooks 数组
  ✓ 钩子插件已扫描
  ✓ tool.before 拒绝时工具结果带拒绝原因
  ✓ 删掉钩子后不再拦截
  ✓ 删掉钩子后工具调用恢复正常
```

- 给 `plugin.toml` 加 `[[hooks]] name = "tool.before"`、wasm 返回 `{"action":"deny","reason":"冒烟钩子拒绝"}`
  → 发「现在几点了？」：`time_now` 没有被真正执行，工具消息里是上面那行拒绝文案；
- 把 `[[hooks]]` 删掉再发同一句 → 工具照常执行（`isError:false`）；
- `cargo test -p lumen-plugins` 的 `tests/hooks.rs` 覆盖了顺序（`ahook` 与 `zhook` 都 deny 时取 `ahook`）、
  非法 JSON / 超时视为放行、`tool.after` 的返回值被忽略。
- 超时实测：让钩子先发一次 `http_request` 到「接受连接但不回包」的本机端口，单次调用被卡住 →
  回合墙钟 **5.6 s**，日志里是
  `插件钩子调用失败，按放行处理 plugin=slow hook=tool.before tool=time_now error=工具错误: 插件 `slow` 的钩子 `tool.before` 超过 5s，已放弃等待`，
  工具照常执行（`time_now` 正常返回、`isError:false`）——慢钩子只浪费 5 秒，不会拦死调用。

## 九、最小示例

`plugin.toml`：

```toml
id = "guard"
name = "写保护"
version = "0.1.0"
wasm = "guard.wasm"

[[hooks]]
name = "tool.before"
```

`guard.wasm`（WAT，手写也行——`wasmi` 直接吃文本；真实插件用 SDK 写）：

```wat
(module
  (memory (export "memory") 2)
  ;; {"action":"deny","reason":"只允许在 workspace 内写"}
  (data (i32.const 2048) "{\"action\":\"deny\",\"reason\":\"guard\"}")
  (func (export "lumen_alloc") (param i32) (result i32) (i32.const 4096))
  (func (export "lumen_invoke") (param i32 i32 i32 i32) (result i64)
    (i64.or
      (i64.shl (i64.const 2048) (i64.const 32))
      (i64.extend_i32_u (i32.const 34)))))
```

用 SDK 时不用管内存，只要在 `lumen_invoke` 里把 `op == "hook"` 分支接到一个
`fn(&Value) -> Value` 处理器上，返回 `{"action":"allow"}` 或 `{"action":"deny","reason":...}` 即可。

## 十、下一步（还没做）

- 消息级钩子（`message.before` / `message.after`）：需要先想清楚它和上下文折叠、记忆提取的先后；
- 钩子注册顺序的显式声明（比如 `priority`）：目前只有 id 字典序，够用且可复现；
- 钩子调用审计（哪个插件拒了哪次调用、多久）：现在只有 warn 日志与 `toolFinished` 事件。