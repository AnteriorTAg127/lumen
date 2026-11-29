//! 插件状态打包：导出 / 导入「启用状态 + 配置」。
//!
//! 借鉴 DSH 的「补丁行 + 可回滚」：一份 bundle 就是一组可复核的声明，
//! 导入时逐条对齐已安装插件，不认识的 id 一律跳过而不是半装。
//!
//! 密钥类配置默认不导出：导出时把它们记进 `redacted`，导入时保留本机原值。

use std::path::Path;

use serde_json::{json, Map, Value};

use lumen_core::models::PluginInfo;
use lumen_core::{Error, Result};

use crate::host::PluginHost;
use crate::manifest::{load_values, save_values, PluginManifest};

/// bundle 的格式标识，导入时严格比对。
pub const FORMAT: &str = "lumen-plugins/1";

/// 导出结果。
pub fn export(host: &PluginHost, plugins: &[PluginInfo], include_secrets: bool) -> Result<Value> {
    let data_dir = &host.config().data_dir;
    let mut items = Vec::new();
    for plugin in plugins {
        let dir = Path::new(&plugin.path);
        let manifest = PluginManifest::from_dir(dir).ok();
        let values = load_values(data_dir, &plugin.id).unwrap_or_else(|_| json!({}));
        let (values, redacted) = match &manifest {
            Some(manifest) => redact_values(manifest, values, include_secrets),
            None => (values, Vec::new()),
        };
        items.push(json!({
            "id": plugin.id,
            "version": plugin.version,
            "enabled": plugin.enabled,
            "minLumen": manifest.as_ref().and_then(|m| m.min_lumen.clone()),
            "config": values,
            "redacted": redacted,
        }));
    }
    Ok(json!({
        "format": FORMAT,
        "exportedAt": lumen_core::time::now_iso(),
        "lumen": env!("CARGO_PKG_VERSION"),
        "plugins": items,
    }))
}

/// 一条导入动作的结果。
#[derive(Debug, Clone, Default)]
pub struct Applied {
    pub id: String,
    pub enabled: Option<bool>,
    pub config_keys: Vec<String>,
}

/// 导入报告。
#[derive(Debug, Clone, Default)]
pub struct Report {
    pub applied: Vec<Applied>,
    pub skipped: Vec<(String, String)>,
    pub dry_run: bool,
}

impl Report {
    pub fn to_json(&self) -> Value {
        json!({
            "dryRun": self.dry_run,
            "applied": self.applied.iter().map(|a| json!({
                "id": a.id,
                "enabled": a.enabled,
                "configKeys": a.config_keys,
            })).collect::<Vec<_>>(),
            "skipped": self.skipped.iter().map(|(id, reason)| json!({
                "id": id,
                "reason": reason,
            })).collect::<Vec<_>>(),
        })
    }
}

/// 导入：只对齐已安装插件；`dry_run` 时只报告会发生什么。
pub async fn import(host: &PluginHost, bundle: &Value, dry_run: bool) -> Result<Report> {
    let format = bundle.get("format").and_then(Value::as_str).unwrap_or("");
    if format != FORMAT {
        return Err(Error::bad_request(format!(
            "不认识的 bundle 格式 `{format}`；期望 `{FORMAT}`"
        )));
    }
    let entries = bundle
        .get("plugins")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::bad_request("bundle 缺少 plugins 数组"))?;
    let installed = host.list().await?;
    let data_dir = host.config().data_dir.clone();
    let mut report = Report {
        dry_run,
        ..Report::default()
    };

    for entry in entries {
        let id = entry.get("id").and_then(Value::as_str).unwrap_or("").trim();
        if id.is_empty() {
            report
                .skipped
                .push((String::new(), "条目缺少 id".to_string()));
            continue;
        }
        let Some(plugin) = installed.iter().find(|p| p.id == id) else {
            report
                .skipped
                .push((id.to_string(), "本机没有安装这个插件".to_string()));
            continue;
        };
        let want = entry.get("version").and_then(Value::as_str);
        if let Some(want) = want {
            if want != plugin.version {
                report.skipped.push((
                    id.to_string(),
                    format!("版本不一致：bundle 是 {want}，本机是 {}", plugin.version),
                ));
                continue;
            }
        }
        let dir = Path::new(&plugin.path);
        let Ok(manifest) = PluginManifest::from_dir(dir) else {
            report
                .skipped
                .push((id.to_string(), "清单不可读".to_string()));
            continue;
        };

        let mut applied = Applied {
            id: id.to_string(),
            ..Applied::default()
        };
        let enabled = entry.get("enabled").and_then(Value::as_bool);
        if let Some(enabled) = enabled {
            if enabled != plugin.enabled {
                if !dry_run {
                    host.set_enabled(id, enabled).await?;
                }
                applied.enabled = Some(enabled);
            }
        }

        let incoming = entry
            .get("config")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let current = load_values(&data_dir, id).unwrap_or_else(|_| json!({}));
        let merged = merge_values(&manifest, current, &incoming);
        let changed: Vec<String> = incoming.keys().cloned().collect();
        if !changed.is_empty() {
            if !dry_run {
                save_values(&data_dir, &manifest, &merged)?;
            }
            applied.config_keys = changed;
        }

        if applied.enabled.is_some() || !applied.config_keys.is_empty() {
            report.applied.push(applied);
        }
    }
    Ok(report)
}

