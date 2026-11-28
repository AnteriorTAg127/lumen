//! 出网客户端：把「走不走代理」做成运行时可改的配置，而不是编译期常量。
//!
//! 为什么需要这一层：`reqwest::Client` 一旦 `build()` 就把代理写死在连接池里，
//! 而用户的代理是随时会改的（直连 → 本地 7890 → 公司代理）。所以这里按
//! 「代理地址 + 直连域 + 连接超时」做键缓存客户端，设置改了换一个键即可，
//! 旧客户端随最后一个引用释放，不影响进行中的请求。
//!
//! 三种模式（见 [`lumen_core::models::ProxyMode`]）：
//! - `Environment`：从 `HTTPS_PROXY` / `HTTP_PROXY` / `ALL_PROXY`（含小写）取一个；
//!   一个都没有就是直连。
//! - `Direct`：强制直连，忽略环境变量（国内调试、内网自建服务常用）。
//! - `Explicit(url)`：显式代理，支持 `http(s)://` 与 `socks5(h)://`。
//!
//! 直连域（`noProxy`）用 reqwest 的 [`reqwest::NoProxy`]，支持 `example.com`、
//! `.example.com`、`10.0.0.0/8` 这几种写法。

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::Duration;

use lumen_core::models::{NetworkSettings, ProxyMode};

/// 缓存键：设置一变就是新键，老客户端自然退役。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    proxy: String,
    no_proxy: String,
    connect_timeout_secs: u64,
}

impl Default for Key {
    fn default() -> Self {
        Self {
            proxy: String::new(),
            no_proxy: String::new(),
            connect_timeout_secs: 20,
        }
    }
}

impl Key {
    fn from_settings(net: &NetworkSettings) -> Self {
        // Environment 模式把解析结果固化进键里：环境变量改了重启即生效，
        // 运行中改设置也会因为 proxy 字符串不同而换键。
        let proxy = match net.proxy_mode() {
            ProxyMode::Environment => env_proxy().unwrap_or_default(),
            ProxyMode::Direct => "direct".to_string(),
            ProxyMode::Explicit(url) => url,
        };
        Self {
            proxy,
            no_proxy: net.no_proxy_list().join(","),
            connect_timeout_secs: net.connect_timeout(),
        }
    }

    fn is_direct(&self) -> bool {
        self.proxy.is_empty() || self.proxy == "direct"
    }
}

static CURRENT: RwLock<Key> = RwLock::new(Key {
    proxy: String::new(),
    no_proxy: String::new(),
    connect_timeout_secs: 20,
});
static CACHE: OnceLock<Mutex<HashMap<Key, reqwest::Client>>> = OnceLock::new();

fn cache() -> &'static Mutex<HashMap<Key, reqwest::Client>> {
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 环境变量里的代理：优先 `HTTPS_PROXY`，其次 `ALL_PROXY`，大小写都认。
pub fn env_proxy() -> Option<String> {
    const NAMES: [&str; 6] = [
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ];
    NAMES.iter().find_map(|name| {
        std::env::var(name)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    })
}

/// 应用设置。返回实际生效的描述串，供设置页与探测接口展示。
pub fn configure(net: &NetworkSettings) -> String {
    let key = Key::from_settings(net);
    let description = describe(&key);
    if let Ok(mut current) = CURRENT.write() {
        *current = key;
    }
    description
}

/// 当前生效描述，例如 `代理 http://127.0.0.1:7890` 或 `直连`。
pub fn current_description() -> String {
    match CURRENT.read() {
        Ok(key) => describe(&key),
        Err(_) => "直连".to_string(),
    }
}

/// 当前是否真的在走代理（探测接口用它给用户一句确定的话）。
pub fn current_uses_proxy() -> bool {
    match CURRENT.read() {
        Ok(key) => !key.is_direct(),
        Err(_) => false,
    }
}

fn describe(key: &Key) -> String {
    if key.is_direct() {
        "直连".to_string()
    } else {
        format!("代理 {}", key.proxy)
    }
}

/// 取当前配置对应的客户端。`reqwest::Client` 内部是 `Arc`，clone 很便宜。
pub fn client() -> reqwest::Client {
    let key = match CURRENT.read() {
        Ok(key) => key.clone(),
        Err(_) => Key::default(),
    };
    if let Some(existing) = cache().lock().ok().and_then(|map| map.get(&key).cloned()) {
        return existing;
    }
    let built = build(&key);
    if let Ok(mut map) = cache().lock() {
        // 上限保护：设置页来回点几十次也不会无限累积。
        if map.len() > 16 {
            map.clear();
        }
        map.insert(key, built.clone());
    }
    built
}

