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
/// 「描述太短」的门槛：description 少于这么多**字符**就算 thin。
///
/// 12 这个数是按「够不够说清什么时候该用」定的：`起草文档` 只有 4 个字，
/// `把会议记录整理成待办清单` 有 13 个，后者模型才挑得准。它是个启发式，
/// 不是校验——写入不拦（见 `skill_write`：只拦空描述），只在体检里报到脸上。
pub const THIN_DESCRIPTION_CHARS: usize = 12;

/// description 的字数口径：先 `trim`，再按**字符**数（一个汉字算 1）。
///
/// 这是 0.88.0 起 `SkillSummary.descriptionChars` / `DraftSummary.descriptionChars`
/// 下发的那个数。放在 store 里的理由和 [`thin_description`] 一样：编辑器、CLI、
/// 接口、体检如果各自 `chars().count()`，边界（trim 与否、按字节还是按列）迟早分叉，
/// 最后就是「列表说 11 字、体检说 13 字」。**服务端数一次，别处只显示**。
///
/// **按字符数，不按词数，也不按显示宽度**：
/// - 中文没有空格，按词切会把「起草文档」当成一个词，「一个词」看起来很够，其实只有 4 个字；
/// - 按显示宽度（东亚字符算 2 列）会把门槛变成「6 个汉字」，用户没法自己数，
///   而 `chars().count()` 是人能一眼看懂的口径，中英混排也一致（`PDF 转图片` = 7 个字符）。
///
/// 先 `trim` 再数：前后空白不该把一条空描述凑成「够长」。空串/全空白是 0 字。
pub fn description_chars(description: &str) -> usize {
    description_metrics(description).0
}

/// 描述的两个派生量：字数，以及「是否不到门槛」。**一次 trim 出两个**。
///
/// 这两个对外出口必须同源：`SkillSummary` 同时下发 `descriptionChars` 与
/// `thinDescription`，客户端（编辑器字数提示、`~` 标记、体检）拿它们互相印证。
/// 若各算各的——一个 trim 前、一个 trim 后，或一个按字节一个按字符——就会
/// 出现「`descriptionChars: 12` 但 `thinDescription: true`」这种自相矛盾的响应，
/// 而且没有任何一处会报错。所以判据只在这里写一次，两个公开函数都从它取。
fn description_metrics(description: &str) -> (usize, bool) {
    let chars = description.trim().chars().count();
    (chars, chars < THIN_DESCRIPTION_CHARS)
}

/// description 是否短到「模型难判断什么时候该用这个技能」。
///
/// 口径见 [`description_chars`]：`trim` 后按字符数 `< THIN_DESCRIPTION_CHARS`。
/// 与字数字段同源（同一个 [`description_metrics`]），不是另算一遍。
pub fn thin_description(description: &str) -> bool {
    description_metrics(description).1
}

