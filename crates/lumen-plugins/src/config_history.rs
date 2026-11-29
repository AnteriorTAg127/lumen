//! 插件配置的历史快照与回滚：改错了要能退回去（借鉴 DSH「补丁行可回滚」）。
//!
//! 落盘位置：`<data>/plugin-config/history/<plugin-id>/<UTC 紧凑时间>-<6 hex>.json`，
//! 内容 `{"savedAt": "...", "values": {...}}`，权限 600。
//!
//! 两件事只在这里做：
//!
//! 1. **留痕**：[`crate::manifest::save_values`] 成功写入新值、且与上一次不同时追加一份快照；
//!    值没变不记。接入点放在 `save_values` 内部，所以 API / CLI / 导入 / 设备同步全都自动有历史。
//! 2. **裁剪**：每个插件最多 [`MAX_VERSIONS`] 份，超出按时间删最旧。
//!
//! 快照里的密钥是**原值**——回滚需要把它写回去；对外接口负责掩码成 `••••`。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};

use chrono::{SecondsFormat, TimeZone, Utc};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use lumen_core::{Error, Result};

use crate::manifest::{config_dir, PluginManifest};

/// 每个插件最多保留多少份快照。
pub const MAX_VERSIONS: usize = 20;

/// 历史文件名的最大长度（时间 20 + 短横 + 6 hex + `.json`，留足余量）。
const MAX_FILE_NAME_LEN: usize = 64;

/// 历史版本的一行：什么时候存的、文件名、当时的键、相对上一版变了哪些键。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigVersion {
    /// RFC3339（毫秒精度、UTC）保存时间。
    pub saved_at: String,
    /// 快照文件名，回滚时原样传回。
    pub file: String,
    /// 这一版里的所有配置键（字典序）。
    pub keys: Vec<String>,
    /// 与上一版（更旧的那份）相比值有变化的键；首版是全部键。
    pub changed: Vec<String>,
}

/// 历史目录：`<data>/plugin-config/history/<plugin-id>`。
pub fn history_dir(data_dir: &Path, plugin_id: &str) -> PathBuf {
    config_dir(data_dir).join("history").join(plugin_id)
}

/// 列出某个插件的历史版本，新 → 旧。
pub fn list_versions(data_dir: &Path, plugin_id: &str) -> Result<Vec<ConfigVersion>> {
    let dir = history_dir(data_dir, plugin_id);
    let mut names = snapshot_names(&dir)?;
    names.reverse(); // 文件名前缀是固定宽度的 UTC 时间，倒序即新 → 旧

    let mut snapshots: Vec<Snapshot> = Vec::new();
    for file in names {
        let text = match std::fs::read_to_string(dir.join(&file)) {
            Ok(text) => text,
            Err(err) => {
                tracing::warn!(plugin = plugin_id, file = %file, %err, "跳过读不出的配置快照");
                continue;
            }
        };
        match parse_snapshot(&text) {
            Some((saved_at, values)) => snapshots.push(Snapshot {
                saved_at,
                file,
                values,
            }),
            None => tracing::warn!(plugin = plugin_id, file = %file, "跳过解析不了的配置快照"),
        }
    }

    let mut versions = Vec::with_capacity(snapshots.len());
    for index in 0..snapshots.len() {
        let keys = sorted_keys(&snapshots[index].values);
        let changed = match snapshots.get(index + 1) {
            Some(older) => diff_keys(&snapshots[index].values, &older.values),
            // 首版没有上一版可比较：整体都算变化
            None => keys.clone(),
        };
        versions.push(ConfigVersion {
            saved_at: snapshots[index].saved_at.clone(),
            file: snapshots[index].file.clone(),
            keys,
            changed,
        });
    }
    Ok(versions)
}

/// 读一份历史快照，返回 `{"savedAt": "...", "values": {...}}`。
///
/// `file` 必须是 [`list_versions`] 里出现过的文件名；带路径分隔符或 `..`
/// 的一律 400，避免 `../x.json` 这类穿越。
pub fn read_version(data_dir: &Path, plugin_id: &str, file: &str) -> Result<Value> {
    let file = file.trim();
    if !is_version_file(file) {
        return Err(Error::bad_request(format!("非法的历史版本文件名 `{file}`")));
    }
    let known = list_versions(data_dir, plugin_id)?;
    if !known.iter().any(|version| version.file == file) {
        return Err(Error::bad_request(format!(
            "插件 `{plugin_id}` 没有历史版本 `{file}`"
        )));
    }
    let text = std::fs::read_to_string(history_dir(data_dir, plugin_id).join(file))?;
    let (saved_at, values) = parse_snapshot(&text)
        .ok_or_else(|| Error::bad_request(format!("历史版本 `{file}` 内容不可解析")))?;
    Ok(json!({ "savedAt": saved_at, "values": values }))
}

