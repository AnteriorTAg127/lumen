//! 迁移 v15：页面动作待确认令牌落库（`page_action_tokens`）。
//!
//! 0.75 之前一次性令牌只活在 API 进程的内存 `HashMap` 里：进程一重启，
//! 「还没确认的」和「已经裁决过的」一起消失——前者从 202 变成 400（用户得重新点一次），
//! 后者从 410 变成 400（宿主界面分不清「从没发过」和「已经处理过」）。落库之后二者
//! 都成了数据库里的事实：`resolved_at IS NULL` 是「还能裁决」，非空是「已经裁决」。
//!
//! 列的含义：
//!
//! - `created_at` / `expires_at`：UTC RFC3339 毫秒时间戳（[`lumen_core::time::now_iso`]
//!   的格式）。TTL 由 API 层算好写进来——存储层不认识 TTL。
//! - `args`：动作参数的 JSON 文本，只有确认通过、真正执行时才会被读。
//! - `session_id`：发起这一轮动作的会话，可空（`NULL` 表示不是回合里触发的）。
//! - `resolved_at` / `resolution`：裁决时刻与裁决方式（`allow` / `deny` / `mismatch`）。
//!   `resolution = 'mismatch'` 是旧 `/confirm` 端点特有的「归属不匹配也消耗令牌」。
//!
//! 过期行不在这里删：清理发生在发令牌（容量满）的那条路径上，`expires_at` 的索引
//! 就是给那条 `DELETE ... WHERE expires_at <= ?` 用的。

pub const SQL: &str = r#"
CREATE TABLE IF NOT EXISTS page_action_tokens (
  id TEXT PRIMARY KEY,
  plugin_id TEXT NOT NULL,
  page TEXT NOT NULL,
  tool TEXT NOT NULL,
  args TEXT NOT NULL DEFAULT '{}',
  session_id TEXT,
  created_at TEXT NOT NULL,
  expires_at TEXT NOT NULL,
  resolved_at TEXT,
  resolution TEXT
);
CREATE INDEX IF NOT EXISTS idx_page_action_tokens_expires ON page_action_tokens(expires_at);
"#;
