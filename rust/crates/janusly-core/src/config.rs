use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use thiserror::Error;

const DEFAULT_DATABASE_URL: &str = "postgres://janusly:janusly-local@127.0.0.1:15473/janusly";
const DEFAULT_PORT: u16 = 3001;
const DEFAULT_API_POOL_SIZE: u32 = 10;
const MAX_REAPER_MS: u64 = 9_223_372_035_854;

#[derive(Debug, Error)]
#[error("invalid configuration: {0}")]
pub struct ConfigError(String);

/// Boot-time stall detection settings, never an organization override.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReaperConfig {
    pub interval: Duration,
    pub threshold: Duration,
    pub floor: Duration,
}

impl Default for ReaperConfig {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(60),
            threshold: Duration::from_secs(60 * 60),
            floor: Duration::from_secs(15 * 60),
        }
    }
}

impl ReaperConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::load(|key| std::env::var(key).ok())
    }

    pub fn load<F>(getenv: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let mut problems = Vec::new();
        let mut millis = |name: &str, default: Duration| {
            let raw = getenv(name).unwrap_or_default();
            if raw.trim().is_empty() {
                return default;
            }
            match raw.trim().parse::<u64>() {
                Ok(ms) if (1..=MAX_REAPER_MS).contains(&ms) => Duration::from_millis(ms),
                _ => {
                    problems.push(format!(
                        "{name} must be an integer between 1 and {MAX_REAPER_MS}"
                    ));
                    default
                }
            }
        };
        let defaults = Self::default();
        let config = Self {
            interval: millis("JANUSLY_REAPER_INTERVAL_MS", defaults.interval),
            threshold: millis("JANUSLY_REAPER_THRESHOLD_MS", defaults.threshold),
            floor: millis("JANUSLY_REAPER_THRESHOLD_FLOOR_MS", defaults.floor),
        };
        if !getenv("JANUSLY_STALLED_NODE_THRESHOLD_MINUTES")
            .unwrap_or_default()
            .trim()
            .is_empty()
        {
            problems.push(
                "JANUSLY_STALLED_NODE_THRESHOLD_MINUTES is unsupported; use JANUSLY_REAPER_THRESHOLD_MS"
                    .to_owned(),
            );
        }
        if problems.is_empty() {
            Ok(config)
        } else {
            Err(ConfigError(problems.join("; ")))
        }
    }

    pub fn effective_threshold(&self) -> Duration {
        self.threshold.max(self.floor)
    }
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub production: bool,
    pub database_url: String,
    pub http_host: String,
    pub port: u16,
    pub api_pool_size: u32,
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

        let port = parse_u16_range(
            &get_trimmed,
            "JANUSLY_PORT",
            DEFAULT_PORT,
            1,
            65535,
            &mut problems,
        );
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
        if !matches!(
            http_host.as_str(),
            "" | "127.0.0.1" | "0.0.0.0" | "::1" | "::"
        ) {
            problems
                .push("JANUSLY_HTTP_HOST must be empty, 127.0.0.1, 0.0.0.0, ::1, or ::".to_owned());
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

        if !problems.is_empty() {
            return Err(ConfigError(problems.join("; ")));
        }

        Ok(Self {
            production,
            database_url,
            http_host,
            port,
            api_pool_size,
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
    getenv("JANUSLY_ENV")
        .trim()
        .eq_ignore_ascii_case("production")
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

    #[test]
    fn reaper_config_reads_the_documented_variables() {
        let defaults = ReaperConfig::load(map_env(&[])).unwrap();
        assert_eq!(defaults, ReaperConfig::default());
        assert_eq!(defaults.effective_threshold(), Duration::from_secs(3600));
        let short = ReaperConfig::load(map_env(&[("JANUSLY_REAPER_THRESHOLD_MS", "1000")]));
        assert_eq!(
            short.unwrap().effective_threshold(),
            Duration::from_secs(15 * 60)
        );
        let lowered = ReaperConfig::load(map_env(&[
            ("JANUSLY_REAPER_THRESHOLD_MS", "1000"),
            ("JANUSLY_REAPER_THRESHOLD_FLOOR_MS", "20"),
        ]));
        assert_eq!(
            lowered.unwrap().effective_threshold(),
            Duration::from_secs(1)
        );
        for (name, value) in [
            ("JANUSLY_REAPER_THRESHOLD_MS", "0"),
            ("JANUSLY_REAPER_INTERVAL_MS", "soon"),
            ("JANUSLY_STALLED_NODE_THRESHOLD_MINUTES", "60"),
        ] {
            assert!(ReaperConfig::load(map_env(&[(name, value)])).is_err());
        }
    }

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
        assert!(
            err.to_string()
                .contains("ALLOW_DEV_AUTH_HEADERS_ON_NETWORK=true")
        );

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
}
