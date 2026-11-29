//! 插件能力的持久化授权闸门（策略层）。
//!
//! 装完插件再改磁盘上的 `plugin.toml` 是绕得过安装期确认的，所以权威点放在**加载期**：
//! 宿主把清单声明的能力与「已授权集合」比对，风险能力未授权就 `status = "blocked"`，
//! wasm 不实例化、工具不注册。
//!
//! 这个模块只放两样东西：
//!
//! - **策略**：哪些能力是风险能力（默认不授予）、哪些是常规能力（首次加载自动授予）。
//!   写死在代码里而不是清单里——让插件自己声明「我不是风险插件」等于没有闸门。
//! - **查询接口**（[`GrantResolver`]）：授权集合从哪来由上层决定。`lumen-plugins`
//!   不该直接读存储：策略要能被服务侧替换与缓存，而本 crate 的职责是「按给定的集合
//!   放行」。默认实现 [`DefaultGrants`] 不落库，只做策略过滤，给测试与旧调用点用
//!   （fail-closed：风险能力即便没有 resolver 也默认不授予）。
//!
//! 完整语义见 `docs/features/plugin-capability-grants.md`。

use async_trait::async_trait;
use lumen_core::models::PluginInfo;
use lumen_core::Result;
use serde::Serialize;

use crate::abi::{Permissions, CAP_HTTP, CAP_KV, CAP_LOG, CAP_TIME};

/// 风险能力：能让数据离开本机，默认**不**授予。
///
/// 目前只有 `http`——它能请求任意地址（含 `127.0.0.1` 与内网）。`kv`/`log`/`time`
/// 都只影响插件自己，归为常规能力。
pub const RISKY_CAPABILITIES: &[&str] = &[CAP_HTTP];

/// 常规能力：首次加载自动授予（并落一条 `auto` 审计记录）。
pub const DEFAULT_CAPABILITIES: &[&str] = &[CAP_LOG, CAP_KV, CAP_TIME];

/// 是不是风险能力。
pub fn is_risky(capability: &str) -> bool {
    RISKY_CAPABILITIES.contains(&capability)
}

/// 是不是「宿主已知 + 默认授予」的常规能力。
pub fn default_granted(capability: &str) -> bool {
    DEFAULT_CAPABILITIES.contains(&capability)
}

/// 把清单里的能力字符串收敛成宿主认识的能力：去重、保序、未知项丢弃。
///
/// 未知能力只 warn 不拒（老清单里写错的 `network` 不该让插件永久 blocked），
/// 但它也不该进入 `pending`——授权一个宿主根本不认识的字符串没有任何效果。
pub fn declared_known(plugin_id: &str, declared: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for cap in declared {
        let cap = cap.trim();
        if cap.is_empty() {
            continue;
        }
        if !Permissions::is_known(cap) {
            tracing::warn!(
                plugin = %plugin_id,
                permission = %cap,
                "plugin.toml 声明了未知能力，宿主不会授予（已知：kv/time/http/log）"
            );
            continue;
        }
        if !out.iter().any(|c| c == cap) {
            out.push(cap.to_string());
        }
    }
    out
}

/// 未授权时的 `last_error` 文案（界面与 CLI 都用它）。
///
/// 单能力时精确等于：`需要授权：http（在「插件」页的能力授权里勾选，或用 `lumen plugin grant netdemo http` 授权）`
pub fn blocked_message(plugin_id: &str, pending: &[String]) -> String {
    let caps = pending.join("、");
    let first = pending.first().map(|s| s.as_str()).unwrap_or_default();
    format!(
        "需要授权：{caps}（在「插件」页的能力授权里勾选，或用 `lumen plugin grant {plugin_id} {first}` 授权）"
    )
}

/// 授权集合的查询口子：给定插件与它声明的能力，返回**现在**被授予的那些。
///
/// 实现方负责落 `auto` 事件（常规能力的隐式授予）与缓存；`lumen-plugins` 只消费结果。
/// 写入也走这里（[`GrantResolver::set_grant`]）：路由层与 CLI 只跟宿主打交道，
/// 不用把「授权存在哪」这件事漏到上层。
#[async_trait]
pub trait GrantResolver: Send + Sync {
    async fn granted(&self, plugin_id: &str, declared: &[String]) -> Result<Vec<String>>;

    /// 授予/撤销一项能力，返回「这次调用有没有真的改变状态」（事件由实现方落）。
    ///
    /// 默认实现拒绝：只读 resolver（如 [`DefaultGrants`]）不该被误当成可写。
    async fn set_grant(
        &self,
        plugin_id: &str,
        capability: &str,
        _grant: bool,
        _note: &str,
    ) -> Result<bool> {
        Err(lumen_core::Error::bad_request(format!(
            "插件 `{plugin_id}` 的能力 `{capability}` 是只读的：当前宿主没有接持久化授权存储"
        )))
    }
}

