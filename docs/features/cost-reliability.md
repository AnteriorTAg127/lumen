# 里程碑 E：成本与可靠性治理

状态：待确认 · 目标里程碑 M4 · 适用范围：Lumen 本地服务与 Web 工作台。

## 1. 背景与目标

现有回合按请求覆盖 → 会话 → 应用默认选择提供商与模型；解析未知模型 ID 时还会选提供商首个模型（`crates/lumen-agent/src/turn.rs:141`、`crates/lumen-agent/src/turn.rs:776`、`crates/lumen-llm/src/lib.rs:92`）。人设已有 `provider_id`、`model_id`，但该回合选模路径未使用它们（`crates/lumen-core/src/models.rs:712`）。

回合结束才写一条聚合 `usage_events`；统计页的总览/模型表为累计值，`days` 只影响 UTC 趋势（`crates/lumen-agent/src/turn.rs:489`、`crates/lumen-store/src/usage.rs:197`、`web/src/pages/StatsPage.tsx:36`）。上游 HTTP 状态被拼进字符串，流错误直接上抛（`crates/lumen-llm/src/util.rs:57`、`crates/lumen-agent/src/turn.rs:347`）。当前没有预算准入、重试回退、模板版本和回合 trace。

- **可靠性**：故障注入样本 ≥1,000 回合，首选模型出现 429 且有合格可用真实备选的回合中，429 引起的终止错误率 <0.5%；Mock 不计真实恢复。
- **不重放**：所有已提交正文、推理或工具增量的断流测试中，静默重放与工具重复执行均为 0，终止帧恰好 1 条（客户端连接仍可用时）。
- **预算**：100 个并发准入压测下，无一笔请求绕过原子预留；得到完整上游用量时，结算金额与按该次费率计算的金额相差 ≤1 微美元/请求。
- **可诊断**：已接纳回合 100% 有 trace 主记录；默认配置下 100% 错误回合有关键 span；本地 10 万条 trace 时列表首屏查询 P95 <150 ms。

## 2. 用户故事

1. 作为日常用户，我选择自动路由后可按任务标签指定便宜工具模型和高质量答复模型，也能临时锁定本轮模型。
2. 作为工作台用户，我希望上游限流时看到重试或切换过程；流已中断时保留草稿并明确告知，而不是重复一段回复。
3. 作为预算管理者，我希望按日、按月、按会话查看美元与 token 水位，并为每个上限选到线后的行为。
4. 作为人设维护者，我希望对比两个模板版本，用同一会话稳定灰度，并能一键撤回坏版本。
5. 作为维护者，我希望从慢请求和错误率钻取回合时间线，区分等待上游、人工审批、工具运行和落库的时间。

## 3. 范围与非目标

- 治理所有会话回合的模型调用，含工具循环、最终答复、回合触发的自动折叠与记忆提取；有会话 ID 的独立手动折叠/上下文工具摘要也走计量与限流，不创建聊天 trace。
- 提供商连通性测试仍是明确触发的诊断调用（`crates/lumen-api/src/routes/providers.rs:184`），保留原返回结构、1 token 与 45 秒超时；共用 QPS 闸门，不参与预算、回退和熔断计数，面板单独标记其不计入指标。
- 单数据目录单服务实例；不做跨实例限流、租户账单、真实供应商账单对账、通用模板脚本引擎或 OpenTelemetry 外发；部分输出后的上游断点续传和客户端 SSE 重放不在 E 内。
- 保留现有审批、权限、显式用模和 REST 契约；自动路由及模板引用由用户启用，预算默认仅告警。

## 4. 数据模型

现状 `SCHEMA_VERSION = 1`，落后时一次性执行 `SCHEMA`（`crates/lumen-store/src/schema.rs:11`、`crates/lumen-store/src/schema.rs:209`）。按总纲顺序迁移（`docs/features/README.md`）：原封保留 `SCHEMA_V1`；本轮版本号固定分配 **B = 2、C = 3、E = 4**，因此 `MIGRATIONS = &[(1, SCHEMA_V1), (2, SCHEMA_B), (3, SCHEMA_C), (4, SCHEMA_E)]`、`pub const SCHEMA_VERSION: i64 = 4`。E 落地时若 B/C 尚未合并，先以 `(2, SCHEMA_E)` 起步并在对方合并时顺延（只改未发布条目，不改已发布编号）。

`migrate(&mut Connection)` 从当前 `user_version` 起顺序执行；每条用 `IMMEDIATE` 事务，拿到写锁后重读版本，执行 DDL 与 `pragma_update(None, "user_version", version)` 后一起提交；数据库版本高于本二进制时退出并提示升级。`Store::open` 传 `&mut conn` 并保持 `foreign_keys=ON`（`crates/lumen-store/src/db.rs:31`）。升级前后保留 v1 数据，不对用量做重复回填；以下 SQL 可单独重复执行，测试时同时检查事务性版本推进。

