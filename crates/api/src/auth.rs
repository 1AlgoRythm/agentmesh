use std::{collections::HashMap, sync::Arc};

use axum::{
    extract::{Request, State},
    http::header::AUTHORIZATION,
    middleware::Next,
    response::Response,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{config::ApiKeyConfig, error::ApiError};

#[derive(Clone)]
pub struct AuthState {
    keys: Arc<HashMap<[u8; 32], Uuid>>,
}

impl AuthState {
    pub fn from_api_keys(keys: Vec<ApiKeyConfig>) -> Self {
        let keys = keys
            .into_iter()
            .map(|entry| (digest(&entry.key), entry.tenant_id))
            .collect();
        Self {
            keys: Arc::new(keys),
        }
    }

    fn tenant_for(&self, key: &str) -> Option<Uuid> {
        self.keys.get(&digest(key)).copied()
    }
}

pub async fn require_api_key(
    State(auth): State<AuthState>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let authorization = request
        .headers()
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or(ApiError::Unauthorized)?;
    let tenant_id = auth
        .tenant_for(authorization)
        .ok_or(ApiError::Unauthorized)?;
    request.extensions_mut().insert(tenant_id);

    Ok(next.run(request).await)
}

fn digest(key: &str) -> [u8; 32] {
    let digest = Sha256::digest(key.as_bytes());
    let mut bytes = [0_u8; 32];
    bytes.copy_from_slice(&digest);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_up_a_tenant_by_digest() {
        let tenant = Uuid::new_v4();
        let auth = AuthState::from_api_keys(vec![ApiKeyConfig {
            key: "secret".into(),
            tenant_id: tenant,
        }]);

        assert_eq!(auth.tenant_for("secret"), Some(tenant));
        assert_eq!(auth.tenant_for("wrong"), None);
    }
}