/// 技能目录列表里的一条摘要：够渲染 `<runtime_state>` 里的「名称 + 一行描述」。
#[derive(Debug, Clone)]
pub struct SkillSummary {
    pub name: String,
    pub description: String,
    /// `description` 的字符数（`trim` 后），与 [`thin_description`] 同一个 trim 结果。
    ///
    /// 下发给 HTTP（`descriptionChars`）与 CLI，让编辑器/脚本不必自己数一遍。
    pub description_chars: usize,
    /// 描述短于 [`THIN_DESCRIPTION_CHARS`]：模型难判断什么时候该用。
    ///
    /// 由 [`assemble`] 在解析 frontmatter 时顺带算好——`list()` 已经读过正文，
    /// 不需要为了这一个布尔再回读一遍文件。与 `description_chars` 由同一次
    /// `trim` 得出（见 [`description_metrics`]），不会互相矛盾。
    pub thin_description: bool,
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
    let (description_chars, thin) = description_metrics(&description);
    Skill {
        summary: SkillSummary {
            name: name.to_string(),
            description,
            description_chars,
            thin_description: thin,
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

// ---------------------------------------------------------------------------
// 候选技能（draft）
//
// 模型可以把经验写成「候选」，但采纳权只属于人：候选落在 `skill-drafts/`，
// 而不是 `skills/`——只要它还在候选目录里，清单、提示词注入、技能页都看不到它。
// 采纳（promote）由 API/页面触发，模型没有对应的工具。
// ---------------------------------------------------------------------------

/// 候选技能目录名：与技能库根目录 `skills/` 平级。
const DRAFTS_DIR: &str = "skill-drafts";
/// 一个候选就是一个 `<name>.md` 文件。
const DRAFT_EXT: &str = "md";
/// 候选技能数量上限：候选是草稿，堆太多说明该清一清了。
pub const MAX_DRAFTS: usize = 200;
/// 候选沉到「陈旧」的阈值（天）：7 天没动过，就该有人看一眼。
pub const STALE_AFTER_DAYS: i64 = 7;
/// 候选沉到「沉睡」的阈值（天）：30 天没动过，基本是没人要的草稿。
pub const SLEEPING_AFTER_DAYS: i64 = 30;

/// 候选的沉睡分档：按 `updated-at` 距今天数划分。
///
/// 只看「多久没动」，不看提议时间：刚改过的草稿是活的，哪怕它是 40 天前提的；
/// 反过来，提完就没再碰过的草稿 30 天后就该由人清理。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DraftBucket {
    /// `age_days < 7`。
    #[default]
    Fresh,
    /// `7 <= age_days < 30`。
    Stale,
    /// `age_days >= 30`。
    Sleeping,
}

impl DraftBucket {
    /// 按距今天数分档；边界是闭区间下界（第 7 天算陈旧、第 30 天算沉睡）。
    pub fn of(age_days: i64) -> Self {
        if age_days >= SLEEPING_AFTER_DAYS {
            Self::Sleeping
        } else if age_days >= STALE_AFTER_DAYS {
            Self::Stale
        } else {
            Self::Fresh
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fresh => "fresh",
            Self::Stale => "stale",
            Self::Sleeping => "sleeping",
        }
    }

    /// 解析查询参数里的分档名；大小写不敏感，其余值一律 `None`。
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "fresh" => Some(Self::Fresh),
            "stale" => Some(Self::Stale),
            "sleeping" => Some(Self::Sleeping),
            _ => None,
        }
    }
}

/// 一次批量清理的结果。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PurgeReport {
    /// 命中条件的候选数（`names.len()`，`dry_run` 时也是这个数）。
    pub matched: usize,
    /// 真正删掉的个数；`dry_run` 恒为 0，单个删失败不计入。
    pub deleted: usize,
    /// 命中的候选名，按 `updated-at` 升序（最久没动的在前），最多 200 个。
    pub names: Vec<String>,
}

/// 候选的来历：谁提的、从哪个会话提的。采纳权在人，这里只做记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftOrigin {
    pub proposed_by: String,
    pub source_session: Option<String>,
}

impl DraftOrigin {
    pub fn new(proposed_by: impl Into<String>, source_session: Option<String>) -> Self {
        Self {
            proposed_by: proposed_by.into(),
            source_session: source_session.filter(|text| !text.trim().is_empty()),
        }
    }
}

/// 候选技能列表项：和技能列表同风格，外加提议者与提议时间。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftSummary {
    pub name: String,
    pub description: String,
    /// 同 [`SkillSummary::description_chars`]：`trim` 后按字符数，与 `thin_description` 同源。
    pub description_chars: usize,
    /// 同 [`SkillSummary::thin_description`]：草稿允许空描述，所以这里几乎总是 true，
    /// 作用是让「看到草稿的人」知道它还没到能用的程度。
    pub thin_description: bool,
    pub proposed_by: String,
    pub proposed_at: String,
    pub source_session: Option<String>,
    pub bytes: u64,
    pub updated_at: String,
    /// `updated_at` 距今天数（向下取整；解析不了或未来时间按 0）。
    pub age_days: i64,
    /// 按 `age_days` 算出来的沉睡分档。
    pub bucket: DraftBucket,
    pub warnings: Vec<String>,
}

