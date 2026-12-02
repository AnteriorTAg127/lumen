//! 技能库（Skills）存储层：一个根目录，每个技能一个 `<root>/<name>/SKILL.md`。
//!
//! 设计取舍：
//! - 技能是给人看、给人改的提示词流程，落在磁盘而不是数据库里：可 diff、可 git、
//!   用户拿编辑器直接改，也不用为它做 schema 迁移；
//! - frontmatter 只做扁平 `key: value` 手写解析，不引 YAML 依赖——技能头部就几行，
//!   手写足够，解析失败还能说清是哪一行；
//! - 目录名是技能的唯一身份。`name` 一律以目录名为准，frontmatter 里的 `name`
//!   只作提示，不一致时给 warning 而不是悄悄换路径。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use lumen_core::{time, Error, Result};

/// 每个技能目录里的入口文件名。
const SKILL_FILE: &str = "SKILL.md";
/// 原子写的临时文件名：与正式文件同目录，`rename` 才是原子的。
const TMP_FILE: &str = "SKILL.md.tmp";
/// 单个 `SKILL.md` 的大小上限：256 KiB。
pub const MAX_SKILL_BYTES: usize = 256 * 1024;
/// 正文首行回落成 description 时的截断长度（字符数）。
const DESCRIPTION_CHARS: usize = 120;
/// 技能名长度上限（字符数）。
const MAX_NAME_CHARS: usize = 64;

/// 技能目录列表里的一条摘要：够渲染 `<runtime_state>` 里的「名称 + 一行描述」。
#[derive(Debug, Clone)]
pub struct SkillSummary {
    pub name: String,
    pub description: String,
    pub enabled: bool,
    /// `SKILL.md` 的路径（不是技能目录）。
    pub path: PathBuf,
    pub bytes: u64,
    /// 文件 mtime 的 RFC3339 时间；取不到 mtime 时退回读取时刻。
    pub updated_at: String,
    /// 解析期间的软问题（frontmatter 名不一致、`enabled` 值不认识等）。
    pub warnings: Vec<String>,
}

/// 一个技能的全文：摘要 + 原始 frontmatter 键值 + 去掉 frontmatter 的正文。
#[derive(Debug, Clone)]
pub struct Skill {
    pub summary: SkillSummary,
    pub frontmatter: BTreeMap<String, String>,
    pub body: String,
}

/// 技能库句柄：只存根路径，可以随便 Clone 后在线程间共享。
#[derive(Debug, Clone)]
pub struct SkillStore {
    root: PathBuf,
}

impl SkillStore {
    /// 单个 `SKILL.md` 的字节上限，给调用方（预设导出/导入）复用的同一份口径。
    ///
    /// 不在 API 层再写一个 `256 * 1024`：两处各写一遍就会漂移，导入端放行、
    /// 存储层拒绝，报错文案还互相对不上。
    pub const MAX_BYTES: usize = MAX_SKILL_BYTES;

    /// 只记录路径，不建目录；生产上根目录是 `config.data_dir.join("skills")`。
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 建根目录，幂等。
    pub fn ensure(&self) -> Result<()> {
        std::fs::create_dir_all(&self.root)?;
        Ok(())
    }

    /// 技能名规则：`^[a-z0-9][a-z0-9_-]{0,63}$`。
    ///
    /// 因为只允许这些字符，`..`、`/`、`\`、绝对路径与控制字符天然被挡住。
    pub fn is_valid_name(name: &str) -> bool {
        let mut chars = name.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        if name.chars().count() > MAX_NAME_CHARS {
            return false;
        }
        let first_ok = first.is_ascii_lowercase() || first.is_ascii_digit();
        first_ok
            && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    }

