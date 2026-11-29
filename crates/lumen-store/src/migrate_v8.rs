//! 迁移 v8：插件能力授权表。
//!
//! 0.32.0 之前，能力确认只发生在安装期（市场条目弹一次），本地目录安装、CLI 安装、
//! 以及「装完改 `plugin.toml` 再重载」都能绕过它。权威点必须落在加载/启用期：
//! 宿主加载插件时把它声明的能力与这里记录的授权集合比对，未授权的风险能力不生效。
//!
//! 两张表：
//!
//! - `plugin_grants`：当前有效的授权，主键 `(plugin_id, capability)` 让重复授予天然幂等；
//! - `plugin_grant_events`：只追加的事件流（`grant` / `revoke` / `auto`），
//!   用于回答「谁在什么时候给它开了网络」。事件不写外键——插件记录会被卸载删掉，
//!   但事件本身的考古价值比一致性更重要；卸载时只清 `plugin_grants`。
//!
//! 两张表都不进 `plugins` 的外键约束，也不改写既有表，升级是纯增量。

pub const SQL: &str = r#"
CREATE TABLE IF NOT EXISTS plugin_grants (
    plugin_id  TEXT NOT NULL,
    capability TEXT NOT NULL,
    granted_at TEXT NOT NULL,
    PRIMARY KEY (plugin_id, capability)
);

CREATE TABLE IF NOT EXISTS plugin_grant_events (
    id         INTEGER PRIMARY KEY,
    plugin_id  TEXT NOT NULL,
    capability TEXT NOT NULL,
    action     TEXT NOT NULL CHECK (action IN ('grant','revoke','auto')),
    at         TEXT NOT NULL,
    note       TEXT
);

CREATE INDEX IF NOT EXISTS idx_plugin_grant_events_plugin
    ON plugin_grant_events (plugin_id, id DESC);

CREATE INDEX IF NOT EXISTS idx_plugin_grant_events_at
    ON plugin_grant_events (at DESC);
"#;
