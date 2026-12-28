use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use thiserror::Error;
use url::Url;

const DEFAULT_DATABASE_URL: &str = "postgres://janusly:janusly-local@127.0.0.1:15473/janusly";
const DEFAULT_PORT: u16 = 3001;
const DEFAULT_API_POOL_SIZE: u32 = 10;

#[derive(Debug, Error)]
#[error("invalid configuration: {0}")]
pub struct ConfigError(String);

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub production: bool,
    pub database_url: String,
    pub http_host: String,
    pub port: u16,
    pub api_pool_size: u32,
    pub upstream_url: Option<Url>,
    pub allow_dev_auth_headers: bool,
}

impl ServerConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::load(|key| std::env::var(key).ok())
    }

    pub fn load<F>(getenv: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let mut problems = Vec::new();
        let get = |name: &str| getenv(name).unwrap_or_default();
        let get_trimmed = |name: &str| get(name).trim().to_owned();

        let production = is_production(&get);

        let port = parse_u16_range(&get_trimmed, "JANUSLY_PORT", DEFAULT_PORT, 1, 65535, &mut problems);
        let api_pool_size = parse_u32_range(
            &get_trimmed,
            "JANUSLY_API_POOL_SIZE",
            DEFAULT_API_POOL_SIZE,
            1,
            100,
            &mut problems,
        );

        let database_url = {
            let raw = get_trimmed("JANUSLY_DATABASE_URL");
            if raw.is_empty() {
                DEFAULT_DATABASE_URL.to_owned()
            } else {
                raw
            }
        };

        let mut http_host = get_trimmed("JANUSLY_HTTP_HOST");
        if !matches!(http_host.as_str(), "" | "127.0.0.1" | "0.0.0.0" | "::1" | "::") {
            problems.push(
                "JANUSLY_HTTP_HOST must be empty, 127.0.0.1, 0.0.0.0, ::1, or ::".to_owned(),
            );
        }

        let dev_auth_active = dev_auth_headers_active(
            !get("SUPABASE_URL").is_empty(),
            production,
            get("ALLOW_DEV_AUTH_HEADERS") == "true",
        );

        if dev_auth_active {
            match http_host.as_str() {
                "" => http_host = "127.0.0.1".to_owned(),
                "0.0.0.0" | "::" if get("ALLOW_DEV_AUTH_HEADERS_ON_NETWORK") != "true" => {
                    problems.push(format!(
                        "development auth headers let any caller act as any user; listening on {http_host} requires ALLOW_DEV_AUTH_HEADERS_ON_NETWORK=true"
                    ));
                }
                _ => {}
            }
        }

        let upstream_url = match get_trimmed("JANUSLY_GO_UPSTREAM_URL") {
            raw if raw.is_empty() => None,
            raw => match Url::parse(&raw) {
                Ok(parsed)
                    if matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some() =>
                {
                    Some(parsed)
                }
                _ => {
                    problems.push(
                        "JANUSLY_GO_UPSTREAM_URL must be a valid http:// or https:// URL"
                            .to_owned(),
                    );
                    None
                }
            },
        };

        if !problems.is_empty() {
            return Err(ConfigError(problems.join("; ")));
        }

        Ok(Self {
            production,
            database_url,
            http_host,
            port,
            api_pool_size,
            upstream_url,
            allow_dev_auth_headers: dev_auth_active,
        })
    }

    pub fn bind_addr(&self) -> SocketAddr {
        let ip: IpAddr = match self.http_host.as_str() {
            "" | "0.0.0.0" => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            "127.0.0.1" => IpAddr::V4(Ipv4Addr::LOCALHOST),
            "::1" => IpAddr::V6(Ipv6Addr::LOCALHOST),
            "::" => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            _ => IpAddr::V4(Ipv4Addr::LOCALHOST),
        };
        SocketAddr::new(ip, self.port)
    }
}

pub fn is_production<F>(getenv: &F) -> bool
where
    F: Fn(&str) -> String,
{
    getenv("JANUSLY_ENV").trim().eq_ignore_ascii_case("production")
}

pub fn dev_auth_headers_active(identity_provider: bool, production: bool, explicit: bool) -> bool {
    explicit || (!identity_provider && !production)
}

fn parse_u16_range<F>(
    get_trimmed: &F,
    name: &str,
    default: u16,
    min: u16,
    max: u16,
    problems: &mut Vec<String>,
) -> u16
where
    F: Fn(&str) -> String,
{
    let raw = get_trimmed(name);
    if raw.is_empty() {
        return default;
    }
    match raw.parse::<u16>() {
        Ok(v) if v >= min && v <= max => v,
        _ => {
            problems.push(format!("{name} must be an integer in [{min}, {max}]"));
            default
        }
    }
}

fn parse_u32_range<F>(
    get_trimmed: &F,
    name: &str,
    default: u32,
    min: u32,
    max: u32,
    problems: &mut Vec<String>,
) -> u32
where
    F: Fn(&str) -> String,
{
    let raw = get_trimmed(name);
    if raw.is_empty() {
        return default;
    }
    match raw.parse::<u32>() {
        Ok(v) if v >= min && v <= max => v,
        _ => {
            problems.push(format!("{name} must be an integer in [{min}, {max}]"));
            default
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn map_env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |k: &str| map.get(k).cloned()
    }

    #[test]
    fn dev_headers_default_to_loopback_and_refuse_wildcard() {
        let cfg = ServerConfig::load(map_env(&[])).expect("default config should succeed");
        assert_eq!(cfg.http_host, "127.0.0.1");
        assert!(cfg.allow_dev_auth_headers);

        let err = ServerConfig::load(map_env(&[("JANUSLY_HTTP_HOST", "0.0.0.0")]))
            .expect_err("wildcard bind without opt-in must fail");
        assert!(err
            .to_string()
            .contains("ALLOW_DEV_AUTH_HEADERS_ON_NETWORK=true"));

        let ok = ServerConfig::load(map_env(&[
            ("JANUSLY_HTTP_HOST", "0.0.0.0"),
            ("ALLOW_DEV_AUTH_HEADERS_ON_NETWORK", "true"),
        ]))
        .expect("explicit opt-in allows wildcard bind");
        assert_eq!(ok.http_host, "0.0.0.0");
    }

    #[test]
    fn production_spelling_is_case_insensitive_and_trimmed() {
        for raw in ["production", "Production", " production "] {
            let cfg = ServerConfig::load(map_env(&[("JANUSLY_ENV", raw)]))
                .expect("production config should load");
            assert!(cfg.production);
            assert!(!cfg.allow_dev_auth_headers);
            assert_eq!(cfg.http_host, "");
        }
    }

    #[test]
    fn upstream_url_is_validated() {
        let ok = ServerConfig::load(map_env(&[("JANUSLY_GO_UPSTREAM_URL", "http://127.0.0.1:13001")]))
            .expect("valid loopback upstream");
        assert_eq!(
            ok.upstream_url.as_ref().map(Url::as_str),
            Some("http://127.0.0.1:13001/")
        );

        let err = ServerConfig::load(map_env(&[("JANUSLY_GO_UPSTREAM_URL", "ftp://127.0.0.1:21")]))
            .expect_err("non-http upstream must fail");
        assert!(err.to_string().contains("JANUSLY_GO_UPSTREAM_URL"));
    }
}