    /// 列出所有技能，按 name 升序；根目录不存在时返回空 vec。
    ///
    /// 不是技能的东西（没有 `SKILL.md` 的目录、名字不合规的目录、读不出来的条目）
    /// 一律跳过：一个坏目录不该让整个技能库列表失败。
    pub fn list(&self) -> Result<Vec<SkillSummary>> {
        let entries = match std::fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(Error::from(err)),
        };
        let mut out = Vec::new();
        for entry in entries {
            let entry = entry?;
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            // 目录项本身可能是符号链接：跟随后再判断是不是目录。
            let is_dir = if file_type.is_symlink() {
                entry.path().is_dir()
            } else {
                file_type.is_dir()
            };
            if !is_dir {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if !Self::is_valid_name(&name) {
                continue;
            }
            if let Ok(Some(skill)) = self.load(&name) {
                out.push(skill.summary);
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// 读一个技能的全文。
    pub fn read(&self, name: &str) -> Result<Skill> {
        Self::validate_name(name)?;
        self.load(name)?
            .ok_or_else(|| Error::not_found(format!("技能 {name}")))
    }

    /// 写入（或覆盖）一个技能：建目录 + 写 `.tmp` + `rename`。
    pub fn save(&self, name: &str, content: &str) -> Result<Skill> {
        Self::validate_name(name)?;
        if content.len() > MAX_SKILL_BYTES {
            return Err(Error::bad_request(format!(
                "技能正文过大：{} 字节，单个 SKILL.md 上限 {} 字节（256 KiB）",
                content.len(),
                MAX_SKILL_BYTES
            )));
        }
        self.ensure()?;
        let dir = self.root.join(name);
        std::fs::create_dir_all(&dir)?;
        // 目录可能是指向库外的符号链接；写入前先确认它没跑出 root。
        self.confine(&dir)?;
        let path = dir.join(SKILL_FILE);
        let tmp = dir.join(TMP_FILE);
        std::fs::write(&tmp, content)?;
        if let Err(err) = replace_file(&tmp, &path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(Error::from(err));
        }
        // 从磁盘回读：bytes/updated_at 以真实文件为准，也顺手复核路径约束。
        self.read(name)
    }

    /// 读 `SKILL.md` 的**原文**（不解析 frontmatter）。
    ///
    /// 导出「预设 + 技能」要带走原样可再导入的文件，而 `read` 只给解析后的
    /// body 与键值表——拼不回原文（空行、引号、键顺序都丢了）。路径约束与
    /// 大小写规则跟 `read` 完全一致。
    pub fn read_raw(&self, name: &str) -> Result<String> {
        Self::validate_name(name)?;
        let path = self.file_path(name);
        // 与 `load` 同口径：跟随符号链接判断存在性，读之前再 canonicalize 兜住逃逸。
        let meta = match std::fs::metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(Error::not_found(format!("技能 {name}")));
            }
            Err(err) => return Err(Error::from(err)),
        };
        if !meta.is_file() {
            return Err(Error::not_found(format!("技能 {name}")));
        }
        self.confine(&path)?;
        Ok(std::fs::read_to_string(&path)?)
    }

    /// 批量读原文，按传入顺序返回 `(落地条目, 缺失/读失败的名字)`。
    ///
    /// 单个技能读失败只是降级（导出时记进 `skillsOmitted`），不让整次导出失败：
    /// 技能是独立资源，一个坏目录不该带走整份配方。
    pub fn read_raw_many(&self, names: &[String]) -> (Vec<(String, String)>, Vec<String>) {
        let mut found = Vec::new();
        let mut missing = Vec::new();
        for name in names {
            match self.read_raw(name) {
                Ok(content) => found.push((name.clone(), content)),
                Err(_) => missing.push(name.clone()),
            }
        }
        (found, missing)
    }

    /// 递归删除一个技能目录；不存在时报 not_found。
    ///
    /// 技能目录本身是符号链接时只删链接，不递归进链接目标。
    pub fn delete(&self, name: &str) -> Result<()> {
        Self::validate_name(name)?;
        let dir = self.root.join(name);
        let meta = match std::fs::symlink_metadata(&dir) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(Error::not_found(format!("技能 {name}")));
            }
            Err(err) => return Err(Error::from(err)),
        };
        if meta.file_type().is_symlink() {
            std::fs::remove_file(&dir)?;
        } else if meta.is_dir() {
            std::fs::remove_dir_all(&dir)?;
        } else {
            std::fs::remove_file(&dir)?;
        }
        Ok(())
    }

    fn validate_name(name: &str) -> Result<()> {
        if Self::is_valid_name(name) {
            Ok(())
        } else {
            Err(Error::bad_request(format!(
                "技能名 {name:?} 不合法：1–64 个字符，以小写字母或数字开头，只允许 a-z、0-9、_、-，不能包含 `..`、`/`、`\\`、绝对路径或控制字符"
            )))
        }
    }

    fn file_path(&self, name: &str) -> PathBuf {
        self.root.join(name).join(SKILL_FILE)
    }

    /// `SKILL.md` 是否存在、是否是普通文件；存在时读出来组装成 `Skill`。
    fn load(&self, name: &str) -> Result<Option<Skill>> {
        let path = self.file_path(name);
        // 用跟随符号链接的 metadata：是否存在以目标为准，读之前再用 canonicalize 兜住逃逸。
        let meta = match std::fs::metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(Error::from(err)),
        };
        if !meta.is_file() {
            return Ok(None);
        }
        self.confine(&path)?;
        let content = std::fs::read_to_string(&path)?;
        Ok(Some(assemble(name, &path, &meta, content)))
    }

    /// canonicalize 之后必须仍在 root 内，否则拒绝——避免 `SKILL.md` 符号链接把
    /// `/etc/passwd` 之类的外部文件读进上下文。
    fn confine(&self, path: &Path) -> Result<()> {
        let root = std::fs::canonicalize(&self.root)?;
        let real = std::fs::canonicalize(path)?;
        if real.starts_with(&root) {
            Ok(())
        } else {
            Err(Error::bad_request(format!(
                "技能路径 {} 指向技能库 {} 之外，已拒绝访问",
                real.display(),
                root.display()
            )))
        }
    }
}

