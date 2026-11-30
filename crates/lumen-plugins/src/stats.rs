//! 插件运行时台账：谁被调用了多少次、失败几次、钩子跑了几趟、每次跑多久、最近一次错误是什么。
//!
//! # 为什么在进程内
//!
//! 台账只回答「这个进程里插件跑得怎么样」：它跟着 [`crate::PluginHost`] 一起生，进程重启即清零。
//! 落库的那份是 `plugin_logs`（插件自己写的日志），两者的口径不同——日志是插件想说的，
//! 台账是宿主看到的，所以这里不写库，也不和日志混在一起。
//!
//! 进程内这份仍然只做「当前值」；要跨重启看趋势，宿主每 60 秒调一次
//! [`StatsRegistry::delta_batch`]，把「上次提交以来的增量」交给 `plugin_stats_daily`
//! 按天累加（见 `lumen-store::plugin_stats`）。增量与清理都在这里：台账自己不碰 SQLite。
//!
//! # 两段式：先取增量、再提交
//!
//! [`StatsRegistry::delta_batch`] 只把「当前 − 已提交水位」拷出来，**不动水位**；调用方
//! 写库成功之后再 [`commit_delta`](StatsRegistry::commit_delta) 这个批次的 `generation`。
//! 于是「写库失败」不再等于「丢掉这一分钟」：水位没动，下一轮 [`delta_batch`]
//! (StatsRegistry::delta_batch) 里那一份还在。
//!
//! 老的单段口子 [`take_delta`](StatsRegistry::take_delta) 保留为
//! 「取完立刻提交」的兼容包装——语义上等于「我确定不会失败」。
//!
//! # 只收两种结局
//!
//! - 工具 / 页面动作调用：[`CallOutcome`]（成功 / 出错 / 超时）；
//! - 钩子回调：[`HookOutcomeKind`]（放行 / 拦截 / 出错），超时另算（见
//!   [`StatsRegistry::record_hook_timeout`]）。
//!
//! 耗时一律由调用方用 `Instant` 量好再传进来（微秒），台账只做累加：
//! 这样「插件跑了多久」和「宿主等了多久」是同一个数，不用在两处各算一遍。

use std::collections::BTreeMap;

use parking_lot::Mutex;

/// 一次工具 / 页面动作调用的结局。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallOutcome {
    /// 正常返回（不论 guest 里业务成败，宿主这边没有错误）。
    Ok,
    /// 宿主或 guest 报错，`message` 是给台账看的一句话（进了 `last_error`）。
    Error { message: String },
    /// 超过外层硬超时（[`crate::runtime::DEFAULT_CALL_TIMEOUT`] + 500ms）。
    ///
    /// 单独一个变体而不是「带特殊文案的 Error」：超时要能被单独计数，
    /// 否则「插件慢」和「插件坏」在数字上分不开。
    Timeout,
}

/// 一次钩子回调的结局；只有 `tool.before` 能真的拦住调用（`deny`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookOutcomeKind {
    /// 放行：没写 `action`，或写了别的东西（宿主是**默认放行**的，见 `hooks::verdict`）。
    Allow,
    /// 拦截：返回了 `{"action":"deny"}`。
    Deny,
    /// 调用本身失败（trap / 未声明 / 线程异常）。钩子是 fail-open 的：失败只记数，不拦。
    Error,
}

/// 单个插件的运行时累计值。
///
/// 全是大整数 / 可空字符串：没有 `chrono` 类型、没有枚举，方便 API 层直接摊成 JSON。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginStats {
    /// 工具与页面动作的调用次数（含失败与超时）。
    pub calls: u64,
    /// 其中失败的次数（往 `Err` 走，或返回了 `ToolOutput::is_error`）。
    pub failures: u64,
    /// 钩子回调次数（含失败，不含「钩子没声明」这类宿主校验）。
    pub hook_runs: u64,
    /// 其中被插件 `deny` 的次数。
    pub hook_denials: u64,
    /// 超时次数（工具 / 页面动作 / 钩子都算）。
    pub timeouts: u64,
    /// 所有运行耗时的总和（微秒）。
    pub total_micros: u64,
    /// 单次最长耗时（微秒）。
    pub max_micros: u64,
    /// 最近一次错误的一句话；成功不会把它清空（「最近一次错误」比「现在是否健康」有用）。
    pub last_error: Option<String>,
    /// 上面那句话发生的时间（RFC3339）。
    pub last_error_at: Option<String>,
    /// 最近一次被调用的时间（RFC3339）；只跑过钩子也有。
    pub last_call_at: Option<String>,
}

