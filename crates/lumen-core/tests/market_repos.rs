//! 市场收藏仓库的规范化：去空白、去重保序、最多 12、丢弃非法地址。

use lumen_core::models::PluginSettings;

fn settings(repos: &[&str]) -> PluginSettings {
    PluginSettings {
        market_repos: repos.iter().map(|repo| repo.to_string()).collect(),
        ..Default::default()
    }
}

#[test]
fn normalized_market_repos_filters_dedupes_and_caps() {
    let repos = [
        "  https://a.example/index.json  ",
        "/srv/repo-a",
        "https://a.example/index.json", // 去空白后与第一条重复
        "relative/dir",                 // 相对路径：丢弃
        "ftp://b.example/repo",         // 非 http(s)：丢弃
        "",
        "   ",
        "http://", // 没有主机：丢弃
        "/",
        "/srv/repo-a",               // 重复，保留第一次出现的位置
        "HTTPS://B.EXAMPLE/plugins", // 大写协议仍合法，原样保留
    ];
    assert_eq!(
        settings(&repos).normalized_market_repos(),
        vec![
            "https://a.example/index.json",
            "/srv/repo-a",
            "HTTPS://B.EXAMPLE/plugins",
        ]
    );
}

#[test]
fn normalized_market_repos_keeps_at_most_twelve_in_order() {
    let repos: Vec<String> = (0..15).map(|index| format!("/srv/repo-{index}")).collect();
    let refs: Vec<&str> = repos.iter().map(String::as_str).collect();
    let normalized = settings(&refs).normalized_market_repos();

    assert_eq!(normalized.len(), 12);
    for (index, repo) in normalized.iter().enumerate() {
        assert_eq!(repo, &format!("/srv/repo-{index}"));
    }
    assert_eq!(
        settings(&[]).normalized_market_repos(),
        Vec::<String>::new()
    );
}
