//! 页面动作一次性令牌（`pa_` 前缀）的存储层：一张 `page_action_tokens` 表。
//!
//! 设计取舍：
//! - 令牌**落库**而不是留在 API 进程的内存 HashMap：120 秒窗口跨进程重启仍然有效，
//!   而「这条已经裁决过」也从内存标记变成 `resolved_at` 这一列的事实——重启不会把 410
//!   变成 400。API 层因此不需要再维护「谁被吃掉过」的旁路表。
//! - 存储层不认识 TTL 与容量上限：`expires_at` 由调用方算好写进来，容量也由调用方
//!   传参（`capacity`）。这样改 TTL 常量不用动迁移，测试也能把容量压到 2 条。
//! - 过期/已裁决的行**不主动删**：只在插入（命中容量上限）时顺手清掉，其余时间让
//!   `expires_at` 索引兜着。GET 不清库，否则「刷新一下列表」就会改变谁的 410。
//! - `resolve_page_action_token` 是 CAS：`WHERE resolved_at IS NULL` 让并发双裁决只有
//!   一个赢家，输家拿到 `false`（API 层据此回 410「已经裁决过」），不会二次执行工具。

use lumen_core::{time, Error, Result};
use rusqlite::{params, OptionalExtension, Row};
use serde_json::Value;

use crate::db::{db_err, from_json, json, Store};

/// 发一条新令牌要写进去的东西。`args` 是动作参数的 JSON 文本，落库前不做校验
/// （API 层已经确认它是对象）。
#[derive(Debug, Clone)]
pub struct NewPageActionToken {
    pub id: String,
    pub plugin_id: String,
    pub page: String,
    pub tool: String,
    pub args: Value,
    pub session_id: Option<String>,
    /// UTC RFC3339 毫秒时间戳，[`lumen_core::time::now_iso`] 的格式。
    pub created_at: String,
    /// 同上；`created_at + TTL`，由调用方算。
    pub expires_at: String,
}

/// 从库里读回来的一条令牌。**不做**过期/裁决过滤：调用方要靠它区分
/// 「没发过」（`None`）、「已裁决」（`resolved_at` 非空）与「过期」（`expires_at` 已过）。
#[derive(Debug, Clone, PartialEq)]
pub struct PageActionToken {
    pub id: String,
    pub plugin_id: String,
    pub page: String,
    pub tool: String,
    pub args: Value,
    pub session_id: Option<String>,
    pub created_at: String,
    pub expires_at: String,
    pub resolved_at: Option<String>,
    pub resolution: Option<String>,
}

impl PageActionToken {
    /// 这条令牌是不是已经过期（按 `expires_at` 与当前墙钟比较）。
    ///
    /// 显式解析成 [`chrono::DateTime<Utc>`] 再比，不做字符串比较：RFC3339 允许
    /// `+00:00` 与 `Z` 两种写法，字符串比大小会得出错误结论。解析失败按「已过期」
    /// 处理——宁可让用户重新触发，也不要拿一条时间戳坏掉的行去执行动作。
    pub fn is_expired(&self) -> bool {
        self.expires_expired_at(chrono::Utc::now())
    }

    fn expires_expired_at(&self, now: chrono::DateTime<chrono::Utc>) -> bool {
        match time::parse_iso(&self.expires_at) {
            Some(expires_at) => expires_at <= now,
            None => true,
        }
    }

    /// 还能被裁决：没被裁决过，且没过期。
    pub fn is_pending(&self) -> bool {
        self.resolved_at.is_none() && !self.is_expired()
    }
}

fn row_to_token(row: &Row<'_>) -> rusqlite::Result<PageActionToken> {
    Ok(PageActionToken {
        id: row.get("id")?,
        plugin_id: row.get("plugin_id")?,
        page: row.get("page")?,
        tool: row.get("tool")?,
        args: from_json(&row.get::<_, String>("args")?),
        session_id: row.get("session_id")?,
        created_at: row.get("created_at")?,
        expires_at: row.get("expires_at")?,
        resolved_at: row.get("resolved_at")?,
        resolution: row.get("resolution")?,
    })
}

