//! 安装计划：从仓库索引算「装这一只要连带装谁」。
//!
//! 全部用内存里手搓的索引条目：`plan_install` / `plan_install_report` 只读索引与
//! 本机版本表，不碰磁盘，正好适合钉住闭包、顺序与挡路原因这几条规则。

use std::collections::BTreeMap;

use lumen_plugins::registry::{
    plan_install, plan_install_report, InstallPlan, RegistryEntry, RegistryIndex,
};

/// 一个最小索引条目：依赖只关心 id → 约束，其余字段给占位值。
fn entry(id: &str, version: &str, deps: &[(&str, &str)]) -> RegistryEntry {
    RegistryEntry {
        id: id.to_string(),
        name: id.to_string(),
        version: version.to_string(),
        description: None,
        author: None,
        permissions: Vec::new(),
        tools: Vec::new(),
        pages: Vec::new(),
        hooks: Vec::new(),
        min_lumen: None,
        dependencies: deps
            .iter()
            .map(|(key, constraint)| (key.to_string(), constraint.to_string()))
            .collect(),
        sha256: String::new(),
        path: format!("plugins/{id}"),
    }
}

fn index(entries: Vec<RegistryEntry>) -> RegistryIndex {
    RegistryIndex {
        schema: 1,
        format: "lumen-index/1".to_string(),
        name: "test-market".to_string(),
        generated_at: "2026-01-01T00:00:00Z".to_string(),
        key_id: None,
        signature: None,
        plugins: entries,
    }
}

fn installed(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(id, version)| (id.to_string(), version.to_string()))
        .collect()
}

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|id| id.to_string()).collect()
}

/// `order` 里 `before` 必须排在 `after` 前面。
fn assert_before(plan: &InstallPlan, before: &str, after: &str) {
    let position = |id: &str| {
        plan.order
            .iter()
            .position(|item| item == id)
            .unwrap_or_else(|| panic!("{id} 应该在 order 里：{:?}", plan.order))
    };
    assert!(
        position(before) < position(after),
        "`{before}` 应该在 `{after}` 前面：{:?}",
        plan.order
    );
}

/// 三层依赖：kit → base → core，装 kit 要连带装两个依赖，且被依赖的在前。
#[test]
fn plan_follows_dependencies_in_order() {
    let market = index(vec![
        entry("core", "1.0.0", &[]),
        entry("base", "0.2.0", &[("core", "*")]),
        entry("kit", "0.3.0", &[("base", ">=0.2.0"), ("core", "*")]),
    ]);

    let plan = plan_install(&market, &BTreeMap::new(), "kit").expect("这个闭包装得上");
    assert_eq!(plan.order.len(), 3, "{:?}", plan.order);
    assert_before(&plan, "core", "base");
    assert_before(&plan, "base", "kit");
    assert!(plan.already.is_empty(), "{:?}", plan.already);
    assert!(!plan.blocked());
    assert_eq!(plan.blocked_reason(&BTreeMap::new()), None);
}

/// 已装且版本满足的依赖进 `already`，不再重装，也不再往里递归它自己的依赖。
#[test]
fn plan_marks_satisfied_dependencies_as_already() {
    let market = index(vec![
        entry("core", "1.0.0", &[]),
        entry("base", "0.2.0", &[("core", "*")]),
        entry("kit", "0.3.0", &[("base", ">=0.2.0")]),
    ]);
    // base 已经装了（而且够新）：它的依赖 core 属于「已装插件自己的事」，这次不碰
    let have = installed(&[("base", "0.2.5")]);

    let plan = plan_install(&market, &have, "kit").expect("依赖已满足");
    assert_eq!(plan.order, ids(&["kit"]));
    assert_eq!(plan.already, ids(&["base"]));
    assert!(plan.version_issues.is_empty());
    assert!(plan.missing.is_empty());
}

/// 本机版本不满足：记进 `version_issues`，不擅自降级/升级，裁决版直接报错。
#[test]
fn plan_reports_version_mismatch_without_upgrading() {
    let market = index(vec![
        entry("base", "0.2.0", &[]),
        entry("kit", "0.3.0", &[("base", ">=0.2.0")]),
    ]);
    let have = installed(&[("base", "0.1.0")]);

    let report = plan_install_report(&market, &have, "kit").expect("算账本身不失败");
    assert_eq!(
        report.version_issues,
        vec![("base".to_string(), ">=0.2.0".to_string())]
    );
    assert_eq!(report.order, ids(&["kit"]), "不该把 base 排进待装");
    assert!(report.blocked());

    let reason = report.blocked_reason(&have).expect("该有原因");
    assert_eq!(reason, "本机 `base` 是 0.1.0，不满足 `>=0.2.0`");

    let err = plan_install(&market, &have, "kit").expect_err("版本不满足装不了");
    let text = err.to_string();
    assert!(text.contains("本机 `base` 是 0.1.0"), "{text}");
    assert!(text.contains("不满足 `>=0.2.0`"), "{text}");
}

/// 仓库里没有的依赖：文案里要带依赖方和需求标签，用户能直接看懂要补什么。
#[test]
fn plan_reports_missing_dependency() {
    let market = index(vec![entry("kit", "0.3.0", &[("ghost", "*")])]);

    let report = plan_install_report(&market, &BTreeMap::new(), "kit").expect("算账本身不失败");
    assert_eq!(
        report.missing,
        vec![("kit".to_string(), "ghost *".to_string())]
    );
    assert_eq!(report.order, ids(&["kit"]));

    let err = plan_install(&market, &BTreeMap::new(), "kit").expect_err("缺依赖装不了");
    let text = err.to_string();
    assert!(text.contains("插件 `kit` 需要 `ghost *`"), "{text}");
    assert!(text.contains("仓库里没有"), "{text}");
}

/// 成环：排不出顺序就只能报错，文案沿用既有的「检测到依赖环：a → b → a」。
#[test]
fn plan_refuses_dependency_cycle() {
    let market = index(vec![
        entry("a", "1.0.0", &[("b", "*")]),
        entry("b", "1.0.0", &[("a", "*")]),
    ]);

    let err = plan_install(&market, &BTreeMap::new(), "a").expect_err("成环装不了");
    let text = err.to_string();
    assert!(text.contains("检测到依赖环"), "{text}");
    assert!(text.contains(" → "), "{text}");
    assert!(text.contains('a') && text.contains('b'), "{text}");
}

/// 报告版多拦几项也照样返回：界面要把所有挡路原因一次显示全。
#[test]
fn report_collects_every_blocker() {
    let market = index(vec![
        entry("base", "0.2.0", &[]),
        entry("kit", "0.3.0", &[("base", ">=0.2.0"), ("ghost", "*")]),
    ]);
    let have = installed(&[("base", "0.1.0")]);

    let report = plan_install_report(&market, &have, "kit").expect("算账本身不失败");
    assert_eq!(report.version_issues.len(), 1);
    assert_eq!(report.missing.len(), 1);
    let blockers = report.blockers(&have);
    assert_eq!(blockers.len(), 2, "{blockers:?}");
    let reason = report.blocked_reason(&have).expect("该有原因");
    assert!(
        reason.contains("仓库里没有") && reason.contains("不满足"),
        "{reason}"
    );
}

/// 目标自己不在仓库里：`index.entry` 的错直接透出，不再编一个空计划。
#[test]
fn plan_requires_target_in_index() {
    let market = index(vec![entry("base", "0.2.0", &[])]);
    let err = plan_install(&market, &BTreeMap::new(), "kit").expect_err("仓库里没有 kit");
    assert!(err.to_string().contains("kit"), "{err}");
}
