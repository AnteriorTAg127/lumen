//! 迁移 v9：统一审批日志表。
//!
//! 0.33.0 之前，工具审批只活在 `ApprovalHub` 的内存里（回合结束就没了），
//! 插件能力授权另有 `plugin_grant_events`。于是「谁在什么时候批准/拒绝过什么」
//! 答不上来。这里加一张只追加的 `approval_events`，把两类来源写进同一本账：
//!
//! - `kind='tool'`：工具调用的审批决定，`subject` 是工具名；
//! - `kind='plugin'`：插件能力授权，`subject` 是 `<pluginId>:<capability>`。
//!
//! 旧表 `plugin_grant_events` 保留不动（`GET /api/plugins/{id}/grants/events`
//! 与 e2e 已在用），插件授权只在这里写一条镜像事件，不搬历史数据——
//! 迁移只加表，不改既有表，升级是纯增量。
//!
//! 保留策略：写入后按 id 裁到最近 5000 条（本地单机，日志不该无限长）。
//! 表上不建外键：会话/插件都可能被删，但「当时发生过什么」不该跟着消失。

pub const SQL: &str = r#"
CREATE TABLE IF NOT EXISTS approval_events (
    id         INTEGER PRIMARY KEY,
    kind       TEXT NOT NULL CHECK (kind IN ('tool','plugin')),
    subject    TEXT NOT NULL,
    action     TEXT NOT NULL CHECK (action IN ('allow','deny','always','grant','revoke','auto')),
    actor      TEXT NOT NULL DEFAULT 'user',
    at         TEXT NOT NULL,
    session_id TEXT,
    note       TEXT,
    meta       TEXT
);

CREATE INDEX IF NOT EXISTS idx_approval_events_kind
    ON approval_events (kind, id DESC);

CREATE INDEX IF NOT EXISTS idx_approval_events_session
    ON approval_events (session_id, id DESC);

CREATE INDEX IF NOT EXISTS idx_approval_events_at
    ON approval_events (at DESC);
"#;