impl PluginStats {
    /// 平均耗时（微秒）。
    ///
    /// 分母是「跑过几次」= 调用 + 钩子：两者都进了 [`total_micros`](Self::total_micros)，
    /// 分母取其中一个就会算偏。一次都没跑过时是 0（调用方负责把这种行藏起来）。
    pub fn avg_micros(&self) -> u64 {
        let runs = self.calls + self.hook_runs;
        if runs == 0 {
            return 0;
        }
        self.total_micros / runs
    }
}

/// 两次 flush 之间攒下来的增量。
///
/// 字段取 [`PluginStats`] 里**可累加**的那部分：宿主每 60 秒取一次
/// [`StatsDeltaBatch`]（见 [`StatsRegistry::delta_batch`]），写库成功之后才提交，
/// 把这批增量按天累加进 `plugin_stats_daily`。
///
/// `last_error` 是「这段时间里最后一句错误」，不是全天累计的列表：同一行里更早的
/// 错误原文由落库时的 `COALESCE` 保住，所以这里没新错误就给 `None`。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatsDelta {
    pub calls: u64,
    pub failures: u64,
    pub hook_runs: u64,
    pub hook_denials: u64,
    pub timeouts: u64,
    pub total_micros: u64,
    pub max_micros: u64,
    pub last_error: Option<String>,
}

impl StatsDelta {
    /// 这段时间没有任何新流量（错误永远伴随计数，所以只看计数就够）。
    pub fn is_empty(&self) -> bool {
        self.calls == 0
            && self.failures == 0
            && self.hook_runs == 0
            && self.hook_denials == 0
            && self.timeouts == 0
            && self.total_micros == 0
            && self.max_micros == 0
    }
}

/// 一次 flush 的候选增量：还没提交，写库成功之后才推进水位。
///
/// 由 [`StatsRegistry::delta_batch`] 产出、[`StatsRegistry::commit_delta`] 消费。两者的
/// 分工就一句话：**取不算数，提交才算数**——写库失败时不提交，这一份下一轮还在。
///
/// 同一 `generation` 的批次必须自洽：`entries` 里的每个数字都是「生成这一刻」的差值。
/// 批次生成之后又有新流量时，下一轮 `delta_batch` 会给出**新** `generation` 的新批次，
/// 旧批次如果还能提交，推进的也只是它自己那份（不会把新流量一起吞掉）。
#[derive(Debug, Clone, Default)]
pub struct StatsDeltaBatch {
    /// 批次号，单调递增。提交时原样交回 [`StatsRegistry::commit_delta`]。
    ///
    /// 起点是 1，`0` 表示「没有批次」（`Default`）。[`StatsRegistry::reset`] 会让它前进一格，
    /// 于是一份「清零之前取的」批次回来后提交不上——清零后的台账不会被旧数写回去。
    pub generation: u64,
    /// 插件 id → 增量，按 id 升序（与 [`StatsRegistry::snapshot`] 同序）。
    pub entries: Vec<(String, StatsDelta)>,
    /// 私有：本批交出去的 `pending_max`（插件 id → 微秒）。
    ///
    /// 提交时用来判断「这一窗的最慢值有没有被生成批次之后的新流量顶掉」：还被顶着就不清，
    /// 让下一批再报一遍（`max_micros` 落库是 `MAX()` 语义，重复报同一个数不会把数字算大）。
    watermark: BTreeMap<String, u64>,
}

