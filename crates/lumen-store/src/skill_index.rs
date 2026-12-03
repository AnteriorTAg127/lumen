//! 技能检索索引：内存倒排 + 中文二元组，**只在目录真的变了才重读正文**。
//!
//! 为什么需要它：`skill_search` 原本是「逐个技能读全文 + 小写 + 子串匹配」，
//! 也就是每次搜索 O(总字节数) 的读盘。技能几十个时这不是问题，但它会随着
//! 技能库增长线性变慢，而模型一旦养成「先搜一下」的习惯，这个代价就落到每轮
//! 对话上。检索的常见走法是把「读盘」换成「查表」——表建一次，之后按表查。
//!
//! 三个刻意的选择：
//!
//! 1. **指纹只在「目录层」取**：`SkillStore::list()` 本来就给出每个技能的
//!    `name / bytes / updatedAt`，这三样变了才去读正文。所以刷新的代价是
//!    「一次目录扫描 + 少数几个文件的正文」，不是全量重读。
//! 2. **中文按「单字 + 相邻双字」切**：这里没有分词器，也不该为了搜索引一个
//!    词典。双字已经足够把「构建流程」和「构建脚本」区分开，而单字兜住
//!    「构建」这类两字查询里只有一个字命中的情况。
//! 3. **有上限，且上限是文档化的**：词表 10 万、倒排项 200 万、单库 2000 篇。
//!    超了就停止收录新词（`dropped` 计数），搜索仍可用但召回会降——宁可
//!    少召回，也不要把进程内存吃光。
//!
//! 索引是**进程内缓存**，不是持久化数据：进程重启、目录在外被改，都靠
//! [`SkillIndex::refresh`] 的指纹比对自愈；没有 fs watcher，也不需要它。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use lumen_core::{Error, Result};

use crate::SkillStore;

/// 单库最多收录多少篇技能；超出的不索引（仍可被 `skill_read` 读到）。
pub const MAX_INDEX_DOCS: usize = 2_000;
/// 词表上限（去重后的 token 数）。
pub const MAX_VOCABULARY: usize = 100_000;
/// 倒排项上限（所有 posting 里 doc 引用的总数）。
pub const MAX_POSTINGS: usize = 2_000_000;
/// 命中行最多给几条、每行截到多少字符（与工具层展示口径一致）。
const MAX_HIT_LINES: usize = 3;
const HIT_LINE_CHARS: usize = 160;
/// 字段（名字/说明）命中的权重：字段命中比正文命中更说明「这个技能讲的就是它」。
const FIELD_WEIGHT: u32 = 3;
/// 查询 token 超过这个数就按 OR 处理：一句自然语言不可能每个双字都出现在同一篇。
const AND_QUERY_TOKENS: usize = 8;

/// 长文本排序时最多看这么多 token（去重后）。
const RANK_TOKENS: usize = 200;

/// 查询不超过这么多字符时才做「整串子串」加权。
const SUBSTRING_QUERY_CHARS: usize = 40;

/// 稀有词的加权阈值：出现在不超过这么多篇里的词，权重更高。
const RARE_DF: usize = 3;

/// 把一段文本切成检索用的 token。
///
/// - 拉丁字母/数字连写：整词小写（长度 < 2 的单字母丢弃，噪声太大）；
/// - 中日韩字符：每个字一个 token，再相邻两字一个 token；
/// - 其余（标点、空白、emoji）一律当分隔符。
pub fn tokenize(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut last_cjk: Option<char> = None;
    for ch in text.chars() {
        if is_cjk(ch) {
            flush_word(&mut word, &mut out);
            out.push(ch.to_lowercase().to_string());
            if let Some(prev) = last_cjk {
                let mut pair = String::with_capacity(8);
                pair.push(prev);
                pair.push(ch);
                out.push(pair);
            }
            last_cjk = Some(ch);
        } else if ch.is_alphanumeric() {
            last_cjk = None;
            for lower in ch.to_lowercase() {
                word.push(lower);
            }
        } else {
            flush_word(&mut word, &mut out);
            last_cjk = None;
        }
    }
    flush_word(&mut word, &mut out);
    out
}