/// 回滚到某一版：读旧值 → 按当前清单校验 → 写回 → 再记一条快照。
///
/// 返回 `(合并默认值后的新取值, 这次写盘产生的快照 savedAt)`。若旧值与当前完全一致
/// （`save_values` 不会记新快照），`savedAt` 是现存最新那版的时间。
pub fn rollback(
    data_dir: &Path,
    manifest: &PluginManifest,
    plugin_id: &str,
    file: &str,
) -> Result<(Value, String)> {
    if manifest.id != plugin_id {
        return Err(Error::bad_request(format!(
            "插件 id 不匹配：清单是 `{}`，请求是 `{plugin_id}`",
            manifest.id
        )));
    }
    let snapshot = read_version(data_dir, plugin_id, file)?;
    let target_saved_at = snapshot
        .get("savedAt")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let values = snapshot.get("values").cloned().unwrap_or_else(|| json!({}));
    let object = values
        .as_object()
        .ok_or_else(|| Error::bad_request(format!("历史版本 `{file}` 的 `values` 不是对象")))?;
    for field in &manifest.config {
        if let Some(value) = object.get(&field.key) {
            field.check(value)?;
        }
    }

    let (merged, saved_at) =
        crate::manifest::save_values_with_snapshot(data_dir, manifest, &values)?;
    let saved_at = match saved_at {
        Some(saved_at) => saved_at,
        None => list_versions(data_dir, plugin_id)?
            .first()
            .map(|version| version.saved_at.clone())
            .unwrap_or(target_saved_at),
    };
    Ok((merged, saved_at))
}

/// 记一份快照（由 `save_values` 在写盘成功后调用），返回 `savedAt`。
pub(crate) fn record_snapshot(data_dir: &Path, plugin_id: &str, values: &Value) -> Result<String> {
    let dir = history_dir(data_dir, plugin_id);
    std::fs::create_dir_all(&dir)?;
    let millis = next_millis();
    let saved_at = time_text(millis);
    let file = format!("{}-{}.json", compact_time(millis), random_hex(3));
    let temp = dir.join(format!(".{file}.tmp"));
    let body = serde_json::to_vec_pretty(&json!({ "savedAt": saved_at, "values": values }))?;
    write_private(&temp, &body)?;
    std::fs::rename(&temp, dir.join(&file))?;
    trim(&dir)?;
    Ok(saved_at)
}

/// 进程内单调递增的毫秒时间：同一毫秒内连写多份也能排先后（文件名排序 = 时间序）。
static LAST_MILLIS: AtomicI64 = AtomicI64::new(0);

fn next_millis() -> i64 {
    let mut previous = LAST_MILLIS.load(Ordering::Relaxed);
    loop {
        let candidate = Utc::now().timestamp_millis().max(previous + 1);
        match LAST_MILLIS.compare_exchange_weak(
            previous,
            candidate,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => return candidate,
            Err(actual) => previous = actual,
        }
    }
}

fn time_text(millis: i64) -> String {
    Utc.timestamp_millis_opt(millis)
        .single()
        .unwrap_or_else(Utc::now)
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn compact_time(millis: i64) -> String {
    Utc.timestamp_millis_opt(millis)
        .single()
        .unwrap_or_else(Utc::now)
        .format("%Y%m%dT%H%M%S%3fZ")
        .to_string()
}

fn random_hex(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    OsRng.fill_bytes(&mut buffer);
    buffer.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 文件名只允许时间/hex 那套字符，且必须以 `.json` 结尾、不以 `.` 开头。
fn is_version_file(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_FILE_NAME_LEN
        && name.ends_with(".json")
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

/// 目录里的快照文件名，按文件名升序（即旧 → 新）。
fn snapshot_names(dir: &Path) -> Result<Vec<String>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err.into()),
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_version_file(&name) {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

fn trim(dir: &Path) -> Result<()> {
    let mut names = snapshot_names(dir)?;
    while names.len() > MAX_VERSIONS {
        let oldest = names.remove(0);
        if let Err(err) = std::fs::remove_file(dir.join(&oldest)) {
            tracing::warn!(file = %oldest, %err, "删除过旧的配置快照失败");
        }
    }
    Ok(())
}

fn parse_snapshot(text: &str) -> Option<(String, Value)> {
    let parsed: Value = serde_json::from_str(text).ok()?;
    let saved_at = parsed.get("savedAt")?.as_str()?.to_string();
    let values = parsed.get("values")?.as_object()?.clone();
    Some((saved_at, Value::Object(values)))
}

fn write_private(path: &Path, body: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(body)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    Ok(())
}

fn sorted_keys(values: &Value) -> Vec<String> {
    let mut keys: Vec<String> = values
        .as_object()
        .map(|map| map.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();
    keys
}

fn diff_keys(newer: &Value, older: &Value) -> Vec<String> {
    let mut keys = sorted_keys(newer);
    for key in sorted_keys(older) {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys.sort();
    keys.retain(|key| newer.get(key) != older.get(key));
    keys
}

struct Snapshot {
    saved_at: String,
    file: String,
    values: Value,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_snapshot_names_are_accepted() {
        assert!(is_version_file("20261129T123456789Z-a1b2c3.json"));
        assert!(!is_version_file("../x.json"));
        assert!(!is_version_file("sub/x.json"));
        assert!(!is_version_file(".hidden.json"));
        assert!(!is_version_file("x.json.tmp"));
        assert!(!is_version_file(""));
    }

    #[test]
    fn diff_lists_added_removed_and_changed_keys() {
        let newer = json!({"a": 1, "b": 2, "c": 3});
        let older = json!({"a": 1, "b": 9, "d": 4});
        assert_eq!(diff_keys(&newer, &older), vec!["b", "c", "d"]);
    }
}
