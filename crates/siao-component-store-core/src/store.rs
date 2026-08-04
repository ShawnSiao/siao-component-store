use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use fs2::FileExt;
use serde::Serialize;

use crate::{
    catalog::{
        ArtifactKind, CatalogComponent, CatalogDocument, ComponentRef, ComponentRequirement,
        validate_consumer_id,
    },
    error::{StoreError, StoreResult},
    hash::{file_manifest_sha256, sha256_file},
    install::{self, DownloadProvider, InstallRequest, InstallResult, ProgressEvent},
    lease::{DEFAULT_LEASE_TTL_MS, Lease, RemoveResult},
    location::{
        acquire_location_lock, config_path, default_root, paths_equal, read_config,
        replace_file_atomic,
    },
    manifest::{InstallationKind, ManifestEntry, StoreManifest, VerificationStatus},
    migration::{
        MigrationCleanupResult, MigrationProgressEvent, MigrationRequest, MigrationResult,
    },
    operation::{OperationJournal, OperationState, validate_operation_id},
};

pub(crate) const PACKAGES_DIR: &str = "packages";
pub(crate) const STAGING_DIR: &str = "staging";
const OPERATIONS_DIR: &str = "operations";
const LOCKS_DIR: &str = "locks";
const MANIFEST_FILE: &str = "store-manifest.json";
const MANIFEST_LOCK_FILE: &str = "store-manifest.lock";

#[derive(Clone, Debug)]
pub struct StoreConfig {
    pub root: PathBuf,
    pub catalog: CatalogDocument,
    pub location_config_path: Option<PathBuf>,
}

impl StoreConfig {
    pub fn new(root: impl Into<PathBuf>, catalog: CatalogDocument) -> Self {
        Self {
            root: root.into(),
            catalog,
            location_config_path: None,
        }
    }

    pub fn with_location_config_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.location_config_path = Some(path.into());
        self
    }
}