impl StatsDeltaBatch {
    /// 这一批一个插件都没有（这个周期里没有新流量）。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 这一批里有几个插件。
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

/// 台账的内部状态：当前值 + 已提交水位 + 最近一批。
///
/// `persisted` 是「已经提交进库」的那份计数，增量就是「`current` − `persisted`」。
/// `pending_max` / `pending_error` 单独记，因为「这段时间里最慢的一次」「这段时间里最后
/// 一句错误」都推不出来：昨天最慢 5s、今天最慢 3s 时，当前最大值减去游标是 0，可今天
/// 这一行该记 3s。
#[derive(Debug, Default)]
struct Ledger {
    current: BTreeMap<String, PluginStats>,
    persisted: BTreeMap<String, PluginStats>,
    pending_max: BTreeMap<String, u64>,
    pending_error: BTreeMap<String, String>,
    /// 最近一次发出去的批次；没有新流量时重复 `delta_batch` 直接返回它（`generation` 不变）。
    latest: Option<StatsDeltaBatch>,
    /// `latest` 生成时的记账代数：与 `revision` 不等就说明期间有新流量，要重算。
    latest_revision: u64,
    /// 每记一笔 +1，只用来判断 `latest` 是不是过时（不是数据，不进库）。
    revision: u64,
    /// 已经发出去的最后一个批次号；`reset` 也会 +1，让在飞的旧批次作废。
    generation: u64,
}

impl Ledger {
    fn note_timing(&mut self, plugin: &str, micros: u64) {
        let max = self.pending_max.entry(plugin.to_string()).or_insert(0);
        *max = (*max).max(micros);
    }

    /// 记了一笔：让缓存的 `latest` 失效。
    fn bump_revision(&mut self) {
        self.revision = self.revision.saturating_add(1);
    }

    /// 生成（或复用）当前未提交的批次。**不动水位**。
    fn build_batch(&mut self) -> StatsDeltaBatch {
        if let Some(batch) = &self.latest {
            if self.latest_revision == self.revision {
                return batch.clone();
            }
        }
        let mut entries = Vec::new();
        let mut watermark = BTreeMap::new();
        for (id, current) in &self.current {
            let prev = self.persisted.get(id);
            let delta = StatsDelta {
                calls: current.calls.saturating_sub(prev.map_or(0, |p| p.calls)),
                failures: current
                    .failures
                    .saturating_sub(prev.map_or(0, |p| p.failures)),
                hook_runs: current
                    .hook_runs
                    .saturating_sub(prev.map_or(0, |p| p.hook_runs)),
                hook_denials: current
                    .hook_denials
                    .saturating_sub(prev.map_or(0, |p| p.hook_denials)),
                timeouts: current
                    .timeouts
                    .saturating_sub(prev.map_or(0, |p| p.timeouts)),
                total_micros: current
                    .total_micros
                    .saturating_sub(prev.map_or(0, |p| p.total_micros)),
                max_micros: self.pending_max.get(id).copied().unwrap_or(0),
                last_error: self.pending_error.get(id).cloned(),
            };
            if delta.is_empty() {
                continue;
            }
            watermark.insert(id.clone(), delta.max_micros);
            entries.push((id.clone(), delta));
        }
        self.generation = self.generation.saturating_add(1);
        let batch = StatsDeltaBatch {
            generation: self.generation,
            entries,
            watermark,
        };
        self.latest = Some(batch.clone());
        self.latest_revision = self.revision;
        batch
    }

    /// 提交最近一批：`generation` 对不上就什么都不做。
    ///
    /// 推进水位用的是**批次自己那份差**（`persisted += delta`），不是「把 `persisted` 抄成
    /// `current`」：批次生成之后新到的流量不在这一批里，抄 current 会把它一起标成已提交，
    /// 那才是真的丢数。
    fn commit(&mut self, generation: u64) -> bool {
        match &self.latest {
            Some(batch) if batch.generation == generation => {}
            _ => return false,
        }
        let Some(batch) = self.latest.take() else {
            return false;
        };
        for (id, delta) in &batch.entries {
            let entry = self.persisted.entry(id.clone()).or_default();
            entry.calls = entry.calls.saturating_add(delta.calls);
            entry.failures = entry.failures.saturating_add(delta.failures);
            entry.hook_runs = entry.hook_runs.saturating_add(delta.hook_runs);
            entry.hook_denials = entry.hook_denials.saturating_add(delta.hook_denials);
            entry.timeouts = entry.timeouts.saturating_add(delta.timeouts);
            entry.total_micros = entry.total_micros.saturating_add(delta.total_micros);
            // 窗口值只在「交出去之后没被新流量顶掉」时才清：否则那一笔更慢的调用
            // （或更晚的错误）就既不在这一批、也不在下一批。
            let reported_max = batch.watermark.get(id).copied().unwrap_or(0);
            if self.pending_max.get(id).copied() == Some(reported_max) {
                self.pending_max.remove(id);
            }
            if self.pending_error.get(id).map(String::as_str) == delta.last_error.as_deref() {
                self.pending_error.remove(id);
            }
        }
        true
    }
}

/// 所有插件的运行时台账。
///
/// 一把 `Mutex` 兜住整张表：写入发生在插件调用线程，读发生在 API handler，
/// 粒度是「一行」，锁里只做算术，不会碰到 wasm 或 IO。水位与批次也在同一把锁里，
/// 所以 `delta_batch` / `commit_delta` 与 `record_*` 之间不会出现「取走一半、丢掉一半」。
///
/// 锁里只拷贝、不算 IO：`delta_batch` 返回的是克隆，提交是纯算术，写库在锁外做——
/// 一次慢的 SQLite 写入不该把插件的调用线程堵住。
#[derive(Debug, Default)]
pub struct StatsRegistry {
    inner: Mutex<Ledger>,
}

impl StatsRegistry {
    /// 空台账。
    pub fn new() -> Self {
        Self::default()
    }