/// 一个候选技能：列表项 + 正文。
#[derive(Debug, Clone)]
pub struct Draft {
    pub summary: DraftSummary,
    pub body: String,
}

impl SkillStore {
    /// 候选目录：`<root>` 的同级目录 `skill-drafts/`。
    pub fn drafts_root(&self) -> PathBuf {
        match self.root.parent() {
            Some(parent) => parent.join(DRAFTS_DIR),
            None => PathBuf::from(DRAFTS_DIR),
        }
    }

    fn draft_path(&self, name: &str) -> PathBuf {
        self.drafts_root().join(format!("{name}.{DRAFT_EXT}"))
    }

    fn ensure_drafts(&self) -> Result<()> {
        std::fs::create_dir_all(self.drafts_root())?;
        Ok(())
    }

    fn confine_draft(&self, path: &Path) -> Result<()> {
        let root = std::fs::canonicalize(self.drafts_root())?;
        let real = std::fs::canonicalize(path)?;
        if !real.starts_with(&root) {
            return Err(Error::bad_request(format!(
                "候选技能路径逃出了候选目录: {}",
                path.display()
            )));
        }
        Ok(())
    }

    fn load_draft(&self, name: &str) -> Result<Option<Draft>> {
        let path = self.draft_path(name);
        let meta = match std::fs::metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(Error::Io(err)),
        };
        if !meta.is_file() {
            return Ok(None);
        }
        self.confine_draft(&path)?;
        let content = std::fs::read_to_string(&path)?;
        Ok(Some(assemble_draft(name, &meta, &content)))
    }

    /// 读一个候选。名字不合法 → `bad_request`，不存在 → `not_found`。
    pub fn read_draft(&self, name: &str) -> Result<Draft> {
        Self::validate_name(name)?;
        self.load_draft(name)?
            .ok_or_else(|| Error::not_found(format!("候选技能 {name} 不存在")))
    }

    /// 列候选：按 `proposed-at` 降序、同名升序。读坏的文件跳过并 warn，不整批失败。
    pub fn list_drafts(&self) -> Result<Vec<DraftSummary>> {
        let dir = self.drafts_root();
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(Error::Io(err)),
        };
        let mut items = Vec::new();
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some(DRAFT_EXT) {
                continue;
            }
            let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if !Self::is_valid_name(name) {
                tracing::warn!(path = %path.display(), "候选技能文件名不合法，已跳过");
                continue;
            }
            match self.load_draft(name) {
                Ok(Some(draft)) => items.push(draft.summary),
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(path = %path.display(), %err, "读取候选技能失败，已跳过")
                }
            }
        }
        items.sort_by(|a, b| {
            b.proposed_at
                .cmp(&a.proposed_at)
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(items)
    }

    /// 按沉睡分档列候选；`None` 等于全部（与 [`Self::list_drafts`] 同一批数据）。
    pub fn list_drafts_in(&self, bucket: Option<DraftBucket>) -> Result<Vec<DraftSummary>> {
        let items = self.list_drafts()?;
        Ok(match bucket {
            None => items,
            Some(bucket) => items
                .into_iter()
                .filter(|item| item.bucket == bucket)
                .collect(),
        })
    }

    /// 写候选：同名候选直接覆盖（草稿改是常态），同名真技能存在则 `conflict`。
    pub fn save_draft(
        &self,
        name: &str,
        description: &str,
        body: &str,
        origin: &DraftOrigin,
    ) -> Result<DraftSummary> {
        Self::validate_name(name)?;
        // 同名真技能存在时没有「候选」这回事：候选只是还没被采纳的草稿。
        if self.load(name)?.is_some() {
            return Err(Error::conflict(format!(
                "技能 {name} 已经存在；要改它用 skill_write，或在 /skills 页编辑。候选技能只用于还没进库的新名字"
            )));
        }
        let existing = self.load_draft(name)?;
        if existing.is_none() && self.list_drafts()?.len() >= MAX_DRAFTS {
            return Err(Error::bad_request(format!(
                "候选技能已经有 {MAX_DRAFTS} 个（上限）；先采纳或丢弃一些，再写新的候选"
            )));
        }
        let proposed_at = time::now_iso();
        let content = render_draft(name, description, body, origin, &proposed_at);
        if content.len() > MAX_SKILL_BYTES {
            return Err(Error::bad_request(format!(
                "候选技能正文过大（{} 字节，上限 {MAX_SKILL_BYTES} 字节）",
                content.len()
            )));
        }
        self.ensure_drafts()?;
        let root = self.drafts_root();
        let path = root.join(format!("{name}.{DRAFT_EXT}"));
        // 已存在的候选可能是符号链接：先确认它没跑出候选目录，避免写穿到外面。
        if std::fs::symlink_metadata(&path).is_ok() {
            self.confine_draft(&path)?;
        }
        let tmp = root.join(format!("{name}.{DRAFT_EXT}.tmp"));
        std::fs::write(&tmp, &content)?;
        if let Err(err) = replace_file(&tmp, &path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(Error::Io(err));
        }
        self.read_draft(name).map(|draft| draft.summary)
    }

    /// 丢弃候选。不存在 → `not_found`。
    pub fn delete_draft(&self, name: &str) -> Result<()> {
        Self::validate_name(name)?;
        let path = self.draft_path(name);
        match std::fs::symlink_metadata(&path) {
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(Error::not_found(format!("候选技能 {name} 不存在")));
            }
            Err(err) => return Err(Error::Io(err)),
        }
        std::fs::remove_file(&path)?;
        Ok(())
    }

    /// 批量清理沉睡候选：`age_days >= older_than_days` 命中（**闭区间**，
    /// 所以 `30` 就是「30 天前及更久没动」）。
    ///
    /// - `older_than_days` 夹到 `1..=3650`，避免一次清空或负数越界；
    /// - 命中项按 `updated_at` 升序（最久没动的在前），最多 [`MAX_DRAFTS`] 个；
    /// - `dry_run` 只算不删；
    /// - 单个文件删失败不中断：`deleted` 只算真删掉的，失败的留给下一次并 warn。
    pub fn purge_drafts(&self, older_than_days: i64, dry_run: bool) -> Result<PurgeReport> {
        let days = older_than_days.clamp(1, 3650);
        let mut matched: Vec<DraftSummary> = self
            .list_drafts()?
            .into_iter()
            .filter(|item| item.age_days >= days)
            .collect();
        matched.sort_by(|a, b| {
            updated_millis(a)
                .cmp(&updated_millis(b))
                .then_with(|| a.name.cmp(&b.name))
        });
        matched.truncate(MAX_DRAFTS);
        let names: Vec<String> = matched.into_iter().map(|item| item.name).collect();
        if dry_run {
            return Ok(PurgeReport {
                matched: names.len(),
                deleted: 0,
                names,
            });
        }
        let mut deleted = 0usize;
        for name in &names {
            match self.delete_draft(name) {
                Ok(()) => deleted += 1,
                // 删不掉（被占用、权限、竞态被删…）就留给下一次，不让整批失败。
                Err(err) => {
                    tracing::warn!(draft = %name, %err, "候选技能清理失败，已跳过")
                }
            }
        }
        Ok(PurgeReport {
            matched: names.len(),
            deleted,
            names,
        })
    }

    /// 采纳候选：渲染成技能正文 → `save` 进技能库 → 删掉候选文件。
    ///
    /// `overwrite == false` 且同名技能已存在 → `conflict`；`true` 则覆盖真实技能。
    pub fn promote_draft(&self, name: &str, overwrite: bool) -> Result<Skill> {
        Self::validate_name(name)?;
        let draft = self.read_draft(name)?;
        if !overwrite && self.load(name)?.is_some() {
            return Err(Error::conflict(format!(
                "技能 {name} 已经存在；要覆盖请带 overwrite: true（或先在 /skills 页删掉旧版本）"
            )));
        }
        let content = render_promoted(&draft);
        let skill = self.save(name, &content)?;
        // 技能已经落地，候选文件继续留着只会让人以为它还没被采纳。
        self.delete_draft(name)?;
        Ok(skill)
    }
}