fn flush_word(word: &mut String, out: &mut Vec<String>) {
    if word.chars().count() >= 2 {
        out.push(std::mem::take(word));
    } else {
        word.clear();
    }
}

/// 中日韩统一表意文字 + 假名 + 谚文：这些文字没有空格分词，只能按字切。
fn is_cjk(ch: char) -> bool {
    matches!(ch as u32,
        0x3040..=0x30FF      // 平假名 / 片假名
        | 0x3400..=0x4DBF    // 扩展 A
        | 0x4E00..=0x9FFF    // 基本区
        | 0xF900..=0xFAFF    // 兼容表意文字
        | 0xAC00..=0xD7AF    // 谚文音节
        | 0x20000..=0x2FA1F  // 扩展 B 及以后
    )
}

/// 一篇被索引的技能。
#[derive(Debug, Clone)]
struct Doc {
    name: String,
    description: String,
    enabled: bool,
    /// 指纹：文件长度 + 修改时间（毫秒），任一变化就重读正文。
    bytes: u64,
    mtime_ms: u128,
    /// 正文里出现过的 token（去重，保留首次出现顺序）。
    tokens: Vec<String>,
    /// 名字与说明里的 token：查询命中这些词时加权——字段命中比正文命中
    /// 更说明「这篇技能讲的就是它」。
    field_tokens: Vec<String>,
    /// 去首尾空白的正文行，用于回填命中行。
    lines: Vec<String>,
}

/// 一条命中。
#[derive(Debug, Clone)]
pub struct SkillMatch {
    pub name: String,
    pub description: String,
    pub enabled: bool,
    pub score: u32,
    pub lines: Vec<String>,
}

/// 一次搜索的结果。
#[derive(Debug, Clone, Default)]
pub struct SearchOutcome {
    /// 命中的技能总数（可能大于 `hits.len()`）。
    pub total: usize,
    /// 本次真正比对过的技能数。
    pub scanned: usize,
    /// 本次因为指纹变化而重读的篇数（0 表示命中缓存）。
    pub refreshed: usize,
    pub hits: Vec<SkillMatch>,
}

/// 索引规模，给页面/体检展示用。
#[derive(Debug, Clone, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexStats {
    pub docs: usize,
    pub tokens: usize,
    pub postings: usize,
    /// 因为超过上限而没有收录的篇数/词数。
    pub dropped_docs: usize,
    pub dropped_tokens: usize,
    /// 上次刷新重读的篇数。
    pub refreshed: usize,
}

/// 给提示词用的轻量行：只有渲染清单需要的三个字段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRow {
    pub name: String,
    pub description: String,
    pub enabled: bool,
}

#[derive(Default)]
pub struct SkillIndex {
    docs: Vec<Doc>,
    postings: HashMap<String, Vec<u32>>,
    dropped_tokens: usize,
    refreshed: usize,
}

