//! 插件依赖声明：约束形状、缺失判定、拓扑序、环、自依赖。
//!
//! 这里全部用手写清单（最小的 `plugin.toml` 文本），不依赖仓库里的示例插件：
//! 依赖是清单里的一段声明，测的就是 `[dependencies]` 这段文本怎么被解读。

use std::path::PathBuf;

use lumen_plugins::manifest::{check_dependency, PluginManifest};
use lumen_plugins::registry::{
    check_constraint, cycle_message, dependency_graph_nodes, dependency_nodes,
    missing_dependencies, parse_constraint, resolve_order, resolve_order_nodes, satisfies,
    ConstraintError, DependencyNode, RegistryIndex, VersionConstraint,
};

/// 手写一份最小清单：`wasm` 是必填项，其余字段能省就省。
fn manifest(id: &str, version: &str, deps: &[(&str, &str)]) -> PluginManifest {
    let mut text =
        format!("id = \"{id}\"\nname = \"{id}\"\nversion = \"{version}\"\nwasm = \"{id}.wasm\"\n");
    if !deps.is_empty() {
        text.push_str("\n[dependencies]\n");
        for (key, constraint) in deps {
            text.push_str(&format!("{key} = \"{constraint}\"\n"));
        }
    }
    PluginManifest::parse(&text).expect("清单应该合法")
}

fn node(id: &str, version: &str, deps: &[(&str, &str)]) -> DependencyNode {
    (
        id.to_string(),
        version.to_string(),
        deps.iter()
            .map(|(key, constraint)| (key.to_string(), constraint.to_string()))
            .collect(),
    )
}

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|id| id.to_string()).collect()
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lumen-plugin-deps-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// 只接受 `*` / `>=x.y.z` / `=x.y.z`，非法形状与非法版本号要能分开。
#[test]
fn satisfies_accepts_three_shapes_and_reports_cause() {
    assert!(satisfies("0.2.0", ">=0.2.0"));
    assert!(satisfies("0.10.0", ">=0.2.0"));
    assert!(!satisfies("0.1.9", ">=0.2.0"));
    assert!(satisfies("0.1.9", "*"), "`*` 只看装没装，不看版本");
    assert!(satisfies("1.2.3", "=1.2.3"));
    assert!(!satisfies("1.2.4", "=1.2.3"));
    assert!(satisfies("1.2.3", " >=1.2.3 "), "两侧空白要忽略");

    // 约束本身写错：形状错误 vs 版本号错误，报不同的错。
    assert_eq!(
        parse_constraint("^1.0.0").unwrap_err(),
        ConstraintError::Shape("^1.0.0".to_string())
    );
    assert_eq!(
        parse_constraint(">=1.0").unwrap_err(),
        ConstraintError::ConstraintVersion(">=1.0".to_string())
    );
    assert!(matches!(
        parse_constraint("=2.0.0").unwrap(),
        VersionConstraint::Exact(version) if version.major == 2
    ));
    // 被依赖插件的版本号非法：既不是「不满足」也不是「约束写错」，单独一类。
    assert_eq!(
        check_constraint("abc", ">=1.0.0").unwrap_err(),
        ConstraintError::Version("abc".to_string())
    );
    assert!(!satisfies("abc", ">=1.0.0"), "任一侧非法一律 false");
    assert!(!satisfies("1.0.0", "^1.0.0"), "任一侧非法一律 false");
}

