use std::{fs, path::Path};

use serde::{Deserialize, Serialize};

use crate::{
    catalog::{
        ComponentRef, PROTOCOL_VERSION, validate_consumer_id, validate_identifier, validate_sha256,
        validate_variant,
    },
    error::{StoreError, StoreResult},
    location::replace_file_atomic,
    manifest::{InstallationKind, ManifestEntry},
};

pub const LEASE_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_LEASE_TTL_MS: u64 = 30_000;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Lease {
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema_url: Option<String>,
    pub schema_version: u32,
    pub protocol_version: u32,
    pub lease_id: String,
    pub consumer_id: String,
    pub component: ComponentRef,
    pub artifact_sha256: String,
    pub installation: InstallationKind,
    #[serde(default)]
    pub package_id: Option<String>,
    #[serde(default)]
    pub external_path: Option<String>,
    pub process_id: u32,
    pub ttl_ms: u64,
    pub created_at_ms: u64,
    pub last_heartbeat_at_ms: u64,
    pub expires_at_ms: u64,
}

impl Lease {
    pub(crate) fn new(
        lease_id: String,
        consumer_id: String,
        component: ComponentRef,
        entry: &ManifestEntry,
        ttl_ms: u64,
        now_ms: u64,
    ) -> StoreResult<Self> {
        let lease = Self {
            schema_url: None,
            schema_version: LEASE_SCHEMA_VERSION,
            protocol_version: PROTOCOL_VERSION,
            lease_id,
            consumer_id,
            component,
            artifact_sha256: entry.artifact_sha256.clone(),
            installation: entry.installation.clone(),
            package_id: entry.package_id.clone(),
            external_path: entry.external_path.clone(),
            process_id: std::process::id(),
            ttl_ms,
            created_at_ms: now_ms,
            last_heartbeat_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(ttl_ms),
        };
        lease.validate()?;
        Ok(lease)
    }

    pub fn validate(&self) -> StoreResult<()> {
        if self.schema_version != LEASE_SCHEMA_VERSION {
            return Err(StoreError::InvalidLease(format!(
                "不支持的 schemaVersion：{}",
                self.schema_version
            )));
        }
        if self.protocol_version != PROTOCOL_VERSION {
            return Err(StoreError::InvalidLease(format!(
                "不支持的 protocolVersion：{}",
                self.protocol_version
            )));
        }
        validate_identifier(&self.lease_id, "leaseId").map_err(invalid_lease)?;
        validate_consumer_id(&self.consumer_id).map_err(invalid_lease)?;
        validate_identifier(&self.component.component_id, "component.componentId")
            .map_err(invalid_lease)?;
        if self.component.version.trim().is_empty() || self.component.version.len() > 128 {
            return Err(StoreError::InvalidLease("component.version 无效".into()));
        }
        validate_variant(&self.component.variant, "component.variant").map_err(invalid_lease)?;
        validate_sha256(Some(&self.artifact_sha256), "artifactSha256").map_err(invalid_lease)?;
        if self.ttl_ms == 0 {
            return Err(StoreError::InvalidLease("ttlMs 必须大于 0".into()));
        }
        if self.process_id == 0 {
            return Err(StoreError::InvalidLease("processId 必须大于 0".into()));
        }
        if self.created_at_ms > self.last_heartbeat_at_ms
            || self.last_heartbeat_at_ms >= self.expires_at_ms
            || self.expires_at_ms - self.last_heartbeat_at_ms != self.ttl_ms
        {
            return Err(StoreError::InvalidLease("租约时间字段不一致".into()));
        }
        match self.installation {
            InstallationKind::Managed => {
                let Some(package_id) = &self.package_id else {
                    return Err(StoreError::InvalidLease(
                        "managed lease 缺少 packageId".into(),
                    ));
                };
                validate_sha256(Some(package_id), "packageId").map_err(invalid_lease)?;
                if self.external_path.is_some() {
                    return Err(StoreError::InvalidLease(
                        "managed lease 不能包含 externalPath".into(),
                    ));
                }
            }
            InstallationKind::External => {
                let Some(external_path) = &self.external_path else {
                    return Err(StoreError::InvalidLease(
                        "external lease 缺少 externalPath".into(),
                    ));
                };
                if external_path.trim().is_empty() || !Path::new(external_path).is_absolute() {
                    return Err(StoreError::InvalidLease(
                        "externalPath 必须是绝对路径".into(),
                    ));
                }
                if self.package_id.is_some() {
                    return Err(StoreError::InvalidLease(
                        "external lease 不能包含 packageId".into(),
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn is_active_at(&self, now_ms: u64) -> bool {
        self.expires_at_ms > now_ms
    }

    pub(crate) fn write_atomic(&self, path: impl AsRef<Path>) -> StoreResult<()> {
        self.validate()?;
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let partial = path.with_extension("json.part");
        fs::write(&partial, serde_json::to_vec_pretty(self)?)?;
        replace_file_atomic(&partial, path)?;
        Ok(())
    }

    pub(crate) fn matches_entry(&self, entry: &ManifestEntry) -> bool {
        self.component.component_id == entry.component_id
            && self.component.version == entry.version
            && self.component.variant == entry.variant
            && self.artifact_sha256 == entry.artifact_sha256
            && self.installation == entry.installation
            && self.package_id == entry.package_id
            && self.external_path == entry.external_path
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveResult {
    pub component: ComponentRef,
    pub removed_managed_packages: Vec<String>,
    pub unregistered_external_paths: Vec<String>,
    pub reaped_lease_ids: Vec<String>,
}

pub(crate) fn validate_component_ref(component: &ComponentRef) -> StoreResult<()> {
    validate_identifier(&component.component_id, "component.componentId").map_err(invalid_lease)?;
    if component.version.trim().is_empty() || component.version.len() > 128 {
        return Err(StoreError::InvalidLease("component.version 无效".into()));
    }
    validate_variant(&component.variant, "component.variant").map_err(invalid_lease)
}

pub(crate) fn invalid_lease(error: StoreError) -> StoreError {
    match error {
        StoreError::InvalidCatalog(message) | StoreError::InvalidConsumerId(message) => {
            StoreError::InvalidLease(message)
        }
        other => other,
    }
}

pub(crate) fn read(path: impl AsRef<Path>) -> StoreResult<Lease> {
    let lease: Lease = serde_json::from_slice(&fs::read(path)?)?;
    lease.validate()?;
    Ok(lease)
}