impl SkillIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stats(&self) -> IndexStats {
        IndexStats {
            docs: self.docs.len(),
            tokens: self.postings.len(),
            postings: self.postings.values().map(Vec::len).sum(),
            dropped_docs: 0,
            dropped_tokens: self.dropped_tokens,
            refreshed: self.refreshed,
        }
    }

    /// 按指纹刷新：只重读「新增或变了」的正文，删掉的技能从表里摘掉。
    ///
    /// 索引重建是整表重建（几百篇、几毫秒），不做增量维护：增量表一旦有 bug
    /// 就是「搜不到」，而全量重建的正确性可以直接用单测钉住。
    pub fn refresh(&mut self, store: &SkillStore) -> Result<usize> {
        // 自己扫目录 + `metadata`，不走 `SkillStore::list()`：后者为了拿 description
        // 会把每篇正文都读一遍，刷新就失去意义了（2000 篇技能 × 每轮一次）。
        let scanned = scan_skills(store.root())?;
        let mut fresh: Vec<Doc> = Vec::with_capacity(scanned.len());
        let mut refreshed = 0usize;
        for entry in scanned.iter().take(MAX_INDEX_DOCS) {
            if let Some(existing) = self.docs.iter().find(|doc| {
                doc.name == entry.name && doc.bytes == entry.bytes && doc.mtime_ms == entry.mtime_ms
            }) {
                fresh.push(existing.clone());
                continue;
            }
            match store.read(&entry.name) {
                Ok(skill) => {
                    refreshed += 1;
                    fresh.push(Doc {
                        name: skill.summary.name.clone(),
                        description: skill.summary.description.clone(),
                        enabled: skill.summary.enabled,
                        bytes: skill.summary.bytes,
                        mtime_ms: entry.mtime_ms,
                        tokens: unique_tokens(&skill.body),
                        field_tokens: unique_tokens(&format!(
                            "{} {}",
                            skill.summary.name, skill.summary.description
                        )),
                        lines: skill
                            .body
                            .lines()
                            .map(|line| line.trim().to_string())
                            .filter(|line| !line.is_empty())
                            .collect(),
                    });
                }
                Err(err) => {
                    // 坏文件不阻断刷新：这一篇本轮不索引，下次变了再试。
                    tracing::warn!(skill = %entry.name, %err, "索引刷新时读取失败，已跳过");
                }
            }
        }
        fresh.sort_by(|a, b| a.name.cmp(&b.name));
        self.docs = fresh;
        self.rebuild_postings();
        self.refreshed = refreshed;
        Ok(refreshed)
    }

    fn rebuild_postings(&mut self) {
        let mut postings: HashMap<String, Vec<u32>> = HashMap::new();
        let mut total = 0usize;
        let mut dropped = 0usize;
        for (idx, doc) in self.docs.iter().enumerate() {
            // 名字的 token 也进倒排（查询侧再按字段命中加权）：字段名里出现过的词，
            // 说明这篇技能「讲的就是它」，不该因为只出现在名字里就搜不到。
            let mut seen: Vec<&String> = doc.field_tokens.iter().collect();
            seen.extend(doc.tokens.iter());
            for token in seen {
                let known = postings.contains_key(token);
                if !known && postings.len() >= MAX_VOCABULARY {
                    dropped += 1;
                    continue;
                }
                if total >= MAX_POSTINGS {
                    dropped += 1;
                    continue;
                }
                let entry = postings.entry(token.clone()).or_default();
                if entry.last() == Some(&(idx as u32)) {
                    continue;
                }
                entry.push(idx as u32);
                total += 1;
            }
        }
        self.postings = postings;
        self.dropped_tokens = dropped;
    }

    /// 检索（短查询）：**AND 语义** —— 每个 token 都得命中。
    ///
    /// 词表只有字与双字，OR 会让「含关键字」也命中「关键词」这类查询：召回高了、
    /// 噪声也高了；AND 更接近原来子串匹配的直觉。token 多于
    /// [`AND_QUERY_TOKENS`] 时自动退回 OR（见 [`Self::rank`] 的说明）。
    pub fn search(
        &mut self,
        store: &SkillStore,
        query: &str,
        limit: usize,
    ) -> Result<SearchOutcome> {
        let refreshed = self.refresh(store)?;
        let limit = limit.clamp(1, 50);
        let tokens = query_tokens(query);
        if tokens.is_empty() {
            return Ok(self.empty(refreshed));
        }
        let require_all = tokens.len() <= AND_QUERY_TOKENS;
        Ok(self.collect(tokens, query, require_all, limit, refreshed))
    }

    /// 相关度排序（长文本）：**OR 语义**，命中越多越靠前，不要求全中。
    ///
    /// 调用方是提示词里「按本轮话题挑技能」：输入是一句自然语言，不是搜索词——
    /// 一句话不可能每个双字都出现在同一篇技能里，硬套 AND 会一条都挑不出来。
    pub fn rank(&mut self, store: &SkillStore, text: &str, limit: usize) -> Result<SearchOutcome> {
        let refreshed = self.refresh(store)?;
        let limit = limit.clamp(1, 50);
        Ok(self.rank_after_refresh(text, limit, refreshed))
    }

    /// 挑出本轮要展示的技能（提示词里的「可用技能」小节）。
    ///
    /// 先按 `query` 的相关度取前 `slots` 个，再按名字升序补齐；`allowed` 是会话
    /// 技能白名单（`None` = 不限制）。返回 `(挑中的行, 白名单内总数)`——总数大于
    /// 挑中数时，调用方要告诉模型「还有更多，用 skill_search 搜」。
    pub fn pick(
        &mut self,
        store: &SkillStore,
        query: &str,
        slots: usize,
        allowed: Option<&[String]>,
    ) -> Result<(Vec<SkillRow>, usize)> {
        self.refresh(store)?;
        let keep = |doc: &&Doc| {
            doc.enabled && allowed.is_none_or(|names| names.iter().any(|name| name == &doc.name))
        };
        let total = self.docs.iter().filter(|doc| keep(doc)).count();
        if total == 0 {
            return Ok((Vec::new(), 0));
        }
        let mut picked: Vec<SkillRow> = Vec::new();
        let push = |doc: &Doc, picked: &mut Vec<SkillRow>| {
            if picked.iter().any(|row| row.name == doc.name) {
                return;
            }
            picked.push(SkillRow {
                name: doc.name.clone(),
                description: doc.description.clone(),
                enabled: doc.enabled,
            });
        };
        if !query.trim().is_empty() {
            let outcome = self.rank_after_refresh(query, slots, 0);
            for hit in &outcome.hits {
                if let Some(doc) = self.docs.iter().find(|doc| doc.name == hit.name) {
                    if keep(&doc) && picked.len() < slots {
                        push(doc, &mut picked);
                    }
                }
            }
        }
        for doc in self.docs.iter() {
            if picked.len() >= slots {
                break;
            }
            if keep(&doc) {
                push(doc, &mut picked);
            }
        }
        Ok((picked, total))
    }

    /// `rank` 的「已经刷新过」版本：`pick` 先刷新一次，不该为排序再扫一遍目录。
    fn rank_after_refresh(&self, text: &str, limit: usize, refreshed: usize) -> SearchOutcome {
        let mut tokens = query_tokens(text);
        // 长文本去重后可能有几百个 token：只取前 [`RANK_TOKENS`] 个，后面的边际
        // 收益极低，而每个 token 都要遍历一遍倒排表。
        tokens.truncate(RANK_TOKENS);
        if tokens.is_empty() {
            return self.empty(refreshed);
        }
        self.collect(tokens, text, false, limit, refreshed)
    }

    fn empty(&self, refreshed: usize) -> SearchOutcome {
        SearchOutcome {
            total: 0,
            scanned: self.docs.len(),
            refreshed,
            hits: Vec::new(),
        }
    }

    fn collect(
        &self,
        tokens: Vec<String>,
        query: &str,
        require_all: bool,
        limit: usize,
        refreshed: usize,
    ) -> SearchOutcome {
        let scanned = self.docs.len();
        let lower = query.trim().to_lowercase();
        // 只有短查询才做「整串子串」加权：长文本几乎不可能整段出现在正文里。
        let substring = lower.chars().count() <= SUBSTRING_QUERY_CHARS;
        let mut lists: Vec<&Vec<u32>> = Vec::with_capacity(tokens.len());
        for token in &tokens {
            match self.postings.get(token) {
                Some(list) => lists.push(list),
                // AND 时缺一个 token 就整轮没有命中；OR 时跳过它继续。
                None if require_all => return self.empty(refreshed),
                None => {}
            }
        }
        if lists.is_empty() {
            return self.empty(refreshed);
        }
        let mut scores: HashMap<u32, u32> = HashMap::new();
        if require_all {
            // 取最短的表当候选集，再逐个 token 二分确认。
            let shortest = lists
                .iter()
                .enumerate()
                .min_by_key(|(_, list)| list.len())
                .map(|(idx, _)| idx)
                .unwrap_or(0);
            for &doc_index in lists[shortest] {
                let mut all_hit = true;
                let mut score = 0u32;
                for list in &lists {
                    if list.binary_search(&doc_index).is_err() {
                        all_hit = false;
                        break;
                    }
                    // 稀有词（≤ RARE_DF 篇）加倍。
                    score += if list.len() <= RARE_DF { 2 } else { 1 };
                }
                if all_hit {
                    scores.insert(doc_index, score);
                }
            }
        } else {
            for list in &lists {
                // 稀有词（≤ RARE_DF 篇）加倍。
                let weight = if list.len() <= RARE_DF { 2 } else { 1 };
                for &doc_index in list.iter() {
                    *scores.entry(doc_index).or_default() += weight;
                }
            }
        }
        for (doc_index, score) in scores.iter_mut() {
            let doc = &self.docs[*doc_index as usize];
            for token in &tokens {
                // `field_tokens` 是「首次出现顺序」而不是字典序（tokenize 的输出
                // 就是那样），这里只能线性找——它只有几十个元素。
                if doc.field_tokens.iter().any(|field| field == token) {
                    *score += FIELD_WEIGHT;
                }
            }
            if substring && !lower.is_empty() {
                if doc.name.to_lowercase().contains(&lower) {
                    *score += 40;
                } else if doc.description.to_lowercase().contains(&lower) {
                    *score += 20;
                }
            }
        }
        let mut ranked: Vec<(u32, u32)> = scores.into_iter().collect();
        ranked.sort_by(|a, b| {
            b.1.cmp(&a.1).then_with(|| {
                self.docs[a.0 as usize]
                    .name
                    .cmp(&self.docs[b.0 as usize].name)
            })
        });
        let total = ranked.len();
        let hits = ranked
            .into_iter()
            .take(limit)
            .map(|(idx, score)| {
                let doc = &self.docs[idx as usize];
                SkillMatch {
                    name: doc.name.clone(),
                    description: doc.description.clone(),
                    enabled: doc.enabled,
                    score,
                    lines: match_lines(doc, &lower, &tokens),
                }
            })
            .collect();
        SearchOutcome {
            total,
            scanned,
            refreshed,
            hits,
        }
    }
}

