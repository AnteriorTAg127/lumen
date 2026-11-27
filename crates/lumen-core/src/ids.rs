use uuid::Uuid;

/// 生成短 UUID（无连字符）作为实体主键。
pub fn new_id() -> String {
    Uuid::new_v4().simple().to_string()
}

/// 生成带前缀的可读 ID，例如 `sess_ab12...`。
pub fn prefixed(prefix: &str) -> String {
    format!("{}_{}", prefix, Uuid::new_v4().simple())
}

/// 会话内消息引用展示名：seq=12 -> `m00012`。
pub fn message_ref(seq: i64) -> String {
    format!("m{:05}", seq)
}
