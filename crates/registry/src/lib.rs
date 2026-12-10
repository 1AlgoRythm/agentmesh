pub mod memory;
pub mod postgres;

use agentmesh_core::{
    Artifact, ArtifactKind, ArtifactVersion, CoreError, NewArtifact, NewArtifactVersion,
};
use async_trait::async_trait;
use semver::Version;
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

pub use memory::MemoryRegistry;
pub use postgres::PostgresRegistry;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum RegistryError {
    #[error("artifact or version not found")]
    NotFound,
    #[error("registry conflict: {0}")]
    Conflict(String),
    #[error("invalid registry input: {0}")]
    Validation(String),
    #[error("registry storage failure: {0}")]
    Storage(String),
}

impl From<CoreError> for RegistryError {
    fn from(error: CoreError) -> Self {
        Self::Validation(error.to_string())
    }
}

#[async_trait]
pub trait RegistryStore: Send + Sync {
    async fn create_artifact(&self, artifact: NewArtifact) -> Result<Artifact, RegistryError>;

    async fn list_artifacts(
        &self,
        tenant_id: Uuid,
        kind: Option<ArtifactKind>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Artifact>, RegistryError>;

    async fn publish_version(
        &self,
        tenant_id: Uuid,
        artifact_id: Uuid,
        version: NewArtifactVersion,
    ) -> Result<ArtifactVersion, RegistryError>;

    async fn get_version(
        &self,
        tenant_id: Uuid,
        artifact_id: Uuid,
        version: &Version,
    ) -> Result<ArtifactVersion, RegistryError>;
}

pub(crate) fn manifest_checksum(manifest: &serde_json::Value) -> Result<String, RegistryError> {
    let bytes = serde_json::to_vec(manifest)
        .map_err(|error| RegistryError::Validation(error.to_string()))?;
    let digest = Sha256::digest(bytes);

    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}