    /// 记一次工具 / 页面动作调用。
    ///
    /// `micros` 是调用方量到的墙钟耗时；`at` 是 RFC3339 时间串（`time::now_iso()`）。
    pub fn record_call(&self, plugin: &str, outcome: CallOutcome, micros: u64, at: &str) {
        let mut ledger = self.inner.lock();
        ledger.note_timing(plugin, micros);
        let entry = ledger.current.entry(plugin.to_string()).or_default();
        entry.calls += 1;
        entry.total_micros = entry.total_micros.saturating_add(micros);
        entry.max_micros = entry.max_micros.max(micros);
        entry.last_call_at = Some(at.to_string());
        let new_error = match outcome {
            CallOutcome::Ok => None,
            CallOutcome::Error { message } => {
                entry.failures = entry.failures.saturating_add(1);
                entry.last_error = Some(message.clone());
                entry.last_error_at = Some(at.to_string());
                Some(message)
            }
            CallOutcome::Timeout => {
                entry.failures = entry.failures.saturating_add(1);
                entry.timeouts = entry.timeouts.saturating_add(1);
                let message = format!("调用超时（{}ms）", micros / 1000);
                entry.last_error = Some(message.clone());
                entry.last_error_at = Some(at.to_string());
                Some(message)
            }
        };
        if let Some(message) = new_error {
            ledger.pending_error.insert(plugin.to_string(), message);
        }
        ledger.bump_revision();
    }

    /// 记一次钩子回调（放行 / 拦截 / 出错）。
    ///
    /// `HookOutcomeKind::Error` 也进 [`PluginStats::failures`]：对使用者来说
    /// 「插件没跑起来」和「插件跑出错了」是同一类问题。超时走
    /// [`record_hook_timeout`](Self::record_hook_timeout)。
    pub fn record_hook(&self, plugin: &str, outcome: HookOutcomeKind, micros: u64, at: &str) {
        let mut ledger = self.inner.lock();
        ledger.note_timing(plugin, micros);
        let entry = ledger.current.entry(plugin.to_string()).or_default();
        entry.hook_runs += 1;
        entry.total_micros = entry.total_micros.saturating_add(micros);
        entry.max_micros = entry.max_micros.max(micros);
        entry.last_call_at = Some(at.to_string());
        let new_error = match outcome {
            HookOutcomeKind::Allow => None,
            HookOutcomeKind::Deny => {
                entry.hook_denials = entry.hook_denials.saturating_add(1);
                None
            }
            HookOutcomeKind::Error => {
                entry.failures = entry.failures.saturating_add(1);
                let message = "钩子执行出错（细节见服务日志）".to_string();
                entry.last_error = Some(message.clone());
                entry.last_error_at = Some(at.to_string());
                Some(message)
            }
        };
        if let Some(message) = new_error {
            ledger.pending_error.insert(plugin.to_string(), message);
        }
        ledger.bump_revision();
    }

