//! 台账增量「两段式」：`delta_batch()` 取、`commit_delta(generation)` 提交。
//!
//! 这里断言的核心只有一条：**取不算数，提交才算数**。写库失败的场景在测试里的等价写法
//! 就是「取了不提交」——那一份必须原样留在下一轮里，而不是被下一次 `delta_batch` 抹掉。
//!
//! 1. 取两次是同一批（`generation` 相同），水位不动；
//! 2. 提交成功之后下一批是空的，同一批不能提交两次；
//! 3. 取了不提交、继续记账 → 下一批把那几笔一起累加进来；
//! 4. 旧 `generation` 提交返回 `false` 且水位不变；
//! 5. `reset()` 之后清零前取的批次提交不上，新批次从 0 重新数；
//! 6. `max_micros` 取窗口最大（不是最大值之差）、`last_error` 取窗口里最后一句非空错误；
//! 7. 批次取走之后才到的流量不会被「提交」吞掉（提交推进的是批次自己那份差）；
//! 8. 批次按插件 id 升序；
//! 9. 多线程并发记账不丢不双计。
//!
//! 只用公开 API（`lumen_plugins::stats::*`），不碰内部 `Ledger`。

use std::sync::Arc;

use lumen_plugins::stats::StatsDeltaBatch;
use lumen_plugins::{CallOutcome, StatsDelta, StatsRegistry};

const AT: &str = "2026-11-30T00:00:00.000Z";

/// 批次里某个插件的增量；没有就是测试写错了，直接 panic（比 `Option` 噪音小）。
fn delta_of<'a>(batch: &'a StatsDeltaBatch, plugin: &str) -> &'a StatsDelta {
    batch
        .entries
        .iter()
        .find(|(id, _)| id == plugin)
        .map(|(_, delta)| delta)
        .unwrap_or_else(|| panic!("批次里没有插件 `{plugin}`：{:?}", batch.entries))
}

// ---------------------------------------------------------------------------
// 1. 取不算数
// ---------------------------------------------------------------------------

#[test]
fn delta_batch_does_not_advance_the_watermark() {
    let registry = StatsRegistry::new();
    registry.record_call("hello", CallOutcome::Ok, 1_000, AT);
    registry.record_call("hello", CallOutcome::Ok, 3_000, AT);

    let first = registry.delta_batch();
    assert_eq!(first.len(), 1);
    assert_eq!(first.entries[0].0, "hello");
    assert_eq!(delta_of(&first, "hello").calls, 2);
    assert_eq!(delta_of(&first, "hello").total_micros, 4_000);
    assert_eq!(delta_of(&first, "hello").failures, 0);
    assert!(!first.is_empty());

    // 没提交、也没有新流量：还是同一批，数字一个字都不变（不是「再报一遍」也不是「变 0」）。
    let again = registry.delta_batch();
    assert_eq!(again.generation, first.generation, "没提交就不该换批次号");
    assert_eq!(again.entries, first.entries);

    // 取走增量不影响 API 看到的当前值。
    let stats = registry.snapshot_of("hello").expect("有记录");
    assert_eq!(stats.calls, 2);
    assert_eq!(stats.total_micros, 4_000);
}

// ---------------------------------------------------------------------------
// 2. 提交之后清空
// ---------------------------------------------------------------------------

#[test]
fn commit_clears_the_next_batch() {
    let registry = StatsRegistry::new();
    registry.record_call("hello", CallOutcome::Ok, 1_000, AT);

    let batch = registry.delta_batch();
    assert!(registry.commit_delta(batch.generation), "最新批可以提交");

    let next = registry.delta_batch();
    assert!(next.is_empty(), "提交过的增量不该再出现");
    assert_eq!(next.len(), 0);
    assert!(
        next.generation > batch.generation,
        "提交之后再取是新批次：{} vs {}",
        next.generation,
        batch.generation
    );
    assert!(
        !registry.commit_delta(batch.generation),
        "同一批不能提交两次"
    );
    assert!(registry.commit_delta(next.generation), "空的批次也能提交");
}

// ---------------------------------------------------------------------------
// 3. 取了不提交：那一份下次还在
// ---------------------------------------------------------------------------