/// 渲染候选文件：frontmatter（扁平 key: value，与技能同风格）+ 正文。
fn render_draft(
    name: &str,
    description: &str,
    body: &str,
    origin: &DraftOrigin,
    proposed_at: &str,
) -> String {
    let description = if description.trim().is_empty() {
        first_line_description(body)
    } else {
        description.trim().to_string()
    };
    let proposed_by = if origin.proposed_by.trim().is_empty() {
        "unknown".to_string()
    } else {
        origin.proposed_by.trim().to_string()
    };
    let mut text = String::new();
    text.push_str("---\n");
    text.push_str(&format!("name: {name}\n"));
    text.push_str(&format!("description: {}\n", quote_value(&description)));
    text.push_str(&format!("proposed-by: {}\n", quote_value(&proposed_by)));
    text.push_str(&format!("proposed-at: {proposed_at}\n"));
    // 写入即「动过」：分档与清理都按这一行算，覆盖同名候选时自然刷新。
    text.push_str(&format!("updated-at: {proposed_at}\n"));
    if let Some(session) = origin
        .source_session
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        text.push_str(&format!("source-session: {}\n", quote_value(session)));
    }
    text.push_str("---\n\n");
    text.push_str(body.trim_end());
    text.push('\n');
    text
}

/// 渲染采纳后的技能正文：description 用候选的、正文原样，另带溯源字段。
fn render_promoted(draft: &Draft) -> String {
    let summary = &draft.summary;
    let mut text = String::new();
    text.push_str("---\n");
    text.push_str(&format!("name: {}\n", summary.name));
    text.push_str(&format!(
        "description: {}\n",
        quote_value(&summary.description)
    ));
    text.push_str("enabled: true\n");
    text.push_str(&format!(
        "proposed-by: {}\n",
        quote_value(&summary.proposed_by)
    ));
    text.push_str(&format!("proposed-at: {}\n", summary.proposed_at));
    if let Some(session) = summary.source_session.as_deref() {
        text.push_str(&format!("source-session: {}\n", quote_value(session)));
    }
    text.push_str("---\n\n");
    text.push_str(draft.body.trim_end());
    text.push('\n');
    text
}