    /// 记一次钩子超时。
    ///
    /// 单独一条是因为超时的现场在 `hooks::invoke`（5s 的 `timeout(...)`），
    /// 那里既没有 `HookOutcomeKind` 也拿不到 guest 的错误文案——它只知道「等够了」。
    /// 钩子仍然算跑过一次（`hook_runs`），否则台账里会凭空少一次调用。
    pub fn record_hook_timeout(&self, plugin: &str, micros: u64, at: &str) {
        let mut ledger = self.inner.lock();
        ledger.note_timing(plugin, micros);
        let entry = ledger.current.entry(plugin.to_string()).or_default();
        entry.hook_runs += 1;
        entry.failures = entry.failures.saturating_add(1);
        entry.timeouts = entry.timeouts.saturating_add(1);
        entry.total_micros = entry.total_micros.saturating_add(micros);
        entry.max_micros = entry.max_micros.max(micros);
        entry.last_call_at = Some(at.to_string());
        let message = format!("钩子超时（{}ms）", micros / 1000);
        entry.last_error = Some(message.clone());
        entry.last_error_at = Some(at.to_string());
        ledger.pending_error.insert(plugin.to_string(), message);
        ledger.bump_revision();
    }

    /// 全部插件的快照，按插件 id 升序（`BTreeMap`）。
    pub fn snapshot(&self) -> BTreeMap<String, PluginStats> {
        self.inner.lock().current.clone()
    }

    /// 单个插件的快照：没跑过就是 `None`（API 层翻成 404）。
    pub fn snapshot_of(&self, plugin: &str) -> Option<PluginStats> {
        self.inner.lock().current.get(plugin).cloned()
    }

    /// 取当前未提交的增量（不推进水位），交给调用方去写库。
    ///
    /// 没有新流量时结果里没有插件；同一个 `generation` 的批次是「自洽的一份差」，可以
    /// 安全地重试写库。两次调用之间没有记账时返回**同一批**（`generation` 相同、内容
    /// 相同）；期间有新流量则返回新批次（`generation` 前进）。
    ///
    /// - 计数（`calls / failures / hook_runs / hook_denials / timeouts / total_micros`）
    ///   是「当前 − 已提交水位」；
    /// - `max_micros` 是这段时间里**单次最长**，不是最大值之差（见 [`Ledger`]）；
    /// - `last_error` 只在这段时间里真的出过错时才有值（`Some`），否则 `None`
    ///   ——落库时 `COALESCE` 会保住这一天更早的错误原文。
    ///
    /// **取不算数**：写库成功之后要 [`commit_delta`](Self::commit_delta) 这个
    /// `generation`，水位才算推进。写库失败就不提交，下一轮 `delta_batch` 里那一份还在。
    pub fn delta_batch(&self) -> StatsDeltaBatch {
        self.inner.lock().build_batch()
    }

    /// 提交：只有 `generation` 与最新批一致才生效；返回是否提交成功。
    ///
    /// 成功 = 这一批的计数并进水位、这一窗的 `pending_max` / `pending_error` 清掉，
    /// 于是下一轮 `delta_batch` 不会再报它们。失败（`false`）什么都不改：批次还是那一批，
    /// 水位原地不动，重试或下一轮都会把它再交一遍。
    ///
    /// 提交推进的是**批次自己那份差**，不是「把水位抄成当前值」：批次生成之后新记的调用
    /// 不在这一批里，那一笔要留给下一批——抄当前值会把它静默标成已提交，等于丢数。
    pub fn commit_delta(&self, generation: u64) -> bool {
        self.inner.lock().commit(generation)
    }

    /// 0.47 的单段口子：取一批增量并**立刻**提交，等价于
    /// `let generation = delta_batch().generation; commit_delta(generation)`。
    ///
    /// 语义上等于「这一轮不会失败」：写库挂了这份差就没了。除非调用方确定不会失败
    /// （或者像测试那样根本不需要容错），否则用两段式：
    /// [`delta_batch`](Self::delta_batch) → 写库 → 成功才
    /// [`commit_delta`](Self::commit_delta)。
    pub fn take_delta(&self) -> BTreeMap<String, StatsDelta> {
        let mut ledger = self.inner.lock();
        let batch = ledger.build_batch();
        let generation = batch.generation;
        let committed = ledger.commit(generation);
        debug_assert!(committed, "刚生成的批次一定提交得掉");
        batch.entries.into_iter().collect()
    }