#[test]
fn uncommitted_deltas_accumulate_in_the_next_batch() {
    let registry = StatsRegistry::new();
    registry.record_call("hello", CallOutcome::Ok, 1_000, AT);
    registry.record_call("hello", CallOutcome::Ok, 2_000, AT);

    let first = registry.delta_batch();
    assert_eq!(delta_of(&first, "hello").calls, 2);

    // 「写库失败」：这一轮不提交。之后又跑了一趟。
    registry.record_call("hello", CallOutcome::Ok, 3_000, AT);

    let second = registry.delta_batch();
    assert!(
        second.generation > first.generation,
        "期间有新流量，换新批次"
    );
    let delta = delta_of(&second, "hello");
    assert_eq!(delta.calls, 3, "没提交的两笔 + 新的一笔都在");
    assert_eq!(delta.total_micros, 6_000);
    assert_eq!(delta.max_micros, 3_000);

    // 这一批提交之后才是真的清空（前两笔与新的一笔一起进水位）。
    assert!(registry.commit_delta(second.generation));
    assert!(registry.delta_batch().is_empty());
}

// ---------------------------------------------------------------------------
// 4. 旧 generation 提交通不过
// ---------------------------------------------------------------------------

#[test]
fn stale_generation_is_rejected_without_moving_the_watermark() {
    let registry = StatsRegistry::new();
    registry.record_call("hello", CallOutcome::Ok, 1_000, AT);
    registry.record_call("hello", CallOutcome::Ok, 2_000, AT);

    let batch = registry.delta_batch();
    assert!(!registry.commit_delta(batch.generation + 1), "未来的批次号");
    assert!(!registry.commit_delta(0), "0 = 没有批次");
    assert!(!registry.commit_delta(u64::MAX), "随便编一个也不行");

    // 水位没动：再取还是同一批（连 generation 都没变），然后正常提交。
    let again = registry.delta_batch();
    assert_eq!(again.generation, batch.generation);
    assert_eq!(again.entries, batch.entries);
    assert!(registry.commit_delta(batch.generation));
    assert!(registry.delta_batch().is_empty());

    // 手里那份旧的 generation 提交第二次照样 false。
    assert!(!registry.commit_delta(batch.generation));
}

// ---------------------------------------------------------------------------
// 5. reset 让在飞的批次作废
// ---------------------------------------------------------------------------

#[test]
fn reset_invalidates_the_in_flight_batch() {
    let registry = StatsRegistry::new();
    registry.record_call("hello", CallOutcome::Ok, 1_000, AT);
    registry.record_call("hello", CallOutcome::Ok, 2_000, AT);
    let batch = registry.delta_batch();

    assert!(registry.reset("hello"));
    assert!(
        !registry.commit_delta(batch.generation),
        "清零之前取的批次不能把旧数写回去"
    );

    let fresh = registry.delta_batch();
    assert!(fresh.generation > batch.generation, "清零也是一次代数推进");
    assert!(fresh.is_empty(), "清零后没有旧数可报");
    assert!(registry.snapshot_of("hello").is_none());

    // 清零后重新跑：从 1 开始数，不是接着旧值。
    registry.record_call("hello", CallOutcome::Ok, 200, AT);
    let after = registry.delta_batch();
    assert_eq!(delta_of(&after, "hello").calls, 1);
    assert_eq!(delta_of(&after, "hello").total_micros, 200);

    // 清零只影响那一个插件：别的插件在飞的批次也不该被它牵连丢掉数据（重新取就是原样）。
    let other = StatsRegistry::new();
    other.record_call("a", CallOutcome::Ok, 10, AT);
    other.record_call("b", CallOutcome::Ok, 20, AT);
    let both = other.delta_batch();
    assert!(other.reset("a"));
    assert!(!other.commit_delta(both.generation));
    let rebuilt = other.delta_batch();
    assert_eq!(delta_of(&rebuilt, "b").calls, 1, "b 的账没被 reset(a) 吞掉");
    assert_eq!(delta_of(&rebuilt, "b").total_micros, 20);
    assert!(rebuilt.entries.iter().all(|(id, _)| id != "a"));
}

// ---------------------------------------------------------------------------
// 6. 窗口值：max 取窗口最大、error 取最后一次非空
// ---------------------------------------------------------------------------