```sql
CREATE TABLE IF NOT EXISTS routing_rules (
    id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0,1)),
    priority INTEGER NOT NULL DEFAULT 100 CHECK (priority BETWEEN 0 AND 10000),
    session_id TEXT REFERENCES sessions(id) ON DELETE CASCADE,
    persona_id TEXT REFERENCES personas(id) ON DELETE CASCADE,
    task_tags_json TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(task_tags_json)),
    min_input_tokens INTEGER CHECK (min_input_tokens >= 0),
    max_input_tokens INTEGER CHECK (max_input_tokens >= COALESCE(min_input_tokens,0)),
    max_attempt_microusd INTEGER CHECK (max_attempt_microusd >= 0),
    strategy_json TEXT NOT NULL CHECK (json_valid(strategy_json)),
    created_at TEXT NOT NULL, updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_e_rules_order ON routing_rules(enabled,priority DESC,id);
CREATE INDEX IF NOT EXISTS idx_e_rules_session ON routing_rules(session_id);
CREATE INDEX IF NOT EXISTS idx_e_rules_persona ON routing_rules(persona_id);

CREATE TABLE IF NOT EXISTS budgets (
    id TEXT PRIMARY KEY NOT NULL, scope TEXT NOT NULL CHECK (scope IN ('day','month','session')),
    session_id TEXT REFERENCES sessions(id) ON DELETE CASCADE,
    enabled INTEGER NOT NULL CHECK (enabled IN (0,1)),
    limit_microusd INTEGER CHECK (limit_microusd >= 0),
    limit_tokens INTEGER CHECK (limit_tokens >= 0),
    warn_percent INTEGER NOT NULL DEFAULT 80 CHECK (warn_percent BETWEEN 1 AND 99),
    action TEXT NOT NULL CHECK (action IN ('block','downgrade','warn')),
    created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
    CHECK ((scope='session' AND session_id IS NOT NULL) OR (scope!='session' AND session_id IS NULL)),
    CHECK (limit_microusd IS NOT NULL OR limit_tokens IS NOT NULL)
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_e_budgets_global ON budgets(scope) WHERE session_id IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS idx_e_budgets_session ON budgets(session_id) WHERE session_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS provider_health (
    provider_id TEXT PRIMARY KEY NOT NULL REFERENCES providers(id) ON DELETE CASCADE,
    state TEXT NOT NULL CHECK (state IN ('closed','open','half_open')),
    generation INTEGER NOT NULL DEFAULT 0, consecutive_failures INTEGER NOT NULL DEFAULT 0,
    last_failure_at_ms INTEGER, open_until_ms INTEGER, probe_attempt_id TEXT,
    created_at TEXT NOT NULL, updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_e_health_state ON provider_health(state,open_until_ms);

CREATE TABLE IF NOT EXISTS prompt_templates (
    name TEXT NOT NULL, version INTEGER NOT NULL CHECK (version > 0),
    content TEXT NOT NULL, variables_json TEXT NOT NULL CHECK (json_valid(variables_json)),
    enabled INTEGER NOT NULL DEFAULT 0 CHECK (enabled IN (0,1)),
    created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
    PRIMARY KEY (name,version)
);
CREATE INDEX IF NOT EXISTS idx_e_templates_enabled ON prompt_templates(name,enabled,version DESC);

CREATE TABLE IF NOT EXISTS prompt_bindings (
    id TEXT PRIMARY KEY NOT NULL, session_id TEXT REFERENCES sessions(id) ON DELETE CASCADE,
    persona_id TEXT REFERENCES personas(id) ON DELETE CASCADE,
    template_name TEXT NOT NULL, version INTEGER, vars_json TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(vars_json)),
    created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
    CHECK ((session_id IS NULL) != (persona_id IS NULL)),
    FOREIGN KEY (template_name,version) REFERENCES prompt_templates(name,version) ON DELETE CASCADE
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_e_bind_session ON prompt_bindings(session_id) WHERE session_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS idx_e_bind_persona ON prompt_bindings(persona_id) WHERE persona_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_e_bind_template ON prompt_bindings(template_name,version);

CREATE TABLE IF NOT EXISTS traces (
    id TEXT PRIMARY KEY NOT NULL, session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    status TEXT NOT NULL CHECK (status IN ('queued','running','complete','error','canceled','degraded')),
    detail_kept INTEGER NOT NULL DEFAULT 1 CHECK (detail_kept IN (0,1)),
    duration_ms INTEGER, error_code TEXT, summary_json TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(summary_json)),
    created_at TEXT NOT NULL, updated_at TEXT NOT NULL, finished_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_e_traces_session ON traces(session_id,created_at DESC,id DESC);
CREATE INDEX IF NOT EXISTS idx_e_traces_page ON traces(created_at DESC,id DESC);
CREATE INDEX IF NOT EXISTS idx_e_traces_finished ON traces(finished_at);
CREATE INDEX IF NOT EXISTS idx_e_traces_slow ON traces(duration_ms DESC,id DESC) WHERE finished_at IS NOT NULL;

CREATE TABLE IF NOT EXISTS trace_spans (
    id TEXT PRIMARY KEY NOT NULL, trace_id TEXT NOT NULL REFERENCES traces(id) ON DELETE CASCADE,
    parent_id TEXT, name TEXT NOT NULL, start_offset_ms INTEGER NOT NULL CHECK (start_offset_ms >= 0),
    duration_ms INTEGER NOT NULL CHECK (duration_ms >= 0), status TEXT NOT NULL,
    attrs_json TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(attrs_json)),
    created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
    UNIQUE (trace_id,id), FOREIGN KEY (trace_id,parent_id) REFERENCES trace_spans(trace_id,id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_e_spans_timeline ON trace_spans(trace_id,start_offset_ms,id);
CREATE INDEX IF NOT EXISTS idx_e_spans_parent ON trace_spans(trace_id,parent_id);

CREATE TABLE IF NOT EXISTS llm_attempts (
    id TEXT PRIMARY KEY NOT NULL, turn_id TEXT, session_id TEXT NOT NULL,
    provider_id TEXT NOT NULL, model_id TEXT NOT NULL, step INTEGER NOT NULL, phase TEXT NOT NULL,
    retry_of TEXT, usage_json TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(usage_json)),
    phase_state TEXT NOT NULL CHECK (phase_state IN ('reserved','dispatched','settled')),
    bill_source TEXT CHECK (bill_source IN ('reported','estimated','not_billed')),
    outcome TEXT, error_code TEXT, day_key TEXT NOT NULL, month_key TEXT NOT NULL,
    reserved_tokens INTEGER NOT NULL DEFAULT 0 CHECK (reserved_tokens >= 0),
    reserved_microusd INTEGER NOT NULL DEFAULT 0 CHECK (reserved_microusd >= 0),
    used_tokens INTEGER NOT NULL DEFAULT 0 CHECK (used_tokens >= 0),
    used_microusd INTEGER NOT NULL DEFAULT 0 CHECK (used_microusd >= 0),
    quote_json TEXT NOT NULL CHECK (json_valid(quote_json)),
    created_at TEXT NOT NULL, updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_e_attempt_day ON llm_attempts(day_key,phase_state);
CREATE INDEX IF NOT EXISTS idx_e_attempt_month ON llm_attempts(month_key,phase_state);
CREATE INDEX IF NOT EXISTS idx_e_attempt_session ON llm_attempts(session_id,phase_state);
CREATE INDEX IF NOT EXISTS idx_e_attempt_provider ON llm_attempts(provider_id,created_at);
CREATE INDEX IF NOT EXISTS idx_e_attempt_turn ON llm_attempts(turn_id);
```

- 共 **8 张新表**。账本的会话/提供商/回合 ID 是不可变历史快照，不是外键：删会话、换模型、清 trace 或重新生成都不退费。路由目标列表中的字符串 ID 是配置快照，保存时校验，执行时再次校验；读取提供商仍走 `Store::get_provider`/`list_providers`，模型仍存 `Provider.models` JSON（`crates/lumen-store/src/providers.rs:7`、`crates/lumen-store/src/providers.rs:64`）。
- 在 `crates/lumen-core/src/models.rs` 增 `RoutingRule`、`ModelRef { provider_id, model_id }`、`RoutingStrategy`、`Budget`/`BudgetAction`、`ProviderHealth`、`PromptTemplate`/`PromptBinding`/`PromptRelease`、`TurnTrace`/`TraceSpan`、`LlmAttempt`；持久化值强类型化，计数与微美元使用非负 `i64`、计算中间值用 checked `i128`。DTO 字段 camelCase，枚举值按本文表格。
- Store 分为 `crates/lumen-store/src/{routing,budgets,prompt_templates,traces}.rs`；账本与旧用量聚合并列放 `crates/lumen-store/src/usage.rs`，从 `crates/lumen-store/src/lib.rs` 暴露所需类型。迁移不新建 crate，不改 v1 列；灰度别名放现有 `settings` 的 `prompt_release:<name>` 键，治理参数在 `key='app'`（`crates/lumen-store/src/settings.rs:46`）。

## 5. 路由与回退

- 给 `ChatBody`、`TurnRequest` 新增可选 `routing_mode`（`fixed` / `auto`）与 `task_tags: Vec<String>`（默认空，最多 8 个，每项 1–32 个 ASCII 小写字母、数字、`_`、`-`，排序去重）；会话 `Session.meta` 的命名空间 `routing` 保存偏好，旧会话不写即 `fixed`。新会话默认亦为 `fixed`，用户从聊天模型选择器选「自动」启用。Web 当前每次带实际选中的两个 ID；`auto` 必须省略它们，否则是显式覆盖（`web/src/pages/ChatPage.tsx:117`、`web/src/pages/ChatPage.tsx:217`）。
- 只要 `TurnRequest.provider_id` 或 `model_id` 非空，本轮最高优先级为显式固定目标；仅 provider 时用该提供商首模型，仅 model 时在会话 → 应用默认 provider 中选首个已配置 ID 后做严格查找，不跨提供商搜索。无显式字段时：`fixed` 取会话 → 应用默认；`auto` 取匹配规则 → 会话 → 人设 → 应用默认。无同 provider 的指定模型才取该 provider 首模型；已明确指定却不存在的 ID 返回 `bad_request`（不走现有 `resolve_model` 的静默替换）。
- `strategy_json` 存 `primary: ModelRef`、`fallbacks: ModelRef[]`（最多 2 个）、可选 `tool_loop: {primary,fallbacks}`、`final_answer: {primary,fallbacks}`（两者成对）。并列规则优先级：`priority DESC` → `session_id` 非空优先 → `persona_id` 非空优先 → 标签数多优先 → token 区间界限数多优先 → `id ASC`（字节序）；只选赢家，不合并其余规则，UI 显示胜出理由及重叠规则。