/// 命中行：优先整串子串，其次任一 token；最多 [`MAX_HIT_LINES`] 行。
fn match_lines(doc: &Doc, lower_query: &str, tokens: &[String]) -> Vec<String> {
    doc.lines
        .iter()
        .filter(|line| {
            let lower_line = line.to_lowercase();
            (!lower_query.is_empty() && lower_line.contains(lower_query))
                || tokens
                    .iter()
                    .any(|token| lower_line.contains(token.as_str()))
        })
        .take(MAX_HIT_LINES)
        .map(|line| clip_line(line))
        .collect()
}

/// 查询用的 token：有双字/整词时丢掉单字（单字的信息已包含在双字里），
/// 只查单字时才退回单字——这样「关键词」不会命中「关键字」。
pub fn query_tokens(text: &str) -> Vec<String> {
    let all = unique_tokens(text);
    let strong: Vec<String> = all
        .iter()
        .filter(|token| !is_single_cjk(token))
        .cloned()
        .collect();
    if strong.is_empty() {
        all
    } else {
        strong
    }
}

/// 单个中日韩字符（字节长度 ≥ 3 且字符数 1）。
fn is_single_cjk(token: &str) -> bool {
    let mut chars = token.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) => is_cjk(ch),
        _ => false,
    }
}

