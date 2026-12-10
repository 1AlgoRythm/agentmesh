use std::{env, net::SocketAddr};

use thiserror::Error;
use uuid::Uuid;

pub struct ApiKeyConfig {
    pub key: String,
    pub tenant_id: Uuid,
}

pub enum RegistryConfig {
    Memory,
    Postgres(String),
}

pub struct Config {
    pub bind_addr: SocketAddr,
    pub registry: RegistryConfig,
    pub api_keys: Vec<ApiKeyConfig>,
    pub provider_base_url: String,
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("invalid {name}: {value}")]
    InvalidValue { name: &'static str, value: String },
    #[error("HUB_API_KEYS is required (format: api-key:tenant-uuid,...)")]
    MissingApiKeys,
    #[error("DATABASE_URL is required when REGISTRY_BACKEND=postgres")]
    MissingDatabaseUrl,
}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        let bind_addr = env::var("BIND_ADDR")
            .unwrap_or_else(|_| "127.0.0.1:8080".into())
            .parse()
            .map_err(|_| ConfigError::InvalidValue {
                name: "BIND_ADDR",
                value: env::var("BIND_ADDR").unwrap_or_default(),
            })?;
        let backend = env::var("REGISTRY_BACKEND").unwrap_or_else(|_| "memory".into());
        let registry = match backend.as_str() {
            "memory" => RegistryConfig::Memory,
            "postgres" => RegistryConfig::Postgres(
                env::var("DATABASE_URL").map_err(|_| ConfigError::MissingDatabaseUrl)?,
            ),
            other => {
                return Err(ConfigError::InvalidValue {
                    name: "REGISTRY_BACKEND",
                    value: other.into(),
                });
            }
        };
        let api_keys =
            parse_api_keys(env::var("HUB_API_KEYS").map_err(|_| ConfigError::MissingApiKeys)?)?;
        let provider_base_url = env::var("MODEL_PROVIDER_BASE_URL")
            .unwrap_or_else(|_| "https://api.openai.com/v1".into());

        Ok(Self {
            bind_addr,
            registry,
            api_keys,
            provider_base_url,
        })
    }
}

fn parse_api_keys(value: String) -> Result<Vec<ApiKeyConfig>, ConfigError> {
    let keys = value
        .split(',')
        .filter(|entry| !entry.trim().is_empty())
        .map(|entry| {
            let (key, tenant_id) =
                entry
                    .rsplit_once(':')
                    .ok_or_else(|| ConfigError::InvalidValue {
                        name: "HUB_API_KEYS",
                        value: entry.into(),
                    })?;
            let tenant_id = Uuid::parse_str(tenant_id).map_err(|_| ConfigError::InvalidValue {
                name: "HUB_API_KEYS",
                value: entry.into(),
            })?;
            if key.trim().is_empty() {
                return Err(ConfigError::InvalidValue {
                    name: "HUB_API_KEYS",
                    value: entry.into(),
                });
            }

            Ok(ApiKeyConfig {
                key: key.into(),
                tenant_id,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    if keys.is_empty() {
        return Err(ConfigError::MissingApiKeys);
    }

    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_multiple_tenant_keys() {
        let tenant = Uuid::new_v4();
        let keys = parse_api_keys(format!("first-key:{tenant},second-key:{tenant}")).unwrap();

        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].tenant_id, tenant);
    }

    #[test]
    fn rejects_a_key_without_a_tenant() {
        assert!(parse_api_keys("missing-tenant".into()).is_err());
    }
}
