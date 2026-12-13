use std::net::SocketAddr;

use crate::address::TronAddress;
use crate::asset::Network;
use crate::payment::model::validate_success_url;

/// Where the process is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppEnv {
    Development,
    Test,
    Demo,
    Production,
}

impl AppEnv {
    fn parse(input: &str) -> Result<Self, ConfigError> {
        match input.trim().to_ascii_lowercase().as_str() {
            "development" | "dev" => Ok(Self::Development),
            "test" => Ok(Self::Test),
            "demo" => Ok(Self::Demo),
            "production" | "prod" => Ok(Self::Production),
            _ => Err(ConfigError::Invalid {
                key: "APP_ENV",
                reason: "expected development, test, demo, or production",
            }),
        }
    }
}

impl std::fmt::Display for AppEnv {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Development => "development",
            Self::Test => "test",
            Self::Demo => "demo",
            Self::Production => "production",
        })
    }
}

/// The only chain provider accepted until another adapter is implemented.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChainProvider {
    Tronvia,
}

impl std::fmt::Display for ChainProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Tronvia => "tronvia",
        })
    }
}

/// Runtime configuration. Do not log `database_url`, `tronvia_api_key`, or `bootstrap_api_key`.
#[derive(Clone)]
pub struct Settings {
    pub app_env: AppEnv,
    pub database_url: String,
    pub public_base_url: String,
    pub api_bind: SocketAddr,
    pub worker_health_bind: SocketAddr,
    pub tron_network: Network,
    pub chain_provider: ChainProvider,
    pub tronvia_api_key: Option<String>,
    pub tron_http_url: Option<url::Url>,
    pub base_rpc_url: Option<url::Url>,
    pub tron_rpc_fallbacks: Vec<url::Url>,
    pub base_rpc_fallbacks: Vec<url::Url>,
    pub usdt_contract_address: Option<TronAddress>,
    pub payment_expiry_seconds: u64,
    pub scan_interval_seconds: u64,
    pub webhook_max_attempts: u32,
    pub dashboard_registration_open: bool,
    /// Present only for local development. Production startup ignores it.
    pub bootstrap_api_key: Option<String>,
}

impl Settings {
    /// Loads `.env` when it exists, without overriding variables already set.
    ///
    /// # Errors
    ///
    /// Returns an error when a required variable is missing or a value is invalid.
    /// The database URL is not included in the error text.
    pub fn from_env() -> Result<Self, ConfigError> {
        if let Err(err) = dotenvy::dotenv()
            && !matches!(err, dotenvy::Error::Io(_))
        {
            return Err(ConfigError::Invalid {
                key: ".env",
                reason: "could not parse the dotenv file",
            });
        }
        Self::from_getter(|key| std::env::var(key).ok())
    }