/// 清单校验：非法约束、依赖自己、依赖 id 非法、超过 16 个，都要在 `validate` 拦住。
#[test]
fn manifest_rejects_bad_dependency_declarations() {
    let bad_shape = PluginManifest::parse(
        "id = \"web\"\nname = \"Web\"\nversion = \"0.1.0\"\nwasm = \"web.wasm\"\n\
         [dependencies]\nbase = \"^0.2\"\n",
    )
    .unwrap_err()
    .to_string();
    assert!(
        bad_shape.contains("`base` 的版本约束 `^0.2` 不支持"),
        "{bad_shape}"
    );
    assert!(
        bad_shape.contains("`*`、`>=1.2.3`、`=1.2.3`"),
        "{bad_shape}"
    );

    let self_dep = PluginManifest::parse(
        "id = \"web\"\nname = \"Web\"\nversion = \"0.1.0\"\nwasm = \"web.wasm\"\n\
         [dependencies]\nweb = \"*\"\n",
    )
    .unwrap_err()
    .to_string();
    assert!(self_dep.contains("不能依赖自己"), "{self_dep}");

    let bad_key = check_dependency("web", "base tools", "*")
        .unwrap_err()
        .to_string();
    assert!(bad_key.contains("只能包含字母、数字"), "{bad_key}");

    let mut toml = String::from(
        "id = \"web\"\nname = \"Web\"\nversion = \"0.1.0\"\nwasm = \"web.wasm\"\n\
         [dependencies]\n",
    );
    for index in 0..17 {
        toml.push_str(&format!("dep{index:02} = \"*\"\n"));
    }
    let too_many = PluginManifest::parse(&toml).unwrap_err().to_string();
    assert!(too_many.contains("超过上限 16"), "{too_many}");
}

/// 加载期 / 安装期的门禁文案：谁没装、谁版本不够，一条一行。
#[test]
fn missing_dependencies_names_every_gap() {
    let web = manifest(
        "web",
        "1.0.0",
        &[
            ("base-tools", ">=0.2.0"),
            ("exact", "=1.0.0"),
            ("other", "*"),
        ],
    );
    let installed = vec![
        ("base-tools".to_string(), "0.1.0".to_string()),
        ("exact".to_string(), "1.0.0".to_string()),
    ];
    assert_eq!(
        missing_dependencies(&web, &installed),
        vec![
            "base-tools >=0.2.0（当前 0.1.0）".to_string(),
            "other *（当前未安装）".to_string(),
        ]
    );

    let installed = vec![
        ("base-tools".to_string(), "0.2.1".to_string()),
        ("exact".to_string(), "1.0.0".to_string()),
        ("other".to_string(), "0.0.1".to_string()),
    ];
    assert!(missing_dependencies(&web, &installed).is_empty());
}

/// 拓扑序：被依赖的排前面；同一层按 id 字典序；输入顺序不影响结果。
#[test]
fn resolve_order_is_layered_and_deterministic() {
    let base = manifest("base", "0.3.0", &[]);
    let zeta = manifest("zeta", "1.0.0", &[]);
    let ui = manifest("ui", "1.0.0", &[("base", ">=0.2.0")]);
    let web = manifest("web", "2.0.0", &[("base", ">=0.2.0"), ("ui", "*")]);

    // base / zeta 是第 0 层，ui 第 1 层，web 第 2 层。
    let expected = ids(&["base", "zeta", "ui", "web"]);
    let forward = resolve_order(&[web.clone(), ui.clone(), base.clone(), zeta.clone()]).unwrap();
    assert_eq!(forward, expected);
    let backward = resolve_order(&[zeta, base, ui, web]).unwrap();
    assert_eq!(backward, expected, "同样的图换个输入顺序，结果必须一样");
    // 重复输入同 id 不该让图膨胀，也不该改变顺序：只认第一条声明。
    let duplicated = resolve_order(&[
        manifest("web", "2.0.0", &[("base", ">=0.2.0"), ("ui", "*")]),
        manifest("web", "1.0.0", &[]),
        manifest("ui", "1.0.0", &[("base", ">=0.2.0")]),
        manifest("base", "0.3.0", &[]),
        manifest("zeta", "1.0.0", &[]),
    ])
    .unwrap();
    assert_eq!(duplicated, expected, "同 id 只认第一条声明");
}

