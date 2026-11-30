//! 迁移 v10：插件日志表。
//!
//! 0.36.0 之前，插件通过 `host_call("log", {level, message})` 输出的内容只走
//! `tracing`，落进终端的滚动缓冲，宿主进程一退出就没了。于是「这个插件刚才为什么
//! 报错」只能靠复现，用户在页面上看不到任何线索。这里加一张 `plugin_logs`，
//! 让日志**留在库里、能按插件查、能清空**。
//!
//! 三条约定（详见 `docs/features/plugin-logs.md`）：
//!
//! - 只读派生：日志是插件的输出，宿主只追加，不改写也不补写历史；
//! - 按插件裁剪：每个插件最多留 2000 条，写入时在**同一个事务**里裁掉最旧的，
//!   所以这张表不会随插件跑得久而无限长；
//! - 表上不建外键：插件被卸载后，它留下的日志仍然可以查到（用来解释「卸载前它
//!   最后做了什么」），清空由显式接口负责。
//!
//! `session_id` 可空：日志可能来自工具调用（有回合），也可能来自加载期钩子
//! （还没有回合）。没有就写 `NULL`，不编一个假 id。

pub const SQL: &str = r#"
CREATE TABLE IF NOT EXISTS plugin_logs (
    id         TEXT PRIMARY KEY,
    plugin_id  TEXT NOT NULL,
    level      TEXT NOT NULL,
    message    TEXT NOT NULL,
    at         TEXT NOT NULL,
    session_id TEXT
);

CREATE INDEX IF NOT EXISTS idx_plugin_logs_plugin
    ON plugin_logs (plugin_id, at DESC);

CREATE INDEX IF NOT EXISTS idx_plugin_logs_at
    ON plugin_logs (at DESC);
"#;
