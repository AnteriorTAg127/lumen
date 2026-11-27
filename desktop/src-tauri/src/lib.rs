//! Testable desktop bootstrap logic, independent of the system WebView.
use std::future::Future;
use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::time::Duration;
use url::Url;

pub const HEALTH_TIMEOUT: Duration = Duration::from_secs(5);
pub const HEALTH_INTERVAL: Duration = Duration::from_millis(50);

pub fn choose_port(preferred: u16) -> io::Result<u16> {
    let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, preferred)) {
        Ok(listener) => listener,
        Err(err) if err.kind() == io::ErrorKind::AddrInUse => {
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
        }
        Err(err) => return Err(err),
    };
    Ok(listener.local_addr()?.port())
}

pub fn generate_token() -> Result<String, getrandom::Error> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes)?;
    Ok(hex::encode(bytes))
}

pub fn loopback_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
}

pub async fn poll_health<F, Fut>(mut probe: F, timeout: Duration, interval: Duration) -> bool
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    tokio::time::timeout(timeout, async {
        let mut steps = tokio::time::interval(interval);
        steps.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            steps.tick().await;
            if probe().await {
                return;
            }
        }
    })
    .await
    .is_ok()
}

#[derive(Debug, PartialEq, Eq)]
pub enum DeepLink {
    Session(String),
    New,
}

pub fn valid_session_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn parse_deep_link(input: &str) -> Option<DeepLink> {
    let url = Url::parse(input).ok()?;
    if url.scheme() != "lumen"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    match url.host_str()? {
        "new" if matches!(url.path(), "" | "/") => Some(DeepLink::New),
        "session" => {
            let id = url.path().strip_prefix('/')?;
            valid_session_id(id).then(|| DeepLink::Session(id.to_string()))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::{pending, ready};
    use tokio::time::Instant;

    #[test]
    fn occupied_port_falls_back_to_an_ephemeral_port() {
        let reserved = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let occupied = reserved.local_addr().unwrap().port();
        let fallback = choose_port(occupied).unwrap();
        assert_ne!(fallback, occupied);
        assert_ne!(fallback, 0);
    }

    #[test]
    fn random_tokens_are_32_bytes_of_lowercase_hex() {
        let token = generate_token().unwrap();
        assert_eq!(token.len(), 64);
        assert!(token
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert_ne!(token, generate_token().unwrap());
    }

    #[tokio::test(start_paused = true)]
    async fn health_retries_every_50_ms_and_stops_on_success() {
        let mut attempts = 0;
        let start = Instant::now();
        assert!(
            poll_health(
                || {
                    attempts += 1;
                    ready(attempts == 3)
                },
                HEALTH_TIMEOUT,
                HEALTH_INTERVAL
            )
            .await
        );
        assert_eq!(attempts, 3);
        assert_eq!(start.elapsed(), Duration::from_millis(100));
    }

    #[tokio::test(start_paused = true)]
    async fn health_budget_includes_an_unresponsive_probe() {
        let start = Instant::now();
        assert!(!poll_health(pending, HEALTH_TIMEOUT, HEALTH_INTERVAL).await);
        assert_eq!(start.elapsed(), HEALTH_TIMEOUT);
    }

    #[test]
    fn deeplinks_accept_only_known_actions_and_plain_session_ids() {
        assert_eq!(parse_deep_link("lumen://new"), Some(DeepLink::New));
        assert_eq!(
            parse_deep_link("lumen://session/s_42"),
            Some(DeepLink::Session("s_42".into()))
        );
        for invalid in [
            "https://session/s_42",
            "lumen://session/",
            "lumen://session/s/42",
            "lumen://session/a%2fb",
            "lumen://session/x?q=1",
            "lumen://user@session/s_42",
        ] {
            assert_eq!(parse_deep_link(invalid), None, "{invalid}");
        }
    }
}
