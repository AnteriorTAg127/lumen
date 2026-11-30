//! 插件运行时台账：谁被调用了多少次、失败几次、钩子跑了几趟、每次跑多久、最近一次错误是什么。
//!
//! # 为什么在进程内
//!
//! 台账只回答「这个进程里插件跑得怎么样」：它跟着 [`crate::PluginHost`] 一起生，进程重启即清零。
//! 落库的那份是 `plugin_logs`（插件自己写的日志），两者的口径不同——日志是插件想说的，
//! 台账是宿主看到的，所以这里不写库，也不和日志混在一起。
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

/// 所有插件的运行时台账。
///
/// 一把 `Mutex` 兜住整张表：写入发生在插件调用线程，读发生在 API handler，
/// 粒度是「一行」，锁里只做算术，不会碰到 wasm 或 IO。
#[derive(Debug, Default)]
pub struct StatsRegistry {
    inner: Mutex<BTreeMap<String, PluginStats>>,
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
        let mut map = self.inner.lock();
        let entry = map.entry(plugin.to_string()).or_default();
        entry.calls += 1;
        entry.total_micros = entry.total_micros.saturating_add(micros);
        entry.max_micros = entry.max_micros.max(micros);
        entry.last_call_at = Some(at.to_string());
        match outcome {
            CallOutcome::Ok => {}
            CallOutcome::Error { message } => {
                entry.failures = entry.failures.saturating_add(1);
                entry.last_error = Some(message);
                entry.last_error_at = Some(at.to_string());
            }
            CallOutcome::Timeout => {
                entry.failures = entry.failures.saturating_add(1);
                entry.timeouts = entry.timeouts.saturating_add(1);
                entry.last_error = Some(format!("调用超时（{}ms）", micros / 1000));
                entry.last_error_at = Some(at.to_string());
            }
        }
    }

    /// 记一次钩子回调（放行 / 拦截 / 出错）。
    ///
    /// `HookOutcomeKind::Error` 也进 [`PluginStats::failures`]：对使用者来说
    /// 「插件没跑起来」和「插件跑出错了」是同一类问题。超时走
    /// [`record_hook_timeout`](Self::record_hook_timeout)。
    pub fn record_hook(&self, plugin: &str, outcome: HookOutcomeKind, micros: u64, at: &str) {
        let mut map = self.inner.lock();
        let entry = map.entry(plugin.to_string()).or_default();
        entry.hook_runs += 1;
        entry.total_micros = entry.total_micros.saturating_add(micros);
        entry.max_micros = entry.max_micros.max(micros);
        entry.last_call_at = Some(at.to_string());
        match outcome {
            HookOutcomeKind::Allow => {}
            HookOutcomeKind::Deny => entry.hook_denials = entry.hook_denials.saturating_add(1),
            HookOutcomeKind::Error => {
                entry.failures = entry.failures.saturating_add(1);
                entry.last_error = Some("钩子执行出错（细节见服务日志）".to_string());
                entry.last_error_at = Some(at.to_string());
            }
        }
    }

    /// 记一次钩子超时。
    ///
    /// 单独一条是因为超时的现场在 `hooks::invoke`（5s 的 `timeout(...)`），
    /// 那里既没有 `HookOutcomeKind` 也拿不到 guest 的错误文案——它只知道「等够了」。
    /// 钩子仍然算跑过一次（`hook_runs`），否则台账里会凭空少一次调用。
    pub fn record_hook_timeout(&self, plugin: &str, micros: u64, at: &str) {
        let mut map = self.inner.lock();
        let entry = map.entry(plugin.to_string()).or_default();
        entry.hook_runs += 1;
        entry.failures = entry.failures.saturating_add(1);
        entry.timeouts = entry.timeouts.saturating_add(1);
        entry.total_micros = entry.total_micros.saturating_add(micros);
        entry.max_micros = entry.max_micros.max(micros);
        entry.last_call_at = Some(at.to_string());
        entry.last_error = Some(format!("钩子超时（{}ms）", micros / 1000));
        entry.last_error_at = Some(at.to_string());
    }

    /// 全部插件的快照，按插件 id 升序（`BTreeMap`）。
    pub fn snapshot(&self) -> BTreeMap<String, PluginStats> {
        self.inner.lock().clone()
    }

    /// 单个插件的快照：没跑过就是 `None`（API 层翻成 404）。
    pub fn snapshot_of(&self, plugin: &str) -> Option<PluginStats> {
        self.inner.lock().get(plugin).cloned()
    }

    /// 清空一个插件的台账，返回「原来有没有记录」（`false` = 本来就没有）。
    pub fn reset(&self, plugin: &str) -> bool {
        self.inner.lock().remove(plugin).is_some()
    }

    /// 台账里有几条（有记录才是一条，跑过但清零的不算）。
    pub fn len(&self) -> usize {
        self.inner.lock().len()
    }

    /// 一条记录都没有。
    pub fn is_empty(&self) -> bool {
        self.inner.lock().is_empty()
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
}
