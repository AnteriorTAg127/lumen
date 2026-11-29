//! 迁移 v7：`sync_conflicts` 放开插件状态冲突。
//!
//! v5 建表时 `entity` 只允许会话级实体（`message/block/document/session`），
//! `session_id` 又是 `REFERENCES sessions(id)` 的非空列。插件状态是整台设备的事实，
//! 不属于任何会话，冲突行需要 `entity = 'plugin'` 且 `session_id IS NULL`
//! （读出来还原成空串），所以这里重建一次表：
//!
//! - `entity` 白名单追加 `'plugin'`；
//! - `session_id` 改成可空，仍保留 `REFERENCES sessions(id) ON DELETE CASCADE`，
//!   会话级冲突继续随会话一起删；
//! - 历史行原样搬过去（`id` / 时间戳 / 裁决结果都不动），
//!   索引按新列重建，并补一个 `(entity, resolution)` 索引供「只查插件冲突」这类过滤用。
//!
//! SQLite 改不了 CHECK 约束，只能「建新表 → 拷数据 → 换名」。整个迁移在
//! `schema::migrate` 的 Immediate 事务里跑，中途失败会整体回滚到 v6。

pub const SQL: &str = r#"
CREATE TABLE IF NOT EXISTS sync_conflicts_v7 (
    id          TEXT PRIMARY KEY NOT NULL,
    session_id  TEXT REFERENCES sessions(id) ON DELETE CASCADE,
    entity      TEXT NOT NULL CHECK (entity IN ('message','block','document','session','plugin')),
    entity_id   TEXT NOT NULL,
    local_json  TEXT NOT NULL CHECK (json_valid(local_json)),
    remote_json TEXT NOT NULL CHECK (json_valid(remote_json)),
    resolution  TEXT NOT NULL DEFAULT 'pending'
                CHECK (resolution IN ('pending','local','remote','merged','dismissed')),
    created_at  TEXT NOT NULL,
    resolved_at TEXT
);

INSERT INTO sync_conflicts_v7 (id, session_id, entity, entity_id, local_json, remote_json,
    resolution, created_at, resolved_at)
SELECT id, session_id, entity, entity_id, local_json, remote_json,
    resolution, created_at, resolved_at
FROM sync_conflicts;

DROP TABLE sync_conflicts;
ALTER TABLE sync_conflicts_v7 RENAME TO sync_conflicts;

CREATE INDEX IF NOT EXISTS idx_f_conflicts_pending ON sync_conflicts(session_id, resolution);
CREATE INDEX IF NOT EXISTS idx_f_conflicts_entity ON sync_conflicts(entity, resolution);
"#;