/// 导出时按清单把密钥字段挖掉（除非显式要求）。
fn redact_values(
    manifest: &PluginManifest,
    values: Value,
    include_secrets: bool,
) -> (Value, Vec<String>) {
    if include_secrets {
        return (values, Vec::new());
    }
    let Some(object) = values.as_object() else {
        return (values, Vec::new());
    };
    let secrets: Vec<&str> = manifest
        .config
        .iter()
        .filter(|field| field.secret)
        .map(|field| field.key.as_str())
        .collect();
    let mut kept = Map::new();
    let mut redacted = Vec::new();
    for (key, value) in object {
        if secrets.contains(&key.as_str()) {
            redacted.push(key.clone());
        } else {
            kept.insert(key.clone(), value.clone());
        }
    }
    (Value::Object(kept), redacted)
}

/// 把 bundle 里的配置并进本机取值：未提到的键保留原值，提错的键交给清单校验。
fn merge_values(manifest: &PluginManifest, current: Value, incoming: &Map<String, Value>) -> Value {
    let mut merged = current.as_object().cloned().unwrap_or_default();
    for (key, value) in incoming {
        merged.insert(key.clone(), value.clone());
    }
    let merged = Value::Object(merged);
    // 交给 save_values 做类型与未知键校验；这里只负责合并，校验失败由调用方冒泡。
    let _ = manifest;
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::PluginConfigField;

    fn manifest_with_secret() -> PluginManifest {
        let mut manifest: PluginManifest = serde_json::from_value(json!({
            "id": "demo",
            "name": "演示",
            "version": "0.1.0",
            "wasm": "demo.wasm",
        }))
        .unwrap();
        manifest.config = vec![PluginConfigField {
            key: "api_key".into(),
            kind: "string".into(),
            label: None,
            description: None,
            default: json!(""),
            options: Vec::new(),
            secret: true,
        }];
        manifest
    }

    #[test]
    fn secrets_are_redacted_by_default() {
        let manifest = manifest_with_secret();
        let values = json!({"api_key": "sk-1", "mode": "fast"});
        let (kept, redacted) = redact_values(&manifest, values, false);
        assert_eq!(kept, json!({"mode": "fast"}));
        assert_eq!(redacted, vec!["api_key".to_string()]);

        let (full, redacted) = redact_values(&manifest, json!({"api_key": "sk-1"}), true);
        assert_eq!(full, json!({"api_key": "sk-1"}));
        assert!(redacted.is_empty());
    }

    #[test]
    fn merge_keeps_untouched_keys() {
        let manifest = manifest_with_secret();
        let current = json!({"api_key": "sk-local", "mode": "fast"});
        let incoming = Map::from_iter([("mode".to_string(), json!("thorough"))]);
        let merged = merge_values(&manifest, current, &incoming);
        assert_eq!(merged, json!({"api_key": "sk-local", "mode": "thorough"}));
    }
}