/// 缺失依赖与版本不满足：宁可排不出来，也不给出一个装不上的顺序。
#[test]
fn resolve_order_reports_missing_and_low_version() {
    let web = manifest("web", "1.0.0", &[("ghost", "*")]);
    let errors = resolve_order(&[web]).unwrap_err();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].contains("插件 `web` 缺少依赖 `ghost *`"),
        "{errors:?}"
    );

    let web = manifest("web", "1.0.0", &[("base", ">=0.2.0")]);
    let base = manifest("base", "0.1.0", &[]);
    let errors = resolve_order(&[web, base]).unwrap_err();
    assert!(
        errors[0].contains("插件 `web` 需要 `base >=0.2.0`，但这里是 0.1.0"),
        "{errors:?}"
    );

    // 约束本身写错（绕过清单校验直接给节点）：报约束的问题，而不是「不满足」。
    let broken = vec![
        node("web", "1.0.0", &[("base", "^0.2")]),
        node("base", "0.2.0", &[]),
    ];
    let errors = resolve_order_nodes(&broken).unwrap_err();
    assert!(errors[0].contains("的版本约束 `^0.2` 不支持"), "{errors:?}");
}

/// 环：给出闭环路径 `a → b → a`，且不把环里的插件排进顺序。
#[test]
fn resolve_order_reports_cycle_path() {
    let a = manifest("a", "1.0.0", &[("b", "*")]);
    let b = manifest("b", "1.0.0", &[("a", "*")]);
    let c = manifest("c", "1.0.0", &[]);
    let errors = resolve_order(&[a, b, c]).unwrap_err();
    assert!(
        errors.iter().any(|line| line.contains("依赖成环")),
        "{errors:?}"
    );
    assert!(
        errors.iter().any(|line| line.contains("`a → b → a`")),
        "环要给出闭环路径：{errors:?}"
    );

    // 三节点的环，路径要完整走一圈再回到起点。
    let errors = resolve_order_nodes(&[
        node("a", "1.0.0", &[("b", "*")]),
        node("b", "1.0.0", &[("c", "*")]),
        node("c", "1.0.0", &[("a", "*")]),
    ])
    .unwrap_err();
    assert!(
        errors.iter().any(|line| line.contains("`a → b → c → a`")),
        "{errors:?}"
    );
}

/// 依赖自己：清单校验与排序两处都要拒绝，且不能死循环。
#[test]
fn self_dependency_is_rejected() {
    let err = check_dependency("solo", "solo", "*")
        .unwrap_err()
        .to_string();
    assert!(err.contains("不能依赖自己"), "{err}");

    let errors = resolve_order_nodes(&[node("solo", "1.0.0", &[("solo", "*")])]).unwrap_err();
    assert!(
        errors[0].contains("插件 `solo` 依赖自己"),
        "自依赖不会进环检测，要单独报：{errors:?}"
    );
}

/// 仓库索引要带上依赖声明，市场预览才能算顺序。
#[test]
fn registry_index_carries_dependencies() {
    let dir = temp_dir("index");
    for (id, version, deps) in [
        ("base", "0.3.0", ""),
        ("web", "1.0.0", "base = \">=0.2.0\"\n"),
    ] {
        let plugin_dir = dir.join(id);
        std::fs::create_dir_all(&plugin_dir).unwrap();
        std::fs::write(
            plugin_dir.join("plugin.toml"),
            format!(
                "id = \"{id}\"\nname = \"{id}\"\nversion = \"{version}\"\nwasm = \"{id}.wasm\"\n\
                 \n[dependencies]\n{deps}"
            ),
        )
        .unwrap();
        std::fs::write(plugin_dir.join(format!("{id}.wasm")), b"\0asm-fake").unwrap();
    }

    let index = RegistryIndex::build(&dir, None).unwrap();
    let web = index.entry("web").unwrap();
    assert_eq!(
        web.dependencies.get("base").map(String::as_str),
        Some(">=0.2.0")
    );
    assert!(index.entry("base").unwrap().dependencies.is_empty());

    // 写盘再读回来，依赖声明不能丢。
    let path = dir.join("index.json");
    index.write(&path).unwrap();
    let loaded = RegistryIndex::load(&dir).unwrap();
    let order = resolve_order_nodes(&dependency_nodes(&loaded.plugins)).unwrap();
    assert_eq!(order, ids(&["base", "web"]));
}

// ---------------------------------------------------------------------------
// 依赖图：`Graph` 是「排序 + 画图」共用的那份结果，环要一条不漏。
// ---------------------------------------------------------------------------

