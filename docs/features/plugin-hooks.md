# 插件钩子：只做四个点（tool.before / tool.after / turn.before / turn.after）

插件除了「暴露工具给模型」，还能**在工具调用前后、回合前后被宿主回调**，并且有权拒绝这次调用。
参照 AstrBot 的事件模型，但只砍下四个点：工具级的 `tool.before` / `tool.after`，
回合级的 `turn.before` / `turn.after`。回合级的那个点**只碰动态段**，见文末
「turn.before：只动动态段，不动 system」。

## 一、借鉴什么，不借什么

AstrBot 的插件是一份常驻 Python 进程里的 `Star` 实例，用装饰器往事件总线上挂监听
（`@filter.on_llm_request`、`@filter.on_decorating_result` 之类），一个事件有多个处理器、
还能按优先级排序、处理器之间互相改 payload。它之所以能这么富，是因为**插件一直在内存里**。

Lumen 的插件是 wasm：每次调用是一次「把 JSON 写进 guest 线性内存 → 调 `lumen_invoke` → 读回来」，
实例之间不共享状态、不共享控制流，也没有进程内事件总线可挂。照搬 AstrBot 的整套事件模型意味着
先造一条总线 + 一套订阅协议 + 一套 payload 改写规则，收益却不清楚。所以只做两个点：

| 取舍 | 理由 |
| --- | --- |
| **只做四个点** | 覆盖了绝大多数真实诉求：拦危险写、审计留痕、脱敏、按会话做限流；回合级只加 `note`，不加「改写请求」 |
| **`turn.*` 不许碰 system** | 提示词装配是缓存的地基：turn 钩子只能往 `<runtime_state>` 动态段追加 note，写 system 就等于每轮废掉整段缓存 |
| **before 同步、after 异步** | before 的结论必须影响这次调用，只能等；after 只是通知，等它就是让插件拖慢回合 |
| **不复用新 ABI** | 直接用现成的 `lumen_invoke(op, args)`，`op = "hook"`，插件侧零改动即可接 |
| **钩子不能改参数、不能改结果** | 只认 `action` / `reason`。要「改」就得让宿主信任插件产出的 payload，那等于把工具语义交给插件 |
| **不做消息级钩子 / LLM 请求改写 / 处理器优先级** | 这些要么需要宿主深度介入提示词装配，要么需要更复杂的排序协议，留到有真实需求再说 |
| **`turn.after` 只通知** | 回合已经结束了，插件能做的只是「记一笔」；返回值无处可去，也就不给它写权力 |

## 二、契约

清单（`plugin.toml`）里声明订阅：

```toml
[[hooks]]
name = "tool.before"     # 白名单：tool.before / tool.after / turn.before / turn.after
```

- `PluginHookDecl { name }`，`PluginManifest.hooks: Vec<PluginHookDecl>`（`#[serde(default)]`）
- 名字必须在白名单内、同一插件内不得重复、每个插件最多 `MAX_HOOKS = 4` 条
- **同名钩子可以在多个插件间声明**（多个订阅者，宿主按 id 字典序依次问）
- 未知名字报错：`不支持的钩子 `xxx`；可用 tool.before / tool.after / turn.before / turn.after`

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

回合级的两个点复用同一套 ABI，但 payload 和语义都不一样（细节见文末那一节）：

```json
{"hook":"turn.before","sessionId":"s_…","userText":"本轮用户文本，前 2000 字符"}
{"hook":"turn.after","sessionId":"s_…","assistantPreview":"助手回答前 200 字符"}
```

`turn.before` 的返回**只认 `note`**：`{"action":"allow","note":"…"}` 会被追加进本轮动态段；
`{"action":"deny"}` 的语义是「本插件本轮不参与」（**不阻断回合**），它带的 `note` 一并忽略。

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
- `turn.before` **不短路**：每个订阅者都可能带自己的 note，宿主按 id 升序问完（最多收 4 条）；
- 每个订阅者之间不传值：钩子只看得到这次调用的工具名 / 参数 / 会话 id。

## 五、安全边界：钩子读不到宿主数据

钩子能拿到的全部信息就是那三个字段（工具名、参数、会话 id）加一个结果摘要；
它读不到会话正文、记忆、知识库、密钥、其他插件的状态——**宿主不会把数据塞进 args**。
插件要别的东西只能走自己的能力（kv / http / log / config），和白名单里的权限一致。

于是钩子的权力只有一句话：**放行，或拒绝并给出理由**。它不能改参数、不能伪造结果、
不能把工具调用重定向到别处。这也是为什么 `deny` 值得给——一个只能「举手说不行」的插件，
比一个能改 payload 的插件安全得多。

