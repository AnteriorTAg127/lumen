//! 诊断包：`GET /api/diagnostics`，一次拿到排查问题需要的全部信息。
//!
//! 形状（顶层键）：
//!
//! ```text
//! generatedAt  lumen{version,dataDir,uptimeSecs,platform,arch}
//! counts{sessions,messages,memory,documents,plugins,skills,providers,…}
//! settings([`AppSettings`] 脱敏副本)   providers[]   plugins[]   grants[]
//! audit{total,byAction}   stats{days,rows}   limits{maxBundleBytes,truncated,degraded}
//! ```
//!
//! 三条硬规则（`tests/diagnostics.rs` 逐条钉住）：
//!
//! 1. **密钥一律 `"••••"`**：提供商 `apiKey`、插件 `[[config]] secret = true` 的值、以及
//!    任何键名带 `key` / `token` / `secret` / `password` / `authorization` 的字段；
//!    值长得像密钥（`sk-…`、`ghp_…` 这类前缀）的字符串也一起抹掉，再加一层兜底。
//! 2. **`baseUrl` 保留**（排查要用），但 `?token=…` / `?api_key=…` 这类 query 参数被摘掉，
//!    `user:pass@host` 里的口令也被摘掉。
//! 3. **路径只留最后一段**：`/home/x/.local/share/lumen` → `lumen`；绝对路径的清单仓库同理。
//!    错误原文（`lastError`）不进包，只保留「有没有」——原文常带路径与消息片段。
//!
//! 另外：**消息正文一条都不进包**，只给计数。
//!
//! 体积超过 [`MAX_BUNDLE_BYTES`] 时按固定顺序降级（台账行 → 200 行、插件钩子 → 数量、
//! 台账行 → 0），实际用到的档位写在 `limits.degraded` 里，绝不静默截断。

use std::path::Path;
use std::sync::Arc;

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use lumen_core::models::{PluginInfo, Provider};
use lumen_plugins::PluginManifest;
use lumen_store::{AuditFilter, DailyStats, SkillStore};
use serde_json::{json, Value};

use crate::error::IntoApi;
use crate::{plugins_bridge, ApiResult, AppState, VERSION};

/// 诊断包序列化后的上限（2 MiB）：再大就不适合当附件发出去了。
const MAX_BUNDLE_BYTES: usize = 2 * 1024 * 1024;
/// 台账窗口天数（与前端「近 7 天」一致）。
const STATS_DAYS: i64 = 7;
/// 降级档①：台账行只留最近多少行。
const STATS_ROWS_KEPT: usize = 200;
/// 脱敏占位符；与前端表单回显同一串字符（`^•{4,}` 会被当成「没改」）。
const MASK: &str = "••••";
/// 键名里出现这些片段就整值脱敏（大小写不敏感）。
const SENSITIVE_PARTS: [&str; 9] = [
    "key",
    "token",
    "secret",
    "password",
    "passwd",
    "credential",
    "authorization",
    "cookie",
    "signature",
];
/// 值本身像密钥时也抹掉：常见提供商 / 代码托管的 key 前缀。
const SECRET_PREFIXES: [&str; 7] = [
    "sk-", "sk_live_", "sk_test_", "ghp_", "gho_", "xoxb-", "xoxp-",
];

/// 受保护路由：`/diagnostics` 需要令牌，且只读。
pub(crate) fn router() -> Router<Arc<AppState>> {
    Router::new().route("/diagnostics", get(bundle))
}

