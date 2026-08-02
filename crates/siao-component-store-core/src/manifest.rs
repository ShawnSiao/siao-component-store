use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    catalog::{
        ComponentRef, PROTOCOL_VERSION, component_key, validate_consumer_id, validate_identifier,
        validate_safe_relative_path, validate_sha256, validate_variant,
    },
    error::{StoreError, StoreResult},
};

pub const LEGACY_MANIFEST_SCHEMA_VERSION: u32 = 1;
pub const MANIFEST_SCHEMA_VERSION: u32 = 2;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StoreManifest {
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema_url: Option<String>,
    pub schema_version: u32,
    pub protocol_version: u32,
    #[serde(default)]
    pub entries: Vec<ManifestEntry>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ManifestEntry {
    pub component_id: String,
    pub version: String,
    pub variant: BTreeMap<String, String>,
    pub artifact_sha256: String,
    #[serde(default)]
    pub file_manifest_sha256: Option<String>,
    #[serde(default)]
    pub distribution_sha256: Option<String>,
    #[serde(default)]
    pub installed_size_bytes: Option<u64>,
    #[serde(default)]
    pub package_id: Option<String>,
    pub installation: InstallationKind,
    #[serde(default)]
    pub relative_path: Option<String>,
    #[serde(default)]
    pub external_path: Option<String>,
    pub verification_status: VerificationStatus,
    #[serde(default)]
    pub consumers: Vec<String>,
    #[serde(default)]
    pub registered_at_ms: Option<u64>,
    #[serde(default)]
    pub last_verified_at_ms: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InstallationKind {
    Managed,
    External,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VerificationStatus {
    Verified,
    Unverified,
    Failed,
    VerifiedArchive,
}

impl StoreManifest {
    pub fn empty() -> Self {
        Self {
            schema_url: None,
            schema_version: MANIFEST_SCHEMA_VERSION,
            protocol_version: PROTOCOL_VERSION,
            entries: Vec::new(),
        }
    }

    pub fn validate(&self) -> StoreResult<()> {
        if !matches!(
            self.schema_version,
            LEGACY_MANIFEST_SCHEMA_VERSION | MANIFEST_SCHEMA_VERSION
        ) {
            return Err(StoreError::InvalidManifest(format!(
                "不支持的 schemaVersion：{}",
                self.schema_version
            )));
        }
        if self.protocol_version != PROTOCOL_VERSION {
            return Err(StoreError::InvalidManifest(format!(
                "不支持的 protocolVersion：{}",
                self.protocol_version
            )));
        }
        for entry in &self.entries {
            validate_identifier(&entry.component_id, "entry.componentId")?;
            if entry.version.trim().is_empty() || entry.version.len() > 128 {
                return Err(StoreError::InvalidManifest(format!(
                    "组件版本无效：{}",
                    entry.version
                )));
            }
            validate_variant(&entry.variant, "entry.variant")?;
            validate_sha256(Some(&entry.artifact_sha256), "entry.artifactSha256")?;
            if let Some(hash) = &entry.file_manifest_sha256 {
                validate_sha256(Some(hash), "entry.fileManifestSha256")?;
            }
            if let Some(hash) = &entry.distribution_sha256 {
                validate_sha256(Some(hash), "entry.distributionSha256")?;
            }
            if let Some(size) = entry.installed_size_bytes {
                if size == 0 {
                    return Err(StoreError::InvalidManifest(
                        "entry.installedSizeBytes 必须大于 0".into(),
                    ));
                }
            }
            if let Some(package_id) = &entry.package_id {
                validate_sha256(Some(package_id), "entry.packageId")?;
            }
            match entry.installation {
                InstallationKind::Managed => {
                    let Some(path) = &entry.relative_path else {
                        return Err(StoreError::InvalidManifest(
                            "managed entry 缺少 relativePath".into(),
                        ));
                    };
                    validate_safe_relative_path(path, "entry.relativePath")?;
                    if entry.external_path.is_some() {
                        return Err(StoreError::InvalidManifest(
                            "managed entry 不能同时包含 externalPath".into(),
                        ));
                    }
                }
                InstallationKind::External => {
                    let Some(path) = &entry.external_path else {
                        return Err(StoreError::InvalidManifest(
                            "external entry 缺少 externalPath".into(),
                        ));
                    };
                    if path.trim().is_empty() || !std::path::Path::new(path).is_absolute() {
                        return Err(StoreError::InvalidManifest(
                            "externalPath 必须是绝对路径".into(),
                        ));
                    }
                    if entry.relative_path.is_some() {
                        return Err(StoreError::InvalidManifest(
                            "external entry 不能同时包含 relativePath".into(),
                        ));
                    }
                }
            }
            let mut consumers = std::collections::HashSet::new();
            for consumer in &entry.consumers {
                validate_consumer_id(consumer)?;
                if !consumers.insert(consumer) {
                    return Err(StoreError::InvalidManifest(format!(
                        "消费者引用重复：{}",
                        consumer
                    )));
                }
            }
        }
        Ok(())
    }

    pub fn upgrade_to_current(&mut self) {
        self.schema_version = MANIFEST_SCHEMA_VERSION;
    }

    pub fn find_mut(
        &mut self,
        component_ref: &ComponentRef,
        path: &str,
    ) -> Option<&mut ManifestEntry> {
        self.entries.iter_mut().find(|entry| {
            entry.component_id == component_ref.component_id
                && entry.version == component_ref.version
                && entry.variant == component_ref.variant
                && entry.external_path.as_deref() == Some(path)
        })
    }

    pub fn find_for(&self, component_ref: &ComponentRef) -> impl Iterator<Item = &ManifestEntry> {
        self.entries.iter().filter(|entry| {
            entry.component_id == component_ref.component_id
                && entry.version == component_ref.version
                && entry.variant == component_ref.variant
        })
    }

    pub fn key(entry: &ManifestEntry) -> String {
        component_key(&entry.component_id, &entry.version, &entry.variant)
    }
}
