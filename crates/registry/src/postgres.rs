use agentmesh_core::{Artifact, ArtifactKind, ArtifactVersion, NewArtifact, NewArtifactVersion};
use async_trait::async_trait;
use semver::Version;
use sqlx::{PgPool, Row, postgres::PgPoolOptions};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{RegistryError, RegistryStore, manifest_checksum};

#[derive(Clone)]
pub struct PostgresRegistry {
    pool: PgPool,
}

impl PostgresRegistry {
    pub async fn connect(database_url: &str) -> Result<Self, RegistryError> {
        let pool = PgPoolOptions::new()
            .max_connections(10)
            .connect(database_url)
            .await
            .map_err(storage_error)?;
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .map_err(storage_error)?;

        Ok(Self { pool })
    }

    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl RegistryStore for PostgresRegistry {
    async fn create_artifact(&self, artifact: NewArtifact) -> Result<Artifact, RegistryError> {
        let row = sqlx::query(
            r#"
            INSERT INTO artifacts (id, tenant_id, kind, name, description)
            VALUES ($1, $2, $3, $4, $5)
            RETURNING id, tenant_id, kind, name, description, created_at, updated_at
            "#,
        )
        .bind(Uuid::new_v4())
        .bind(artifact.tenant_id)
        .bind(artifact.kind.as_str())
        .bind(artifact.name)
        .bind(artifact.description)
        .fetch_one(&self.pool)
        .await
        .map_err(map_write_error)?;

        row_to_artifact(&row)
    }

    async fn get_artifact(
        &self,
        tenant_id: Uuid,
        artifact_id: Uuid,
    ) -> Result<Artifact, RegistryError> {
        let row = sqlx::query(
            r#"
            SELECT id, tenant_id, kind, name, description, created_at, updated_at
            FROM artifacts
            WHERE tenant_id = $1 AND id = $2
            "#,
        )
        .bind(tenant_id)
        .bind(artifact_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(storage_error)?
        .ok_or(RegistryError::NotFound)?;

        row_to_artifact(&row)
    }

    async fn list_artifacts(
        &self,
        tenant_id: Uuid,
        kind: Option<ArtifactKind>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Artifact>, RegistryError> {
        let rows = sqlx::query(
            r#"
            SELECT id, tenant_id, kind, name, description, created_at, updated_at
            FROM artifacts
            WHERE tenant_id = $1 AND ($2::text IS NULL OR kind = $2)
            ORDER BY name
            LIMIT $3 OFFSET $4
            "#,
        )
        .bind(tenant_id)
        .bind(kind.map(ArtifactKind::as_str))
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await
        .map_err(storage_error)?;

        rows.iter().map(row_to_artifact).collect()
    }

    async fn list_versions(
        &self,
        tenant_id: Uuid,
        artifact_id: Uuid,
    ) -> Result<Vec<ArtifactVersion>, RegistryError> {
        let rows = sqlx::query(
            r#"
            SELECT v.id, v.artifact_id, v.version, v.manifest, v.checksum, v.created_at
            FROM artifact_versions v
            JOIN artifacts a ON a.id = v.artifact_id
            WHERE a.tenant_id = $1 AND v.artifact_id = $2
            "#,
        )
        .bind(tenant_id)
        .bind(artifact_id)
        .fetch_all(&self.pool)
        .await
        .map_err(storage_error)?;
        let mut versions = rows
            .iter()
            .map(row_to_version)
            .collect::<Result<Vec<_>, _>>()?;
        versions.sort_by(|left, right| right.version.cmp(&left.version));

        Ok(versions)
    }

    async fn publish_version(
        &self,
        tenant_id: Uuid,
        artifact_id: Uuid,
        version: NewArtifactVersion,
    ) -> Result<ArtifactVersion, RegistryError> {
        let checksum = manifest_checksum(&version.manifest)?;
        let version_text = version.version.to_string();
        let mut transaction = self.pool.begin().await.map_err(storage_error)?;
        let owns_artifact: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM artifacts WHERE id = $1 AND tenant_id = $2)",
        )
        .bind(artifact_id)
        .bind(tenant_id)
        .fetch_one(&mut *transaction)
        .await
        .map_err(storage_error)?;
        if !owns_artifact {
            return Err(RegistryError::NotFound);
        }

        let inserted = sqlx::query(
            r#"
            INSERT INTO artifact_versions (id, artifact_id, version, manifest, checksum)
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT (artifact_id, version) DO NOTHING
            RETURNING id, artifact_id, version, manifest, checksum, created_at
            "#,
        )
        .bind(Uuid::new_v4())
        .bind(artifact_id)
        .bind(&version_text)
        .bind(&version.manifest)
        .bind(&checksum)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(storage_error)?;

        if let Some(row) = inserted {
            transaction.commit().await.map_err(storage_error)?;
            return row_to_version(&row);
        }

        let existing = sqlx::query(
            "SELECT id, artifact_id, version, manifest, checksum, created_at FROM artifact_versions WHERE artifact_id = $1 AND version = $2",
        )
        .bind(artifact_id)
        .bind(&version_text)
        .fetch_one(&mut *transaction)
        .await
        .map_err(storage_error)?;
        transaction.commit().await.map_err(storage_error)?;
        let existing = row_to_version(&existing)?;
        if existing.checksum == checksum {
            Ok(existing)
        } else {
            Err(RegistryError::Conflict(
                "version already exists with different content".into(),
            ))
        }
    }

    async fn get_version(
        &self,
        tenant_id: Uuid,
        artifact_id: Uuid,
        version: &Version,
    ) -> Result<ArtifactVersion, RegistryError> {
        let row = sqlx::query(
            r#"
            SELECT v.id, v.artifact_id, v.version, v.manifest, v.checksum, v.created_at
            FROM artifact_versions v
            JOIN artifacts a ON a.id = v.artifact_id
            WHERE a.tenant_id = $1 AND v.artifact_id = $2 AND v.version = $3
            "#,
        )
        .bind(tenant_id)
        .bind(artifact_id)
        .bind(version.to_string())
        .fetch_optional(&self.pool)
        .await
        .map_err(storage_error)?
        .ok_or(RegistryError::NotFound)?;

        row_to_version(&row)
    }
}

fn row_to_artifact(row: &sqlx::postgres::PgRow) -> Result<Artifact, RegistryError> {
    let kind: String = row.try_get("kind").map_err(storage_error)?;
    Ok(Artifact {
        id: row.try_get("id").map_err(storage_error)?,
        tenant_id: row.try_get("tenant_id").map_err(storage_error)?,
        kind: ArtifactKind::try_from(kind.as_str())
            .map_err(|error| RegistryError::Storage(error.to_string()))?,
        name: row.try_get("name").map_err(storage_error)?,
        description: row.try_get("description").map_err(storage_error)?,
        created_at: row
            .try_get::<OffsetDateTime, _>("created_at")
            .map_err(storage_error)?,
        updated_at: row
            .try_get::<OffsetDateTime, _>("updated_at")
            .map_err(storage_error)?,
    })
}

fn row_to_version(row: &sqlx::postgres::PgRow) -> Result<ArtifactVersion, RegistryError> {
    let version: String = row.try_get("version").map_err(storage_error)?;
    Ok(ArtifactVersion {
        id: row.try_get("id").map_err(storage_error)?,
        artifact_id: row.try_get("artifact_id").map_err(storage_error)?,
        version: Version::parse(&version)
            .map_err(|error| RegistryError::Storage(error.to_string()))?,
        manifest: row.try_get("manifest").map_err(storage_error)?,
        checksum: row.try_get("checksum").map_err(storage_error)?,
        created_at: row
            .try_get::<OffsetDateTime, _>("created_at")
            .map_err(storage_error)?,
    })
}

fn map_write_error(error: sqlx::Error) -> RegistryError {
    if let sqlx::Error::Database(database_error) = &error {
        if database_error.code().as_deref() == Some("23505") {
            return RegistryError::Conflict(
                "artifact already exists for this tenant and kind".into(),
            );
        }
    }

    storage_error(error)
}

fn storage_error(error: impl std::fmt::Display) -> RegistryError {
    RegistryError::Storage(error.to_string())
}
