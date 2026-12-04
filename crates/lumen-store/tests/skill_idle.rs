//! 冷技能判据（`lumen_store::idle_skills`）的单元测试。
//!
//! 判据被刻意做成**纯函数**（吃「库」与「露过面的名字」两份现成数据，不吃 `&Store`），
//! 所以这里不需要 async、不需要建库、不需要造事件——直接喂两份 `Vec` 就能钉住语义。
//! 这正是 0.92.0 把它从 `doctor.rs` 下沉到库层的原因：判据和 SQLite 无关，
//! 体检（`skills.idle`）与终端（`lumen skill idle`）调同一个函数，谁也漂不了。

use lumen_store::{idle_skills, since_day, SKILL_USAGE_DAYS_MAX, SKILL_USAGE_DAYS_MIN};

fn library(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_string()).collect()
}

/// 语义就是「库全量 − 出现过」，而不是「台账里四列全 0 的行」。
///
/// 后者结构上恒为空集：`bump_skill_usage` 一次只加一列、从不写 0 增量，没事件就没有行。
/// 所以这里断言的是**减出来的差集**，并且**台账里多出来的名字不影响结果**（技能删了、
/// 行还在，是最常见的一种）。
#[test]
fn idle_is_library_minus_seen() {
    let lib = library(&["doc-draft", "release-notes", "short-smoke"]);
    // `seen` 里既有库里存在的名字（release-notes），也有库里已经没有的名字（ghost-skill）。
    let idle = idle_skills(&lib, &["release-notes", "ghost-skill"]);

    assert_eq!(
        idle,
        vec!["doc-draft".to_string(), "short-smoke".to_string()],
        "只减掉「库里有且露过面」的名字；库外多出来的 ghost-skill 既不能造出一条冷技能，\
         也不能把谁挤出去"
    );
    assert!(
        !idle.iter().any(|name| name == "ghost-skill"),
        "库外名字不该出现在结果里：{idle:?}"
    );
}

/// 全都没露过面时就是整个库；全都露过面时是空集——两个极端都钉住。
#[test]
fn idle_is_whole_library_when_nothing_seen() {
    let lib = library(&["a", "b"]);
    assert_eq!(idle_skills(&lib, &[]), lib, "空台账 = 谁都没被看见");
    assert!(
        idle_skills(&lib, &["a", "b"]).is_empty(),
        "都露过面 → 空名单（体检据此报 ok、CLI 打印「每个技能都被看见过」）"
    );
    assert!(idle_skills(&[], &["a"]).is_empty(), "空库 → 空名单");
}

/// 结果必须排好序：体检列前 5 个、CLI 整份名单都读它，同一份库每次输出的顺序必须一样。
///
/// 故意把库倒序、并在 `seen` 里塞一个无关名字，确认排序不受输入顺序影响。
#[test]
fn idle_is_sorted() {
    let lib = library(&["zeta", "alpha", "mid-2", "mid-10", "Alpha"]);
    let idle = idle_skills(&lib, &["mid-10"]);
    assert_eq!(
        idle,
        vec![
            "Alpha".to_string(),
            "alpha".to_string(),
            "mid-2".to_string(),
            "zeta".to_string(),
        ],
        "字典序（字节序）升序，大写在前面；被看见过的 mid-10 不在名单里"
    );

    // 同一份输入跑两次结果逐字相同（不依赖哈希迭代顺序）。
    assert_eq!(idle, idle_skills(&lib, &["mid-10"]));
}

/// 窗口起点 `since_day` 与台账同口径：`days` 夹到 1–365，永远给一个 `YYYY-MM-DD`。
///
/// 只断言形状与夹取：具体日期取决于今天，写死就会跨天变红。
#[test]
fn since_day_is_clamped_and_shaped() {
    for days in [SKILL_USAGE_DAYS_MIN, 7, SKILL_USAGE_DAYS_MAX, 0, 9999] {
        let day = since_day(days);
        assert_eq!(day.len(), 10, "`{day}` 不是 YYYY-MM-DD");
        assert_eq!(
            day.as_bytes()[4],
            b'-',
            "`{day}` 不是 YYYY-MM-DD（第 5 个字符该是 -）"
        );
        assert_eq!(day.as_bytes()[7], b'-', "`{day}` 不是 YYYY-MM-DD");
        assert!(
            day.chars().all(|ch| ch.is_ascii_digit() || ch == '-'),
            "`{day}` 里有非日期字符"
        );
    }
    // 越界与边界夹到同一支：0 天当成 1 天（就是今天），9999 天当成 365 天。
    assert_eq!(since_day(0), since_day(SKILL_USAGE_DAYS_MIN));
    assert_eq!(since_day(9999), since_day(SKILL_USAGE_DAYS_MAX));
    // 窗口越大起点越早（字典序对 `YYYY-MM-DD` 就是时间序）。
    assert!(since_day(30) <= since_day(7), "30 天的起点不该晚于 7 天");
}