#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
    catalog: CatalogDocument,
    location_config_path: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallationRecord {
    pub component_id: String,
    pub version: String,
    pub variant: BTreeMap<String, String>,
    pub identity_hash: String,
    pub installation: InstallationKind,
    pub path: String,
    pub consumers: Vec<String>,
    pub verification_status: VerificationStatus,
    pub registered_at_ms: Option<u64>,
    pub last_verified_at_ms: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct ResolveRequest {
    pub requirement: ComponentRequirement,
    pub consumer_id: String,
    pub ttl_ms: u64,
}

impl ResolveRequest {
    pub fn new(requirement: ComponentRequirement, consumer_id: impl Into<String>) -> Self {
        Self {
            requirement,
            consumer_id: consumer_id.into(),
            ttl_ms: DEFAULT_LEASE_TTL_MS,
        }
    }

    pub fn with_ttl(mut self, ttl_ms: u64) -> Self {
        self.ttl_ms = ttl_ms;
        self
    }
}

#[derive(Clone, Debug)]
pub struct LeasedComponent {
    pub component_id: String,
    pub version: String,
    pub variant: BTreeMap<String, String>,
    pub identity_hash: String,
    pub root_path: PathBuf,
    pub entrypoints: BTreeMap<String, PathBuf>,
    pub lease: Lease,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentStatus {
    pub component_id: String,
    pub version: String,
    pub variant: BTreeMap<String, String>,
    pub state: ComponentState,
    pub paths: Vec<String>,
    pub consumers: Vec<String>,
    pub details: Vec<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ComponentState {
    NotInstalled,
    Verified,
    Unverified,
    Failed,
    VerifiedArchive,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationReport {
    pub component_id: String,
    pub version: String,
    pub variant: BTreeMap<String, String>,
    pub state: ComponentState,
    pub path: Option<String>,
    pub details: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ResolvedComponent {
    pub component_id: String,
    pub version: String,
    pub variant: BTreeMap<String, String>,
    pub artifact_sha256: String,
    pub root_path: PathBuf,
    pub entrypoints: BTreeMap<String, PathBuf>,
}

impl Store {
    pub fn open(config: StoreConfig) -> StoreResult<Self> {
        config.catalog.validate()?;
        if !config.root.is_absolute() {
            return Err(StoreError::InvalidLocation(format!(
                "Store 根目录必须是绝对路径：{}",
                config.root.display()
            )));
        }
        fs::create_dir_all(&config.root)?;
        fs::create_dir_all(config.root.join(PACKAGES_DIR))?;
        fs::create_dir_all(config.root.join(STAGING_DIR))?;
        fs::create_dir_all(config.root.join(OPERATIONS_DIR))?;
        fs::create_dir_all(config.root.join(LOCKS_DIR))?;
        fs::create_dir_all(config.root.join("leases"))?;
        let store = Self {
            root: config.root,
            catalog: config.catalog,
            location_config_path: config.location_config_path,
        };
        store.with_manifest(|_| Ok(()))?;
        store.recover_operations()?;
        store.reap_expired_leases()?;
        store.recover_migrations()?;
        Ok(store)
    }

    pub(crate) fn open_existing(config: StoreConfig) -> StoreResult<Self> {
        config.catalog.validate()?;
        if !config.root.is_absolute() {
            return Err(StoreError::InvalidLocation(format!(
                "Store 根目录必须是绝对路径：{}",
                config.root.display()
            )));
        }
        if !config.root.is_dir() {
            return Err(StoreError::PathNotFound(config.root));
        }
        let store = Self {
            root: config.root,
            catalog: config.catalog,
            location_config_path: config.location_config_path,
        };
        store.read_manifest()?;
        Ok(store)
    }

    pub fn open_default(catalog: CatalogDocument) -> StoreResult<Self> {
        let location_config_path = config_path()?;
        let location_lock = acquire_location_lock(&location_config_path)?;
        let root = read_config(&location_config_path)?
            .map(|config| PathBuf::from(config.root_path))
            .unwrap_or(default_root()?);
        drop(location_lock);
        Self::open(StoreConfig::new(root, catalog).with_location_config_path(location_config_path))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn catalog(&self) -> &CatalogDocument {
        &self.catalog
    }

    pub fn manifest_path(&self) -> PathBuf {
        self.root.join(MANIFEST_FILE)
    }

    pub fn location_config_path(&self) -> Option<&Path> {
        self.location_config_path.as_deref()
    }

    pub fn list_installations(&self) -> StoreResult<Vec<InstallationRecord>> {
        let manifest = self.read_manifest()?;
        let mut records = Vec::with_capacity(manifest.entries.len());
        for entry in &manifest.entries {
            let component_ref = ComponentRef {
                component_id: entry.component_id.clone(),
                version: entry.version.clone(),
                variant: entry.variant.clone(),
            };
            let identity_hash = self
                .catalog
                .find_component(&component_ref)
                .map(|component| component.identity_hash())
                .transpose()?
                .unwrap_or_else(|| entry.package_id.clone().unwrap_or_default());
            records.push(InstallationRecord {
                component_id: entry.component_id.clone(),
                version: entry.version.clone(),
                variant: entry.variant.clone(),
                identity_hash,
                installation: entry.installation.clone(),
                path: self.entry_path(entry)?.to_string_lossy().into_owned(),
                consumers: entry.consumers.clone(),
                verification_status: entry.verification_status.clone(),
                registered_at_ms: entry.registered_at_ms,
                last_verified_at_ms: entry.last_verified_at_ms,
            });
        }
        Ok(records)
    }

    pub fn operation_path(&self, operation_id: &str) -> StoreResult<PathBuf> {
        validate_operation_id(operation_id)?;
        Ok(self
            .root
            .join(OPERATIONS_DIR)
            .join(format!("{}.json", operation_id)))
    }

    pub fn write_operation(&self, operation: &OperationJournal) -> StoreResult<()> {
        self.ensure_current_location()?;
        let path = self.operation_path(&operation.operation_id)?;
        operation.write_atomic(path)
    }

    pub fn read_operation(&self, operation_id: &str) -> StoreResult<OperationJournal> {
        OperationJournal::read(self.operation_path(operation_id)?)
    }

    pub fn list_operations(&self) -> StoreResult<Vec<OperationJournal>> {
        let directory = self.root.join(OPERATIONS_DIR);
        let mut operations = Vec::new();
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            match OperationJournal::read(&path) {
                Ok(operation) => operations.push(operation),
                Err(StoreError::ForeignOrIncompatibleOperation(_)) => {
                    // Keep newer/foreign journals untouched. Explicit status
                    // or resume calls surface the structured incompatibility.
                }
                Err(error) => return Err(error),
            }
        }
        operations.sort_by(|left, right| left.operation_id.cmp(&right.operation_id));
        Ok(operations)
    }

    pub fn list_recoverable_operations(&self) -> StoreResult<Vec<OperationJournal>> {
        Ok(self
            .list_operations()?
            .into_iter()
            .filter(|operation| operation.state == OperationState::Recoverable)
            .collect())
    }

    pub fn list_components(&self) -> StoreResult<Vec<ComponentStatus>> {
        let manifest = self.read_manifest()?;
        Ok(self
            .catalog
            .components
            .iter()
            .map(|component| self.status_for_component(component, &manifest))
            .collect())
    }

    pub fn install(
        &self,
        request: InstallRequest,
        observer: Option<&mut dyn FnMut(ProgressEvent)>,
    ) -> StoreResult<InstallResult> {
        let provider = install::HttpDownloadProvider;
        self.install_with_provider(request, &provider, observer)
    }

    pub fn install_with_provider(
        &self,
        request: InstallRequest,
        provider: &dyn DownloadProvider,
        observer: Option<&mut dyn FnMut(ProgressEvent)>,
    ) -> StoreResult<InstallResult> {
        self.ensure_current_location()?;
        install::install(self, request, provider, observer)
    }

    pub fn pause(&self, operation_id: &str) -> StoreResult<OperationJournal> {
        self.ensure_current_location()?;
        let mut operation = self.read_operation(operation_id)?;
        let operation_lock = if operation.owner_process_id == Some(std::process::id()) {
            None
        } else {
            Some(self.acquire_operation_owner(operation_id)?)
        };
        if operation_lock.is_some() {
            operation = self.read_operation(operation_id)?;
        }
        if operation.state != OperationState::Downloading {
            return Err(StoreError::InvalidOperation(format!(
                "操作 {} 当前不能暂停：{:?}",
                operation_id, operation.state
            )));
        }
        operation.transition(OperationState::Paused)?;
        self.write_operation(&operation)?;
        drop(operation_lock);
        Ok(operation)
    }

    pub fn resume(
        &self,
        operation_id: &str,
        observer: Option<&mut dyn FnMut(ProgressEvent)>,
    ) -> StoreResult<InstallResult> {
        self.ensure_current_location()?;
        let operation = self.read_operation(operation_id)?;
        self.ensure_operation_compatible(&operation)?;
        if operation.operation_type != crate::operation::OperationType::Install {
            return Err(StoreError::InvalidOperation(
                "只有 install 操作可以 resume".into(),
            ));
        }
        let component = operation
            .component
            .clone()
            .ok_or_else(|| StoreError::InvalidOperation("install 操作缺少 component".into()))?;
        let mut request = InstallRequest::new(component).reusing_staging(operation_id);
        if let Some(consumer_id) = operation.consumer_id {
            request.consumer_id = Some(consumer_id);
        }
        self.install(request, observer)
    }

    pub fn cancel(&self, operation_id: &str) -> StoreResult<OperationJournal> {
        self.ensure_current_location()?;
        let mut operation = self.read_operation(operation_id)?;
        let operation_lock = if operation.owner_process_id == Some(std::process::id()) {
            None
        } else {
            Some(self.acquire_operation_owner(operation_id)?)
        };
        if operation_lock.is_some() {
            operation = self.read_operation(operation_id)?;
        }
        if !operation.can_cancel {
            return Err(StoreError::InvalidOperation(format!(
                "操作 {} 当前不能取消：{:?}",
                operation_id, operation.state
            )));
        }
        operation.transition(OperationState::Cancelled)?;
        self.write_operation(&operation)?;
        drop(operation_lock);
        Ok(operation)
    }

    pub fn operation_status(&self, operation_id: &str) -> StoreResult<OperationJournal> {
        self.read_operation(operation_id)
    }

    pub fn recover_operations(&self) -> StoreResult<()> {
        install::recover_operations(self)
    }

    pub fn recover_migrations(&self) -> StoreResult<()> {
        crate::migration::recover_migrations(self)
    }

    pub fn resume_migration(
        &self,
        operation_id: &str,
        observer: Option<&mut dyn FnMut(MigrationProgressEvent)>,
    ) -> StoreResult<MigrationResult> {
        crate::migration::resume(self, operation_id, observer)
    }

    pub fn acquire(&self, consumer_id: &str, component_ref: &ComponentRef) -> StoreResult<Lease> {
        self.acquire_with_ttl(consumer_id, component_ref, DEFAULT_LEASE_TTL_MS)
    }

    pub fn acquire_with_ttl(
        &self,
        consumer_id: &str,
        component_ref: &ComponentRef,
        ttl_ms: u64,
    ) -> StoreResult<Lease> {
        self.ensure_current_location()?;
        crate::lifecycle::acquire(self, consumer_id, component_ref, ttl_ms)
    }

    pub fn resolve_and_acquire(&self, request: ResolveRequest) -> StoreResult<LeasedComponent> {
        self.ensure_current_location()?;
        crate::lifecycle::resolve_and_acquire(self, request)
    }

    pub fn heartbeat(&self, lease_id: &str) -> StoreResult<Lease> {
        crate::lifecycle::heartbeat(self, lease_id)
    }

    pub fn release(&self, lease_id: &str) -> StoreResult<()> {
        crate::lifecycle::release(self, lease_id)
    }

    pub fn release_consumer(
        &self,
        consumer_id: &str,
        component_ref: &ComponentRef,
    ) -> StoreResult<usize> {
        self.ensure_current_location()?;
        crate::lifecycle::release_consumer(self, consumer_id, component_ref)
    }

    pub fn list_leases(&self) -> StoreResult<Vec<Lease>> {
        crate::lifecycle::list_leases(self)
    }

    pub fn reap_expired_leases(&self) -> StoreResult<Vec<String>> {
        crate::lifecycle::reap_expired_leases(self)
    }

    pub fn remove_if_unused(&self, component_ref: &ComponentRef) -> StoreResult<RemoveResult> {
        self.ensure_current_location()?;
        crate::lifecycle::remove_if_unused(self, component_ref)
    }

    pub fn unregister_external(
        &self,
        component_ref: &ComponentRef,
        path: impl AsRef<Path>,
    ) -> StoreResult<bool> {
        self.ensure_current_location()?;
        crate::lifecycle::unregister_external(self, component_ref, path)
    }

    pub fn migrate_root(
        &self,
        request: MigrationRequest,
        observer: Option<&mut dyn FnMut(MigrationProgressEvent)>,
    ) -> StoreResult<MigrationResult> {
        self.ensure_current_location()?;
        crate::migration::migrate(self, request, observer)
    }

    pub fn cleanup_migration_source(
        &self,
        operation_id: &str,
    ) -> StoreResult<MigrationCleanupResult> {
        self.ensure_current_location()?;
        crate::migration::cleanup_source(self, operation_id)
    }

    pub fn register_existing_for_consumer(
        &self,
        component_ref: &ComponentRef,
        path: impl AsRef<Path>,
        consumer_id: &str,
    ) -> StoreResult<ComponentStatus> {
        self.ensure_current_location()?;
        validate_consumer_id(consumer_id)?;
        let component = self.component(component_ref)?.clone();
        let path = path.as_ref();
        if !path.exists() {
            return Err(StoreError::PathNotFound(path.to_path_buf()));
        }
        let canonical_path = path.canonicalize()?;
        let assessment = assess_component(&component, &canonical_path)?;
        if assessment.status != AssessmentStatus::Verified {
            return Err(StoreError::ComponentUnavailable(format!(
                "{} 未通过 external 校验：{}",
                component.component_key(),
                assessment.details.join("；")
            )));
        }
        let identity_hash = component.identity_hash()?;
        let identity_lock = crate::lifecycle::acquire_identity_lock(self, &identity_hash)?;
        let external_path = canonical_path.to_string_lossy().into_owned();
        let result = self.with_manifest(|manifest| {
            for entry in manifest.entries.iter_mut().filter(|entry| {
                entry.component_id == component_ref.component_id
                    && entry.version == component_ref.version
                    && entry.variant == component_ref.variant
            }) {
                entry.consumers.retain(|consumer| consumer != consumer_id);
            }
            if let Some(entry) = manifest.find_mut(component_ref, &external_path) {
                entry.verification_status = VerificationStatus::Verified;
                entry.last_verified_at_ms = Some(now_ms());
                add_consumer(&mut entry.consumers, consumer_id);
            } else {
                manifest.entries.push(ManifestEntry {
                    component_id: component_ref.component_id.clone(),
                    version: component_ref.version.clone(),
                    variant: component_ref.variant.clone(),
                    artifact_sha256: component_artifact_hash(&component)?,
                    file_manifest_sha256: component.artifact.file_manifest_sha256.clone(),
                    distribution_sha256: component
                        .artifact
                        .distribution
                        .as_ref()
                        .map(|distribution| distribution.download_sha256.clone()),
                    installed_size_bytes: Some(component.artifact.installed_size()?),
                    package_id: None,
                    installation: InstallationKind::External,
                    relative_path: None,
                    external_path: Some(external_path),
                    verification_status: VerificationStatus::Verified,
                    consumers: vec![consumer_id.to_owned()],
                    registered_at_ms: Some(now_ms()),
                    last_verified_at_ms: Some(now_ms()),
                });
            }
            Ok(self.status_for_component(&component, manifest))
        });
        drop(identity_lock);
        result
    }

    pub fn register_existing(
        &self,
        component_ref: &ComponentRef,
        path: impl AsRef<Path>,
        consumer_id: Option<&str>,
    ) -> StoreResult<ComponentStatus> {
        self.ensure_current_location()?;
        if let Some(consumer_id) = consumer_id {
            return self.register_existing_for_consumer(component_ref, path, consumer_id);
        }
        let component = self.component(component_ref)?;
        let path = path.as_ref();
        if !path.exists() {
            return Err(StoreError::PathNotFound(path.to_path_buf()));
        }
        let canonical_path = path.canonicalize()?;
        let assessment = assess_component(component, &canonical_path)?;
        let external_path = canonical_path.to_string_lossy().into_owned();
        self.with_manifest(|manifest| {
            if let Some(entry) = manifest.find_mut(component_ref, &external_path) {
                entry.verification_status = assessment.status.clone().into();
                entry.last_verified_at_ms = Some(now_ms());
                if let Some(consumer_id) = consumer_id {
                    add_consumer(&mut entry.consumers, consumer_id);
                }
            } else {
                let mut entry = ManifestEntry {
                    component_id: component_ref.component_id.clone(),
                    version: component_ref.version.clone(),
                    variant: component_ref.variant.clone(),
                    artifact_sha256: component_artifact_hash(component)?,
                    file_manifest_sha256: component.artifact.file_manifest_sha256.clone(),
                    distribution_sha256: component
                        .artifact
                        .distribution
                        .as_ref()
                        .map(|distribution| distribution.download_sha256.clone()),
                    installed_size_bytes: Some(component.artifact.installed_size()?),
                    package_id: None,
                    installation: InstallationKind::External,
                    relative_path: None,
                    external_path: Some(external_path.clone()),
                    verification_status: assessment.status.clone().into(),
                    consumers: Vec::new(),
                    registered_at_ms: Some(now_ms()),
                    last_verified_at_ms: Some(now_ms()),
                };
                if let Some(consumer_id) = consumer_id {
                    add_consumer(&mut entry.consumers, consumer_id);
                }
                manifest.entries.push(entry);
            }
            Ok(self.status_for_component(component, manifest))
        })
    }

    pub fn verify(&self, component_ref: &ComponentRef) -> StoreResult<VerificationReport> {
        let component = self.component(component_ref)?;
        self.with_manifest(|manifest| {
            let mut reports = Vec::new();
            for entry in manifest.entries.iter_mut().filter(|entry| {
                entry.component_id == component_ref.component_id
                    && entry.version == component_ref.version
                    && entry.variant == component_ref.variant
            }) {
                let path = self.entry_path(entry)?;
                let assessment = assess_component(component, &path)?;
                entry.verification_status = assessment.status.clone().into();
                entry.last_verified_at_ms = Some(now_ms());
                reports.push(VerificationReport {
                    component_id: component_ref.component_id.clone(),
                    version: component_ref.version.clone(),
                    variant: component_ref.variant.clone(),
                    state: assessment.status.into(),
                    path: Some(path.to_string_lossy().into_owned()),
                    details: assessment.details,
                });
            }
            if let Some(report) = reports
                .iter()
                .find(|report| report.state == ComponentState::Verified)
            {
                return Ok(report.clone());
            }
            if let Some(report) = reports.into_iter().next() {
                return Ok(report);
            }
            Ok(VerificationReport {
                component_id: component_ref.component_id.clone(),
                version: component_ref.version.clone(),
                variant: component_ref.variant.clone(),
                state: ComponentState::NotInstalled,
                path: None,
                details: vec!["组件尚未登记".into()],
            })
        })
    }

    pub fn resolve(&self, requirement: &ComponentRequirement) -> StoreResult<ResolvedComponent> {
        let component_ref = requirement.component_ref();
        let component = self.component(&component_ref)?;
        for capability in &requirement.capabilities {
            if !component
                .capabilities
                .iter()
                .any(|candidate| candidate == capability)
            {
                return Err(StoreError::ComponentUnavailable(format!(
                    "{} 缺少能力 {}",
                    component.component_key(),
                    capability
                )));
            }
        }
        let manifest = self.read_manifest()?;
        for entry in manifest.find_for(&component_ref) {
            let path = self.entry_path(entry)?;
            let assessment = assess_component(component, &path)?;
            if assessment.status == AssessmentStatus::Verified {
                let entrypoints = resolve_entrypoints(component, &path)?;
                return Ok(ResolvedComponent {
                    component_id: component.component_id.clone(),
                    version: component.version.clone(),
                    variant: component.variant.clone(),
                    artifact_sha256: component_artifact_hash(component)?,
                    root_path: path,
                    entrypoints,
                });
            }
        }
        Err(StoreError::ComponentUnavailable(component.component_key()))
    }

    pub(crate) fn resolved_entry_for(
        &self,
        component_ref: &ComponentRef,
        entry: &ManifestEntry,
    ) -> StoreResult<ResolvedComponent> {
        let component = self.component(component_ref)?;
        let root_path = self.entry_path(entry)?;
        let entrypoints = resolve_entrypoints(component, &root_path)?;
        Ok(ResolvedComponent {
            component_id: component.component_id.clone(),
            version: component.version.clone(),
            variant: component.variant.clone(),
            artifact_sha256: component_artifact_hash(component)?,
            root_path,
            entrypoints,
        })
    }

    pub(crate) fn component(&self, component_ref: &ComponentRef) -> StoreResult<&CatalogComponent> {
        self.catalog
            .find_component(component_ref)
            .ok_or_else(|| StoreError::UnknownComponent(component_ref.component_id.clone()))
    }

    pub(crate) fn operation_lock_path(&self, operation_id: &str) -> StoreResult<PathBuf> {
        validate_operation_id(operation_id)?;
        Ok(self
            .root
            .join(LOCKS_DIR)
            .join(format!("operation-{}.lock", operation_id)))
    }

    pub(crate) fn acquire_operation_owner(&self, operation_id: &str) -> StoreResult<File> {
        let path = self.operation_lock_path(operation_id)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        lock.try_lock_exclusive().map_err(|error| {
            if error.kind() == io::ErrorKind::WouldBlock {
                StoreError::OperationOwned(operation_id.to_owned())
            } else {
                StoreError::FileSystem(error)
            }
        })?;
        Ok(lock)
    }

    pub(crate) fn ensure_operation_compatible(
        &self,
        operation: &OperationJournal,
    ) -> StoreResult<()> {
        if operation.schema_version != crate::operation::OPERATION_SCHEMA_VERSION {
            return Err(StoreError::ForeignOrIncompatibleOperation(format!(
                "operation schemaVersion {} 不属于当前 core",
                operation.schema_version
            )));
        }
        if operation.protocol_version != crate::catalog::PROTOCOL_VERSION {
            return Err(StoreError::ForeignOrIncompatibleOperation(
                "operation protocolVersion 不匹配".into(),
            ));
        }
        let Some(catalog_id) = operation.catalog_id.as_deref() else {
            return Err(StoreError::ForeignOrIncompatibleOperation(
                "operation 缺少 catalogId".into(),
            ));
        };
        if catalog_id != self.catalog.catalog_id {
            return Err(StoreError::ForeignOrIncompatibleOperation(format!(
                "catalogId {} 与当前 {} 不匹配",
                catalog_id, self.catalog.catalog_id
            )));
        }
        let Some(component) = &operation.component else {
            return Ok(());
        };
        let Some(identity_hash) = operation.component_identity_hash.as_deref() else {
            return Err(StoreError::ForeignOrIncompatibleOperation(
                "operation 缺少 componentIdentityHash".into(),
            ));
        };
        let current = self.component(component)?.identity_hash()?;
        if current != identity_hash {
            return Err(StoreError::ForeignOrIncompatibleOperation(format!(
                "组件 {} 的 identity hash 不匹配",
                component.component_id
            )));
        }
        Ok(())
    }

    fn ensure_current_location(&self) -> StoreResult<()> {
        let Some(config_path) = self.location_config_path.as_deref() else {
            return Ok(());
        };
        let location_lock = acquire_location_lock(config_path)?;
        let current_root = read_config(config_path)?
            .map(|config| PathBuf::from(config.root_path))
            .unwrap_or(default_root()?);
        let matches = paths_equal(&self.root, &current_root)?;
        drop(location_lock);
        if matches {
            Ok(())
        } else {
            Err(StoreError::StaleStoreRoot {
                opened_root: self.root.clone(),
                current_root,
            })
        }
    }

    fn status_for_component(
        &self,
        component: &CatalogComponent,
        manifest: &StoreManifest,
    ) -> ComponentStatus {
        let component_ref = component.component_ref();
        let entries = manifest.find_for(&component_ref).collect::<Vec<_>>();
        if entries.is_empty() {
            return ComponentStatus {
                component_id: component.component_id.clone(),
                version: component.version.clone(),
                variant: component.variant.clone(),
                state: ComponentState::NotInstalled,
                paths: Vec::new(),
                consumers: Vec::new(),
                details: vec!["组件尚未登记".into()],
            };
        }
        let mut state = ComponentState::Failed;
        let mut paths = Vec::new();
        let mut consumers = HashSet::new();
        let mut details = Vec::new();
        for entry in entries {
            if let Ok(path) = self.entry_path(entry) {
                paths.push(path.to_string_lossy().into_owned());
                if let Ok(assessment) = assess_component(component, &path) {
                    let candidate_state: ComponentState = assessment.status.into();
                    if candidate_state == ComponentState::Verified {
                        state = ComponentState::Verified;
                    } else if state != ComponentState::Verified {
                        state = candidate_state;
                    }
                    details.extend(assessment.details);
                } else if state != ComponentState::Verified {
                    state = ComponentState::Failed;
                }
            }
            consumers.extend(entry.consumers.iter().cloned());
        }
        let mut consumers = consumers.into_iter().collect::<Vec<_>>();
        consumers.sort();
        ComponentStatus {
            component_id: component.component_id.clone(),
            version: component.version.clone(),
            variant: component.variant.clone(),
            state,
            paths,
            consumers,
            details,
        }
    }

    pub(crate) fn entry_path(&self, entry: &ManifestEntry) -> StoreResult<PathBuf> {
        match entry.installation {
            InstallationKind::Managed => {
                let relative = entry.relative_path.as_deref().ok_or_else(|| {
                    StoreError::InvalidManifest("managed entry 缺少 relativePath".into())
                })?;
                Ok(self.root.join(relative))
            }
            InstallationKind::External => entry
                .external_path
                .as_ref()
                .map(PathBuf::from)
                .ok_or_else(|| {
                    StoreError::InvalidManifest("external entry 缺少 externalPath".into())
                }),
        }
    }

    pub(crate) fn read_manifest(&self) -> StoreResult<StoreManifest> {
        let path = self.manifest_path();
        if !path.is_file() {
            return Ok(StoreManifest::empty());
        }
        let manifest: StoreManifest = serde_json::from_slice(&fs::read(path)?)?;
        manifest.validate()?;
        let mut manifest = manifest;
        manifest.upgrade_to_current();
        Ok(manifest)
    }

    pub(crate) fn with_manifest<T>(
        &self,
        operation: impl FnOnce(&mut StoreManifest) -> StoreResult<T>,
    ) -> StoreResult<T> {
        self.ensure_current_location()?;
        let lock_path = self.root.join(LOCKS_DIR).join(MANIFEST_LOCK_FILE);
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock_path)?;
        lock.lock_exclusive()?;
        let mut manifest = self.read_manifest()?;
        let result = operation(&mut manifest);
        if result.is_ok() {
            self.write_manifest(&manifest)?;
        }
        drop(lock);
        result
    }

    fn write_manifest(&self, manifest: &StoreManifest) -> StoreResult<()> {
        manifest.validate()?;
        let path = self.manifest_path();
        let partial = path.with_extension("json.part");
        fs::write(&partial, serde_json::to_vec_pretty(manifest)?)?;
        replace_file_atomic(&partial, &path)?;
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Assessment {
    pub(crate) status: AssessmentStatus,
    pub(crate) details: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AssessmentStatus {
    Verified,
    Unverified,
    Failed,
    VerifiedArchive,
}

impl From<AssessmentStatus> for ComponentState {
    fn from(value: AssessmentStatus) -> Self {
        match value {
            AssessmentStatus::Verified => Self::Verified,
            AssessmentStatus::Unverified => Self::Unverified,
            AssessmentStatus::Failed => Self::Failed,
            AssessmentStatus::VerifiedArchive => Self::VerifiedArchive,
        }
    }
}

impl From<AssessmentStatus> for VerificationStatus {
    fn from(value: AssessmentStatus) -> Self {
        match value {
            AssessmentStatus::Verified => Self::Verified,
            AssessmentStatus::Unverified => Self::Unverified,
            AssessmentStatus::Failed => Self::Failed,
            AssessmentStatus::VerifiedArchive => Self::VerifiedArchive,
        }
    }
}

pub(crate) fn assess_component(
    component: &CatalogComponent,
    path: &Path,
) -> StoreResult<Assessment> {
    if !path.exists() {
        return Ok(Assessment {
            status: AssessmentStatus::Unverified,
            details: vec![format!("路径不存在：{}", path.display())],
        });
    }
    match component.artifact.kind {
        ArtifactKind::File | ArtifactKind::Archive => {
            if !path.is_file() {
                return Ok(Assessment {
                    status: AssessmentStatus::Failed,
                    details: vec![format!("不是文件：{}", path.display())],
                });
            }
            let metadata = fs::metadata(path)?;
            let expected_size = component.artifact.installed_size()?;
            let expected_hash =
                component.artifact.sha256.as_deref().ok_or_else(|| {
                    StoreError::InvalidCatalog("文件组件缺少 artifact.sha256".into())
                })?;
            if metadata.len() != expected_size {
                return Ok(Assessment {
                    status: AssessmentStatus::Failed,
                    details: vec![format!(
                        "大小不匹配：期望 {}，实际 {}",
                        expected_size,
                        metadata.len()
                    )],
                });
            }
            let actual_hash = sha256_file(path)?;
            if !actual_hash.eq_ignore_ascii_case(expected_hash) {
                return Ok(Assessment {
                    status: AssessmentStatus::Failed,
                    details: vec![format!(
                        "SHA-256 不匹配：期望 {}，实际 {}",
                        expected_hash, actual_hash
                    )],
                });
            }
            Ok(Assessment {
                status: if component.artifact.kind == ArtifactKind::Archive {
                    AssessmentStatus::VerifiedArchive
                } else {
                    AssessmentStatus::Verified
                },
                details: vec!["固定大小和 SHA-256 校验通过".into()],
            })
        }
        ArtifactKind::Directory => {
            if !path.is_dir() {
                return Ok(Assessment {
                    status: AssessmentStatus::Failed,
                    details: vec![format!("不是目录：{}", path.display())],
                });
            }
            let mut details = Vec::new();
            for file in &component.artifact.files {
                let file_path = path.join(&file.path);
                if !file_path.is_file() {
                    return Ok(Assessment {
                        status: AssessmentStatus::Failed,
                        details: vec![format!("缺少文件：{}", file_path.display())],
                    });
                }
                let metadata = fs::metadata(&file_path)?;
                if metadata.len() != file.size_bytes {
                    return Ok(Assessment {
                        status: AssessmentStatus::Failed,
                        details: vec![format!("文件大小不匹配：{}", file.path)],
                    });
                }
                let actual_hash = sha256_file(&file_path)?;
                if !actual_hash.eq_ignore_ascii_case(&file.sha256) {
                    return Ok(Assessment {
                        status: AssessmentStatus::Failed,
                        details: vec![format!("文件 SHA-256 不匹配：{}", file.path)],
                    });
                }
            }
            let expected_files = component
                .artifact
                .files
                .iter()
                .map(|file| (normalize_relative_path(&file.path), file.size_bytes))
                .collect::<BTreeMap<_, _>>();
            let actual_files = match enumerate_directory_files(path) {
                Ok(files) => files,
                Err(detail) => {
                    return Ok(Assessment {
                        status: AssessmentStatus::Failed,
                        details: vec![detail],
                    });
                }
            };
            if actual_files != expected_files {
                let expected_paths = expected_files.keys().collect::<BTreeSet<_>>();
                let actual_paths = actual_files.keys().collect::<BTreeSet<_>>();
                let missing = expected_paths
                    .difference(&actual_paths)
                    .map(|path| path.as_str())
                    .collect::<Vec<_>>();
                let unexpected = actual_paths
                    .difference(&expected_paths)
                    .map(|path| path.as_str())
                    .collect::<Vec<_>>();
                return Ok(Assessment {
                    status: AssessmentStatus::Failed,
                    details: vec![format!(
                        "目录文件集合不匹配：缺少 {:?}，多出 {:?}",
                        missing, unexpected
                    )],
                });
            }
            let expected_manifest = component
                .artifact
                .file_manifest_sha256
                .as_deref()
                .ok_or_else(|| {
                    StoreError::InvalidCatalog("目录组件缺少 fileManifestSha256".into())
                })?;
            let actual_manifest = file_manifest_sha256(&component.artifact.files);
            if !actual_manifest.eq_ignore_ascii_case(expected_manifest) {
                return Ok(Assessment {
                    status: AssessmentStatus::Failed,
                    details: vec!["清单自身的 fileManifestSha256 不匹配".into()],
                });
            }
            details.push("目录文件清单和 SHA-256 校验通过".into());
            Ok(Assessment {
                status: AssessmentStatus::Verified,
                details,
            })
        }
    }
}

fn enumerate_directory_files(root: &Path) -> Result<BTreeMap<String, u64>, String> {
    let mut pending = vec![root.to_path_buf()];
    let mut files = BTreeMap::new();
    while let Some(directory) = pending.pop() {
        let entries = fs::read_dir(&directory)
            .map_err(|error| format!("目录读取失败：{}：{}", directory.display(), error))?;
        for entry in entries {
            let entry = entry.map_err(|error| format!("目录项读取失败：{}", error))?;
            let entry_path = entry.path();
            let file_type = entry.file_type().map_err(|error| {
                format!("文件类型读取失败：{}：{}", entry_path.display(), error)
            })?;
            if file_type.is_symlink() {
                return Err(format!(
                    "目录包含不支持的符号链接：{}",
                    entry_path.display()
                ));
            }
            if file_type.is_dir() {
                pending.push(entry_path);
                continue;
            }
            if !file_type.is_file() {
                return Err(format!(
                    "目录包含不支持的文件类型：{}",
                    entry_path.display()
                ));
            }
            let relative = entry_path
                .strip_prefix(root)
                .map_err(|error| format!("目录相对路径计算失败：{}", error))?;
            let relative = normalize_relative_path(&relative.to_string_lossy());
            let size = entry
                .metadata()
                .map_err(|error| {
                    format!("文件元数据读取失败：{}：{}", entry_path.display(), error)
                })?
                .len();
            files.insert(relative, size);
        }
    }
    Ok(files)
}

fn normalize_relative_path(path: &str) -> String {
    path.replace('\\', "/")
}

pub(crate) fn resolve_entrypoints(
    component: &CatalogComponent,
    base: &Path,
) -> StoreResult<BTreeMap<String, PathBuf>> {
    if component.artifact.kind == ArtifactKind::Archive {
        return Err(StoreError::ComponentUnavailable(format!(
            "归档尚未展开，不能解析入口：{}",
            component.component_key()
        )));
    }
    let mut resolved = BTreeMap::new();
    for (name, relative) in &component.entrypoints {
        let path = if base.is_file() {
            if component.entrypoints.len() != 1 {
                return Err(StoreError::ComponentUnavailable(format!(
                    "文件组件 {} 有多个入口，无法从单文件路径解析",
                    component.component_key()
                )));
            }
            base.to_path_buf()
        } else {
            base.join(relative)
        };
        if !path.is_file() {
            return Err(StoreError::ComponentUnavailable(format!(
                "入口文件不存在：{}",
                path.display()
            )));
        }
        resolved.insert(name.clone(), path);
    }
    Ok(resolved)
}

fn component_artifact_hash(component: &CatalogComponent) -> StoreResult<String> {
    component
        .artifact
        .sha256
        .clone()
        .or_else(|| component.artifact.file_manifest_sha256.clone())
        .ok_or_else(|| {
            StoreError::InvalidCatalog(format!(
                "{} 缺少 artifact.sha256 或 artifact.fileManifestSha256",
                component.component_key()
            ))
        })
}

pub(crate) fn add_consumer(consumers: &mut Vec<String>, consumer_id: &str) {
    if !consumers.iter().any(|item| item == consumer_id) {
        consumers.push(consumer_id.to_owned());
        consumers.sort();
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}
