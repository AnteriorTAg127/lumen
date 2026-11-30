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

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};

use chrono::{DateTime, SecondsFormat, TimeZone, Utc};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use lumen_core::{Error, Result};

use crate::manifest::{config_dir, load_values, PluginManifest};

/// 每个插件最多保留多少份快照。
pub const MAX_VERSIONS: usize = 20;

/// 历史文件名的最大长度（时间 20 + 短横 + 6 hex + `.json`，留足余量）。
const MAX_FILE_NAME_LEN: usize = 64;

/// 差异对比里代表「本机当前配置」的那个名字（`?against=current`、`--against current`）。
pub const CURRENT_LABEL: &str = "current";

/// 对外展示的密钥掩码。
const SECRET_MASK: &str = "••••";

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

/// 一个键在两版之间的变化：`before` / `after` 为 `None` 表示那一版没有这个键。
///
/// `before` 取较旧的一侧、`after` 取较新的一侧（按保存时间），所以「新增的键」
/// `before` 是 `None`、「删除的键」`after` 是 `None`。密钥键的取值一律是 `••••`。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FieldChange {
    /// 配置键名。
    pub key: String,
    /// 较旧那一版的取值；`None` = 当时没有这个键。
    pub before: Option<Value>,
    /// 较新那一版的取值；`None` = 现在没有这个键。
    pub after: Option<Value>,
    /// 清单里 `secret = true`：两侧的取值都已掩码成 `••••`。
    pub secret: bool,
}

/// 两版配置的逐键差异：`changes` 只放变了的键，`unchanged` 只放没变的键名。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VersionDiff {
    /// 本次对比的主体：文件对文件时是较新的那份快照，与当前配置比时是那份快照。
    pub file: String,
    /// 对照方：另一份快照文件名，或 `current`（本机当前配置）。
    pub other: String,
    /// 变了的键，按 key 字典序。
    pub changes: Vec<FieldChange>,
    /// 两侧都有、取值相同的键名，按字典序。
    pub unchanged: Vec<String>,
}

/// 历史目录：`<data>/plugin-config/history/<plugin-id>`。
pub fn history_dir(data_dir: &Path, plugin_id: &str) -> PathBuf {
    config_dir(data_dir).join("history").join(plugin_id)
}