/// 扫技能库：只要名字与指纹（长度 + 修改时间），不读正文。
fn scan_skills(root: &Path) -> Result<Vec<ScannedSkill>> {
    let entries = match std::fs::read_dir(root) {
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
        if !SkillStore::is_valid_name(&name) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(entry.path().join("SKILL.md")) else {
            continue;
        };
        let mtime_ms = meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|delta| delta.as_millis())
            .unwrap_or(0);
        out.push(ScannedSkill {
            name,
            bytes: meta.len(),
            mtime_ms,
        });
    }
    out.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(out)
}

/// 一次目录扫描的结果：名字 + 指纹。
struct ScannedSkill {
    name: String,
    bytes: u64,
    mtime_ms: u128,
}

/// 去重的 token 序列（保留首次出现顺序，保证打分与命中行稳定）。
fn unique_tokens(text: &str) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    tokenize(text)
        .into_iter()
        .filter(|token| seen.insert(token.clone()))
        .collect()
}

fn clip_line(line: &str) -> String {
    let mut text: String = line.chars().take(HIT_LINE_CHARS).collect();
    if line.chars().count() > HIT_LINE_CHARS {
        text.push('…');
    }
    text
}

/// 进程内共享的索引：以技能库根目录为键。
///
/// 工具、HTTP、CLI 都是同一份规则；共享一份索引能让同一次对话里的多次搜索
/// 只付一次读盘代价。测试里每个 `TempDir` 有独立根目录，互不干扰。
static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<SkillIndex>>>>> = OnceLock::new();