/// frontmatter 取值统一加引号：说明里常有冒号，裸写会截断解析。
fn quote_value(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            '\n' | '\r' => out.push(' '),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// 把一个候选文件解析成 [`Draft`]。文件名是唯一身份，frontmatter 只做提示。
fn assemble_draft(name: &str, meta: &std::fs::Metadata, content: &str) -> Draft {
    let (frontmatter, body, mut warnings) = parse_document(content);
    match frontmatter.get("name") {
        Some(declared) if declared.trim() != name => warnings.push(format!(
            "frontmatter 的 name「{}」与文件名「{name}」不一致，以文件名为准",
            declared.trim()
        )),
        Some(_) => {}
        None => warnings.push("缺少 name 字段，按文件名处理".to_string()),
    }
    let description = frontmatter
        .get("description")
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| first_line_description(&body));
    let (description_chars, thin) = description_metrics(&description);
    let proposed_by = frontmatter
        .get("proposed-by")
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| {
            warnings.push("缺少 proposed-by 字段".to_string());
            "unknown".to_string()
        });
    let proposed_at = match frontmatter.get("proposed-at").map(|text| text.trim()) {
        Some(text) if !text.is_empty() && time::parse_iso(text).is_some() => text.to_string(),
        Some(text) if !text.is_empty() => {
            warnings.push(format!(
                "proposed-at「{text}」不是 RFC3339 时间，改用文件修改时间"
            ));
            iso_from_mtime(meta)
        }
        _ => {
            warnings.push("缺少 proposed-at 字段".to_string());
            iso_from_mtime(meta)
        }
    };
    let source_session = frontmatter
        .get("source-session")
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());
    let updated_at = match frontmatter.get("updated-at").map(|text| text.trim()) {
        // `updated-at` 是分档/清理的权威值：写入路径会刷新它，测试与手工整理也能直接改。
        Some(text) if !text.is_empty() && time::parse_iso(text).is_some() => text.to_string(),
        Some(text) if !text.is_empty() => {
            warnings.push(format!(
                "updated-at「{text}」不是 RFC3339 时间，改用文件修改时间"
            ));
            iso_from_mtime(meta)
        }
        // 老候选没有这一行（或手写文件没写）：退回文件 mtime。
        _ => iso_from_mtime(meta),
    };
    let age_days = age_in_days(&updated_at);
    Draft {
        summary: DraftSummary {
            name: name.to_string(),
            description,
            description_chars,
            thin_description: thin,
            proposed_by,
            proposed_at,
            source_session,
            bytes: content.len() as u64,
            updated_at,
            age_days,
            bucket: DraftBucket::of(age_days),
            warnings,
        },
        body,
    }
}