    /// 清空一个插件的台账，返回「原来有没有记录」（`false` = 本来就没有）。
    ///
    /// 水位一起清零：否则清零后再跑出来的调用会被「当前 − 旧水位」压成 0，
    /// 那一整天的数字都会少算。`generation` 同时 +1 并丢掉缓存的批次：清零之前取走的
    /// 那份增量回来后提交不上，否则它会把清零前的计数写回水位、再被下一批减掉。
    pub fn reset(&self, plugin: &str) -> bool {
        let mut ledger = self.inner.lock();
        ledger.generation = ledger.generation.saturating_add(1);
        ledger.latest = None;
        ledger.persisted.remove(plugin);
        ledger.pending_max.remove(plugin);
        ledger.pending_error.remove(plugin);
        ledger.current.remove(plugin).is_some()
    }

    /// 台账里有几条（有记录才是一条，跑过但清零的不算）。
    pub fn len(&self) -> usize {
        self.inner.lock().current.len()
    }

    /// 一条记录都没有。
    pub fn is_empty(&self) -> bool {
        self.inner.lock().current.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at() -> &'static str {
        "2026-11-30T00:00:00.000Z"
    }

    #[test]
    fn records_calls_failures_and_timing() {
        let registry = StatsRegistry::new();
        registry.record_call("hello", CallOutcome::Ok, 1_000, at());
        registry.record_call(
            "hello",
            CallOutcome::Error {
                message: "插件 `hello` 炸了".into(),
            },
            3_000,
            at(),
        );
        registry.record_call("hello", CallOutcome::Timeout, 8_500_000, at());

        let stats = registry.snapshot_of("hello").expect("有记录");
        assert_eq!(stats.calls, 3);
        assert_eq!(stats.failures, 2);
        assert_eq!(stats.timeouts, 1);
        assert_eq!(stats.total_micros, 1_000 + 3_000 + 8_500_000);
        assert_eq!(stats.max_micros, 8_500_000);
        assert_eq!(stats.avg_micros(), (1_000 + 3_000 + 8_500_000) / 3);
        assert_eq!(stats.last_error.as_deref(), Some("调用超时（8500ms）"));
        assert_eq!(stats.last_error_at.as_deref(), Some(at()));
        assert_eq!(stats.last_call_at.as_deref(), Some(at()));
    }

    #[test]
    fn records_hooks_and_denials() {
        let registry = StatsRegistry::new();
        registry.record_hook("guard", HookOutcomeKind::Allow, 100, at());
        registry.record_hook("guard", HookOutcomeKind::Deny, 200, at());
        registry.record_hook("guard", HookOutcomeKind::Error, 300, at());
        registry.record_hook_timeout("guard", 5_000_000, at());

        let stats = registry.snapshot_of("guard").expect("有记录");
        assert_eq!(stats.calls, 0);
        assert_eq!(stats.hook_runs, 4);
        assert_eq!(stats.hook_denials, 1);
        assert_eq!(stats.failures, 2, "钩子出错与超时都算失败");
        assert_eq!(stats.timeouts, 1);
        assert_eq!(stats.max_micros, 5_000_000);
        assert_eq!(stats.last_error.as_deref(), Some("钩子超时（5000ms）"));
        assert_eq!(stats.avg_micros(), (100 + 200 + 300 + 5_000_000) / 4);
    }

    #[test]
    fn snapshot_of_unknown_plugin_is_none_and_reset_is_honest() {
        let registry = StatsRegistry::new();
        assert!(registry.is_empty());
        assert!(registry.snapshot_of("nope").is_none());

        registry.record_call("a", CallOutcome::Ok, 10, at());
        registry.record_call("b", CallOutcome::Ok, 10, at());
        assert_eq!(registry.len(), 2);
        let ids: Vec<String> = registry.snapshot().into_keys().collect();
        assert_eq!(ids, vec!["a".to_string(), "b".to_string()]);

        assert!(registry.reset("a"));
        assert!(!registry.reset("a"), "第二次清零已经没有东西可清");
        assert!(registry.snapshot_of("a").is_none());
        assert!(registry.snapshot_of("b").is_some());

        // 清零之后重新跑，是从零开始的新行，不是接着旧值。
        registry.record_call(
            "a",
            CallOutcome::Error {
                message: "x".into(),
            },
            5,
            at(),
        );
        let again = registry.snapshot_of("a").expect("又有记录了");
        assert_eq!(again.calls, 1);
        assert_eq!(again.failures, 1);
    }