```text
ctx = snapshot(session, persona, settings, rules, providers, task_tags)
input0 = estimate(system + history_after_regenerate_anchor + new_user + tool_schema)
mode = req.routing_mode ?? session.meta.routing.mode ?? fixed
rule = if explicit_target exists or mode == fixed: none
       else: first(sort(enabled_rules).filter(match_session_and_persona(ctx)
                 && rule.tags ⊆ ctx.tags && min <= input0 <= max))  // NULL = 无界
plan = explicit_target ?? rule?.plan ?? default_pair_plan(ctx, mode)
for phase in current_turn_phases:
    chain = dedup(plan[phase].primary + plan[phase].fallbacks + allowed_mock)
    candidates = chain.filter(exact_active_model && credential && eligible_for_request)
                      .filter(rule?.max_attempt_microusd is null or quote <= cap)
    run candidates under budget/QPS/breaker (§6–7)
    if no candidate succeeded: fail with recorded reason, never choose another rule
```

`input0` 使用计划前统一估算；每次调用以真实待发送请求重新估算：系统段、适配器实际序列化的历史/工具 schema/附件及输出留量；不为满足预算静默剪掉附件或工具历史。首选能力不足在写入或重新生成删除前校验；后续步骤不满足时错误定稿。跨协议须通过已用工具消息往返契约测试；传输不兼容的思考内容/签名不跨 provider 转发，工具调用与结果按原 ID 保留。路由规则、价格和模板在回合快照内固定，禁用/删除供方及账本配置在每次发请求前即时复核。

**分阶段例**：任务标签 `research` 的规则把便宜模型用于 `tool_loop`，贵模型用于 `final_answer`。有可用工具时低价模型最多占 `max_turn_steps - 1` 步。低价模型无工具调用的完整步表示结束工具阶段；正文与推理只在该步内暂存，既不发给前端也不入历史，结算记账后丢弃。若有完整工具调用，在确认 `Finish` 后才提交工具调用及审批，保留工具结果，不重试工具；直至无工具调用或达到低价步数上限。最后用贵模型、历史工具结果和无工具 schema 完成答复；无可用工具或 `max_turn_steps=1` 直接进最终阶段。低价步最多缓冲 256 KiB 增量；超出明确报错，不执行该步工具。

**兜底**：`fixed` 或显式目标默认仅原目标重试；只有用户打开固定目标的降级许可才附加配置备选与 Mock。自动模式末尾默认可加本地 Mock：优先已启用的 `prov_mock:lumen-mock`（`crates/lumen-store/src/schema.rs:224`）；不存在则直接使用独立的内置无网络 Mock 降级响应，不接收历史或调用工具，仅显示「远程模型暂不可用，此为本地降级说明」，用户显式停用兜底则跳过。候选 Mock 兜底统一采用此无工具说明语义，不发起补全、无计费 token，不当作超限后继续提供模型服务；正常显式选择 Mock 仍用现有工具演示模式、按实际 token 和零 USD 计量。SSE 保持 `turnFinished.status=complete` 以兼容旧客户端，trace 标 `degraded`，面板不计真实恢复。

## 6. 重试、熔断与流式中断

保持 `stream_chat(req: ChatRequest) -> LlmStream` 的职责是单次协议调用（`crates/lumen-llm/src/lib.rs:79`）；现有 `StreamEvent` 已含文本、推理、工具增量、`Usage`、`Finish`（`crates/lumen-llm/src/lib.rs:60`），新增 `UsageSnapshot` 供治理层观察中途用量，最终 `Usage` 作为同一尝试的末次快照；先更新现有穷举消费者，再启用适配器快照。重试在 Agent 调用层。新增 `UpstreamFailure` 结构化核心错误变体，保留旧 `Error::Provider(String)` 的 `provider_error` 映射（`crates/lumen-core/src/error.rs:54`、`crates/lumen-core/src/error.rs:66`）。`ensure_ok` 先取 status/`Retry-After` 再读最多 8 KiB 错误体，复用错误提取只作受限诊断；依据数字状态、允许列表枚举、`reqwest::Error` 谓词分类，禁止解析中文错误文字。

| 失败分类 | 同目标重试 | 转下一个候选（提交前） | 计入熔断 |
| --- | --- | --- | --- |
| HTTP 429 / SSE `rate_limit_error`、Gemini `RESOURCE_EXHAUSTED`（无账单标记） | 是，遵守 `Retry-After` | 是 | 是 |
| HTTP 500–599（含 Anthropic 529）/ SSE `overloaded_error`、`UNAVAILABLE`、`INTERNAL` / HTTP 408 | 是 | 是 | 是 |
| DNS/断开/连接超时、首事件超时、读空闲、缺终止标记的 EOF | 是 | 是 | 是 |
| 401/403、402，或 `insufficient_quota` 等明确账单拒付（包括 HTTP 429 外层） | 否 | 仅选其它 provider | 否，打配置诊断 |
| 400/404/422、TLS 证书或地址配置错误、未知上游错误、协议畸形或工具参数无效 | 否 | 否 | 否 |
| 用户取消、本地预算与排队拒绝、内容过滤的正常结束 | 否 | 否 | 否；正常结束算成功 |

三家当前都把连接/流错误字符串化，且 SSE 错误形状各异（`crates/lumen-llm/src/openai.rs:38`、`crates/lumen-llm/src/openai.rs:78`、`crates/lumen-llm/src/anthropic.rs:47`、`crates/lumen-llm/src/anthropic.rs:152`、`crates/lumen-llm/src/gemini.rs:34`、`crates/lumen-llm/src/gemini.rs:70`）。适配器须识别协议合法终帧：OpenAI `[DONE]` 或已收到 `finish_reason` 后正常 EOF；Anthropic `message_stop`；Gemini `finishReason` 或已完成合法函数调用后正常 EOF（合规 usage-only 尾帧可跟随）；连接明确异常即失败，不能用默认 `stop` 掩盖。`Finish { reason: "error" }` 不算正常结束。

```text
deadline = now + 180s; remote_attempts = 0              // 每个模型步重置
for target in chain:
    for retry in 0..=cfg.retry_max:                    // 默认含首次 3 次/目标
        if canceled or now >= deadline: stop
        if local_mock: return local_degraded_response() // 不占远程次数；不发送历史
        if remote_attempts == 5: break                 // 仅余 Mock 仍可执行
        if breaker_hint_skips(target) or !await_qps(target, deadline): break
        admission = txn_acquire_breaker_ticket_and_budget(target)
        if admission == BlockBudget: stop(budget_exceeded)
        if admission == DowngradeBudget: reorder_cheaper_remaining_or_stop(); break
        if admission == SkipCircuit: break
        mark_dispatched(); remote_attempts += 1
        outcome = run_attempt(select cancel, timeout, receive)
        settle_idempotently(); report_health(ticket, outcome)
        if success: return
        if canceled or committed or terminal: stop
        if retryable and !ticket.is_probe and retry < cfg.retry_max and circuit_allows and remote_attempts < 5:
            delay = uniform(0, min(cfg.retry_cap_ms, cfg.retry_base_ms * 2^retry))  // 默认 250/500 ms
            delay = max(delay, valid_retry_after_or_zero)  // 秒数或 HTTP-date
            if delay <= 5s and delay < deadline - now: sleep_cancellable(delay); continue
        break  // 只进入错误分类允许的后继；鉴权错误排除同 provider 的所有后继
```