impl Store {
    /// 发一条令牌。
    ///
    /// 一个写事务里做三件事，顺序与旧的进程内实现一致：
    /// 1. 先清掉已经过期或已经裁决的行（否则这些死行会一直占着容量）；
    /// 2. 清完还满，就把**最老的一条**挤掉——旧实现就是这么处理的，容量是软上限，
    ///    不因为满了就拒绝发令牌（拒绝会让用户手里的按钮直接报错）；
    /// 3. 插入新行。
    ///
    /// `capacity` 是「未过期且未裁决」的上限，由 API 层传 `PAGE_APPROVAL_MAX`
    /// （测试传小值来验证清理逻辑）。
    pub async fn insert_page_action_token(
        &self,
        token: NewPageActionToken,
        capacity: usize,
    ) -> Result<()> {
        let now = time::now_iso();
        self.call_mut(move |conn| {
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(db_err)?;
            tx.execute(
                "DELETE FROM page_action_tokens WHERE expires_at <= ?1 OR resolved_at IS NOT NULL",
                params![now],
            )
            .map_err(db_err)?;
            let live: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM page_action_tokens WHERE resolved_at IS NULL AND expires_at > ?1",
                    params![now],
                    |row| row.get(0),
                )
                .map_err(db_err)?;
            if live as usize >= capacity {
                tx.execute(
                    "DELETE FROM page_action_tokens WHERE id = (
                        SELECT id FROM page_action_tokens
                        WHERE resolved_at IS NULL AND expires_at > ?1
                        ORDER BY created_at ASC, id ASC
                        LIMIT 1
                    )",
                    params![now],
                )
                .map_err(db_err)?;
            }
            tx.execute(
                "INSERT INTO page_action_tokens
                    (id, plugin_id, page, tool, args, session_id, created_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    token.id,
                    token.plugin_id,
                    token.page,
                    token.tool,
                    json(&token.args),
                    token.session_id,
                    token.created_at,
                    token.expires_at,
                ],
            )
            .map_err(|err| match err {
                rusqlite::Error::SqliteFailure(failure, _)
                    if failure.code == rusqlite::ErrorCode::ConstraintViolation =>
                {
                    Error::conflict(format!("页面动作令牌 id 已存在: {}", token.id))
                }
                other => db_err(other),
            })?;
            tx.commit().map_err(db_err)
        })
        .await
    }

    /// 按 id 读一条令牌，**不**过滤过期与裁决状态。
    ///
    /// 调用方需要自己分辨三种「不能确认」：`None` → 从没发过（400）；`resolved_at`
    /// 非空 → 已经裁决过（410）；`is_expired()` → 过期（410）。
    pub async fn get_page_action_token(&self, id: &str) -> Result<Option<PageActionToken>> {
        let id = id.to_string();
        self.call(move |conn| {
            conn.query_row(
                "SELECT id, plugin_id, page, tool, args, session_id, created_at, expires_at,
                        resolved_at, resolution
                 FROM page_action_tokens WHERE id = ?1",
                params![id],
                row_to_token,
            )
            .optional()
            .map_err(db_err)
        })
        .await
    }

    /// 认领一条令牌（CAS）：只有「还没裁决」的那一次会成功。
    ///
    /// 返回 `true` = 这次裁决赢了；`false` = 别人已经抢先裁决（或这条根本不再是可裁决状态），
    /// 调用方按「已经裁决过」回 410，绝不能再执行一次动作。
    pub async fn resolve_page_action_token(&self, id: &str, resolution: &str) -> Result<bool> {
        let (id, resolution, now) = (id.to_string(), resolution.to_string(), time::now_iso());
        self.call(move |conn| {
            let changed = conn
                .execute(
                    "UPDATE page_action_tokens SET resolved_at = ?2, resolution = ?3
                     WHERE id = ?1 AND resolved_at IS NULL",
                    params![id, now, resolution],
                )
                .map_err(db_err)?;
            Ok(changed > 0)
        })
        .await
    }

    /// 宿主账本与收件箱用的列表：只列**还能裁决**的，最老的在前。
    ///
    /// 排序与旧的内存快照一致：`created_at ASC`，同一毫秒内再按 `id` 兜底，
    /// 保证分页/两次 GET 之间顺序稳定。过期项不在这里出现——界面不该催一条点不动的令牌。
    pub async fn list_page_action_tokens(&self) -> Result<Vec<PageActionToken>> {
        let now = time::now_iso();
        self.call(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, plugin_id, page, tool, args, session_id, created_at, expires_at,
                            resolved_at, resolution
                     FROM page_action_tokens
                     WHERE resolved_at IS NULL AND expires_at > ?1
                     ORDER BY created_at ASC, id ASC",
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map(params![now], row_to_token)
                .map_err(db_err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(db_err)?;
            Ok(rows)
        })
        .await
    }

    /// 只给测试与冒烟用：把一条令牌的 `expires_at` 改到过去，制造「过期」而不用真等 120 秒。
    ///
    /// 返回 `false` 表示库里没这条 id。整张表就这一行是测试专用的写入路径，
    /// 生产代码不需要它（真过期靠时间自己走）。
    #[doc(hidden)]
    pub async fn expire_page_action_token_for_test(&self, id: &str) -> Result<bool> {
        let (id, past) = (id.to_string(), time::now_iso());
        let past = time::parse_iso(&past)
            .map(|at| at - chrono::Duration::seconds(5))
            .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
            .ok_or_else(|| Error::internal("无法生成过去时间戳"))?;
        self.call(move |conn| {
            let changed = conn
                .execute(
                    "UPDATE page_action_tokens SET expires_at = ?2 WHERE id = ?1",
                    params![id, past],
                )
                .map_err(db_err)?;
            Ok(changed > 0)
        })
        .await
    }
}