/// `updated_at` 到现在的天数（向下取整）；解析不了或未来时间一律按 0 算。
fn age_in_days(updated_at: &str) -> i64 {
    time::parse_iso(updated_at)
        .map(|stamp| (time::now_ms() - stamp.timestamp_millis()) / 86_400_000)
        .unwrap_or(0)
        .max(0)
}

/// 排序用的毫秒时间戳；解析不了排最前（当作最久没动）。
fn updated_millis(summary: &DraftSummary) -> i64 {
    time::parse_iso(&summary.updated_at)
        .map(|stamp| stamp.timestamp_millis())
        .unwrap_or(i64::MIN)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0.88.0：`descriptionChars` 与 `thinDescription` 是同一把尺子。
    ///
    /// 覆盖门槛两侧与空串：中文 4 字、恰好 11 字、恰好 12 字、全空白（0 字），
    /// 外加一条首尾带空白的（trim 前后字数一样）。每条都同时断言三件事：
    /// 字数是几、布尔是几、**布尔 == (字数 < 12)**——谁要是把 `trim` 或
    /// `chars()` 挪到只在一处生效，这里立刻红。
    #[test]
    fn description_chars_matches_thin_flag() {
        for (description, chars) in [
            ("起草文档", 4usize),
            ("一二三四五六七八九十一", 11),
            ("一二三四五六七八九十一二", 12),
            ("", 0),
            ("   \t\n  ", 0),
            ("  起草文档  \n", 4),
        ] {
            assert_eq!(
                description_chars(description),
                chars,
                "字数不对：{description:?}"
            );
            assert_eq!(
                thin_description(description),
                chars < THIN_DESCRIPTION_CHARS,
                "布尔必须由同一个字数推出：{description:?}"
            );
        }
        // 边界写死：12 是 0.83.0 起的对外口径（`<` 不是 `<=`）。
        assert_eq!(THIN_DESCRIPTION_CHARS, 12);
        assert!(!thin_description("一二三四五六七八九十一二"));
        assert_eq!(description_chars("一二三四五六七八九十一二"), 12);
    }

    /// 摘要里的两个字段来自**同一次** trim：恰好 12 字 → 字数 12 且**不** thin。
    #[test]
    fn summary_carries_description_chars() {
        let path = std::env::temp_dir().join(format!(
            "lumen-skill-chars-{}-{}.md",
            std::process::id(),
            time::now_ms()
        ));
        std::fs::write(
            &path,
            "---\nname: demo\ndescription: 一二三四五六七八九十一二\n---\n\n正文\n",
        )
        .unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        let content = std::fs::read_to_string(&path).unwrap();
        let skill = assemble("demo", &path, &meta, content);
        let _ = std::fs::remove_file(&path);

        assert_eq!(skill.summary.description_chars, 12);
        assert!(
            !skill.summary.thin_description,
            "恰好 12 字不算 thin，别把 `<` 写成 `<=`"
        );
        assert_eq!(
            skill.summary.description_chars < THIN_DESCRIPTION_CHARS,
            skill.summary.thin_description,
            "摘要里的字数与布尔必须同源"
        );
    }
}