请求自 dispatch 起连接/响应头 ≤20 秒、首个有效协议事件 ≤20 秒、之后有效协议事件间隔 ≤30 秒，同时服从步截止时间；仅注释/心跳不续空闲计时。响应头也与首个事件同口径为 20 秒，是因为中转站高峰期实测首字节常在 10 秒以上，10 秒会把「能用但慢」误判为失败（`crates/lumen-llm/src/util.rs` 的 `HEADER_DEADLINE_SECS`）。合法 `Retry-After` 还更新该 provider 的进程内 `not_before`（服务运行期间新调用均遵守），超过等待预算则跳至不同 provider，绝不提前再打原提供商。每次尝试消耗一次 QPS；取消/排队等本地跳过不制造上游错误。

**熔断（按 provider ID）**：按完成顺序更新，`closed` 同代连续 3 次可重试失败且相邻失败间隔 ≤60 秒，则 `open` 30 秒；间隔超出或同代出现成功/不可重试上游结果则清零后重计。`open` 到期后在同一 Store 事务内抢占唯一 `half_open` 探针票，其他调用跳过，探针不做同目标重试；成功关闸清零，任意上游失败重开 30 秒（较长的 `Retry-After` 仍单独生效）。本地取消探针：清票、重开 30 秒但不增加失败计数；无 dispatch 的闸门拒绝不抢占探针。状态迁移递增 `generation`，过期完成结果只记账不改状态；重启恢复已持久化的 `open_until_ms`，遗留 `half_open` 在启动时重开 30 秒。运行中用单调钟等待，UTC 毫秒只用于落盘恢复。

```text
// Store IMMEDIATE 事务；默认 N=3, W=60s, C=30s
acquire(id, now):
    h = load_or_insert_closed(id)
    if h.state == half_open or (h.state == open and now < h.open_until): return SkipCircuit
    if h.state == open: transition(h, half_open, probe_attempt_id=attempt.id)
    return Ticket(h.generation, h.state == half_open)
report(ticket, result, now):
    if ticket.generation != h.generation: return
    if ticket.is_probe: transition(h, result.success ? closed : open, cooldown=C); return
    if !result.dispatched or result.canceled: return
    if !result.retryable_failure: reset_streak(h); return
    h.streak = (now - h.last_failure > W ? 0 : h.streak) + 1; h.last_failure = now
    if h.streak >= N: transition(h, open, open_until=now+C)
// transition 递增 generation；清掉旧 probe；进入 closed 清零。
```

**SSE 提交水位按模型步计算，不按 HTTP 已发头计算**：排队、心跳、`turnStarted`、空助手占位不算内容提交。正文、推理、工具增量对客户端可见或进入消息库前，先锁定本步的 `committed=true`；不同尝试重用同一空助手占位并更新实际 `Message.model`。未提交时可无损切换至备选；已完成的上一工具步虽已执行，重试只用当前步历史快照，不重执行过去的工具。对普通流，工具参数也视同已提交内容；缓冲的低价步以其首个对外工具事件为提交点。

已提交后失败时，持久化已有正文/推理为 `MessageStatus::Error`，禁用未完成的 tool call（下一轮上下文不带未成对工具调用），帧顺序 `message_updated → stream_interrupted → error → turn_finished(status=error)`，带受影响消息 ID、真实步数及已结算用量。终止事件收口至 Agent，API 只转发日志，不重复发送（现两处都发：`crates/lumen-agent/src/turn.rs:55`、`crates/lumen-api/src/routes/chat.rs:188`）。浏览器断线即取消；重连只 GET 消息与 trace，不重发 POST；「重新生成」仍为显式新回合，提示其会删除后续消息且工具需重新审批（现有锚点语义见 `docs/API.md:607`，无恢复协议见 `docs/API.md:1545`）。

## 7. 预算与限流

日/月用 UTC 自然日/自然月（`YYYY-MM-DD`、`YYYY-MM`），按尝试预留时刻锁定归属，跨零点不迁移；每个会话生命周期累加，不因归档、删除消息、折叠或重试而减计。默认日 `$5 / 500,000` token、月 `$50 / 5,000,000`、会话 `$2 / 200,000`，预警 80%，三类阈值默认 `warn`；无会话单独设置使用 `AppSettings` 会话默认。某口径 `null` 为不限，`0` 禁用该口径的正消耗；任一口径超限即触发。治理水位从 vE 账本首笔起计，UI 明示生效起点；旧统计仍显示历史用量，不将 v1 的不完整计量导入限额。

**供应商计量归一**：账本 `Usage` 的输入含缓存读/写，输出含已包含或单列的推理 token；总 token 为归一输入 + 输出，缓存与推理是子项。价格按尝试的 `ModelSpec.price_in/price_out/price_cache_read/price_cache_write` 快照计算，每笔 USD 四舍五入到微美元；预留向上取整。`Usage::price` 已假定缓存是输入子项（`crates/lumen-core/src/models.rs:414`、`crates/lumen-core/src/models.rs:465`），先在适配器对齐再给该函数计价。

| 协议 | 当前字段与缺口 | 新归一方式 |
| --- | --- | --- |
| OpenAI 兼容 | `prompt_tokens`、`completion_tokens`、`prompt_tokens_details.cached_tokens`、`completion_tokens_details.reasoning_tokens`，可有 `total_tokens`（`crates/lumen-llm/src/openai.rs:262`）；是否请求尾部 usage 由 `stream_usage` 决定（`crates/lumen-llm/src/openai.rs:184`） | 两个主计数已含各自子项，勿加第二遍；保留原报总数作差异诊断，不覆盖治理口径 |
| Anthropic | `message_start.message.usage` 的 `input_tokens`、`cache_read_input_tokens`、`cache_creation_input_tokens`；`message_delta.usage.output_tokens` 累计（`crates/lumen-llm/src/anthropic.rs:84`、`crates/lumen-llm/src/anthropic.rs:142`） | 输入三项相加，输出取末次快照；推理无单列就只计入输出总量 |
| Gemini | `usageMetadata` 的 `promptTokenCount`、`cachedContentTokenCount`、`candidatesTokenCount`、`thoughtsTokenCount`、`totalTokenCount`（`crates/lumen-llm/src/gemini.rs:75`） | 缓存是 prompt 子项；输出为 candidates + thoughts，原 `totalTokenCount` 独立保留作校验 |

