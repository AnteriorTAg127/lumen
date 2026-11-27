//! v4 = 里程碑 E：成本与可靠性治理。
//! SQL 对应 `docs/features/cost-reliability.md` §4，可重复执行。

pub const SQL: &str = r#"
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
"#;