async fn bundle(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let counters = state.store.diagnostics_counters().await?;
    let providers = state.store.list_providers().await?;
    let plugins = plugins_bridge::list(&state.plugins).await.api()?;
    let settings = state.store.app_settings().await?;
    let rollup = state.store.audit_rollup(AuditFilter::new(1)).await?;
    let stats = state
        .store
        .list_plugin_stats_daily(STATS_DAYS, None)
        .await?;
    let skills = SkillStore::new(state.config.data_dir.join("skills"))
        .list()
        .map(|items| items.len())
        .unwrap_or(0);

    let mut grants = Vec::with_capacity(plugins.len());
    let mut plugin_rows = Vec::with_capacity(plugins.len());
    for plugin in &plugins {
        let view = state.plugins.grant_view(plugin).await;
        for capability in &view.declared {
            grants.push(json!({
                "pluginId": view.id,
                "capability": capability,
                "granted": view.granted.iter().any(|item| item == capability),
            }));
        }
        plugin_rows.push(plugin_row(&state, plugin).await);
    }

    let enabled_plugins = plugins.iter().filter(|plugin| plugin.enabled).count();
    let servers = state.mcp.statuses();
    let connected = servers
        .iter()
        .filter(|server| matches!(server.status, lumen_mcp::Status::Connected))
        .count();
    let db = state.config.db_path();
    let file_size =
        |path: &Path| -> u64 { std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0) };

    let bundle = json!({
        "generatedAt": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "lumen": {
            "version": VERSION,
            // 路径只留最后一段：包可能被贴进工单，别把用户名带出去。
            "dataDir": tail(&state.config.data_dir.to_string_lossy()),
            "uptimeSecs": state.uptime_secs(),
            "platform": platform(),
            "arch": std::env::consts::ARCH,
        },
        "counts": {
            "sessions": counters.sessions,
            "messages": counters.messages,
            // `memory` 是诊断包口径（记忆条数），`memories` 保留给老客户端。
            "memory": counters.memories,
            "memories": counters.memories,
            "documents": counters.documents,
            "plugins": plugins.len(),
            "skills": skills,
            "providers": providers.len(),
            "contextBlocks": counters.context_blocks,
            "chunks": counters.chunks,
            "embeddings": counters.embeddings,
            "traces": counters.traces,
            "tracesRunning": counters.traces_running,
            "attemptsOpen": counters.attempts_open,
            "jobsPending": counters.jobs_pending,
            "healthOpen": counters.health_open,
            "schemaVersion": counters.schema_version,
        },
        "settings": sanitized(&settings),
        "providers": providers.iter().map(provider_row).collect::<Vec<_>>(),
        "plugins": plugin_rows,
        "grants": grants,
        "audit": {
            "total": rollup.totals.total,
            "byAction": {
                "allow": rollup.totals.allow,
                "deny": rollup.totals.deny,
                "always": rollup.totals.always,
                "grant": rollup.totals.grant,
                "revoke": rollup.totals.revoke,
                "auto": rollup.totals.auto,
            },
        },
        "stats": {
            "days": STATS_DAYS,
            "rows": stats.iter().map(stats_row).collect::<Vec<_>>(),
        },
        // —— 以下三块是旧诊断端点（实例健康）的原样字段，smoke.sh / bench.sh 在读。
        "storage": {
            "dataDir": tail(&state.config.data_dir.to_string_lossy()),
            "dbBytes": file_size(&db),
            "walBytes": file_size(Path::new(&format!("{}-wal", db.display()))),
            "shmBytes": file_size(Path::new(&format!("{}-shm", db.display()))),
            "dataDirBytes": dir_size(&state.config.data_dir),
        },
        "integrations": {
            "tools": state.agent.registry.len(),
            "plugins": plugins.len(),
            "pluginsEnabled": enabled_plugins,
            "mcpServers": servers.len(),
            "mcpConnected": connected,
            "pendingApprovals": state.agent.approvals.pending().len(),
        },
        "process": {
            "residentBytes": resident_bytes(),
            "threads": thread_count(),
        },
    });

    Ok(Json(enforce_budget(bundle)))
}

/// 提供商：`apiKey` / `headers` 一概不进包（`headers` 里常有一条 `Authorization`）。
fn provider_row(provider: &Provider) -> Value {
    json!({
        "id": provider.id,
        "name": provider.name,
        "kind": provider.kind,
        "baseUrl": url_without_secrets(&provider.base_url),
        "enabled": provider.enabled,
        "models": provider.models.len(),
    })
}