1. **预留**：估算适配器实际发送的文本、工具与多模态输入（复用 `tokens::estimate_tokens`，按图像尺寸/协议上界；未知尺寸拒绝硬预算下发起），文本估算乘 1.2 并向上取整；输出预留 `ChatRequest::effective_max_tokens()`（`crates/lumen-llm/src/lib.rs:44`，并对单列推理且无明确上限的模型拒绝硬预算准入）。输入取四价中三个输入费率的最大值；非 Mock 模型费率全零视为未配置，除非显式确认免费覆盖，硬预算拒发，告警模式标未知。
2. **准入**：`BEGIN IMMEDIATE` 读三个预算配置与所属窗口账本，在同一事务中比较 `settled.used + Σ active.max(reserved, used) + new_quote`；任一 `block` 优先，次为 `downgrade`，`warn` 不阻止。入账 `reserved` 后立即 CAS 成 `dispatched` 再轮询请求；事务不包网络。降级只从许可候选里按估算成本、稳定链顺序挑更便宜且可容纳者，重新原子校验所有上限；无合格目标按 `block`，显式固定目标未经降级许可也按 `block`。规则的单次成本上限始终是硬筛选。
3. **流式**：按尝试累计、不是按帧相加：每个文本/推理/工具参数片段增加估计；新 `UsageSnapshot` 用累计字段覆盖旧快照，结合尚未覆盖的本地输出估计，既不重复加账也不因暂缺字段回退。每 200 ms 或累计增 128 输出 token 更新账本与水位，最终强制刷盘。小于预留的用量显示为「已用 + 剩余预留」，不重复累加；超出预留时原子扩容并重新判限，硬上限超过时仍结算已消耗部分并中断（有已提交内容不切模型），仅告警模式继续。80% 与超限告警按预算/窗口/阈值边沿合并，UTC 窗口切换后重置。
4. **结算**：按 `id` CAS `settled`，完整可靠快照按报告量，明确未受理的 4xx 与连接未建立取消计零，已发出却无完整用量的超时/断流/取消/5xx 按已知输入和输出保守估计，标 `estimated`；进程崩溃时启动扫描，未 dispatch 的预留释放，已 dispatch 的以 `max(预留,最后水位)` 估算结算，必要时人工核销偏差。未结算前不释放额度；写入失败保留占用、阻止新 dispatch，健康检查恢复后重做幂等结算。金额是 Lumen 估算口径而非供应商扣费保证。
5. **聚合**：主回合 `TurnOutcome.usage` 和最终 SSE 汇总真实已结算尝试（包括失败已计费、自动折叠和记忆），按尝试计价再求和，不用最后模型重算；每步消息只存自己的用量，最终回合汇总另给终止帧。E 启用后不再额外写该回合的聚合 `usage_events`，`usage_for_message` 保留历史兼容并关联新尝试（成功步的消息 ID 放入 `quote_json`，消息详情优先 `Message.usage`）。旧 stats 累加 v1 `usage_events` 和新账本的已结算量；全局/日/会话 `requests` 按旧行 + 新 `DISTINCT turn_id`（独立手动摘要用尝试 ID 替代），按模型用同样口径在组内计数，因此各模型行次数不可相加为全局次数；重试计数另见面板。

**回合闸门**：`AgentService` 加共享 `TurnAdmission` 与 `GovernedLlm`（`crates/lumen-agent/src/lib.rs:81`）；`chat::start_turn` 在返回 SSE 前调用前者，直接 `run_turn` 的调用者共用同一入口，不重复拿票。会话 ID 占位与队列准入原子化，替代当前 `is_running` 再 `begin_turn` 的分步操作（`crates/lumen-api/src/routes/chat.rs:169`、`crates/lumen-api/src/state.rs:58`）。全局运行上限 4、FIFO 等待队列 16、排队上限 10 秒；运行票持有到回合定稿（含审批），同会话已有等待或运行回合返回 409；队列满返回 HTTP 429（`Retry-After: 1`），已返回 SSE 后排队超时以 `queue_timeout` 终止。排队期间不插入消息、不做重生成删除，进入运行后先校验可构造的首步计划再改历史；后续预算不足不回滚已执行工具。

**上游闸门与取消**：按 provider ID 用单调钟令牌桶，默认 2 QPS、桶容量 2，FIFO 等待 ≤2 秒/候选；拿不到额度跳至允许的下一候选，所有候选被限流则 `provider_busy`。重试、回退、辅助调用都走同一桶。保留 `POST /api/sessions/{id}/cancel` 与审批取消（`crates/lumen-api/src/routes/chat.rs:142`）；把唤醒式取消 token 并入会话运行条目，和队列、sleep、QPS、网络读取、审批、SSE 断连做 `select!`。排队取消不写消息；运行中取消即停止新调用，已启动的不可中止工具等待结束后保留结果，显示「正在停止」且不承诺撤销工具副作用。RAII 释放运行票、队列槽和同会话占位，按 turn ID 比对注销；取消时不开启折叠或记忆提取。

重新生成时，把首步 `txn_acquire_breaker_ticket_and_budget` 插到删除历史之前：先按拟议历史为首个获准目标取得 QPS/探针/占用票，不拿票就不改历史；拿票后在消息事务中校验锚点并更新历史与插入用户消息，再 dispatch。若锚点校验、写入、取消或供方复核失败，释放未 dispatch 预留并归还探针资格；首步直接使用原占用票，后继各自重新准入。

回合自动折叠和记忆调用改用同一 `GovernedLlm`（现有直连见 `crates/lumen-agent/src/context.rs:258`、`crates/lumen-agent/src/memory.rs:86`），共享回合 trace 和预算，失败只记诊断；折叠沿用机械摘要回退，不把依赖治理阻断变成聊天答复失败。手动折叠不持有会话聊天运行票，但共享 provider 闸门与会话预算。

## 8. Prompt 版本化

`prompt_templates` 对 `(name,version)` 存不可变内容和变量声明，发布只改 `enabled` 与别名；`prompt_bindings.version` 非空是固定版本，空则跟随该名称当前发布配置。模板名称和变量名为稳定标识，不从模板内容解释绑定语法。会话和人设现有纯文本字段仍可读写（`crates/lumen-core/src/models.rs:586`、`crates/lumen-core/src/models.rs:712`）。

- 有会话绑定先渲染会话模板，否则非空 `Session.system_prompt_override`；其次人设模板引用、非空 `Persona.system_prompt`，最后 `DEFAULT_PERSONA_PROMPT`。模板只替换稳定前缀，保留「能力与工具 → 风格 → 动态」的拼接顺序（`crates/lumen-agent/src/prompt.rs:57`、`crates/lumen-agent/src/prompt.rs:73`、`crates/lumen-agent/src/prompt.rs:89`）。显式引用渲染失败不默默转纯文本，返回 `prompt_invalid`。
- 只支持 `{{identifier}}`，变量名 `[a-z][a-z0-9_]{0,31}`；声明 `name/type/required/default`（`string`、`integer`、`boolean`），模板保存时严格验证语法及声明与占位的一致性。绑定只用人工配置值或稳定的服务端 `session_id`、`persona_name`；系统键不可覆盖。缺必填、额外键、类型不符、重复声明、格式不闭合立即报错；缺省可选变量用声明默认或空串。变量不递归展开；模板和渲染后分别限 64 KiB，单字符串值 4 KiB，预览和运行复用校验器。
- 别名 `PromptRelease { stable_version, canary_version, canary_percent, revision }`；`bucket = u64::from_be_bytes(SHA256(UTF8("lumen-prompt-v1") || 0x00 || UTF8(name) || 0x00 || UTF8(session.id))[0..8]) % 10_000`（`0x00` 是单个零字节）；`bucket < canary_percent * 100` 走 B，其他走 A。默认 0%，UI 首次灰度预填 10%，固定版本绕过灰度；哈希不含版本，比例变化只移动边界。选中版本/桶/变量快照 pin 到回合，重试不重算；新发或重新生成是新回合。
- 发布、停用、绑定更新在同一事务域验证版本存在、启用且变量 schema 对现有跟随引用兼容；停用仍被活跃别名/固定引用使用的版本返回 409。回滚以 `expectedRevision` 做 CAS，把上一个健康版本作为 stable、清空 B 与灰度比例，旧 trace/运行中回合仍保持旧版本；不删版本、不中途修改内容。发布页按名称选择任意两版，后端返回行级 diff 与变量增删改，在设置页并排显示，输出按文本渲染，禁止解释成 HTML。