回合级也守同一条线：`turn.before` 拿到的只有会话 id + 本轮用户文本（截断 2000 字符），
它能给的只有一段自由文本 note，宿主把它当作**附加提示**（不是用户发言、不是系统指令，
更不是工具结果），既不回显给用户当答案，也不写进消息历史。

`reads` / `writes` 让这条边界在加载期就定死：`crates/lumen-plugins/src/hooks.rs` 的 `filter_payload`
按声明裁剪载荷——写了非空 `reads` 的钩子只拿到白名单里的顶层键，没声明才收全量（0.35 之前的老清单走这条）；
它是裁剪，不是「钩子被允许去读」，所以权限仍只由能力授权决定。契约细节见
[`plugin-hook-contract.md`](plugin-hook-contract.md)。

「调用记录」把同一条线延伸到磁盘：`crates/lumen-plugins/src/hook_log.rs` 的 `HookCall` 只存
`plugin` / `point` / `verdict` / `micros` / `session_id` / `tool` / `note` / `payload_keys` / `payload_bytes`，
`payload_keys` 是参数键名（排序去重）、`payload_bytes` 是序列化长度——**参数值一个字节都不落**，
`note` 截到 200 字符，环形 500 条，读写只有 `GET/DELETE /api/plugins/{id}/hook-log`。

## 六、落地

| 层 | 文件 | 内容 |
| --- | --- | --- |
| 声明与校验 | `crates/lumen-plugins/src/manifest.rs` | `PluginHookDecl`、`hooks` 字段、`MAX_HOOKS`、白名单/重复/数量校验、`hook_subscribed` |
| 钩子点与裁决 | `crates/lumen-plugins/src/hooks.rs` | `HookPoint`、`HookOutcome`、`run_tool_before`（242）、`run_tool_after`（313）、`collect_turn_notes`（374）、`run_turn_after`（413）、`verdict`（488）、`invoke`（526）——5 秒超时用 `tokio::time::timeout` 包 `spawn_blocking` |
| 桩到现有 wasm 路径 | `crates/lumen-plugins/src/host.rs` | `PluginHost::call_hook`（210）→ `HostInner::call_hook`，最终复用到 `HostInner::invoke_on_thread`（604）：原来给 `call_tool` 用的那条「spawn 一个 `lumen-plugin-{id}` 线程 + `recv_timeout`」硬超时通道，只是把 op 从工具名换成 `hook` |
| 回合接线 | `crates/lumen-agent/src/turn.rs` | `tool_before_hook`（1052）/ `spawn_tool_after_hook`（1062）；调用点：审批判定之后（987），after 在收尾（1040） |
| 回合级接线 | `crates/lumen-agent/src/turn.rs` + `crates/lumen-agent/src/prompt.rs` | `collect_turn_notes_for`（1082）在 `build_turn_state` 之后调（225），`prompt::append_plugin_notes`（prompt.rs:114）追加动态段；`spawn_turn_after_hook`（1090）在 `run_turn` 收尾调（77），成功失败都发 |
| 列表接口 | `crates/lumen-api/src/routes/plugins.rs` | `GET /api/plugins` 每项补压平后的 `hooks: [name...]`（`declared_hooks`，80）；详情端点形状不变 |
| 测试 | `crates/lumen-plugins/tests/hooks.rs` | 27 例：deny / allow / 非法 JSON / 未知 action / 缺 reason / 顺序与短路 / after 不 gate / after 错误被吞 / 未声明钩子报错 / args 契约（preview 200 字符）/ 清单四条拒绝路径 / turn.before 的 note 收集与截断、deny 忽略、id 排序、4 条上限 |
| 缓存守门 | `crates/lumen-agent/tests/turn_note_cache.rs` | 三轮对话换三次插件返回：断言 system 逐字节稳定、历史消息严格前缀、note 只在最后一条消息的 `<runtime_state>` 里 |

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
▸ 回合钩子
  ✓ 回合钩子插件已扫描
  ✓ 插件列表的 hooks 含 turn.before
  ✓ turn.before 的 note 不影响工具调用
  ✓ turn.before 不影响健康检查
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
## turn.before：只动动态段，不动 system

### 它只能往哪儿写

整条链路是一根直线，没有任何岔路能走到 system：

1. `crates/lumen-agent/src/turn.rs:225` 先按原样算基础状态：`prompt::build_turn_state(...)`；
2. 紧接着 `collect_turn_notes_for(&session_id, &req.text)`（`turn.rs:1082`）问一遍 `turn.before`
   订阅者，拿回 `Vec<(插件 id, note)>`；
3. `prompt::append_plugin_notes`（`crates/lumen-agent/src/prompt.rs:114`）把 note 拼到这段状态的
   **末尾**（`render_plugin_notes`，`prompt.rs:128` 负责渲染）；
