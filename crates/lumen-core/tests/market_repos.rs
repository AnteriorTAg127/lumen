//! 市场收藏仓库的规范化：去空白、去重保序、最多 12、丢弃非法地址。

use lumen_core::models::PluginSettings;

/// 一个本地绝对路径。Windows 上 `/srv/...` 不是绝对路径，得用盘符。
const ABS: &str = if cfg!(windows) {
    r"C:\srv\repo-a"
} else {
    "/srv/repo-a"
};

fn settings(repos: &[&str]) -> PluginSettings {
    PluginSettings {
        market_repos: repos.iter().map(|repo| repo.to_string()).collect(),
        ..Default::default()
    }
}

#[test]
fn normalized_market_repos_filters_dedupes_and_keeps_order() {
    let repos = [
        "  https://a.example/index.json  ",
        ABS,
        "https://a.example/index.json", // 去空白后与第一条重复
        "relative/dir",                 // 相对路径：丢弃
        "ftp://b.example/repo",         // 非 http(s)：丢弃
        "",
        "   ",
        "http://", // 没有主机：丢弃
        "/",
        ABS,                         // 重复，保留第一次出现的位置
        "HTTPS://B.EXAMPLE/plugins", // 大写协议仍合法，原样保留
    ];
    assert_eq!(
        settings(&repos).normalized_market_repos(),
        vec![
            "https://a.example/index.json",
            ABS,
            "HTTPS://B.EXAMPLE/plugins",
        ]
    );
}

#[test]
fn normalized_market_repos_keeps_at_most_twelve_in_order() {
    let repos: Vec<String> = (0..15).map(|index| local_repo(index)).collect();
    let refs: Vec<&str> = repos.iter().map(String::as_str).collect();
    let normalized = settings(&refs).normalized_market_repos();

    assert_eq!(normalized.len(), 12);
    for (index, repo) in normalized.iter().enumerate() {
        assert_eq!(repo, &local_repo(index));
    }
    assert_eq!(
        settings(&[]).normalized_market_repos(),
        Vec::<String>::new()
    );
}

#[cfg(unix)]
#[test]
fn unix_absolute_paths_are_accepted() {
    assert_eq!(
        settings(&["/srv/repo-a", "/srv/repo-a/"]).normalized_market_repos(),
        vec!["/srv/repo-a", "/srv/repo-a/"]
    );
}

#[cfg(windows)]
#[test]
fn windows_absolute_paths_are_accepted() {
    assert_eq!(
        settings(&[r"C:\data\plugin-repo", r"\\server\share\repo"]).normalized_market_repos(),
        vec![r"C:\data\plugin-repo", r"\\server\share\repo"]
    );
    assert!(settings(&[r"data\plugin-repo"])
        .normalized_market_repos()
        .is_empty());
}

fn local_repo(index: usize) -> String {
    if cfg!(windows) {
        format!(r"C:\srv\repo-{index}")
    } else {
        format!("/srv/repo-{index}")
    }
}