#[test]
fn window_max_and_last_error_are_taken_per_window() {
    let registry = StatsRegistry::new();
    registry.record_call("hello", CallOutcome::Ok, 3_000, AT);
    registry.record_call("hello", CallOutcome::Ok, 3_000, AT);

    let first = registry.delta_batch();
    let delta = delta_of(&first, "hello");
    assert_eq!(delta.calls, 2);
    assert_eq!(
        delta.max_micros, 3_000,
        "窗口最长是 3ms，不是「当前最大 3ms − 水位 3ms = 0」"
    );
    assert_eq!(delta.total_micros, 6_000);
    assert_eq!(delta.last_error, None, "这一窗没出错就别带错误");
    assert!(
        registry.commit_delta(first.generation),
        "第一窗写库成功，窗口值一起清掉"
    );

    // 第二窗里出错两次：`last_error` 是最后一次非空，`max` 是这一窗最慢的那次。
    registry.record_call(
        "hello",
        CallOutcome::Error {
            message: "第一次失败".into(),
        },
        1_000,
        AT,
    );
    registry.record_call(
        "hello",
        CallOutcome::Error {
            message: "第二次失败".into(),
        },
        500,
        AT,
    );
    let second = registry.delta_batch();
    let delta = delta_of(&second, "hello");
    assert_eq!(delta.calls, 2, "只报新到的两笔");
    assert_eq!(delta.failures, 2);
    assert_eq!(delta.max_micros, 1_000, "这一窗最慢的是 1ms");
    assert_eq!(delta.last_error.as_deref(), Some("第二次失败"));

    // 提交把窗口值一起清掉：下一窗不出错就不再把旧错误交一遍。
    assert!(registry.commit_delta(second.generation));
    registry.record_call("hello", CallOutcome::Ok, 100, AT);
    let third = registry.delta_batch();
    let delta = delta_of(&third, "hello");
    assert_eq!(delta.max_micros, 100, "上一窗的 3ms 不该再报");
    assert_eq!(delta.last_error, None);
    assert_eq!(
        registry
            .snapshot_of("hello")
            .expect("还在")
            .last_error
            .as_deref(),
        Some("第二次失败"),
        "当前值里的最近一次错误照旧保留"
    );
}

// ---------------------------------------------------------------------------
// 7. 批次取走之后才到的流量，提交时不能一起吞掉
// ---------------------------------------------------------------------------

#[test]
fn commit_keeps_the_window_value_topped_up_by_newer_traffic() {
    let registry = StatsRegistry::new();
    registry.record_call("hello", CallOutcome::Ok, 1_000, AT);
    let batch = registry.delta_batch();
    assert_eq!(delta_of(&batch, "hello").max_micros, 1_000);

    // 批次已经交出去、还没提交，这时来了一笔更慢的（9ms）：它不在这一批里。
    registry.record_call("hello", CallOutcome::Ok, 9_000, AT);
    assert!(registry.commit_delta(batch.generation));

    let next = registry.delta_batch();
    let delta = delta_of(&next, "hello");
    assert_eq!(delta.calls, 1, "只有新到的那一笔");
    assert_eq!(delta.total_micros, 9_000);
    assert_eq!(
        delta.max_micros, 9_000,
        "9ms 不能既不在这一批、也不在下一批"
    );

    assert!(registry.commit_delta(next.generation));
    assert!(registry.delta_batch().is_empty());
}

// ---------------------------------------------------------------------------
// 8. 顺序
// ---------------------------------------------------------------------------

#[test]
fn entries_are_sorted_by_plugin_id() {
    let registry = StatsRegistry::new();
    registry.record_call("zeta", CallOutcome::Ok, 1, AT);
    registry.record_call("alpha", CallOutcome::Ok, 1, AT);
    registry.record_call("mid", CallOutcome::Ok, 1, AT);
    registry.record_call("alpha", CallOutcome::Ok, 1, AT);

    let batch = registry.delta_batch();
    let ids: Vec<&str> = batch.entries.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, ["alpha", "mid", "zeta"], "按 id 升序，稳定");
    assert_eq!(delta_of(&batch, "alpha").calls, 2);
}

// ---------------------------------------------------------------------------
// 9. 并发记账
// ---------------------------------------------------------------------------

#[test]
fn concurrent_records_are_neither_lost_nor_double_counted() {
    const THREADS: usize = 8;
    const PER_THREAD: u64 = 100;
    const MICROS: u64 = 500;

    let registry = Arc::new(StatsRegistry::new());
    let handles: Vec<_> = (0..THREADS)
        .map(|_| {
            let registry = Arc::clone(&registry);
            std::thread::spawn(move || {
                for _ in 0..PER_THREAD {
                    registry.record_call("hello", CallOutcome::Ok, MICROS, AT);
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("线程不 panic");
    }

    let batch = registry.delta_batch();
    let delta = delta_of(&batch, "hello");
    let total = THREADS as u64 * PER_THREAD;
    assert_eq!(delta.calls, total);
    assert_eq!(delta.total_micros, total * MICROS);
    assert_eq!(delta.max_micros, MICROS);
    assert_eq!(registry.snapshot_of("hello").expect("有记录").calls, total);
}