    /// Builds settings from an explicit lookup. Tests use this instead of the process environment.
    ///
    /// # Errors
    ///
    /// Returns an error when a required variable is missing or a value is invalid.
    pub fn from_getter(getter: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let database_url = required(&getter, "DATABASE_URL")?;
        let sqlite_file = database_url.strip_prefix("sqlite://").is_some_and(|path| {
            !path.is_empty() && !path.contains(['?', '#']) && path != ":memory:"
        });
        if !(database_url.starts_with("postgres://")
            || database_url.starts_with("postgresql://")
            || sqlite_file)
        {
            return Err(ConfigError::Invalid {
                key: "DATABASE_URL",
                reason: "expected a PostgreSQL URL or sqlite:// followed by a database file path",
            });
        }
        let public_base_url = var_or(&getter, "PUBLIC_BASE_URL", "http://localhost:8080")?;
        let public_base_url =
            validate_success_url(&public_base_url).map_err(|_| ConfigError::Invalid {
                key: "PUBLIC_BASE_URL",
                reason: "must be https, or http on localhost",
            })?;
        let usdt_contract_address = match optional(&getter, "USDT_CONTRACT_ADDRESS") {
            Some(raw) => Some(TronAddress::parse(&raw).map_err(|_| ConfigError::Invalid {
                key: "USDT_CONTRACT_ADDRESS",
                reason: "must be a TRON base58check address",
            })?),
            None => None,
        };

        let base_rpc_url = optional_http_url(&getter, "BASE_RPC_URL")?;
        let tron_http_url = optional_http_url(&getter, "TRON_HTTP_URL")?;

        let tron_rpc_fallbacks =
            fallback_urls(&getter, "TRON_RPC_FALLBACKS", tron_http_url.as_ref())?;
        let base_rpc_fallbacks =
            fallback_urls(&getter, "BASE_RPC_FALLBACKS", base_rpc_url.as_ref())?;

        let app_env = AppEnv::parse(&var_or(&getter, "APP_ENV", "development")?)?;
        let bootstrap_api_key = optional(&getter, "BOOTSTRAP_API_KEY");
        if app_env == AppEnv::Demo
            && (base_rpc_url.is_some() || tron_http_url.is_some() || bootstrap_api_key.is_some())
        {
            return Err(ConfigError::Invalid {
                key: "APP_ENV",
                reason: "demo requires an isolated database without chain RPCs or a bootstrap key",
            });
        }
        let dashboard_registration_open =
            match optional(&getter, "DASHBOARD_REGISTRATION_OPEN").as_deref() {
                None => app_env != AppEnv::Production,
                Some("true") => true,
                Some("false") => false,
                _ => {
                    return Err(ConfigError::Invalid {
                        key: "DASHBOARD_REGISTRATION_OPEN",
                        reason: "expected true or false",
                    });
                }
            };

        Ok(Self {
            base_rpc_url,
            tron_rpc_fallbacks,
            base_rpc_fallbacks,
            app_env,
            dashboard_registration_open,
            database_url,
            public_base_url,
            api_bind: parse_addr(&var_or(&getter, "API_BIND", "0.0.0.0:8080")?, "API_BIND")?,
            worker_health_bind: parse_addr(
                &var_or(&getter, "WORKER_HEALTH_BIND", "0.0.0.0:8081")?,
                "WORKER_HEALTH_BIND",
            )?,
            tron_network: Network::from_config(&var_or(&getter, "TRON_NETWORK", "nile")?).map_err(
                |_| ConfigError::Invalid {
                    key: "TRON_NETWORK",
                    reason: "expected nile or mainnet",
                },
            )?,
            chain_provider: parse_provider(&var_or(&getter, "CHAIN_PROVIDER", "tronvia")?)?,
            tronvia_api_key: optional(&getter, "TRONVIA_API_KEY"),
            tron_http_url,
            usdt_contract_address,
            payment_expiry_seconds: parse_u64(
                "PAYMENT_EXPIRY_SECONDS",
                &var_or(&getter, "PAYMENT_EXPIRY_SECONDS", "900")?,
                60,
                86_400,
            )?,
            scan_interval_seconds: parse_u64(
                "SCAN_INTERVAL_SECONDS",
                &var_or(&getter, "SCAN_INTERVAL_SECONDS", "10")?,
                1,
                3_600,
            )?,
            webhook_max_attempts: u32::try_from(parse_u64(
                "WEBHOOK_MAX_ATTEMPTS",
                &var_or(&getter, "WEBHOOK_MAX_ATTEMPTS", "12")?,
                1,
                100,
            )?)
            .map_err(|_| ConfigError::Invalid {
                key: "WEBHOOK_MAX_ATTEMPTS",
                reason: "out of range",
            })?,
            bootstrap_api_key,
        })
    }
}

fn optional_http_url(
    getter: &impl Fn(&str) -> Option<String>,
    key: &'static str,
) -> Result<Option<url::Url>, ConfigError> {
    optional(getter, key)
        .map(|value| {
            url::Url::parse(&value)
                .ok()
                .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
                .ok_or(ConfigError::Invalid {
                    key,
                    reason: "must be an HTTP or HTTPS endpoint",
                })
        })
        .transpose()
}

fn fallback_urls(
    getter: &impl Fn(&str) -> Option<String>,
    key: &'static str,
    primary: Option<&url::Url>,
) -> Result<Vec<url::Url>, ConfigError> {
    let Some(raw) = optional(getter, key) else {
        return Ok(Vec::new());
    };
    let mut urls = Vec::new();
    for value in raw.split(',').map(str::trim) {
        let url =
            optional_http_url(&|_| Some(value.to_owned()), key)?.ok_or(ConfigError::Invalid {
                key,
                reason: "empty RPC endpoint",
            })?;
        if primary.is_none() || primary == Some(&url) || urls.contains(&url) || urls.len() == 4 {
            return Err(ConfigError::Invalid {
                key,
                reason: "requires a primary and at most four distinct fallback endpoints",
            });
        }
        urls.push(url);
    }
    Ok(urls)
}

/// Configuration failure. Values that may contain secrets are not interpolated.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    #[error("missing environment variable {0}")]
    Missing(&'static str),
    #[error("invalid {key}: {reason}")]
    Invalid {
        key: &'static str,
        reason: &'static str,
    },
}

fn required(
    getter: impl Fn(&str) -> Option<String>,
    key: &'static str,
) -> Result<String, ConfigError> {
    match getter(key).map(|value| value.trim().to_owned()) {
        Some(value) if !value.is_empty() => Ok(value),
        _ => Err(ConfigError::Missing(key)),
    }
}