    #[test]
    fn success_keeps_the_last_error() {
        let registry = StatsRegistry::new();
        registry.record_call(
            "hello",
            CallOutcome::Error {
                message: "第一次失败".into(),
            },
            1,
            at(),
        );
        registry.record_call("hello", CallOutcome::Ok, 1, "2026-11-30T00:00:01.000Z");
        let stats = registry.snapshot_of("hello").expect("有记录");
        assert_eq!(stats.calls, 2);
        assert_eq!(stats.failures, 1);
        assert_eq!(
            stats.last_error.as_deref(),
            Some("第一次失败"),
            "成功不清空最近一次错误"
        );
        assert_eq!(
            stats.last_call_at.as_deref(),
            Some("2026-11-30T00:00:01.000Z"),
            "但最近调用时间要往前推"
        );
    }

    #[test]
    fn delta_is_incremental_and_cursor_advances() {
        let registry = StatsRegistry::new();
        registry.record_call("hello", CallOutcome::Ok, 1_000, at());
        registry.record_call(
            "hello",
            CallOutcome::Error {
                message: "炸了".into(),
            },
            3_000,
            at(),
        );

        let first = registry.take_delta();
        let delta = first.get("hello").expect("有增量");
        assert_eq!(delta.calls, 2);
        assert_eq!(delta.failures, 1);
        assert_eq!(delta.total_micros, 4_000);
        assert_eq!(delta.max_micros, 3_000);
        assert_eq!(delta.last_error.as_deref(), Some("炸了"));

        assert!(registry.take_delta().is_empty(), "没有新流量就没有增量");

        registry.record_call("hello", CallOutcome::Ok, 10, at());
        let second = registry.take_delta();
        assert_eq!(second["hello"].calls, 1, "只报这一窗的增量");
        assert_eq!(second["hello"].failures, 0);
        assert_eq!(second["hello"].total_micros, 10);
        assert_eq!(
            second["hello"].last_error, None,
            "这一窗没出错，就不把旧错误再交一遍"
        );

        // 增量不影响 API 看到的当前值。
        let stats = registry.snapshot_of("hello").expect("还在");
        assert_eq!(stats.calls, 3);
        assert_eq!(stats.failures, 1);
    }

    #[test]
    fn delta_max_is_per_window_not_high_water_gap() {
        let registry = StatsRegistry::new();
        registry.record_call("hello", CallOutcome::Ok, 5_000, at());
        assert_eq!(registry.take_delta()["hello"].max_micros, 5_000);

        // 这一窗最慢只有 3ms，比历史最慢的 5ms 小：增量仍要报 3ms。
        registry.record_call("hello", CallOutcome::Ok, 3_000, at());
        assert_eq!(registry.take_delta()["hello"].max_micros, 3_000);
        assert_eq!(
            registry.snapshot_of("hello").expect("还在").max_micros,
            5_000,
            "当前值里的最长耗时只增不减"
        );
    }

    #[test]
    fn reset_clears_the_delta_cursor() {
        let registry = StatsRegistry::new();
        registry.record_call("hello", CallOutcome::Ok, 1_000, at());
        let _ = registry.take_delta();
        assert!(registry.reset("hello"));

        // 清零后重新跑：增量必须是 1，而不是「当前 1 − 旧游标 1 = 0」。
        registry.record_call("hello", CallOutcome::Ok, 200, at());
        let delta = registry.take_delta();
        assert_eq!(delta["hello"].calls, 1);
        assert_eq!(delta["hello"].total_micros, 200);
    }

    #[test]
    fn hook_timeout_shows_up_in_delta() {
        let registry = StatsRegistry::new();
        registry.record_hook_timeout("guard", 5_000_000, at());
        let delta = registry.take_delta();
        assert_eq!(delta["guard"].hook_runs, 1);
        assert_eq!(delta["guard"].timeouts, 1);
        assert_eq!(delta["guard"].failures, 1);
        assert_eq!(delta["guard"].max_micros, 5_000_000);
        assert!(delta["guard"]
            .last_error
            .as_deref()
            .is_some_and(|message| message.contains("钩子超时")));
    }
}
