//! v5 = 里程碑 F：协作与远程。
//! SQL 对应 `docs/features/collaboration.md` §3，可重复执行。

pub const SQL: &str = r#"
CREATE TABLE IF NOT EXISTS devices (
    id           TEXT PRIMARY KEY NOT NULL,
    name         TEXT NOT NULL,
    platform     TEXT NOT NULL DEFAULT '',
    role         TEXT NOT NULL DEFAULT 'peer' CHECK (role IN ('self','peer')),
    secret_hash  TEXT NOT NULL DEFAULT '',
    scopes_json  TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(scopes_json)),
    base_url     TEXT NOT NULL DEFAULT '',
    last_seen_at TEXT,
    revoked_at   TEXT,
    meta         TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(meta)),
    created_at   TEXT NOT NULL,
    updated_at   TEXT NOT NULL,
    CHECK (role != 'self' OR length(id) > 0)
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_f_devices_self ON devices(role) WHERE role = 'self';
CREATE INDEX IF NOT EXISTS idx_f_devices_seen ON devices(last_seen_at DESC);

CREATE TABLE IF NOT EXISTS pairing_codes (
    code        TEXT PRIMARY KEY NOT NULL,
    created_at  TEXT NOT NULL,
    expires_at  TEXT NOT NULL,
    attempts    INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    consumed_at TEXT,
    device_id   TEXT REFERENCES devices(id) ON DELETE SET NULL
);
CREATE INDEX IF NOT EXISTS idx_f_pairing_expiry ON pairing_codes(expires_at);

CREATE TABLE IF NOT EXISTS sync_bundles (
    id         TEXT PRIMARY KEY NOT NULL,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    direction  TEXT NOT NULL CHECK (direction IN ('export','import')),
    peer_id    TEXT REFERENCES devices(id) ON DELETE SET NULL,
    bytes      INTEGER NOT NULL DEFAULT 0 CHECK (bytes >= 0),
    sha256     TEXT NOT NULL DEFAULT '',
    status     TEXT NOT NULL CHECK (status IN ('ready','applied','failed')),
    message    TEXT,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_f_bundles_session ON sync_bundles(session_id, created_at DESC);

CREATE TABLE IF NOT EXISTS sync_conflicts (
    id          TEXT PRIMARY KEY NOT NULL,
    session_id  TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    entity      TEXT NOT NULL CHECK (entity IN ('message','block','document','session')),
    entity_id   TEXT NOT NULL,
    local_json  TEXT NOT NULL CHECK (json_valid(local_json)),
    remote_json TEXT NOT NULL CHECK (json_valid(remote_json)),
    resolution  TEXT NOT NULL DEFAULT 'pending'
                CHECK (resolution IN ('pending','local','remote','merged','dismissed')),
    created_at  TEXT NOT NULL,
    resolved_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_f_conflicts_pending ON sync_conflicts(session_id, resolution);

CREATE TABLE IF NOT EXISTS device_events (
    id          TEXT PRIMARY KEY NOT NULL,
    device_id   TEXT NOT NULL,
    direction   TEXT NOT NULL CHECK (direction IN ('in','out')),
    action      TEXT NOT NULL,
    target      TEXT NOT NULL DEFAULT '',
    status      TEXT NOT NULL CHECK (status IN ('ok','denied','error')),
    detail      TEXT NOT NULL DEFAULT '',
    duration_ms INTEGER NOT NULL DEFAULT 0 CHECK (duration_ms >= 0),
    created_at  TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_f_device_events ON device_events(device_id, created_at DESC);
"#;