pub fn shared_index(root: &Path) -> Arc<Mutex<SkillIndex>> {
    let registry = REGISTRY.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = registry.lock().unwrap_or_else(|poison| poison.into_inner());
    guard
        .entry(root.to_path_buf())
        .or_insert_with(|| Arc::new(Mutex::new(SkillIndex::new())))
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Tmp(PathBuf);

    impl Tmp {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "lumen-skill-index-{}",
                lumen_core::ids::prefixed("temp")
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn store(&self) -> SkillStore {
            SkillStore::new(self.0.join("skills"))
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 造一份合法 SKILL.md：frontmatter 写名字与说明，正文就是 body。
    fn md(name: &str, description: &str, body: &str) -> String {
        format!("---\nname: {name}\ndescription: \"{description}\"\n---\n{body}\n")
    }

    #[test]
    fn refresh_only_rereads_changed_docs() {
        let tmp = Tmp::new();
        let store = tmp.store();
        store
            .save("alpha-one", &md("alpha-one", "说明", "构建流程与关键词"))
            .unwrap();
        store
            .save("beta-two", &md("beta-two", "说明", "发布流程"))
            .unwrap();
        let mut index = SkillIndex::default();
        assert_eq!(index.refresh(&store).unwrap(), 2, "首轮全读");
        assert_eq!(index.refresh(&store).unwrap(), 0, "没变就不重读");

        store
            .save(
                "alpha-one",
                &md("alpha-one", "说明", "构建流程与关键词，补一句"),
            )
            .unwrap();
        assert_eq!(index.refresh(&store).unwrap(), 1, "只重读变的那篇");

        store.delete("beta-two").unwrap();
        assert_eq!(index.refresh(&store).unwrap(), 0, "删除不触发重读");
        let outcome = index.search(&store, "发布流程", 5).unwrap();
        assert_eq!(outcome.total, 0, "删掉的技能不该再命中");
        assert_eq!(outcome.scanned, 1);
    }

    #[test]
    fn long_hit_lines_are_clipped_with_ellipsis() {
        let tmp = Tmp::new();
        let store = tmp.store();
        let long = format!("构建流程说明：{}", "很长的正文".repeat(80));
        store
            .save(
                "alpha-one",
                &md("alpha-one", "说明", &format!("前言\n{long}\n结尾")),
            )
            .unwrap();
        let mut index = SkillIndex::default();
        let outcome = index.search(&store, "构建流程", 5).unwrap();
        assert_eq!(outcome.hits.len(), 1);
        let hit = &outcome.hits[0];
        assert_eq!(hit.lines.len(), 1, "只有一行含查询词");
        let line = &hit.lines[0];
        assert!(line.chars().count() <= HIT_LINE_CHARS + 1, "{line}");
        assert!(line.ends_with('…'), "长行要有省略号：{line}");
    }

    #[test]
    fn short_query_needs_every_token_but_a_sentence_falls_back_to_or() {
        let tmp = Tmp::new();
        let store = tmp.store();
        store
            .save(
                "deploy",
                &md("deploy", "部署流程", "先构建再发布，最后回滚演练"),
            )
            .unwrap();
        store
            .save("release", &md("release", "发版说明", "整理提交历史"))
            .unwrap();
        let mut index = SkillIndex::default();

        // 短查询（≤ AND_QUERY_TOKENS 个 token）要求全中：「流程回滚」拆出
        // 流程 / 程回 / 回滚，没有一篇同时含这三者。
        let strict = index.search(&store, "流程回滚", 5).unwrap();
        assert_eq!(strict.total, 0, "短查询走 AND：{:?}", strict.hits);

        // 一句话（token 多）自动退回 OR：两篇都能命中，`deploy` 分更高。
        let sentence = "帮我按部署流程把服务发布上去，顺便看看发版说明";
        let loose = index.search(&store, sentence, 5).unwrap();
        assert_eq!(loose.total, 2, "{:?}", loose.hits);
        assert_eq!(loose.hits[0].name, "deploy");

        // `rank` 是给长文本用的同一个 OR 口径。
        let ranked = index.rank(&store, sentence, 5).unwrap();
        assert_eq!(ranked.total, 2, "{:?}", ranked.hits);
        assert_eq!(ranked.hits[0].name, "deploy");
        assert!(ranked.hits[0].score > ranked.hits[1].score);
    }

    #[test]
    fn five_hundred_skills_index_in_one_pass() {
        let tmp = Tmp::new();
        let store = tmp.store();
        for index in 0..500 {
            let name = format!("skill-{index:03}");
            store
                .save(
                    &name,
                    &md(
                        &name,
                        &format!("技能 {index}"),
                        &format!("正文 {index} 部署 流程"),
                    ),
                )
                .unwrap();
        }
        let mut index = SkillIndex::default();
        let outcome = index.search(&store, "部署", 5).unwrap();
        assert_eq!(outcome.scanned, 500);
        assert_eq!(outcome.refreshed, 500, "第一次全读");
        assert_eq!(outcome.hits.len(), 5);
        assert_eq!(outcome.total, 500);

        // 第二遍不改文件：一篇都不该重读。
        let again = index.search(&store, "部署", 5).unwrap();
        assert_eq!(again.refreshed, 0, "没变就不重读正文");
        assert_eq!(again.total, 500);
        let stats = index.stats();
        assert_eq!(stats.docs, 500);
        assert!(
            stats.tokens > 500,
            "双字 token 应该有一批：{}",
            stats.tokens
        );
    }

    #[test]
    fn pick_fills_slots_and_honors_allowlist() {
        let tmp = Tmp::new();
        let store = tmp.store();
        for index in 0..5 {
            let name = format!("skill-{index:02}");
            store
                .save(
                    &name,
                    &md(&name, &format!("说明 {index}"), &format!("正文 {index}")),
                )
                .unwrap();
        }
        store
            .save(
                "skill-off",
                "---\nname: skill-off\ndescription: 停用\nenabled: false\n---\n正文\n",
            )
            .unwrap();

        let mut index = SkillIndex::default();
        let (rows, total) = index.pick(&store, "", 2, None).unwrap();
        assert_eq!(total, 5, "停用的不算总数");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "skill-00", "无查询时按名字升序");

        let (rows, total) = index
            .pick(&store, "", 10, Some(&["skill-03".to_string()]))
            .unwrap();
        assert_eq!(total, 1);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "skill-03");

        // 一句话挑技能：命中的排在字母序之前。
        store
            .save("zzz-deploy", &md("zzz-deploy", "部署流程", "部署与回滚"))
            .unwrap();
        let (rows, total) = index.pick(&store, "帮我按部署流程发布", 2, None).unwrap();
        assert_eq!(total, 6);
        assert_eq!(rows[0].name, "zzz-deploy", "相关度优先");
    }

    #[test]
    fn field_hits_outrank_body_hits() {
        let tmp = Tmp::new();
        let store = tmp.store();
        // 两篇都命中「部署」，但只有 zeta 把它写在说明里。
        store
            .save("alpha-one", &md("alpha-one", "别的东西", "部署之前先备份"))
            .unwrap();
        store
            .save("zeta-nine", &md("zeta-nine", "部署清单", "没什么特别的"))
            .unwrap();
        let mut index = SkillIndex::default();
        let outcome = index.search(&store, "部署", 5).unwrap();
        assert_eq!(outcome.total, 2, "{:?}", outcome.hits);
        assert_eq!(outcome.hits[0].name, "zeta-nine", "字段命中要排前");
    }

    #[test]
    fn description_words_are_searchable() {
        let tmp = Tmp::new();
        let store = tmp.store();
        store
            .save(
                "alpha-one",
                &md("alpha-one", "只在说明里的秘密词", "正文无关"),
            )
            .unwrap();
        let mut index = SkillIndex::default();
        let outcome = index.search(&store, "秘密词", 5).unwrap();
        assert_eq!(outcome.total, 1, "说明里的词也要能搜到");
        assert_eq!(outcome.hits[0].name, "alpha-one");
    }

    #[test]
    fn tokenizer_splits_latin_and_pairs_cjk() {
        let tokens = tokenize("Release Notes：发版流程 v2");
        assert!(tokens.contains(&"release".to_string()));
        assert!(tokens.contains(&"notes".to_string()));
        assert!(tokens.contains(&"发".to_string()), "{tokens:?}");
        assert!(tokens.contains(&"发版".to_string()), "{tokens:?}");
        assert!(tokens.contains(&"版流".to_string()), "{tokens:?}");
        assert!(tokens.contains(&"流程".to_string()), "{tokens:?}");
        // 单字母 `v` 被丢弃，数字 `2` 也丢弃（长度 < 2）。
        assert!(!tokens.iter().any(|t| t == "v"));
    }

    #[test]
    fn tokenizer_drops_punctuation_and_keeps_long_words() {
        let tokens = tokenize("a, bb ... ccc!!");
        assert_eq!(tokens, vec!["bb".to_string(), "ccc".to_string()]);
    }

    #[test]
    fn unique_tokens_keeps_first_seen_order() {
        let tokens = unique_tokens("构建 构建 流程");
        // 顺序是「字先、双字后」：读到第二个字时才可能凑出双字，
        // 所以 `构` 在 `建` 与 `构建` 之前。
        let expected: Vec<String> = ["构", "建", "构建", "流", "程", "流程"]
            .iter()
            .map(|token| (*token).to_string())
            .collect();
        assert_eq!(tokens, expected);
    }

    #[test]
    fn cjk_bigram_can_tell_neighbouring_phrases_apart() {
        let a = unique_tokens("构建流程");
        let b = unique_tokens("构建脚本");
        assert!(a.contains(&"构建".to_string()));
        assert!(b.contains(&"构建".to_string()));
        assert!(!a.contains(&"脚本".to_string()));
    }
}
