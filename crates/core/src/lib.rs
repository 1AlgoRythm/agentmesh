use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use time::OffsetDateTime;
use uuid::Uuid;

pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CoreError {
    #[error("artifact name must be 1-64 lowercase letters, digits, or hyphens")]
    InvalidArtifactName,
    #[error("invalid semantic version: {0}")]
    InvalidVersion(String),
    #[error("manifest must be a JSON object")]
    InvalidManifest,
    #[error("unsupported manifest schema version {0}")]
    UnsupportedManifestVersion(u32),
    #[error("unknown artifact kind: {0}")]
    UnknownArtifactKind(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    Agent,
    McpServer,
}

impl ArtifactKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::McpServer => "mcp_server",
        }
    }
}

impl TryFrom<&str> for ArtifactKind {
    type Error = CoreError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "agent" => Ok(Self::Agent),
            "mcp_server" => Ok(Self::McpServer),
            other => Err(CoreError::UnknownArtifactKind(other.to_owned())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub kind: ArtifactKind,
    pub name: String,
    pub description: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewArtifact {
    pub tenant_id: Uuid,
    pub kind: ArtifactKind,
    pub name: String,
    pub description: String,
}

impl NewArtifact {
    pub fn new(
        tenant_id: Uuid,
        kind: ArtifactKind,
        name: impl Into<String>,
        description: impl Into<String>,
    ) -> Result<Self, CoreError> {
        let name = name.into();
        if !is_valid_artifact_name(&name) {
            return Err(CoreError::InvalidArtifactName);
        }

        Ok(Self {
            tenant_id,
            kind,
            name,
            description: description.into(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArtifactVersion {
    pub id: Uuid,
    pub artifact_id: Uuid,
    pub version: Version,
    pub manifest: Value,
    pub checksum: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewArtifactVersion {
    pub version: Version,
    pub manifest: Value,
}

impl NewArtifactVersion {
    pub fn new(version: impl AsRef<str>, manifest: Value) -> Result<Self, CoreError> {
        if !manifest.is_object() {
            return Err(CoreError::InvalidManifest);
        }

        let version = Version::parse(version.as_ref())
            .map_err(|error| CoreError::InvalidVersion(error.to_string()))?;

        Ok(Self { version, manifest })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolGrant {
    pub name: String,
    pub kind: String,
    #[serde(default)]
    pub permissions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionManifest {
    pub schema_version: u32,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub runtime: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub ui: Value,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub tools: Vec<ToolGrant>,
}

impl SessionManifest {
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.schema_version != MANIFEST_SCHEMA_VERSION {
            return Err(CoreError::UnsupportedManifestVersion(self.schema_version));
        }
        if self.name.trim().is_empty() || !is_valid_runtime_id(&self.runtime) {
            return Err(CoreError::InvalidManifest);
        }
        if self
            .capabilities
            .iter()
            .any(|capability| capability.trim().is_empty())
        {
            return Err(CoreError::InvalidManifest);
        }

        Ok(())
    }
}

pub fn is_valid_runtime_id(runtime: &str) -> bool {
    !runtime.is_empty()
        && runtime.len() <= 128
        && runtime
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'/'))
}

pub fn is_valid_artifact_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    if bytes.first() == Some(&b'-') || bytes.last() == Some(&b'-') {
        return false;
    }

    bytes
        .iter()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifact_names_are_strict_slugs() {
        assert!(is_valid_artifact_name("support-agent"));
        assert!(is_valid_artifact_name("mcp2"));
        assert!(!is_valid_artifact_name("Support Agent"));
        assert!(!is_valid_artifact_name("-agent"));
        assert!(!is_valid_artifact_name("agent-"));
    }

    #[test]
    fn new_artifact_rejects_invalid_names() {
        let result = NewArtifact::new(
            Uuid::nil(),
            ArtifactKind::Agent,
            "Not A Slug",
            "description",
        );

        assert_eq!(result, Err(CoreError::InvalidArtifactName));
    }

    #[test]
    fn session_manifest_checks_schema_version() {
        let manifest = SessionManifest {
            schema_version: MANIFEST_SCHEMA_VERSION + 1,
            name: "calculator".into(),
            description: String::new(),
            runtime: "calculator".into(),
            capabilities: vec!["math.evaluate".into()],
            ui: serde_json::json!({}),
            model: None,
            tools: Vec::new(),
        };

        assert_eq!(
            manifest.validate(),
            Err(CoreError::UnsupportedManifestVersion(
                MANIFEST_SCHEMA_VERSION + 1
            ))
        );
    }
}