## 9. Trace 与面板

每个接纳的回合生成 `turn_id` 并同值作为 trace ID，早于进入队列；HTTP 入场拒绝不是回合，不创建 trace。`Instant` 测偏移与耗时，UTC 为墙钟显示与查询。重启将遗留 `queued/running` 定稿为 `error` / `process_interrupted`，与账本恢复独立。

| Span 名 | 起止 | 关键属性（白名单） |
| --- | --- | --- |
| `queue.wait` | 进队 → 运行/取消/超时 | 等待序号、结果 |
| `prompt.assemble` | 读取绑定 → 完成稳定和动态拼接 | 模板名/版本、A/B、输入估算，不存变量值 |
| `route.select` | 规则匹配 → 候选选定 | rule ID、阶段、跳过原因、候选 ID |
| `upstream.attempt` | dispatch → 结束/取消 | attempt ID、provider/model、step、HTTP 状态、重试/回退、用量来源、输入/输出/缓存/推理 token、微美元 |
| `upstream.first_token` | dispatch → 首个正文/推理/工具增量 | 首增量类型；无增量用 `null`，不记成 0 |
| `retry.wait` | 计算退避 → 醒来/取消 | 失败类、请求/实际延时 |
| `tool.approval` | 审批登记 → 决定/超时/取消 | 工具名、决定 |
| `tool.execute` | 每次工具真正开始 → 完成/报错 | tool call ID、工具名、结果类，不存参数及结果 |
| `db.persist` | 消息/用量写入开始 → 事务结束 | 写入类型、数量；合并节流批次 |
| `context.compact` | 折叠检查 → 成功/跳过 | 块 ID、源消息数、节省 token；上游尝试为子 span |
| `memory.extract` | 开始记忆提取 → 写库/跳过 | 写入条数、结果类；上游尝试为子 span |

首字计时覆盖现有 `ttft_ms` 兼容字段；回合首字取首次真正对外输出的时间，不把各步首字相加（现有累计逻辑见 `crates/lumen-agent/src/turn.rs:844`）。span 以 `parent_id` 表示层级，可记录重叠；不存 prompt、生成文本、附件、工具参数结果、URL、密钥及原始上游错误体。详情最多 512 span，达到上限优先保留失败/换模和终止摘要，标 `truncated`；上游账本不受 span 限制。

保留：主记录全量，成功细节默认 100%（可配 0–100%，按 trace ID 确定性取样），错误、降级、取消及 ≥10 秒一律保留关键 span。入内存环形缓冲用于尾采样，最多 512 条；在终止帧前批量写，进行中的详情展示概要与「运行中」，不承诺实时 span。首次启动、其后每小时跑清理，每事务删除最多 500 条已终止且完成超过 30 天记录；超过 100,000 主记录时先删最旧已结束记录（包含 span 级联），保留运行中记录。账本不随 trace 清理；`DELETE` 后 trace 查询返回 404。