/// 自依赖也是环：`cycles` 里是 `[solo, solo]`，图上一条自指的边。
#[test]
fn graph_reports_self_dependency_as_cycle() {
    let graph = dependency_graph_nodes(&[node("solo", "1.0.0", &[("solo", "*")])]);
    assert_eq!(
        graph.cycles,
        vec![ids(&["solo", "solo"])],
        "{:?}",
        graph.cycles
    );
    assert_eq!(
        graph.edges,
        vec![("solo".to_string(), "solo".to_string())],
        "自指的边得画出来，否则图上根本看不出问题"
    );
    assert!(
        graph.order.is_empty(),
        "自依赖的插件排不进安装顺序：{:?}",
        graph.order
    );
    assert!(graph.missing.is_empty(), "{:?}", graph.missing);
    assert_eq!(cycle_message(&graph.cycles[0]), "检测到依赖环：solo → solo");
}

/// 两个插件互相依赖：一条边都摘不掉，只能报环。
#[test]
fn graph_reports_mutual_dependency_cycle() {
    let graph = dependency_graph_nodes(&[
        node("a", "1.0.0", &[("b", "*")]),
        node("b", "1.0.0", &[("a", "*")]),
    ]);
    assert_eq!(
        graph.cycles,
        vec![ids(&["a", "b", "a"])],
        "{:?}",
        graph.cycles
    );
    assert_eq!(graph.nodes, ids(&["a", "b"]));
    assert_eq!(
        graph.edges,
        vec![
            ("a".to_string(), "b".to_string()),
            ("b".to_string(), "a".to_string())
        ]
    );
    assert!(graph.order.is_empty(), "{:?}", graph.order);
    assert_eq!(cycle_message(&graph.cycles[0]), "检测到依赖环：a → b → a");
}

/// 三节点的环：路径要首尾闭合，且从字典序最小的节点起步（文案稳定）。
#[test]
fn graph_reports_three_node_cycle() {
    let graph = dependency_graph_nodes(&[
        node("a", "1.0.0", &[("b", "*")]),
        node("b", "1.0.0", &[("c", "*")]),
        node("c", "1.0.0", &[("a", "*")]),
    ]);
    assert_eq!(
        graph.cycles,
        vec![ids(&["a", "b", "c", "a"])],
        "{:?}",
        graph.cycles
    );
    assert!(graph.order.is_empty(), "{:?}", graph.order);
    assert_eq!(
        cycle_message(&graph.cycles[0]),
        "检测到依赖环：a → b → c → a"
    );
}

/// 无环时 `cycles` 必须是空的，而且 `order` 与老的拓扑序逐位一致、重算稳定。
#[test]
fn graph_without_cycles_keeps_order_stable() {
    let nodes = vec![
        node("web", "1.0.0", &[("ui", "*"), ("base", ">=0.2.0")]),
        node("ui", "1.0.0", &[("base", ">=0.2.0")]),
        node("zeta", "1.0.0", &[]),
        node("base", "1.0.0", &[]),
    ];
    let graph = dependency_graph_nodes(&nodes);
    assert!(graph.cycles.is_empty(), "{:?}", graph.cycles);
    assert!(graph.missing.is_empty(), "{:?}", graph.missing);
    assert_eq!(graph.order, ids(&["base", "zeta", "ui", "web"]));
    // 同一份输入再算一次：顺序不该靠 HashMap 的运气。
    assert_eq!(dependency_graph_nodes(&nodes).order, graph.order);
    // 边是声明方向（依赖方 → 被依赖方），按字典序排好。
    assert_eq!(
        graph.edges,
        vec![
            ("ui".to_string(), "base".to_string()),
            ("web".to_string(), "base".to_string()),
            ("web".to_string(), "ui".to_string())
        ]
    );
    // 图和排序器不能各说各话：无环时两边给出同一个顺序。
    assert_eq!(
        resolve_order_nodes(&nodes).unwrap(),
        graph.order,
        "Graph::order 与 resolve_order 必须是同一个顺序"
    );
}