fn build(key: &Key) -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .user_agent(format!("Lumen/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(key.connect_timeout_secs.max(1)))
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_nodelay(true);

    if !key.is_direct() {
        match reqwest::Proxy::all(&key.proxy) {
            Ok(proxy) => {
                let proxy = match reqwest::NoProxy::from_string(&key.no_proxy) {
                    Some(bypass) => proxy.no_proxy(Some(bypass)),
                    None => proxy,
                };
                builder = builder.proxy(proxy);
            }
            Err(err) => {
                // 代理地址写错时不要静默直连：留日志，且这一次按直连走，
                // 用户能在设置页的「测试」里立刻看到失败原因。
                tracing::warn!(proxy = %key.proxy, error = %err, "代理地址无效，本次按直连处理");
                builder = builder.no_proxy();
            }
        }
    } else {
        // 显式直连：不走 reqwest 的隐式环境变量，避免「明明关了代理还在走」。
        builder = builder.no_proxy();
    }

    builder.build().unwrap_or_default()
}

/// 校验代理地址是否可用（设置页保存前调用，避免存进去一个错的）。
pub fn validate_proxy(proxy: &str) -> Result<(), String> {
    let proxy = proxy.trim();
    if proxy.is_empty()
        || proxy.eq_ignore_ascii_case("direct")
        || proxy.eq_ignore_ascii_case("none")
    {
        return Ok(());
    }
    let lower = proxy.to_ascii_lowercase();
    const SCHEMES: [&str; 4] = ["http://", "https://", "socks5://", "socks5h://"];
    if !SCHEMES.iter().any(|scheme| lower.starts_with(scheme)) {
        return Err(format!(
            "代理地址要以 http://、https://、socks5:// 或 socks5h:// 开头：{proxy}"
        ));
    }
    reqwest::Proxy::all(proxy).map_err(|err| format!("代理地址无效：{err}"))?;
    Ok(())
}

/// 把 reqwest 的错误翻成人话，供设置页的「测一次」直接展示。
pub fn describe_error(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        "连接超时：代理没起来，或目标站点被墙".to_string()
    } else if err.is_connect() {
        "连不上：检查代理地址、端口，以及代理本身是否在运行".to_string()
    } else if err.is_request() {
        format!("请求未发出：{err}")
    } else {
        err.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 这些用例改的是同一份全局代理配置，必须串行跑（否则互相把 current 改掉）。
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn guard() -> std::sync::MutexGuard<'static, ()> {
        TEST_LOCK.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn net(proxy: &str, no_proxy: &str) -> NetworkSettings {
        NetworkSettings {
            proxy: Some(proxy.to_string()),
            no_proxy: Some(no_proxy.to_string()),
            connect_timeout_secs: Some(7),
        }
    }

    #[test]
    fn direct_when_proxy_is_empty_or_direct() {
        assert!(Key::from_settings(&net("", "")).is_direct());
        assert!(Key::from_settings(&net("direct", "")).is_direct());
        assert!(Key::from_settings(&net("NONE", "")).is_direct());
        assert!(!Key::from_settings(&net("http://127.0.0.1:7890", "")).is_direct());
    }

    #[test]
    fn no_proxy_list_splits_on_common_separators() {
        let settings = net(
            "http://127.0.0.1:7890",
            " localhost, .internal ,10.0.0.0/8 ",
        );
        assert_eq!(
            settings.no_proxy_list(),
            vec!["localhost", ".internal", "10.0.0.0/8"]
        );
        assert_eq!(
            Key::from_settings(&settings).no_proxy,
            "localhost,.internal,10.0.0.0/8"
        );
    }

    #[test]
    fn validate_proxy_rejects_bad_scheme_and_accepts_good_ones() {
        assert!(validate_proxy("").is_ok());
        assert!(validate_proxy("direct").is_ok());
        assert!(validate_proxy("http://127.0.0.1:7890").is_ok());
        assert!(validate_proxy("socks5h://127.0.0.1:1080").is_ok());
        assert!(validate_proxy("127.0.0.1:7890").is_err());
        assert!(validate_proxy("ftp://127.0.0.1:21").is_err());
    }

    #[test]
    fn configure_switches_current_key() {
        let _guard = guard();
        configure(&net("http://127.0.0.1:7890", ""));
        assert!(current_uses_proxy());
        assert!(current_description().contains("7890"));
        configure(&net("direct", ""));
        assert!(!current_uses_proxy());
        assert_eq!(current_description(), "直连");
    }

    #[test]
    fn client_builds_for_every_mode() {
        let _guard = guard();
        for proxy in [
            "direct",
            "http://127.0.0.1:7890",
            "socks5h://127.0.0.1:1080",
            "",
        ] {
            configure(&net(proxy, "localhost,10.0.0.0/8"));
            // 建得出来、且模式描述跟着变，就是这条链路的契约。
            let _client = client();
            assert_eq!(current_uses_proxy(), !proxy.is_empty() && proxy != "direct");
        }
        configure(&NetworkSettings::default());
    }
}