界面：沿用 [用量页](<../../web/src/pages/StatsPage.tsx#L12>) 的统计与 7/30 天选择，新增「可靠性」tab，按 provider 展示尝试错误率（失败/已出结果，取消排除）、重试次数（已发起且 `retry_of` 非空）、当前断路状态和冷却倒计时；全局展示日/月/所选会话双口径预算水位、排队深度与慢请求 Top N（默认 10，按总耗时 DESC/id DESC，含排队）。429 可见失败率按出现 429 的已完成远程回合计，另显示真实恢复与 Mock 降级，避免把 Mock 算作成功恢复。零样本显示「无数据」，不显示 0% 假象；旧统计口径变化见 §7。

Trace 列表按时间倒序、可筛会话/状态/时间，点开右侧详情抽屉：左列树形阶段、右侧毫秒瀑布、底部选中 span 的模型/重试/用量明细，窄屏堆叠，键盘可展开，颜色与文本并用。复用 [统计组件](<web/src/components/stats/StatsWidgets.tsx#L7>) 与 [样式](<web/src/components/stats/stats.css#L18>) 的卡片、空状态与窄屏规则；新界面在 `web/src/components/{stats,settings}/`，在 [设置页](<web/src/pages/SettingsPage.tsx#L14>) 加「成本与可靠性」「Prompt 模板」标签。类型与客户端扩写 `web/src/lib/{types,api}.ts`，旧统计 `StatsReport` 对应 Rust `UsageOverview`（`web/src/lib/types.ts:123`、`crates/lumen-core/src/models.rs:502`、`crates/lumen-core/src/models.rs:545`）。

## 10. API 设计

下表为实施后契约。「扩展」仅增加可选输入/响应与明确的拒绝情形。现有路由以 `crates/lumen-api/src/routes/stats.rs:15`、`crates/lumen-api/src/routes/settings.rs:16`、`crates/lumen-api/src/routes/providers.rs:25`、`crates/lumen-api/src/routes/chat.rs:26`、`crates/lumen-api/src/openapi.rs:13` 为准。成功 JSON 裸对象/数组、200；业务错误 `{error,code,detail}`，保留 `detail` 可空/旧接口可省略语义和现有 Axum 提取器行为（`docs/API.md:13`）。

| 方法和路径 | 状态 | 请求或查询 | 200 响应 / 业务失败 |
| --- | --- | --- | --- |
| `GET /api/routing-rules` | 新 | — | `RoutingRule[]`（规则排序） |
| `POST /api/routing-rules` | 新 | 规则字段，服务端生成 ID | `RoutingRule`；400 条件/候选非法 |
| `PATCH /api/routing-rules/{id}` | 新 | 部分字段；标签/策略整组替换 | `RoutingRule`；400 非法、404 缺失 |
| `DELETE /api/routing-rules/{id}` | 新 | — | `{ok,deleted}`；404 缺失 |
| `GET /api/budgets` | 新 | `sessionId?` | `{items:BudgetView[]}`，含已用/预留/上限/窗口；404 会话不存在 |
| `PUT /api/budgets/{scope}` | 新 | `{sessionId?,enabled,limitUsd,limitTokens,warnPercent,action}` | `BudgetView`；400 scope/上限非法，404 会话不存在 |
| `GET /api/prompt-templates` | 新 | `name?` | `{versions:PromptTemplateMeta[],releases:PromptReleaseView[]}` |
| `POST /api/prompt-templates` | 新 | `{name,content,variables}`，名称内事务分配版本 | `PromptTemplate`；400 `prompt_invalid` |
| `GET /api/prompt-templates/{name}/{version}` | 新 | — | `PromptTemplate`；404 缺失 |
| `PATCH /api/prompt-templates/{name}/{version}` | 新 | `{enabled}` | `PromptTemplate`；404 缺失、409 仍被引用 |
| `PUT /api/prompt-templates/{name}/release` | 新 | `{stableVersion,canaryVersion,canaryPercent,expectedRevision}` | `PromptReleaseView`；400 不兼容/非法、404 缺版、409 revision 冲突 |
| `GET /api/prompt-templates/{name}/diff` | 新 | `from,to`（正整数版本） | `{hunks,variablesAdded,variablesRemoved,variablesChanged}`；400 参数非法、404 缺版 |
| `PUT /api/prompt-bindings/{scope}/{id}` | 新 | `scope=personas/sessions`；`{templateName,version?,vars}` | `PromptBinding`；400 `prompt_invalid`、404 缺失 |
| `DELETE /api/prompt-bindings/{scope}/{id}` | 新 | — | `{ok,deleted}`；404 缺失 |
| `GET /api/traces` | 新 | `sessionId?,status?,from?,to?,cursor?,limit?` | `{items:TurnTrace[],nextCursor}`；400 查询非法 |
| `GET /api/traces/{id}` | 新 | — | `{trace:TurnTrace,spans:TraceSpan[]}`；404 缺失/已过期 |
| `GET /api/stats/reliability` | 新 | `days?=7`（1–30）、`top?=10`（1–50）、`sessionId?` | `{window,providers,turns,budgets,queue,slowTraces}`；400 越界、404 会话不存在 |
| `GET /api/settings` | 扩展 | — | `AppSettings` 加 `costReliability?`；另给只读 env override 字段 `costReliabilityEnvKeys?` |
| `PATCH /api/settings` | 扩展 | 按原语义深合并，只写配置 | `AppSettings`；400 配置非法、409 字段被 env 锁定 |
| `PATCH /api/sessions/{id}` | 扩展 | `routingMode?`（单独写 `Session.meta.routing`） | `Session` 加可选 `routingMode`；400 模式非法、404 会话不存在 |
| `POST /api/sessions/{id}/messages` | 扩展 | 原 `ChatBody` 加 `routingMode?,taskTags?` | SSE；HTTP 429 `queue_full`（连接前），已有 400/404/409 保留 |
| `POST /api/sessions/{id}/regenerate` | 扩展 | 同上；仍需要 `messageId` | SSE；HTTP 429 `queue_full`（连接前），已有 400/404/409 保留 |
| `POST /api/sessions/{id}/cancel` | 扩展 | — | `{ok,cancelled}` 不变，等待中也能取消 |
| `GET /api/sessions/{id}/system-prompt` | 扩展 | — | `{prompt,template?}`；400 `prompt_invalid`，404 会话不存在 |

`GET /api/traces` 默认 50、最多 100；`from` 含、`to` 不含，ISO UTC，最多查保留窗口；cursor 为服务端 base64url 序列化 `(createdAt,id)`，过滤条件改变时重置游标。路由成本上限和预算输入的 USD 最多 6 位小数；内部统一转微美元，水位视图同时返回 `accountingSince` 与 `estimated` 标识。模板列表只给元数据，详情单独取内容，diff 用结构化变更行；发布和回滚共用 `PUT .../release`。

| `code` | HTTP 映射（未建立 SSE） | 中文业务提示 |
| --- | --- | --- |
| `queue_full` / `queue_timeout` | 429 / 429 | 当前请求过多／排队超时，请稍后再试 |
| `provider_busy` / `circuit_open` | 429 / 503 | 提供商繁忙／暂不可用，请稍后再试 |
| `budget_exceeded` | 429 | 已达到{日/月/会话}{金额/token}上限，可调整配额或切换低成本模型 |
| `no_route` | 400 | 没有符合能力、预算或路由约束的模型 |
| `prompt_invalid` | 400 | 模板或变量校验失败，请检查模板设置 |
| `stream_interrupted` / `provider_error` | 502 / 502 | 生成已中断，已保留部分输出／模型请求失败，请检查提供商 |

连接后继续用 `ChatEvent::Error { message, code }`，不得试图改 HTTP 状态；上游鉴权失败不是 Lumen 令牌 401。新增字段仅做向后兼容追加，`ChatEvent` 与 `GlobalEvent` 在 `crates/lumen-core/src/events.rs:13`、`crates/lumen-core/src/events.rs:130` 扩展，保留 `rename_all_fields = "camelCase"`；SSE 仍用 `crates/lumen-api/src/sse.rs`，现有约定见 `docs/API.md:1480`。

| 类别 | `event:` / `data.type` | 必要字段与时机 |
| --- | --- | --- |
| Chat | `turn_queued` / `turnQueued` | `turnId,sessionId,position`；已入队且未运行 |
| Chat | `route_changed` / `routeChanged` | `turnId,step,phase,from?,to,reason,degraded`；回退、阶段切换或降级；首次选路可无 `from` |
| Chat | `retry_scheduled` / `retryScheduled` | `turnId,step,providerId,retryIndex,delayMs,reason`；睡眠前 |
| Chat | `budget_warning` / `budgetWarning` | `turnId,scope,metric,used,reserved,limit,action`；触及告警或超限 |
| Chat | `stream_interrupted` / `streamInterrupted` | `turnId,messageId,step,reason,partial=true`；持久化部分输出后 |
| Chat | `turn_started` / `turnStarted`、`turn_finished` / `turnFinished` | 各加 `traceId?`；排队取消/超时可只收到终止帧（`messageId` 为空字符串） |
| Global | — / `providerHealthChanged` | `providerId,state,openUntilMs?`；转换后 |
| Global | — / `budgetWatermarkChanged` | `scope,sessionId?,windowKey`；水位变化节流为 1 Hz/预算 |
| Global | — / `traceCompleted` | `traceId,sessionId,status,durationMs`；定稿事务提交后 |

`GlobalEvent` 当前无网络传输（`crates/lumen-core/src/events.rs:122`）；E 增进程内广播，Web 面板用同源 GET 每 5 秒刷新、活跃 trace 每 2 秒刷新，失焦暂停，聊天终止时主动失效查询，不新增全局 SSE/WS。旧客户端忽略新增事件，仍只识别现有终止协议。所有新增方法+路径登记进 `crates/lumen-api/src/openapi.rs`（含状态码、SSE 标识），同步 `docs/API.md`、`web/src/lib/types.ts` 与 API 审计用例。

## 11. 配置项

新增 `AppSettings.cost_reliability: CostReliabilitySettings`，该字段和子字段都加 `#[serde(default)]`，延续设置深合并（`crates/lumen-core/src/models.rs:992`、`crates/lumen-api/src/routes/settings.rs:25`）。以下用 Rust snake_case，JSON 使用 camelCase；规则、具体预算覆盖和发布版本走独立 CRUD。env 用 `LUMEN_E_*` 命名，按「非空 env > 已存值 > 编译默认」，启动严格解析与校验，不把 env 覆盖写回 SQLite。未列 env 的字段只从设置读写。

| `cost_reliability` 字段 | 默认与约束 | env |
| --- | --- | --- |
| `retry_max` / `retry_base_ms` / `retry_cap_ms` | 2 次；250 / 4000 ms；次数 0–2，50≤基数≤上限≤5000；full jitter，每步远程尝试固定至多 5 次 | `LUMEN_E_RETRY_MAX` |
| `breaker_failures` / `breaker_window_secs` / `breaker_cooldown_secs` | 3 / 60 / 30；次数 1–10、窗口 1–300 秒、冷却 1–600 秒 | `LUMEN_E_BREAKER_COOLDOWN_SECS` |
| `max_active_turns` / `queue_capacity` / `queue_wait_ms` | 4 / 16 / 10000；运行 1–32、队列 0–128、等待 100–60000 ms | `LUMEN_E_MAX_ACTIVE_TURNS` |
| `provider_qps` / `provider_burst` / `provider_wait_ms` / `provider_limits` | 2 / 2 / 2000 / `{}`；QPS 0.1–100、桶 1–100、等待 100–10000 ms；按 provider ID 覆盖前三项 | `LUMEN_E_PROVIDER_QPS` |
| `day_budget` / `month_budget` / `session_budget` | 对象 `{limit_usd,limit_tokens,warn_percent,action}`；分别 5/500000、50/5000000、2/200000，统一 80 / `warn`；具体预算表记录覆盖默认 | `LUMEN_E_BUDGET_ACTION`（只覆盖三个默认对象的 action） |
| `confirmed_free_models` | `[]`；`ModelRef` 列表，仅列经用户确认且四个费率均为 0 的非 Mock 模型 | — |
| `fixed_fallback_enabled` / `fixed_fallbacks` / `mock_fallback_enabled` | false / `[]`（最多 2 个 `ModelRef`）/ true | `LUMEN_E_MOCK_FALLBACK`（`true` 或 `false`） |
| `trace_success_sample_percent` / `trace_retention_days` | 100（0–100）/ 30（1–90）；10 万条硬上限不开放修改 | `LUMEN_E_TRACE_RETENTION_DAYS` |

设置页显示实际有效值与 env 锁，降低并发上限时不杀运行中回合；缩减等待容量不驱逐已入队回合，运行/等待配置对后续调度生效。价格确认与 provider 限流覆盖按 provider/model ID 保存，不修改现有 `ModelSpec` 已有字段（`crates/lumen-core/src/models.rs:59`）；旧设置读写仍正常。

## 12. 实施拆解

未来实现走 `feat/cost-reliability`，每步一个可编译、可测试的提交，正文解释原因；完成后按实际里程碑编号打预发布 tag。文档与代码分开提交（`docs/features/README.md:88`）。本设计不执行 Git 操作。

| 步 | 可独立验收的交付 | 提交信息 |
| --- | --- | --- |
| 1 | 顺序迁移器、E DDL、Serde 默认；旧运行路径不变，v0/v1 启动通过 | `refactor(store): run versioned SQLite migrations` |
| 2 | 三家结构化错误/结束与用量归一，维持现有 SSE 兼容 | `feat(llm): normalize stream failures and usage` |
| 3 | 共享队列、取消和 provider 令牌桶，去掉双发终止 | `feat(agent): bound and cancel turn admission` |
| 4 | 占用/结算账本与预算条目、旧新统计合并；默认只告警 | `feat(store): reserve and reconcile model budgets` |
| 5 | 规则优先级、退避、断路、分阶段与 Mock；新增路由管理接口 | `feat(agent): route model phases with bounded fallback` |
| 6 | Prompt 版本/绑定、校验、灰度、回滚和 diff；未绑定保持行为 | `feat(agent): render versioned prompt templates` |
| 7 | Trace/span/清理、可靠性 API、Web 设置与时间线，启用可观测控制 | `feat(web): surface reliability traces and budgets` |
| 8 | 真二进制 smoke，覆盖规则、模板、预算及 trace 接口 | `test: exercise cost and reliability smoke flows` |
| 9 | 同步 API 契约、能力表及状态；复跑 API 审计 | `docs: publish cost and reliability contracts` |

## 13. 测试计划

| 单元/集成测试 | 断言 |
| --- | --- |
| `migrate_v0_v1_and_replay_e` | v0、带真实用量的 v1、vE 重开等价；重复跑 DDL 无变化，FK 生效；注入 DDL 错误时 `user_version` 与数据一起回滚 |
| `routing_ties_and_explicit_override_win` | 匹配区间边界、标签子集、五级排序、低价/最终阶段模型，部分显式 ID 不会偷偷换模型 |
| `usage_normalizes_vendor_cache_and_reasoning` | 三家原始 fixture 对应归一 token 子项与精确微美元；多次累计快照不重复，缺尾帧算估计或失败 |
| `fake_sse_429_retries_then_falls_back` | 本地随机端口 Axum 脚本首选返回 429 三次，备选发送规范 SSE；断言请求序列 A/A/A/B、预算按尝试、SSE 单用户/助手和唯一终止；另一轮 `Retry-After: 20` 不重打 A |
| `fake_sse_half_open_admits_one_probe` | 首选 3 次失败打开，窗口内其它请求不打它；注入时钟推进 30 秒，10 个竞争者只有一个探针，成功关闭、失败再次冷却；取消探针和重启都无锁死 |
| `fake_sse_partial_never_replays_and_tools_run_once` | 本地先送正文/推理/工具参数再挂断：不发备选，保留草稿，不执行半个调用；已完成副作用工具的下一步超时只重试模型；`error` 与 `turnFinished` 均恰好一次 |
| `budget_reservations_are_atomic_and_cancel_settles` | 并发抢最后额度只有一个成功；两个维度各自触发，三种动作正确；USD 0 与 null 区分；跨 UTC 日/月按预留归属，取消与重启账本不泄漏/漏账 |
| `queued_cancel_releases_slot_and_approval` | 等待中 `/cancel` 唤醒，不写用户消息；运行中 cancel 打断上游静默和 retry sleep，审批状态清理；重复同会话并发入场只成功一个 |
| `prompt_hash_is_sticky_and_rollback_is_atomic` | 固定 SHA256 向量、0/100% 边界、跨重启一致；CAS 冲突、缺变量报错、回滚只影响以后回合 |
| `trace_retention_keeps_billing_and_error_spans` | 明细采样 0 仍保留错误 span；详情正向排序、级联清理、不会泄漏密钥或删除账本；列表游标无重复/跳项 |

假 SSE 服务器只绑定 `127.0.0.1:0`，响应脚本覆盖 HTTP 状态、头、逐帧写入、干净 EOF 与中途断开；断路/退避以注入单调时钟与确定性 jitter 验证，不连真实提供商，不因系统时钟或真实 sleep 抖动。

`scripts/smoke.sh`：新库与 v1 升级加载成功；规则 CRUD 和新端点都在 OpenAPI 清单；Mock 回合一条 trace、首字 span、用量可查询；硬预算拒绝且零上游 dispatch；取消排队不产生消息；模板灰度和回滚能在系统提示预览验证。CI 运行 `cargo test --workspace`、`cargo clippy --workspace --all-targets`（零告警）、Web `tsc --noEmit` 与 `pnpm build`（总纲 `docs/features/README.md:78`）。

手工验收：浏览器跑一次低价工具→高价定稿；禁用首选看换模通知和熔断倒计时；切断已出正文的 upstream 看草稿与中断提示；同时打开两会话验证排队取消、水位更新；比较 A/B、点回滚、核对 trace 模板版本；窄屏用键盘从慢请求榜打开可读时间线，检查所有未采样/过期状态均有明确提示。

## 14. 风险与开放问题

| 风险 / 待定 | A / B 与倾向 |
| --- | --- |
| **预算估算偏差**：图片、推理及缺失 usage 拉高预留；迟到的真实账单也会超出本地估计 | A 默认仅告警；B 默认硬拦。倾向 A 保持升级兼容，硬拦为显式选择，并显示估计标识与结算差额。 |
| **回退导致答复质量下降**：Mock 的降级说明不是有效答案 | A 自动模式可用带标签 Mock；B 无真实备选直接失败。倾向 A，但不给它执行工具，不计真实恢复，固定模式默认不降级。 |
| **UTC 与本地预算感知不一致**：同名「今日」在本地午夜不同步 | A 统一 UTC；B 跟随设置时区并处理 DST 与迁移。倾向 A，账本、统计和 UI 明示 UTC。 |
| 跨协议工具历史并非完全等价 | A 对不兼容组合跳过；B 丢掉工具关联继续答复。倾向 A，不牺牲可溯源性。 |
| 折叠/记忆被预算压制后上下文膨胀 | A 机械折叠、记忆跳过；B 给辅助调用单独豁免。倾向 A，禁止绕开硬限。 |
| trace 与长期账本增长 | A 明细有上限、账本独立保留；B 统一随 trace 删除。倾向 A，未来引入不可逆的日/月摘要前不牺牲水位正确性。 |
| 协议未承诺幂等，重试可能重复收费 | A 上限内每次独立记账并展示重试；B 对不确定是否送达的尝试禁用重试。倾向 A；工具副作用始终只允许已确认的完整调用触发。 |