/// 列出某个插件的历史版本，新 → 旧。
pub fn list_versions(data_dir: &Path, plugin_id: &str) -> Result<Vec<ConfigVersion>> {
    let dir = history_dir(data_dir, plugin_id);
    let mut snapshots = read_snapshots(&dir, plugin_id)?;
    snapshots.reverse(); // 文件名前缀是固定宽度的 UTC 时间，倒序即新 → 旧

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

/// 两份快照逐键对比，方向 `older` → `newer`：`before` 取 `older`、`after` 取 `newer`。
///
/// 返回里 `file` 是较新的那份、`other` 是较旧的那份。哪些键算密钥从
/// `<data>/plugins/<id>/plugin.toml` 的 `secret = true` 推断；清单读不到时全部按键
/// 掩码 —— 宁可整页都是 `••••`，也不把明文摊到终端或日志里。
pub fn diff_versions(
    data_dir: &Path,
    plugin_id: &str,
    older: &str,
    newer: &str,
) -> Result<VersionDiff> {
    let secrets = manifest_secret_keys(data_dir, plugin_id);
    diff_snapshots(data_dir, plugin_id, older, newer, secrets.as_deref())
}

/// [`diff_versions`] 的显式密钥版：调用方已经持有清单时用它，不依赖插件目录约定。
pub fn diff_versions_with_secrets(
    data_dir: &Path,
    plugin_id: &str,
    older: &str,
    newer: &str,
    secret_keys: &[String],
) -> Result<VersionDiff> {
    diff_snapshots(data_dir, plugin_id, older, newer, Some(secret_keys))
}

/// 一份快照与本机当前配置对比：`file` 是那份快照、`other` 固定为 [`CURRENT_LABEL`]。
///
/// 当前配置由调用方传入（`manifest::load_values` 的结果），库不替调用方猜插件目录。
pub fn diff_against_current(
    data_dir: &Path,
    plugin_id: &str,
    file: &str,
    current: &Value,
) -> Result<VersionDiff> {
    let secrets = manifest_secret_keys(data_dir, plugin_id);
    diff_snapshot_current(data_dir, plugin_id, file, current, secrets.as_deref())
}

/// [`diff_against_current`] 的显式密钥版。
pub fn diff_against_current_with_secrets(
    data_dir: &Path,
    plugin_id: &str,
    file: &str,
    current: &Value,
    secret_keys: &[String],
) -> Result<VersionDiff> {
    diff_snapshot_current(data_dir, plugin_id, file, current, Some(secret_keys))
}

/// 导出某个插件的配置历史，旧 → 新排列，最多 `limit` 条（不超过 [`MAX_VERSIONS`]）。
///
/// 每条的对外形状是 `{"file", "capturedAt", "values", "redacted"}`。`secret = true`
/// 的配置键会从 `values` 里挖掉、只留键名进 `redacted`：历史要跟着同步包跨机走，
/// 宁可回滚后重填密钥，也不让快照把明文密钥带出去。
///
/// 清单从 `<data>/plugins/<id>/plugin.toml` 读取；读不到时返回空列表并 `warn`
/// —— 不知道哪些键是密钥，就不能猜着导出。bundle 导出走
/// [`export_versions_with_secrets`]，用调用方已经持有的清单，不依赖这个约定。
pub fn export_versions(data_dir: &Path, plugin_id: &str, limit: usize) -> Result<Vec<Value>> {
    if !is_plain_plugin_id(plugin_id) {
        return Err(Error::bad_request(format!("非法的插件 id `{plugin_id}`")));
    }
    let manifest = match PluginManifest::from_dir(&data_dir.join("plugins").join(plugin_id)) {
        Ok(manifest) => manifest,
        Err(err) => {
            tracing::warn!(plugin = plugin_id, error = %err, "读不到插件清单，跳过配置历史导出");
            return Ok(Vec::new());
        }
    };
    let secrets: Vec<String> = manifest
        .config
        .iter()
        .filter(|field| field.secret)
        .map(|field| field.key.clone())
        .collect();
    export_versions_with_secrets(data_dir, plugin_id, limit, &secrets)
}

/// [`export_versions`] 的内核：密钥键由调用方给出，避免重复读清单。
pub fn export_versions_with_secrets(
    data_dir: &Path,
    plugin_id: &str,
    limit: usize,
    secret_keys: &[String],
) -> Result<Vec<Value>> {
    if !is_plain_plugin_id(plugin_id) {
        return Err(Error::bad_request(format!("非法的插件 id `{plugin_id}`")));
    }
    let limit = limit.min(MAX_VERSIONS);
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut snapshots = read_snapshots(&history_dir(data_dir, plugin_id), plugin_id)?;
    snapshots.sort_by_key(|snapshot| snapshot.sort_key());
    let start = snapshots.len().saturating_sub(limit);
    Ok(snapshots[start..]
        .iter()
        .map(|snapshot| {
            let (values, redacted) = mask_values(&snapshot.values, secret_keys);
            json!({
                "file": snapshot.file,
                "capturedAt": snapshot.saved_at,
                "values": values,
                "redacted": redacted,
            })
        })
        .collect())
}

/// 把同步包里的历史条目合并进本机，返回真正写入的条数。
///
/// 规则（与 `docs/features/plugin-config-history-sync.md` 一致）：
/// - `file` 必须是合法的快照文件名；本机已有同名文件或本批里重复的一律跳过；
/// - `capturedAt` 必须能解析成 RFC 3339，落盘时统一成 UTC 毫秒；
/// - `values` 必须是对象；`redacted` 列出的键用本机当前值补回——包里那些键是掩码后的，
///   不能拿占位符覆盖真实密钥；
/// - 合并后总量仍受 [`MAX_VERSIONS`] 约束，按 `capturedAt` 保留最新的那些，旧的删掉。
pub fn import_versions(data_dir: &Path, plugin_id: &str, versions: &[Value]) -> Result<usize> {
    if !is_plain_plugin_id(plugin_id) {
        return Err(Error::bad_request(format!("非法的插件 id `{plugin_id}`")));
    }
    if versions.is_empty() {
        return Ok(0);
    }
    let local_values = load_values(data_dir, plugin_id).unwrap_or_else(|err| {
        tracing::warn!(plugin = plugin_id, error = %err, "读不到本机配置，历史里的密钥键按缺省处理");
        json!({})
    });
    let dir = history_dir(data_dir, plugin_id);
    let existing_names = snapshot_names(&dir)?;
    let existing_set: HashSet<&str> = existing_names.iter().map(String::as_str).collect();
    let existing = read_snapshots(&dir, plugin_id)?;

    struct Incoming {
        saved_at: String,
        file: String,
        values: Value,
    }

    let mut incoming: Vec<Incoming> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (index, raw) in versions.iter().enumerate() {
        let object = raw
            .as_object()
            .ok_or_else(|| Error::bad_request(format!("历史条目 #{index} 不是对象")))?;
        let file = object
            .get("file")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if !is_version_file(file) {
            return Err(Error::bad_request(format!(
                "历史条目 #{index} 的 `file` 不合法：`{file}`"
            )));
        }
        let captured_at = object
            .get("capturedAt")
            .or_else(|| object.get("savedAt"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        let captured_at = DateTime::parse_from_rfc3339(captured_at).map_err(|err| {
            Error::bad_request(format!(
                "历史条目 #{index} 的 `capturedAt` 不是 RFC 3339 时间（`{captured_at}`）：{err}"
            ))
        })?;
        let saved_at = captured_at
            .with_timezone(&Utc)
            .to_rfc3339_opts(SecondsFormat::Millis, true);
        let mut values = object
            .get("values")
            .and_then(Value::as_object)
            .cloned()
            .ok_or_else(|| Error::bad_request(format!("历史条目 #{index} 的 `values` 不是对象")))?;
        if let Some(redacted) = object.get("redacted") {
            let list = redacted.as_array().ok_or_else(|| {
                Error::bad_request(format!("历史条目 #{index} 的 `redacted` 不是数组"))
            })?;
            for key in list {
                let key = key.as_str().ok_or_else(|| {
                    Error::bad_request(format!("历史条目 #{index} 的 `redacted` 里有非字符串键"))
                })?;
                if let Some(local) = local_values.get(key) {
                    values.insert(key.to_string(), local.clone());
                }
            }
        }
        if existing_set.contains(file) || !seen.insert(file.to_string()) {
            continue;
        }
        incoming.push(Incoming {
            saved_at,
            file: file.to_string(),
            values: Value::Object(values),
        });
    }
    if incoming.is_empty() {
        return Ok(0);
    }

    // 合并时间线：按 capturedAt 排序，只留最新 MAX_VERSIONS 条（老文件要删掉）。
    let mut timeline: Vec<(i64, String)> = existing
        .iter()
        .map(|snapshot| (snapshot.timestamp(), snapshot.file.clone()))
        .collect();
    timeline.extend(
        incoming
            .iter()
            .map(|entry| (timestamp_millis(&entry.saved_at), entry.file.clone())),
    );
    timeline.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    let keep_from = timeline.len().saturating_sub(MAX_VERSIONS);
    let keep: HashSet<&str> = timeline[keep_from..]
        .iter()
        .map(|(_, file)| file.as_str())
        .collect();

    for file in &existing_names {
        if !keep.contains(file.as_str()) {
            if let Err(err) = std::fs::remove_file(dir.join(file)) {
                tracing::warn!(plugin = plugin_id, file, error = %err, "删除超限的旧快照失败");
            }
        }
    }
    std::fs::create_dir_all(&dir)?;
    let mut written = 0;
    for entry in incoming
        .iter()
        .filter(|entry| keep.contains(entry.file.as_str()))
    {
        let temp = dir.join(format!(".{}.tmp", entry.file));
        let body = serde_json::to_vec_pretty(&json!({
            "savedAt": entry.saved_at,
            "values": entry.values,
        }))?;
        write_private(&temp, &body)?;
        std::fs::rename(&temp, dir.join(&entry.file))?;
        written += 1;
    }
    Ok(written)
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
        crate::manifest::save_values_with_snapshot(data_dir, None, manifest, &values)?;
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

/// 读出目录里所有能解析的快照，按文件名升序（即旧 → 新）。
fn read_snapshots(dir: &Path, plugin_id: &str) -> Result<Vec<Snapshot>> {
    let mut snapshots = Vec::new();
    for file in snapshot_names(dir)? {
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
    Ok(snapshots)
}

fn timestamp_millis(saved_at: &str) -> i64 {
    DateTime::parse_from_rfc3339(saved_at)
        .map(|time| time.timestamp_millis())
        .unwrap_or(i64::MIN)
}

/// 插件 id 只允许字母、数字、`_`、`-`：拼进路径前先挡掉穿越。
fn is_plain_plugin_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_FILE_NAME_LEN
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// 把密钥键从值里挖掉，返回 `(掩码后的值, 被挖掉的键名)`。
fn mask_values(values: &Value, secret_keys: &[String]) -> (Value, Vec<String>) {
    let mut object: Map<String, Value> = values.as_object().cloned().unwrap_or_default();
    let mut redacted = Vec::new();
    for key in secret_keys {
        if object.remove(key).is_some() {
            redacted.push(key.clone());
        }
    }
    redacted.sort();
    (Value::Object(object), redacted)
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

/// diff 用到的文件名：只允许 `[A-Za-z0-9._-]`，且不能出现 `..`（挡路径穿越）。
///
/// 比私有校验 `is_version_file` 宽一点（不强制 `.json` 后缀）：名字合不合规由用户输入决定，
/// 但「有没有这一版」交给后面的存在性检查给出具体的 `bad_request`。
pub fn is_diff_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_FILE_NAME_LEN
        && !name.contains("..")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

/// 按文件名读一份快照的 `values`，顺带挡掉非法名与不存在的版本。
fn read_snapshot_values(data_dir: &Path, plugin_id: &str, file: &str) -> Result<Value> {
    let file = file.trim();
    if !is_plain_plugin_id(plugin_id) {
        return Err(Error::bad_request(format!("非法的插件 id `{plugin_id}`")));
    }
    if !is_diff_file_name(file) {
        return Err(Error::bad_request(format!("非法的历史版本文件名 `{file}`")));
    }
    let path = history_dir(data_dir, plugin_id).join(file);
    if !path.is_file() {
        return Err(Error::bad_request(format!(
            "插件 `{plugin_id}` 没有历史版本 `{file}`"
        )));
    }
    let text = std::fs::read_to_string(&path)?;
    let (_, values) = parse_snapshot(&text)
        .ok_or_else(|| Error::bad_request(format!("历史版本 `{file}` 内容不可解析")))?;
    Ok(values)
}

fn diff_snapshots(
    data_dir: &Path,
    plugin_id: &str,
    older: &str,
    newer: &str,
    secret_keys: Option<&[String]>,
) -> Result<VersionDiff> {
    let before = read_snapshot_values(data_dir, plugin_id, older)?;
    let after = read_snapshot_values(data_dir, plugin_id, newer)?;
    Ok(diff_maps(
        &before,
        &after,
        newer.trim(),
        older.trim(),
        secret_keys,
    ))
}

fn diff_snapshot_current(
    data_dir: &Path,
    plugin_id: &str,
    file: &str,
    current: &Value,
    secret_keys: Option<&[String]>,
) -> Result<VersionDiff> {
    let before = read_snapshot_values(data_dir, plugin_id, file)?;
    if !current.is_object() {
        return Err(Error::bad_request("当前配置必须是 JSON 对象"));
    }
    Ok(diff_maps(
        &before,
        current,
        file.trim(),
        CURRENT_LABEL,
        secret_keys,
    ))
}

/// 逐键对比两份配置：`before_map` 是较旧的一侧、`after_map` 是较新的一侧。
///
/// `secret_keys` 为 `None` 表示「不知道哪些键是密钥」——此时所有取值都掩码。
fn diff_maps(
    before: &Value,
    after: &Value,
    file: &str,
    other: &str,
    secret_keys: Option<&[String]>,
) -> VersionDiff {
    let before_map: Map<String, Value> = before.as_object().cloned().unwrap_or_default();
    let after_map: Map<String, Value> = after.as_object().cloned().unwrap_or_default();
    let mut keys = sorted_keys(before);
    for key in sorted_keys(after) {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys.sort();

    let mut changes = Vec::new();
    let mut unchanged = Vec::new();
    for key in keys {
        let old = before_map.get(&key);
        let new = after_map.get(&key);
        if old == new {
            unchanged.push(key);
            continue;
        }
        let secret = match secret_keys {
            Some(secret_keys) => secret_keys.contains(&key),
            None => true,
        };
        changes.push(FieldChange {
            key,
            before: old.map(|value| diff_value(value, secret)),
            after: new.map(|value| diff_value(value, secret)),
            secret,
        });
    }

    VersionDiff {
        file: file.to_string(),
        other: other.to_string(),
        changes,
        unchanged,
    }
}

fn diff_value(value: &Value, secret: bool) -> Value {
    if secret {
        json!(SECRET_MASK)
    } else {
        value.clone()
    }
}

/// 从 `<data>/plugins/<id>/plugin.toml` 读出 `secret = true` 的键名；读不到返回 `None`。
fn manifest_secret_keys(data_dir: &Path, plugin_id: &str) -> Option<Vec<String>> {
    if !is_plain_plugin_id(plugin_id) {
        return None;
    }
    match PluginManifest::from_dir(&data_dir.join("plugins").join(plugin_id)) {
        Ok(manifest) => Some(
            manifest
                .config
                .iter()
                .filter(|field| field.secret)
                .map(|field| field.key.clone())
                .collect(),
        ),
        Err(err) => {
            tracing::warn!(plugin = plugin_id, %err, "读不到插件清单，配置差异里的所有取值都按密钥掩码");
            None
        }
    }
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

impl Snapshot {
    fn timestamp(&self) -> i64 {
        timestamp_millis(&self.saved_at)
    }

    fn sort_key(&self) -> (i64, String) {
        (self.timestamp(), self.file.clone())
    }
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