4. `turn.rs:227` 起把它包成 `<runtime_state>…</runtime_state>`，只在 step 0 插进**本轮最后一条
   用户消息**的开头。历史消息、system 都不经过它。

渲染形状（按插件 id 升序，一个插件一行）：

```text
### 插件提示
- [tip] 用户正在写 Rust，示例都写成 Rust
- [zzz] 回答控制在三句以内
```

没有可用 note 时**整段不出现**——连 `### 插件提示` 这个标题都不留，否则每轮空标题也会让动态段
字节无端抖动。

### 为什么不能用它改 system

system 是缓存前缀的地基。各家提供商（Anthropic 的 `cache_control` 断点、OpenAI 兼容的自动前缀
缓存）都只按**前缀字节**判定命中：

- note 写进 system → system 一变，它后面所有 token（system 尾部 + 全部历史 + 本轮问题）一起失效；
  而 note 本来就是个「每轮可能不同」的东西（它拿得到本轮用户文本），等于每轮必然失效。
- note 写进动态段 → 只有「本轮最后一条消息」里新增的那一小段尾部 token 不命中，而这段本来就每轮
  都在变（时间、记忆、待办、工作区），边际成本可以忽略。

所以 `append_plugin_notes` 只接受「基础状态 + notes」这一个输入形状，实现里也没有任何分支能把它
写进 `build_system_prompt`；`crates/lumen-agent/tests/turn_note_cache.rs` 就是这条线的守门人
（三条断言：system 三次逐字节相同、第 2/3 轮的请求以前一轮为严格前缀、note 只出现在最后一条消息的
`<runtime_state>` 里）。

### note 的长度与条数上限

| 限制 | 值 | 常量 |
| --- | --- | --- |
| 单条 note | 800 字符（超出的按 `char` 截断，不切坏 UTF-8） | `MAX_NOTE_CHARS` |
| 每回合注入条数 | 4 条（按插件 id 升序取前 4 条） | `MAX_TURN_NOTES` |
| `userText` | 2000 字符 | `MAX_USER_TEXT_CHARS` |
| `assistantPreview` | 200 字符 | `MAX_PREVIEW_CHARS` |
| 单个插件的钩子声明 | 4 条（`MAX_HOOKS`，白名单 4 个名字，所以实际取决于它订阅几个点） | `MAX_HOOKS` |

note 会去首尾空白、空串直接丢弃；超限按字符截（不是字节），所以中英混排不会切出半个汉字。
4 条 × 800 字符 ≈ 3200 字符，足够写几条行为约束，又不至于把动态段撑成第二份 system。

### deny 的语义

`turn.before` 里的 `{"action":"deny"}` **不阻断回合**，语义只有一句：**本插件本轮不参与**，
它带的 `note` 也一并忽略。其它插件照常注入，回合照常开跑。

工具层的 deny 之所以有否决权，是因为它否决的是**一次操作**（用户看得见、可以重试）；
回合层的 deny 若也能否决，一个插件就能让整个产品「发不出消息」——那是拒绝服务，不是治理能力。
所以回合层只给「说话」的权力，不给「掐断」的权力。

### 慢、崩、返回垃圾

| 情况 | 处理 |
| --- | --- |
| 返回非法 JSON / 缺 `action` / 未知 `action` | 当作「没有 note」，`warn` |
| `deny` | 当作「没有 note」（不阻断回合），`debug` |
| 超过 5 秒（`HOOK_TIMEOUT`） | 当作「没有 note」，`warn`，后台调用被丢掉 |
| 插件 trap / 燃料耗尽 / 没有 note | 当作「没有 note」，`warn` |

`turn.before` 在关键路径上（它得在本轮第一次请求之前问完），所以每个慢插件最多加 5 秒首字延迟；
`turn.after` 则是 `tokio::spawn` 的 fire-and-forget，回合不等它。

### 对缓存的影响（实测）

`cargo test -p lumen-agent --test turn_note_cache`：三轮对话，每轮之前把插件的 note 换一份
（第一轮 allow + note A，第二轮 allow + note B，第三轮直接 deny），抓三份真实请求体：

- 三次请求的 `messages[0]`（system）**逐字节相同**，且不含 `### 插件提示`；
- 第二轮的前 `len-1` 条与第一轮逐条相同；第三轮的前 `len-1` 条与第二轮逐条相同（严格的请求前缀）；
- `### 插件提示` 与 note 文本只出现在**最后一条**消息的 `<runtime_state>` 里，历史消息里一个字都没有；
- note 段在动态段末尾（工作区之后），顺序与字节都可复现；deny 的那一轮整段不出现。

冒烟（mock 上游）另加两项：`/api/plugins` 里能读到 `turn.before` 声明；插件返回 note 后工具调用
与 `/api/health` 都不受影响。至于「模型是否真的照 note 做」，那需要真实上游，冒烟断不了。
