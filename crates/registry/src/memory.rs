use std::{collections::HashMap, sync::Arc};

use agentmesh_core::{Artifact, ArtifactKind, ArtifactVersion, NewArtifact, NewArtifactVersion};
use async_trait::async_trait;
use semver::Version;
use time::OffsetDateTime;
use tokio::sync::RwLock;
use uuid::Uuid;

use crate::{RegistryError, RegistryStore, manifest_checksum};

#[derive(Clone, Default)]
pub struct MemoryRegistry {
    state: Arc<RwLock<MemoryState>>,
}

#[derive(Default)]
struct MemoryState {
    artifacts: HashMap<Uuid, Artifact>,
    versions: HashMap<(Uuid, String), ArtifactVersion>,
}

impl MemoryRegistry {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl RegistryStore for MemoryRegistry {
    async fn create_artifact(&self, artifact: NewArtifact) -> Result<Artifact, RegistryError> {
        let mut state = self.state.write().await;
        let duplicate = state.artifacts.values().any(|existing| {
            existing.tenant_id == artifact.tenant_id
                && existing.kind == artifact.kind
                && existing.name == artifact.name
        });
        if duplicate {
            return Err(RegistryError::Conflict(
                "artifact already exists for this tenant and kind".into(),
            ));
        }

        let now = OffsetDateTime::now_utc();
        let artifact = Artifact {
            id: Uuid::new_v4(),
            tenant_id: artifact.tenant_id,
            kind: artifact.kind,
            name: artifact.name,
            description: artifact.description,
            created_at: now,
            updated_at: now,
        };
        state.artifacts.insert(artifact.id, artifact.clone());

        Ok(artifact)
    }

    async fn list_artifacts(
        &self,
        tenant_id: Uuid,
        kind: Option<ArtifactKind>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Artifact>, RegistryError> {
        let state = self.state.read().await;
        let mut artifacts: Vec<_> = state
            .artifacts
            .values()
            .filter(|artifact| artifact.tenant_id == tenant_id)
            .filter(|artifact| kind.is_none_or(|kind| artifact.kind == kind))
            .cloned()
            .collect();
        artifacts.sort_by(|left, right| left.name.cmp(&right.name));

        Ok(artifacts
            .into_iter()
            .skip(offset.max(0) as usize)
            .take(limit.max(0) as usize)
            .collect())
    }

    async fn publish_version(
        &self,
        tenant_id: Uuid,
        artifact_id: Uuid,
        version: NewArtifactVersion,
    ) -> Result<ArtifactVersion, RegistryError> {
        let checksum = manifest_checksum(&version.manifest)?;
        let mut state = self.state.write().await;
        let artifact = state
            .artifacts
            .get(&artifact_id)
            .filter(|artifact| artifact.tenant_id == tenant_id)
            .ok_or(RegistryError::NotFound)?;

        let key = (artifact_id, version.version.to_string());
        if let Some(existing) = state.versions.get(&key) {
            if existing.checksum == checksum {
                return Ok(existing.clone());
            }
            return Err(RegistryError::Conflict(
                "version already exists with different content".into(),
            ));
        }

        let published = ArtifactVersion {
            id: Uuid::new_v4(),
            artifact_id: artifact.id,
            version: version.version,
            manifest: version.manifest,
            checksum,
            created_at: OffsetDateTime::now_utc(),
        };
        state.versions.insert(key, published.clone());

        Ok(published)
    }

    async fn get_version(
        &self,
        tenant_id: Uuid,
        artifact_id: Uuid,
        version: &Version,
    ) -> Result<ArtifactVersion, RegistryError> {
        let state = self.state.read().await;
        let belongs_to_tenant = state
            .artifacts
            .get(&artifact_id)
            .is_some_and(|artifact| artifact.tenant_id == tenant_id);
        if !belongs_to_tenant {
            return Err(RegistryError::NotFound);
        }

        state
            .versions
            .get(&(artifact_id, version.to_string()))
            .cloned()
            .ok_or(RegistryError::NotFound)
    }
}

#[cfg(test)]
mod tests {
    use agentmesh_core::ArtifactKind;
    use serde_json::json;

    use super::*;

    fn artifact(tenant_id: Uuid) -> NewArtifact {
        NewArtifact::new(
            tenant_id,
            ArtifactKind::Agent,
            "support-agent",
            "Answers support questions",
        )
        .unwrap()
    }

    #[tokio::test]
    async fn tenants_cannot_read_each_others_versions() {
        let registry = MemoryRegistry::new();
        let owner = Uuid::new_v4();
        let other = Uuid::new_v4();
        let created = registry.create_artifact(artifact(owner)).await.unwrap();
        let version = NewArtifactVersion::new("1.0.0", json!({"kind": "agent"})).unwrap();
        registry
            .publish_version(owner, created.id, version)
            .await
            .unwrap();

        let result = registry
            .get_version(other, created.id, &Version::parse("1.0.0").unwrap())
            .await;

        assert_eq!(result, Err(RegistryError::NotFound));
    }

    #[tokio::test]
    async fn republishing_identical_content_is_idempotent() {
        let registry = MemoryRegistry::new();
        let tenant_id = Uuid::new_v4();
        let created = registry.create_artifact(artifact(tenant_id)).await.unwrap();
        let manifest = json!({"kind": "agent", "model": "example"});

        let first = registry
            .publish_version(
                tenant_id,
                created.id,
                NewArtifactVersion::new("1.0.0", manifest.clone()).unwrap(),
            )
            .await
            .unwrap();
        let second = registry
            .publish_version(
                tenant_id,
                created.id,
                NewArtifactVersion::new("1.0.0", manifest).unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(first, second);
    }

    #[tokio::test]
    async fn republishing_a_changed_version_is_a_conflict() {
        let registry = MemoryRegistry::new();
        let tenant_id = Uuid::new_v4();
        let created = registry.create_artifact(artifact(tenant_id)).await.unwrap();
        registry
            .publish_version(
                tenant_id,
                created.id,
                NewArtifactVersion::new("1.0.0", json!({"model": "a"})).unwrap(),
            )
            .await
            .unwrap();

        let result = registry
            .publish_version(
                tenant_id,
                created.id,
                NewArtifactVersion::new("1.0.0", json!({"model": "b"})).unwrap(),
            )
            .await;

        assert!(matches!(result, Err(RegistryError::Conflict(_))));
    }
}