fn optional(getter: impl Fn(&str) -> Option<String>, key: &str) -> Option<String> {
    getter(key)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn var_or(
    getter: impl Fn(&str) -> Option<String>,
    key: &'static str,
    default: &str,
) -> Result<String, ConfigError> {
    Ok(optional(&getter, key).unwrap_or_else(|| default.to_owned()))
}

fn parse_addr(raw: &str, key: &'static str) -> Result<SocketAddr, ConfigError> {
    raw.parse().map_err(|_| ConfigError::Invalid {
        key,
        reason: "expected host:port",
    })
}

fn parse_provider(raw: &str) -> Result<ChainProvider, ConfigError> {
    match raw {
        "tronvia" => Ok(ChainProvider::Tronvia),
        _ => Err(ConfigError::Invalid {
            key: "CHAIN_PROVIDER",
            reason: "only tronvia is implemented",
        }),
    }
}

fn parse_u64(key: &'static str, raw: &str, min: u64, max: u64) -> Result<u64, ConfigError> {
    let value: u64 = raw.parse().map_err(|_| ConfigError::Invalid {
        key,
        reason: "expected an integer",
    })?;
    if !(min..=max).contains(&value) {
        return Err(ConfigError::Invalid {
            key,
            reason: "out of range",
        });
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn defaults_match_the_env_example() {
        let mut vars = HashMap::new();
        vars.insert(
            "DATABASE_URL".to_owned(),
            "postgres://gateway:change-me@localhost:5432/gateway".to_owned(),
        );
        let settings = Settings::from_getter(|key| vars.get(key).cloned()).unwrap();
        assert_eq!(settings.app_env, AppEnv::Development);
        assert_eq!(
            settings.public_base_url,
            format!("http://localhost:{}", settings.api_bind.port())
        );
        assert_eq!(settings.tron_network, Network::TronNile);
        assert_eq!(settings.chain_provider, ChainProvider::Tronvia);
        assert_eq!(settings.payment_expiry_seconds, 900);
        assert_eq!(settings.scan_interval_seconds, 10);
        assert_eq!(settings.webhook_max_attempts, 12);
        assert!(settings.tronvia_api_key.is_none());
        assert!(settings.bootstrap_api_key.is_none());
        assert!(settings.database_url.contains("localhost"));
    }

    #[test]
    fn rpc_fallbacks_keep_order_and_require_a_distinct_primary() {
        let mut vars = HashMap::from([
            ("DATABASE_URL", "postgres://localhost/gateway"),
            (
                "BASE_RPC_FALLBACKS",
                "http://backup.example, https://third.example",
            ),
        ]);
        assert!(
            Settings::from_getter(|key| vars.get(key).map(|value| (*value).to_owned())).is_err()
        );
        vars.insert("BASE_RPC_URL", "https://primary.example");
        let settings =
            Settings::from_getter(|key| vars.get(key).map(|value| (*value).to_owned())).unwrap();
        assert_eq!(
            settings.base_rpc_fallbacks[0].host_str(),
            Some("backup.example")
        );
        assert_eq!(
            settings.base_rpc_fallbacks[1].host_str(),
            Some("third.example")
        );
        vars.insert("BASE_RPC_URL", "https://third.example");
        assert!(
            Settings::from_getter(|key| vars.get(key).map(|value| (*value).to_owned())).is_err()
        );
    }

    #[test]
    fn rejects_missing_database_bad_provider_and_short_expiry() {
        let empty: HashMap<String, String> = HashMap::new();
        assert!(matches!(
            Settings::from_getter(|key| empty.get(key).cloned()),
            Err(ConfigError::Missing("DATABASE_URL"))
        ));

        let mut vars = HashMap::from([(
            "DATABASE_URL".to_owned(),
            "postgres://localhost/gateway".to_owned(),
        )]);
        vars.insert("CHAIN_PROVIDER".to_owned(), "tronz".to_owned());
        assert!(matches!(
            Settings::from_getter(|key| vars.get(key).cloned()),
            Err(ConfigError::Invalid {
                key: "CHAIN_PROVIDER",
                ..
            })
        ));

        vars.insert("CHAIN_PROVIDER".to_owned(), "tronvia".to_owned());
        vars.insert("PAYMENT_EXPIRY_SECONDS".to_owned(), "10".to_owned());
        assert!(matches!(
            Settings::from_getter(|key| vars.get(key).cloned()),
            Err(ConfigError::Invalid {
                key: "PAYMENT_EXPIRY_SECONDS",
                ..
            })
        ));
    }
}