/// 插件：只给「是什么、能不能用、要了什么、崩没崩」，不给安装路径与错误原文。
async fn plugin_row(state: &AppState, plugin: &PluginInfo) -> Value {
    let dir = state.config.plugins_dir.join(&plugin.id);
    let manifest = PluginManifest::from_dir(&dir).ok();
    let hooks: Vec<Value> = manifest
        .as_ref()
        .map(|item| item.hooks.iter().map(|hook| json!(hook.name)).collect())
        .unwrap_or_default();
    json!({
        "id": plugin.id,
        "name": plugin.name,
        "version": plugin.version,
        "status": plugin.status,
        "enabled": plugin.enabled,
        "permissions": sanitized(&plugin.permissions),
        "config": plugin_config(state, plugin, manifest.as_ref()),
        "tools": plugin.tools.len(),
        "hooks": hooks,
        "warnings": plugin.warnings.len(),
        // 原文可能带路径与消息片段：只回答「有没有」。
        "lastError": plugin.last_error.is_some(),
    })
}

/// 插件配置值：声明了 `secret = true` 的字段一律 `"••••"`，其余按键名/值形状再筛一遍。
fn plugin_config(
    state: &AppState,
    plugin: &PluginInfo,
    manifest: Option<&PluginManifest>,
) -> Value {
    let Ok(stored) = lumen_plugins::manifest::load_values(&state.config.data_dir, &plugin.id)
    else {
        return json!({});
    };
    let Some(fields) = stored.as_object() else {
        return json!({});
    };
    let mut out = serde_json::Map::with_capacity(fields.len());
    for (key, value) in fields {
        let declared_secret = manifest.is_some_and(|item| {
            item.config
                .iter()
                .any(|field| field.key == *key && field.secret)
        });
        out.insert(
            key.clone(),
            if declared_secret {
                json!(MASK)
            } else {
                sanitized(value)
            },
        );
    }
    Value::Object(out)
}

/// 台账行：`lastError` 换成 `hasError`（原文可能带路径），平均值分母与
/// `GET /api/plugins/stats/history` 同口径（调用 + 钩子）。
fn stats_row(stats: &DailyStats) -> Value {
    let runs = stats.calls + stats.hook_runs;
    let avg_ms = if runs > 0 {
        millis(stats.total_micros / runs)
    } else {
        0.0
    };
    json!({
        "pluginId": stats.plugin_id,
        "day": stats.day,
        "calls": stats.calls,
        "failures": stats.failures,
        "hookRuns": stats.hook_runs,
        "hookDenials": stats.hook_denials,
        "timeouts": stats.timeouts,
        "avgMs": avg_ms,
        "maxMs": millis(stats.max_micros),
        "hasError": stats.last_error.is_some(),
        "updatedAt": stats.updated_at,
    })
}

/// 微秒 → 毫秒，两位小数（与 `routes::plugin_stats` 同口径）。
fn millis(micros: i64) -> f64 {
    let value = micros.max(0) as f64 / 1000.0;
    (value * 100.0).round() / 100.0
}

// ---------- 体积预算 ----------

/// 超过上限就按固定顺序降级，并把用到的档位写进 `limits`。
fn enforce_budget(mut bundle: Value) -> Value {
    let mut degraded: Vec<&str> = Vec::new();
    if size(&bundle) > MAX_BUNDLE_BYTES {
        // ① 台账行留最近 200 行（数组按 day 升序，砍头就是留最近）。
        if let Some(rows) = bundle
            .pointer_mut("/stats/rows")
            .and_then(Value::as_array_mut)
        {
            let drop = rows.len().saturating_sub(STATS_ROWS_KEPT);
            rows.drain(..drop);
        }
        degraded.push("stats.rows=200");
    }
    if size(&bundle) > MAX_BUNDLE_BYTES {
        // ② 插件钩子只留数量（`tools` 在基础形状里本来就是数量）。
        if let Some(rows) = bundle.get_mut("plugins").and_then(Value::as_array_mut) {
            for row in rows {
                if let Some(hooks) = row.get_mut("hooks").and_then(Value::as_array_mut) {
                    *hooks = vec![json!(hooks.len())];
                }
            }
        }
        degraded.push("plugins.hooks=count");
    }
    if size(&bundle) > MAX_BUNDLE_BYTES {
        // ③ 还超就整块丢台账：宁可少数据，也不发一个超限的包。
        bundle["stats"]["rows"] = json!([]);
        degraded.push("stats.rows=0");
    }
    bundle["limits"] = json!({
        "maxBundleBytes": MAX_BUNDLE_BYTES,
        "truncated": !degraded.is_empty(),
        "degraded": degraded,
    });
    bundle
}