fn assemble(name: &str, path: &Path, meta: &std::fs::Metadata, content: String) -> Skill {
    let (frontmatter, body, mut warnings) = parse_document(&content);
    if let Some(declared) = frontmatter.get("name").map(|v| v.trim()) {
        if !declared.is_empty() && declared != name {
            warnings.push(format!(
                "frontmatter 里的 name `{declared}` 与目录名 `{name}` 不一致，已按目录名处理"
            ));
        }
    }
    let description = frontmatter
        .get("description")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| first_line_description(&body));
    let enabled = match frontmatter
        .get("enabled")
        .map(|value| value.trim().to_ascii_lowercase())
    {
        None => true,
        Some(value) => match value.as_str() {
            "true" | "1" | "yes" => true,
            "false" | "0" | "no" => false,
            _ => {
                warnings.push(format!(
                    "enabled 值 `{value}` 无法识别（只接受 true/false/1/0/yes/no），已按启用处理"
                ));
                true
            }
        },
    };
    Skill {
        summary: SkillSummary {
            name: name.to_string(),
            description,
            enabled,
            path: path.to_path_buf(),
            bytes: meta.len(),
            updated_at: iso_from_mtime(meta),
            warnings,
        },
        frontmatter,
        body,
    }
}

/// 拆 frontmatter 与正文。没有 frontmatter 时返回整篇正文与空键值表。
fn parse_document(content: &str) -> (BTreeMap<String, String>, String, Vec<String>) {
    let text = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut warnings = Vec::new();
    let lines = line_spans(text);
    let Some((_, _, first)) = lines.first() else {
        return (BTreeMap::new(), text.to_string(), warnings);
    };
    if first.trim() != "---" {
        return (BTreeMap::new(), text.to_string(), warnings);
    }
    let Some(close) = lines
        .iter()
        .skip(1)
        .position(|(_, _, line)| line.trim() == "---")
    else {
        warnings.push("frontmatter 未闭合（缺少结束的 ---），已把整篇当作正文".to_string());
        return (BTreeMap::new(), text.to_string(), warnings);
    };
    let close = close + 1;
    let mut frontmatter = BTreeMap::new();
    for (_, _, raw) in &lines[1..close] {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(colon) = line.find(':') else {
            warnings.push(format!("frontmatter 行缺少 `key: value` 结构：{line}"));
            continue;
        };
        let key = line[..colon].trim().to_ascii_lowercase();
        let value = unquote(line[colon + 1..].trim());
        if key.is_empty() {
            warnings.push(format!("frontmatter 行没有键名：{line}"));
            continue;
        }
        if frontmatter.insert(key.clone(), value).is_some() {
            warnings.push(format!("frontmatter 键 `{key}` 重复，后面的值覆盖前面的"));
        }
    }
    let body = text[lines[close].1..].to_string();
    (frontmatter, body, warnings)
}

/// 每行的 `(起始字节, 结束字节（含换行）, 去换行的文本)`。
fn line_spans(content: &str) -> Vec<(usize, usize, &str)> {
    let mut out = Vec::new();
    let mut start = 0;
    while start < content.len() {
        let end = content[start..]
            .find('\n')
            .map_or(content.len(), |idx| start + idx + 1);
        let raw = content[start..end].trim_end_matches(['\n', '\r']);
        out.push((start, end, raw));
        start = end;
    }
    out
}

/// 值去掉首尾空白与成对引号（`"..."` / `'...'`）。
fn unquote(value: &str) -> String {
    let value = value.trim();
    for quote in ['"', '\''] {
        if value.len() >= 2 && value.starts_with(quote) && value.ends_with(quote) {
            return value[1..value.len() - 1].trim().to_string();
        }
    }
    value.to_string()
}

/// description 的回落：正文第一条非空行，去掉 markdown 标题井号，截断到 120 字符。
fn first_line_description(body: &str) -> String {
    let line = body
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    truncate_chars(line.trim_start_matches('#').trim(), DESCRIPTION_CHARS)
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().take(max).collect()
}

/// 文件 mtime 转 RFC3339；拿不到就退回读取时刻。
fn iso_from_mtime(meta: &std::fs::Metadata) -> String {
    meta.modified()
        .ok()
        .map(chrono::DateTime::<chrono::Utc>::from)
        .map(|stamp| stamp.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_else(time::now_iso)
}

/// 先 `rename`；目标已存在时不支持的平台（Windows）退一步先删再换。
fn replace_file(tmp: &Path, path: &Path) -> std::io::Result<()> {
    match std::fs::rename(tmp, path) {
        Ok(()) => Ok(()),
        Err(_) if path.exists() => {
            std::fs::remove_file(path)?;
            std::fs::rename(tmp, path)
        }
        Err(err) => Err(err),
    }
}