/// 一个插件的能力授权视图（`GET /api/plugins/{id}/grants` 的载荷）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GrantView {
    pub id: String,
    /// 清单声明过、宿主认识的能力（保序，去重）。
    pub declared: Vec<String>,
    /// 其中已授权的部分（按 `declared` 顺序）。
    pub granted: Vec<String>,
    /// 还没授权的部分——非空就是这个插件被 `blocked` 的原因。
    pub pending: Vec<String>,
}

impl GrantView {
    /// `granted` 里超出 `declared` 的项会被丢掉：给没声明的能力授权没有意义，
    /// 展示成「已授权」只会误导。
    pub fn new(id: String, declared: Vec<String>, granted: Vec<String>) -> Self {
        let granted: Vec<String> = declared
            .iter()
            .filter(|cap| granted.iter().any(|g| g == *cap))
            .cloned()
            .collect();
        let pending: Vec<String> = declared
            .iter()
            .filter(|cap| !granted.iter().any(|g| g == *cap))
            .cloned()
            .collect();
        Self {
            id,
            declared,
            granted,
            pending,
        }
    }

    /// 授权视图是否已经满足加载条件。
    pub fn ready(&self) -> bool {
        self.pending.is_empty()
    }
}

/// 从插件记录里读出「清单声明的宿主已知能力」。
///
/// `PluginInfo.permissions` 是清单的原样 JSON 数组；老记录里可能没有它，
/// 于是回落到 `manifest.permissions`。
pub fn declared_of(plugin: &PluginInfo) -> Vec<String> {
    let read = |value: &serde_json::Value| -> Vec<String> {
        value
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut declared = read(&plugin.permissions);
    if declared.is_empty() {
        if let Some(perms) = plugin.manifest.get("permissions") {
            declared = read(perms);
        }
    }
    declared_known(&plugin.id, &declared)
}

/// 不落库的默认 resolver：只按策略过滤（常规能力授予、风险能力不授予）。
///
/// 给测试与「没有存储的调用点」用。它每次都会把风险能力判成未授权，
/// 所以误用的后果是**少加载**一个插件，而不是悄悄放行。
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultGrants;

#[async_trait]
impl GrantResolver for DefaultGrants {
    async fn granted(&self, _plugin_id: &str, declared: &[String]) -> Result<Vec<String>> {
        Ok(declared
            .iter()
            .filter(|cap| default_granted(cap))
            .cloned()
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risk_and_default_sets_do_not_overlap() {
        assert!(is_risky("http"));
        assert!(!is_risky("kv"));
        assert!(default_granted("kv"));
        assert!(default_granted("log"));
        assert!(default_granted("time"));
        assert!(!default_granted("http"));
        for cap in DEFAULT_CAPABILITIES {
            assert!(!is_risky(cap), "{cap} 不能同时是风险能力与常规能力");
        }
        // 四个已知能力都被分类过，没有漏网的。
        for cap in Permissions::all().as_vec() {
            assert!(
                is_risky(&cap) || default_granted(&cap),
                "{cap} 没有分类：闸门会把它当成永久未授权"
            );
        }
    }

    #[test]
    fn declared_known_filters_unknown_and_dedupes() {
        let declared = vec![
            "kv".to_string(),
            "network".to_string(),
            "kv".to_string(),
            "http".to_string(),
        ];
        assert_eq!(declared_known("netdemo", &declared), vec!["kv", "http"]);
    }

    #[test]
    fn blocked_message_matches_the_documented_text() {
        assert_eq!(
            blocked_message("netdemo", &["http".to_string()]),
            "需要授权：http（在「插件」页的能力授权里勾选，或用 `lumen plugin grant netdemo http` 授权）"
        );
        assert_eq!(
            blocked_message("netdemo", &["http".to_string(), "kv".to_string()]),
            "需要授权：http、kv（在「插件」页的能力授权里勾选，或用 `lumen plugin grant netdemo http` 授权）"
        );
    }

    #[tokio::test]
    async fn default_resolver_grants_routine_and_withholds_risky() {
        let declared = vec!["kv".to_string(), "http".to_string(), "log".to_string()];
        let granted = DefaultGrants.granted("netdemo", &declared).await.unwrap();
        assert_eq!(granted, vec!["kv".to_string(), "log".to_string()]);
    }
}