fn size(value: &Value) -> usize {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .unwrap_or(0)
}

// ---------- 脱敏 ----------

/// 键名敏感 → 整值 `"••••"`（数组按长度给同样多的占位，形状别丢）。
fn mask_field(value: &Value) -> Value {
    match value {
        Value::Array(items) if !items.is_empty() => {
            Value::Array(items.iter().map(|_| json!(MASK)).collect())
        }
        Value::Array(_) => Value::Array(Vec::new()),
        _ => json!(MASK),
    }
}

fn sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    SENSITIVE_PARTS.iter().any(|part| lower.contains(part))
}

fn looks_like_secret(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && SECRET_PREFIXES
            .iter()
            .any(|prefix| trimmed.starts_with(prefix))
}

/// 递归脱敏：键 → 值。
fn sanitize(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                if sensitive_key(key) {
                    *item = mask_field(item);
                } else {
                    sanitize(item);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(sanitize),
        Value::String(text) => *text = scrub_text(text),
        _ => {}
    }
}

fn sanitized<T: serde::Serialize>(value: &T) -> Value {
    let mut value = serde_json::to_value(value).unwrap_or(Value::Null);
    sanitize(&mut value);
    value
}

/// 字符串字段：像密钥就抹掉，是 URL 就摘口令参数，是绝对路径就只留最后一段。
fn scrub_text(text: &str) -> String {
    if looks_like_secret(text) {
        return MASK.to_string();
    }
    if text.contains("://") {
        return url_without_secrets(text);
    }
    if is_absolute_path(text) {
        return tail(text);
    }
    text.to_string()
}

/// `https://user:pass@host/v1?token=abc` → `https://host/v1`。
fn url_without_secrets(raw: &str) -> String {
    let (head, fragment) = match raw.split_once('#') {
        Some((head, fragment)) => (head, Some(fragment)),
        None => (raw, None),
    };
    let (base, query) = match head.split_once('?') {
        Some((base, query)) => (base, Some(query)),
        None => (head, None),
    };
    let mut out = strip_userinfo(base);
    if let Some(query) = query {
        // 只摘口令类参数，其余原样保留：排查时 `?api-version=` 之类还有用。
        let kept: Vec<&str> = query
            .split('&')
            .filter(|pair| {
                let name = pair.split('=').next().unwrap_or_default();
                !pair.is_empty() && !sensitive_key(name)
            })
            .collect();
        if !kept.is_empty() {
            out.push('?');
            out.push_str(&kept.join("&"));
        }
    }
    if let Some(fragment) = fragment {
        out.push('#');
        out.push_str(fragment);
    }
    out
}

fn strip_userinfo(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let (authority, tail) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    format!("{scheme}://{host}{tail}")
}

fn is_absolute_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    text.starts_with('/')
        || (bytes.len() > 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/'))
}

/// 路径的最后一段：`/home/x/.local/share/lumen` → `lumen`。
fn tail(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    match trimmed.rsplit(['/', '\\']).find(|part| !part.is_empty()) {
        Some(part) => part.to_string(),
        None => "/".to_string(),
    }
}

fn platform() -> &'static str {
    // `std::env::consts::OS` 已经是 `linux / windows / macos`；别的平台照原样，
    // 不谎报成这三者之一。
    std::env::consts::OS
}

// ---------- 进程与存储体积 ----------

fn dir_size(root: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                total += meta.len();
            }
        }
    }
    total
}

#[cfg(target_os = "linux")]
fn resident_bytes() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/statm").ok()?;
    let rss_pages: u64 = text.split_whitespace().nth(1)?.parse().ok()?;
    Some(rss_pages * 4096)
}

#[cfg(not(target_os = "linux"))]
fn resident_bytes() -> Option<u64> {
    None
}

#[cfg(target_os = "linux")]
fn thread_count() -> Option<usize> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    text.lines()
        .find_map(|line| line.strip_prefix("Threads:"))
        .and_then(|value| value.trim().parse().ok())
}

#[cfg(not(target_os = "linux"))]
fn thread_count() -> Option<usize> {
    None
}
