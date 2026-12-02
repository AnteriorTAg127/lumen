//! 迁移 v12：会话预设（Agent Preset）台账。
//!
//! 预设是「会话起点」的可复用配置：人格 + 模型 + 工具白名单 + 提示词模板 + 工作区。
//! 它本身**不参与回合组装**——套用时会被物化成一条 `personas` 记录
//! （`id = "preset:<preset_id>"`），agent 侧只读人格，不需要新分支。
//!
//! 列与 [`lumen_core::models::AgentPreset`] 一一对应：
//!
//! - `name` 唯一（`UNIQUE`），比较前由存储层 `trim()`，大小写不折叠（中文为主）；
//! - `allowed_tools` 存 JSON 文本，空数组 `[]` 表示不限制工具，与人设语义一致；
//! - 布尔一律 `INTEGER 0/1`，时间一律 `TEXT`（RFC3339，字符串字典序即时间序）；
//! - 不建外键：预设被删掉后，会话上仍可能挂着物化人格，那是历史事实，不该级联清空。
//!
//! `idx_agent_presets_name` 与 `UNIQUE(name)` 的隐式索引重复，但列表按 name 升序是
//! 这个功能的主查询，显式留一个同名索引让 `EXPLAIN QUERY PLAN` 一眼能对上。

pub const SQL: &str = r#"
CREATE TABLE IF NOT EXISTS agent_presets (
    id              TEXT PRIMARY KEY,
    name            TEXT NOT NULL UNIQUE,
    description     TEXT,
    system_prompt   TEXT NOT NULL DEFAULT '',
    provider_id     TEXT,
    model_id        TEXT,
    temperature     REAL NOT NULL DEFAULT 0.7,
    top_p           REAL NOT NULL DEFAULT 1.0,
    max_tokens      INTEGER NOT NULL DEFAULT 4096,
    approval        TEXT NOT NULL DEFAULT 'ask',
    allowed_tools   TEXT NOT NULL DEFAULT '[]',
    memory_scope    TEXT NOT NULL DEFAULT 'off',
    time_awareness  INTEGER NOT NULL DEFAULT 1,
    auto_compact    INTEGER NOT NULL DEFAULT 1,
    prompt_template TEXT,
    workspace_dir   TEXT,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_agent_presets_name ON agent_presets(name);
"#;
