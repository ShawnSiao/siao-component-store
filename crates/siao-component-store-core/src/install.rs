use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use fs2::FileExt;
use serde::{Deserialize, Serialize};
use url::Url;
use zip::ZipArchive;

use crate::{
    catalog::{
        ArtifactKind, CatalogComponent, ComponentRef, DistributionKind, validate_consumer_id,
    },
    error::{StoreError, StoreResult},
    hash::sha256_file,
    location::replace_file_atomic,
    manifest::{InstallationKind, ManifestEntry, StoreManifest, VerificationStatus},
    operation::{OperationJournal, OperationState, OperationType},
    store::{AssessmentStatus, PACKAGES_DIR, STAGING_DIR, Store, add_consumer, assess_component},
};

const DOWNLOAD_PART_FILE: &str = "download.part";
const DOWNLOAD_METADATA_FILE: &str = "download.meta.json";
const PAYLOAD_DIR: &str = "payload";
const PACKAGE_METADATA_FILE: &str = "package.json";
const DOWNLOAD_PROGRESS_PERSIST_BYTES: u64 = 4 * 1024 * 1024;
const IDENTITY_LOCK_PREFIX: &str = "identity-";
const IDENTITY_LOCK_SUFFIX: &str = ".lock";

static OPERATION_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourcePolicy {
    CatalogOnly,
    Url(String),
}

#[derive(Clone, Debug)]
pub struct InstallRequest {
    pub component: ComponentRef,
    pub consumer_id: Option<String>,
    pub source_policy: SourcePolicy,
    pub reuse_staging: bool,
    pub overwrite_corrupt_package: bool,
    pub operation_id: Option<String>,
}

impl InstallRequest {
    pub fn new(component: ComponentRef) -> Self {
        Self {
            component,
            consumer_id: None,
            source_policy: SourcePolicy::CatalogOnly,
            reuse_staging: false,
            overwrite_corrupt_package: false,
            operation_id: None,
        }
    }

    pub fn with_consumer(mut self, consumer_id: impl Into<String>) -> Self {
        self.consumer_id = Some(consumer_id.into());
        self
    }

    pub fn reusing_staging(mut self, operation_id: impl Into<String>) -> Self {
        self.reuse_staging = true;
        self.operation_id = Some(operation_id.into());
        self
    }

    pub fn overwriting_corrupt_package(mut self) -> Self {
        self.overwrite_corrupt_package = true;
        self
    }

    fn validate(&self) -> StoreResult<()> {
        if let SourcePolicy::Url(url) = &self.source_policy {
            return Err(StoreError::InvalidInstall(format!(
                "不允许请求自带下载 URL：{}",
                redact_url(url)
            )));
        }
        if let Some(consumer_id) = &self.consumer_id {
            validate_consumer_id(consumer_id).map_err(|error| match error {
                StoreError::InvalidConsumerId(message) => StoreError::InvalidInstall(message),
                other => other,
            })?;
        }
        if self.reuse_staging && self.operation_id.is_none() {
            return Err(StoreError::InvalidInstall(
                "复用 staging 时必须提供 operationId".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressEvent {
    pub operation_id: String,
    pub component: ComponentRef,
    pub state: OperationState,
    pub processed_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub current_path: Option<String>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub can_resume: bool,
    pub can_cancel: bool,
}

#[derive(Clone, Debug)]
pub struct InstallResult {
    pub operation_id: Option<String>,
    pub component: ComponentRef,
    pub identity_hash: String,
    pub payload_path: PathBuf,
    pub reused_existing: bool,
}

#[derive(Clone, Debug)]
pub struct DownloadRequest {
    pub url: String,
    pub expected_size: u64,
    pub expected_sha256: String,
}

pub trait DownloadProvider {
    fn download(
        &self,
        request: &DownloadRequest,
        destination: &Path,
        resume_from: u64,
        progress: &mut dyn FnMut(u64) -> StoreResult<()>,
    ) -> StoreResult<()>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct HttpDownloadProvider;

impl DownloadProvider for HttpDownloadProvider {
    fn download(
        &self,
        request: &DownloadRequest,
        destination: &Path,
        resume_from: u64,
        progress: &mut dyn FnMut(u64) -> StoreResult<()>,
    ) -> StoreResult<()> {
        let parsed = Url::parse(&request.url).map_err(|error| {
            StoreError::Download(format!(
                "下载 URL 无效：{}：{}",
                redact_url(&request.url),
                error
            ))
        })?;
        if parsed.scheme() != "https" || parsed.host_str().is_none() {
            return Err(StoreError::Download(format!(
                "下载 URL 必须是 HTTPS：{}",
                redact_url(&request.url)
            )));
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut request_builder = ureq::get(&request.url);
        let range_header = format!("bytes={}-", resume_from);
        if resume_from > 0 {
            request_builder = request_builder.header("Range", &range_header);
        }
        let mut response = request_builder
            .call()
            .map_err(|error| StoreError::Download(error.to_string()))?;
        let status = response.status().as_u16();
        let append = resume_from > 0 && status == 206;
        if status != 200 && status != 206 {
            return Err(StoreError::Download(format!(
                "下载服务返回 HTTP {}",
                status
            )));
        }
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .append(append)
            .truncate(!append)
            .open(destination)?;
        let mut reader = response.body_mut().as_reader();
        let mut buffer = [0_u8; 64 * 1024];
        let mut processed = if append { resume_from } else { 0 };
        loop {
            let count = reader
                .read(&mut buffer)
                .map_err(|error| StoreError::Download(error.to_string()))?;
            if count == 0 {
                break;
            }
            let next = processed
                .checked_add(count as u64)
                .ok_or_else(|| StoreError::Download("下载体积超过 u64 范围".into()))?;
            if next > request.expected_size {
                return Err(StoreError::Download(format!(
                    "下载体积超过清单值：期望 {}，实际至少 {}",
                    request.expected_size, next
                )));
            }
            file.write_all(&buffer[..count])?;
            processed = next;
            progress(processed)?;
        }
        file.flush()?;
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct DownloadMetadata {
    pub url: String,
    pub identity_hash: String,
    pub kind: DistributionKind,
    pub download_size_bytes: u64,
    pub download_sha256: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PackageMetadata {
    pub schema_version: u32,
    pub package_id: String,
    pub component: ComponentRef,
    pub artifact_sha256: String,
    pub file_manifest_sha256: Option<String>,
    pub distribution_sha256: String,
    pub installed_size_bytes: u64,
    pub payload_kind: ArtifactKind,
}

pub(crate) fn install(
    store: &Store,
    request: InstallRequest,
    provider: &dyn DownloadProvider,
    observer: Option<&mut dyn FnMut(ProgressEvent)>,
) -> StoreResult<InstallResult> {
    request.validate()?;
    let component = store.component(&request.component)?.clone();
    let distribution = component.artifact.distribution.clone().ok_or_else(|| {
        StoreError::InvalidInstall(format!(
            "组件 {} 没有固定 distribution 元数据",
            component.component_key()
        ))
    })?;
    if component.artifact.kind == ArtifactKind::Archive {
        return Err(StoreError::InvalidInstall(
            "托管安装的 artifact.kind 不能是 archive；archive 应作为 distribution 解压".into(),
        ));
    }
    match (&component.artifact.kind, &distribution.kind) {
        (ArtifactKind::File, DistributionKind::File)
        | (ArtifactKind::Directory, DistributionKind::Archive) => {}
        (artifact_kind, distribution_kind) => {
            return Err(StoreError::InvalidInstall(format!(
                "artifact.kind {:?} 与 distribution.kind {:?} 不匹配",
                artifact_kind, distribution_kind
            )));
        }
    }
    let identity_hash = component_identity_hash(&component)?;
    let identity_lock = acquire_identity_lock(store, &identity_hash)?;
    let existing_manifest = store.read_manifest()?;
    if let Some(existing) =
        find_verified_managed_entry(store, &component, &identity_hash, &existing_manifest)?
    {
        if let Some(consumer_id) = request.consumer_id.as_deref() {
            store.with_manifest(|manifest| {
                for entry in manifest.entries.iter_mut().filter(|entry| {
                    entry.component_id == component.component_id
                        && entry.version == component.version
                        && entry.variant == component.variant
                }) {
                    entry.consumers.retain(|consumer| consumer != consumer_id);
                }
                if let Some(entry) = manifest.entries.iter_mut().find(|entry| {
                    entry.installation == InstallationKind::Managed
                        && entry.package_id.as_deref() == Some(identity_hash.as_str())
                        && entry.component_id == component.component_id
                        && entry.version == component.version
                        && entry.variant == component.variant
                }) {
                    add_consumer(&mut entry.consumers, consumer_id);
                }
                Ok(())
            })?;
        }
        drop(identity_lock);
        return Ok(InstallResult {
            operation_id: None,
            component: request.component,
            identity_hash,
            payload_path: store.entry_path(existing)?,
            reused_existing: true,
        });
    }

    let operation_id = request
        .operation_id
        .clone()
        .unwrap_or_else(generate_operation_id);
    let operation_lock = store.acquire_operation_owner(&operation_id)?;
    let mut request = request;
    request.operation_id = Some(operation_id);
    let (mut operation, staging_root, reused_operation) =
        prepare_operation(store, &request, &component)?;
    store.ensure_operation_compatible(&operation)?;
    let mut observer = observer;
    persist_progress(store, &operation, None, &mut observer)?;
    let download_path = staging_root.join(DOWNLOAD_PART_FILE);
    let metadata_path = staging_root.join(DOWNLOAD_METADATA_FILE);
    fs::create_dir_all(&staging_root)?;
    let metadata = DownloadMetadata {
        url: distribution.url.clone(),
        identity_hash: identity_hash.clone(),
        kind: distribution.kind.clone(),
        download_size_bytes: distribution.download_size_bytes,
        download_sha256: distribution.download_sha256.clone(),
    };
    if reused_operation && !download_metadata_matches(&metadata_path, &metadata)? {
        reset_file(&download_path)?;
        write_json_atomic(&metadata_path, &metadata)?;
    } else if !metadata_path.is_file() {
        write_json_atomic(&metadata_path, &metadata)?;
    }

    operation.total_bytes = Some(distribution.download_size_bytes);
    let existing_size = fs::metadata(&download_path)
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    if existing_size > distribution.download_size_bytes {
        reset_file(&download_path)?;
    }
    operation.processed_bytes = Some(
        fs::metadata(&download_path)
            .map(|metadata| metadata.len())
            .unwrap_or(0),
    );
    if operation.state == OperationState::Queued || operation.state == OperationState::Recoverable {
        operation.transition(OperationState::Preparing)?;
        persist_progress(store, &operation, Some(&staging_root), &mut observer)?;
    }
    let resume_from = operation.processed_bytes.unwrap_or(0);
    if resume_from < distribution.download_size_bytes {
        if matches!(
            operation.state,
            OperationState::Paused | OperationState::Preparing
        ) {
            operation.transition(OperationState::Downloading)?;
        }
        persist_progress(store, &operation, Some(&download_path), &mut observer)?;
        let download_request = DownloadRequest {
            url: distribution.url.clone(),
            expected_size: distribution.download_size_bytes,
            expected_sha256: distribution.download_sha256.clone(),
        };
        let mut last_persisted = resume_from;
        let download_result = provider.download(
            &download_request,
            &download_path,
            resume_from,
            &mut |processed| {
                check_operation_control(store, &operation.operation_id)?;
                operation.processed_bytes = Some(processed);
                if should_persist_download_progress(
                    last_persisted,
                    processed,
                    distribution.download_size_bytes,
                ) {
                    persist_progress(store, &operation, Some(&download_path), &mut observer)?;
                    last_persisted = processed;
                } else {
                    emit_progress(&operation, Some(&download_path), &mut observer);
                }
                Ok(())
            },
        );
        if let Err(error) = download_result {
            match error {
                StoreError::OperationPaused(_) | StoreError::OperationCancelled(_) => {
                    let latest = store.read_operation(&operation.operation_id)?;
                    emit_progress(&latest, None, &mut observer);
                    drop(operation_lock);
                    drop(identity_lock);
                    return Err(error);
                }
                other => {
                    operation.mark_recoverable("download-failed", other.to_string());
                    store.write_operation(&operation)?;
                    emit_progress(&operation, None, &mut observer);
                    drop(operation_lock);
                    drop(identity_lock);
                    return Err(other);
                }
            }
        }
    } else if operation.state == OperationState::Paused {
        operation.transition(OperationState::Downloading)?;
    }

    operation.processed_bytes = Some(distribution.download_size_bytes);
    if operation.state == OperationState::Preparing
        || operation.state == OperationState::Downloading
    {
        operation.transition(OperationState::VerifyingDownload)?;
    }
    persist_progress(store, &operation, Some(&download_path), &mut observer)?;
    if let Err(error) = verify_download(
        &download_path,
        &distribution.download_size_bytes,
        &distribution.download_sha256,
    ) {
        return fail_install(
            store,
            &mut operation,
            &mut observer,
            "download-verification-failed",
            error,
        );
    }

    if operation.state == OperationState::VerifyingDownload {
        operation.transition(OperationState::Extracting)?;
    }
    persist_progress(store, &operation, Some(&staging_root), &mut observer)?;
    let payload_root = staging_root.join(PAYLOAD_DIR);
    if payload_root.exists() {
        fs::remove_dir_all(&payload_root)?;
    }
    fs::create_dir_all(&payload_root)?;
    if let Err(error) = materialize_payload(
        &component,
        &distribution.kind,
        &download_path,
        &payload_root,
    ) {
        return fail_install(
            store,
            &mut operation,
            &mut observer,
            "payload-materialization-failed",
            error,
        );
    }
    if operation.state == OperationState::Extracting {
        operation.transition(OperationState::VerifyingPayload)?;
    }
    persist_progress(store, &operation, Some(&payload_root), &mut observer)?;
    let staged_payload_path = payload_path_for_kind(&payload_root, component.artifact.kind.clone());
    let assessment = assess_component(&component, &staged_payload_path)?;
    if assessment.status != AssessmentStatus::Verified {
        return fail_install(
            store,
            &mut operation,
            &mut observer,
            "payload-verification-failed",
            StoreError::InvalidInstall(assessment.details.join("；")),
        );
    }

    let package_staging_root = staging_root.join("package");
    if package_staging_root.exists() {
        fs::remove_dir_all(&package_staging_root)?;
    }
    fs::create_dir_all(&package_staging_root)?;
    let package_payload_path = package_staging_root.join(PAYLOAD_DIR);
    fs::rename(&payload_root, &package_payload_path)?;
    let artifact_sha256 = component_artifact_hash(&component)?;
    let package_metadata = PackageMetadata {
        schema_version: 1,
        package_id: identity_hash.clone(),
        component: component.component_ref(),
        artifact_sha256: artifact_sha256.clone(),
        file_manifest_sha256: component.artifact.file_manifest_sha256.clone(),
        distribution_sha256: distribution.download_sha256.clone(),
        installed_size_bytes: component.artifact.installed_size()?,
        payload_kind: component.artifact.kind.clone(),
    };
    write_json_atomic(
        &package_staging_root.join(PACKAGE_METADATA_FILE),
        &package_metadata,
    )?;

    operation.transition(OperationState::Committing)?;
    persist_progress(
        store,
        &operation,
        Some(&package_staging_root),
        &mut observer,
    )?;
    let package_target = store
        .root()
        .join(PACKAGES_DIR)
        .join(&component.component_id)
        .join(&identity_hash);
    fs::create_dir_all(
        package_target
            .parent()
            .ok_or_else(|| StoreError::InvalidInstall("无法确定 package 父目录".into()))?,
    )?;
    let payload_path = if package_target.exists() {
        let existing_payload = payload_path_for_kind(
            &package_target.join(PAYLOAD_DIR),
            component.artifact.kind.clone(),
        );
        let existing_assessment = assess_component(&component, &existing_payload)?;
        if existing_assessment.status == AssessmentStatus::Verified {
            fs::remove_dir_all(&package_staging_root)?;
            existing_payload
        } else if request.overwrite_corrupt_package {
            fs::remove_dir_all(&package_target)?;
            fs::rename(&package_staging_root, &package_target)?;
            payload_path_for_kind(
                &package_target.join(PAYLOAD_DIR),
                component.artifact.kind.clone(),
            )
        } else {
            return fail_install(
                store,
                &mut operation,
                &mut observer,
                "package-conflict",
                StoreError::InvalidInstall(format!(
                    "目标 package 已存在但未通过校验：{}",
                    package_target.display()
                )),
            );
        }
    } else {
        fs::rename(&package_staging_root, &package_target)?;
        payload_path_for_kind(
            &package_target.join(PAYLOAD_DIR),
            component.artifact.kind.clone(),
        )
    };
    let manifest_result = upsert_managed_manifest(
        store,
        &component,
        &identity_hash,
        &payload_path,
        &artifact_sha256,
        &distribution.download_sha256,
        request.consumer_id.as_deref(),
    );
    if let Err(error) = manifest_result {
        operation.mark_recoverable("manifest-commit-failed", error.to_string());
        store.write_operation(&operation)?;
        emit_progress(&operation, Some(&payload_path), &mut observer);
        drop(operation_lock);
        drop(identity_lock);
        return Err(error);
    }
    operation.transition(OperationState::Completed)?;
    store.write_operation(&operation)?;
    emit_progress(&operation, Some(&payload_path), &mut observer);
    if staging_root.exists() {
        fs::remove_dir_all(&staging_root)?;
    }
    drop(operation_lock);
    drop(identity_lock);
    Ok(InstallResult {
        operation_id: Some(operation.operation_id),
        component: request.component,
        identity_hash,
        payload_path,
        reused_existing: false,
    })
}

pub(crate) fn recover_operations(store: &Store) -> StoreResult<()> {
    for mut operation in store.list_operations()? {
        let Ok(operation_lock) = store.acquire_operation_owner(&operation.operation_id) else {
            continue;
        };
        if store.ensure_operation_compatible(&operation).is_err() {
            drop(operation_lock);
            continue;
        }
        if operation.state == OperationState::Completed {
            cleanup_staging_path(store, operation.staging_path.as_deref().map(Path::new))?;
            drop(operation_lock);
            continue;
        }
        if operation.operation_type != OperationType::Install
            || !matches!(
                operation.state,
                OperationState::Committing | OperationState::Recoverable
            )
        {
            drop(operation_lock);
            continue;
        }
        let Some(component_ref) = operation.component.clone() else {
            drop(operation_lock);
            continue;
        };
        let component = store.component(&component_ref)?.clone();
        let identity_hash = component_identity_hash(&component)?;
        let package_target = store
            .root()
            .join(PACKAGES_DIR)
            .join(&component.component_id)
            .join(&identity_hash);
        let staging_root = operation
            .staging_path
            .as_deref()
            .map(PathBuf::from)
            .ok_or_else(|| StoreError::InvalidOperation("install 操作缺少 stagingPath".into()))?;
        ensure_staging_path(store, &operation.operation_id, &staging_root)?;
        let has_candidate = package_target.exists() || staging_root.join("package").is_dir();
        if !has_candidate {
            drop(operation_lock);
            continue;
        }
        if !package_target.exists() && staging_root.join("package").is_dir() {
            let staged_payload = payload_path_for_kind(
                &staging_root.join("package").join(PAYLOAD_DIR),
                component.artifact.kind.clone(),
            );
            if assess_component(&component, &staged_payload)?.status == AssessmentStatus::Verified {
                fs::create_dir_all(package_target.parent().ok_or_else(|| {
                    StoreError::InvalidInstall("无法确定 package 父目录".into())
                })?)?;
                fs::rename(staging_root.join("package"), &package_target)?;
            }
        }
        let payload_path = payload_path_for_kind(
            &package_target.join(PAYLOAD_DIR),
            component.artifact.kind.clone(),
        );
        if assess_component(&component, &payload_path)?.status != AssessmentStatus::Verified {
            operation.mark_recoverable("commit-recovery-needed", "未发现可安全提交的 package");
            store.write_operation(&operation)?;
            drop(operation_lock);
            continue;
        }
        let artifact_sha256 = component_artifact_hash(&component)?;
        let distribution_sha256 = component
            .artifact
            .distribution
            .as_ref()
            .map(|distribution| distribution.download_sha256.clone())
            .ok_or_else(|| StoreError::InvalidInstall("组件缺少 distribution 元数据".into()))?;
        upsert_managed_manifest(
            store,
            &component,
            &identity_hash,
            &payload_path,
            &artifact_sha256,
            &distribution_sha256,
            operation.consumer_id.as_deref(),
        )?;
        operation.state = OperationState::Committing;
        operation.can_resume = false;
        operation.can_cancel = false;
        operation.transition(OperationState::Completed)?;
        store.write_operation(&operation)?;
        cleanup_staging_path(store, Some(&staging_root))?;
        drop(operation_lock);
    }
    Ok(())
}

pub(crate) fn component_identity_hash(component: &CatalogComponent) -> StoreResult<String> {
    component.identity_hash()
}

fn prepare_operation(
    store: &Store,
    request: &InstallRequest,
    component: &CatalogComponent,
) -> StoreResult<(OperationJournal, PathBuf, bool)> {
    if request.reuse_staging {
        let operation_id = request
            .operation_id
            .as_deref()
            .ok_or_else(|| StoreError::InvalidInstall("复用 staging 时缺少 operationId".into()))?;
        let operation = store.read_operation(operation_id)?;
        if operation.operation_type != OperationType::Install
            || operation.component.as_ref() != Some(&component.component_ref())
        {
            return Err(StoreError::InvalidInstall(
                "待恢复操作与当前组件身份不一致".into(),
            ));
        }
        if !matches!(
            operation.state,
            OperationState::Paused | OperationState::Recoverable
        ) {
            return Err(StoreError::InvalidInstall(format!(
                "操作 {} 当前不能 resume：{:?}",
                operation_id, operation.state
            )));
        }
        let staging_root =
            PathBuf::from(operation.staging_path.as_deref().ok_or_else(|| {
                StoreError::InvalidOperation("install 操作缺少 stagingPath".into())
            })?);
        ensure_staging_path(store, operation_id, &staging_root)?;
        return Ok((operation, staging_root, true));
    }
    let operation_id = request
        .operation_id
        .clone()
        .unwrap_or_else(generate_operation_id);
    let operation_path = store.operation_path(&operation_id)?;
    if operation_path.exists() {
        return Err(StoreError::InvalidInstall(format!(
            "operationId 已存在：{}",
            operation_id
        )));
    }
    let staging_root = store.root().join(STAGING_DIR).join(&operation_id);
    ensure_staging_path(store, &operation_id, &staging_root)?;
    let operation = OperationJournal::new_install(
        operation_id,
        component.component_ref(),
        staging_root.clone(),
        request.consumer_id.clone(),
    )?;
    let mut operation = operation;
    decorate_operation(store, &mut operation, component)?;
    store.write_operation(&operation)?;
    Ok((operation, staging_root, false))
}

fn decorate_operation(
    store: &Store,
    operation: &mut OperationJournal,
    component: &CatalogComponent,
) -> StoreResult<()> {
    operation.catalog_id = Some(store.catalog().catalog_id.clone());
    operation.catalog_digest = Some(store.catalog().digest()?);
    operation.component_identity_hash = Some(component.identity_hash()?);
    operation.owner_id = Some(format!("pid-{}", std::process::id()));
    operation.owner_process_id = Some(std::process::id());
    operation.validate()
}

fn acquire_identity_lock(store: &Store, identity_hash: &str) -> StoreResult<File> {
    let lock_path = store.root().join("locks").join(format!(
        "{}{}{}",
        IDENTITY_LOCK_PREFIX, identity_hash, IDENTITY_LOCK_SUFFIX
    ));
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)?;
    lock.lock_exclusive()?;
    Ok(lock)
}

fn find_verified_managed_entry<'a>(
    store: &Store,
    component: &CatalogComponent,
    identity_hash: &str,
    manifest: &'a StoreManifest,
) -> StoreResult<Option<&'a ManifestEntry>> {
    for entry in manifest.find_for(&component.component_ref()) {
        if entry.installation != InstallationKind::Managed
            || entry.package_id.as_deref() != Some(identity_hash)
        {
            continue;
        }
        let path = store.entry_path(entry)?;
        if assess_component(component, &path)?.status == AssessmentStatus::Verified {
            return Ok(Some(entry));
        }
    }
    Ok(None)
}

fn upsert_managed_manifest(
    store: &Store,
    component: &CatalogComponent,
    identity_hash: &str,
    payload_path: &Path,
    artifact_sha256: &str,
    distribution_sha256: &str,
    consumer_id: Option<&str>,
) -> StoreResult<()> {
    let relative_path = payload_path
        .strip_prefix(store.root())
        .map_err(|error| {
            StoreError::InvalidInstall(format!("managed 路径不在 Store 根目录内：{}", error))
        })?
        .to_string_lossy()
        .replace('\\', "/");
    store.with_manifest(|manifest| {
        if let Some(entry) = manifest.entries.iter_mut().find(|entry| {
            entry.installation == InstallationKind::Managed
                && entry.component_id == component.component_id
                && entry.version == component.version
                && entry.variant == component.variant
                && entry.package_id.as_deref() == Some(identity_hash)
        }) {
            entry.relative_path = Some(relative_path.clone());
            entry.artifact_sha256 = artifact_sha256.to_owned();
            entry.file_manifest_sha256 = component.artifact.file_manifest_sha256.clone();
            entry.distribution_sha256 = Some(distribution_sha256.to_owned());
            entry.installed_size_bytes = Some(component.artifact.installed_size()?);
            entry.verification_status = VerificationStatus::Verified;
            entry.last_verified_at_ms = Some(now_ms());
            if let Some(consumer_id) = consumer_id {
                add_consumer(&mut entry.consumers, consumer_id);
            }
            return Ok(());
        }
        let mut entry = ManifestEntry {
            component_id: component.component_id.clone(),
            version: component.version.clone(),
            variant: component.variant.clone(),
            artifact_sha256: artifact_sha256.to_owned(),
            file_manifest_sha256: component.artifact.file_manifest_sha256.clone(),
            distribution_sha256: Some(distribution_sha256.to_owned()),
            installed_size_bytes: Some(component.artifact.installed_size()?),
            package_id: Some(identity_hash.to_owned()),
            installation: InstallationKind::Managed,
            relative_path: Some(relative_path),
            external_path: None,
            verification_status: VerificationStatus::Verified,
            consumers: Vec::new(),
            registered_at_ms: Some(now_ms()),
            last_verified_at_ms: Some(now_ms()),
        };
        if let Some(consumer_id) = consumer_id {
            add_consumer(&mut entry.consumers, consumer_id);
        }
        manifest.entries.push(entry);
        Ok(())
    })
}

fn materialize_payload(
    component: &CatalogComponent,
    distribution_kind: &DistributionKind,
    download_path: &Path,
    payload_root: &Path,
) -> StoreResult<()> {
    match (component.artifact.kind.clone(), distribution_kind) {
        (ArtifactKind::File, DistributionKind::File) => {
            let destination = payload_root.join("payload.bin");
            fs::copy(download_path, destination)?;
            Ok(())
        }
        (ArtifactKind::Directory, DistributionKind::Archive) => {
            extract_zip_safely(download_path, payload_root, component)
        }
        _ => Err(StoreError::InvalidInstall(
            "artifact 与 distribution 类型不匹配".into(),
        )),
    }
}

fn extract_zip_safely(
    archive_path: &Path,
    payload_root: &Path,
    component: &CatalogComponent,
) -> StoreResult<()> {
    let file = File::open(archive_path)?;
    let mut archive =
        ZipArchive::new(file).map_err(|error| StoreError::InvalidArchive(error.to_string()))?;
    if archive
        .has_overlapping_files()
        .map_err(|error| StoreError::InvalidArchive(error.to_string()))?
    {
        return Err(StoreError::InvalidArchive("归档包含重叠文件数据".into()));
    }
    let expected_file_count = component.artifact.files.len();
    let expected_size = component.artifact.installed_size()?;
    let mut seen_paths = HashSet::new();
    let mut total_size = 0_u64;
    let mut regular_file_count = 0_usize;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| StoreError::InvalidArchive(error.to_string()))?;
        let raw_name = entry.name().to_owned();
        let normalized = validate_archive_entry_name(&raw_name)?;
        let safe_name = entry
            .enclosed_name()
            .ok_or_else(|| StoreError::InvalidArchive(format!("归档路径不安全：{}", raw_name)))?;
        let safe_name = safe_name
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_owned();
        if safe_name != normalized || !seen_paths.insert(safe_name.clone()) {
            return Err(StoreError::InvalidArchive(format!(
                "归档路径重复或规范化不一致：{}",
                raw_name
            )));
        }
        let destination = payload_root.join(&safe_name);
        if entry.is_dir() {
            fs::create_dir_all(&destination)?;
            continue;
        }
        if !entry.is_file() || entry.is_symlink() {
            return Err(StoreError::InvalidArchive(format!(
                "归档包含非普通文件：{}",
                raw_name
            )));
        }
        if let Some(mode) = entry.unix_mode() {
            let file_type = mode & 0o170000;
            if file_type != 0 && file_type != 0o100000 {
                return Err(StoreError::InvalidArchive(format!(
                    "归档包含特殊文件：{}",
                    raw_name
                )));
            }
        }
        regular_file_count += 1;
        if regular_file_count > expected_file_count {
            return Err(StoreError::InvalidArchive(
                "归档文件数超过 catalog 文件清单".into(),
            ));
        }
        total_size = total_size
            .checked_add(entry.size())
            .ok_or_else(|| StoreError::InvalidArchive("归档解压体积溢出".into()))?;
        if total_size > expected_size {
            return Err(StoreError::InvalidArchive(
                "归档解压体积超过 catalog 安装体积".into(),
            ));
        }
        let parent = destination.parent().ok_or_else(|| {
            StoreError::InvalidArchive(format!("归档目标路径无父目录：{}", raw_name))
        })?;
        fs::create_dir_all(parent)?;
        let mut output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&destination)?;
        io::copy(&mut entry, &mut output)?;
        output.flush()?;
    }
    Ok(())
}

fn validate_archive_entry_name(name: &str) -> StoreResult<String> {
    if name.is_empty() || name.contains('\0') {
        return Err(StoreError::InvalidArchive("归档包含空路径".into()));
    }
    let normalized = name.replace('\\', "/");
    if normalized.starts_with('/')
        || normalized.starts_with("//")
        || normalized.len() >= 2 && normalized.as_bytes()[1] == b':'
    {
        return Err(StoreError::InvalidArchive(format!(
            "归档包含绝对路径：{}",
            name
        )));
    }
    let normalized = normalized.trim_end_matches('/');
    if normalized.is_empty() {
        return Err(StoreError::InvalidArchive(format!(
            "归档包含空目录路径：{}",
            name
        )));
    }
    let parts = normalized.split('/').collect::<Vec<_>>();
    if parts
        .iter()
        .any(|part| part.is_empty() || *part == "." || *part == "..")
    {
        return Err(StoreError::InvalidArchive(format!(
            "归档包含不安全路径成分：{}",
            name
        )));
    }
    Ok(normalized.to_owned())
}

fn verify_download(path: &Path, expected_size: &u64, expected_sha256: &str) -> StoreResult<()> {
    let actual_size = fs::metadata(path)?.len();
    if actual_size != *expected_size {
        return Err(StoreError::Download(format!(
            "下载大小不匹配：期望 {}，实际 {}",
            expected_size, actual_size
        )));
    }
    let actual_hash = sha256_file(path)?;
    if !actual_hash.eq_ignore_ascii_case(expected_sha256) {
        return Err(StoreError::Download(format!(
            "下载 SHA-256 不匹配：期望 {}，实际 {}",
            expected_sha256, actual_hash
        )));
    }
    Ok(())
}

fn fail_install(
    store: &Store,
    operation: &mut OperationJournal,
    observer: &mut Option<&mut dyn FnMut(ProgressEvent)>,
    error_code: &str,
    error: StoreError,
) -> StoreResult<InstallResult> {
    let message = error.to_string();
    operation.fail(error_code, message.clone());
    store.write_operation(operation)?;
    emit_progress(operation, None, observer);
    Err(error)
}

fn persist_progress(
    store: &Store,
    operation: &OperationJournal,
    current_path: Option<&Path>,
    observer: &mut Option<&mut dyn FnMut(ProgressEvent)>,
) -> StoreResult<()> {
    store.write_operation(operation)?;
    emit_progress(operation, current_path, observer);
    Ok(())
}

fn should_persist_download_progress(last_persisted: u64, processed: u64, total: u64) -> bool {
    processed >= total
        || processed.saturating_sub(last_persisted) >= DOWNLOAD_PROGRESS_PERSIST_BYTES
}

fn emit_progress(
    operation: &OperationJournal,
    current_path: Option<&Path>,
    observer: &mut Option<&mut dyn FnMut(ProgressEvent)>,
) {
    let Some(component) = operation.component.clone() else {
        return;
    };
    let Some(observer) = observer.as_deref_mut() else {
        return;
    };
    observer(ProgressEvent {
        operation_id: operation.operation_id.clone(),
        component,
        state: operation.state,
        processed_bytes: operation.processed_bytes,
        total_bytes: operation.total_bytes,
        current_path: current_path.map(|path| path.to_string_lossy().into_owned()),
        error_code: operation.error_code.clone(),
        error_message: operation.error_message.clone(),
        can_resume: operation.can_resume,
        can_cancel: operation.can_cancel,
    });
}

fn check_operation_control(store: &Store, operation_id: &str) -> StoreResult<()> {
    let operation = store.read_operation(operation_id)?;
    match operation.state {
        OperationState::Paused => Err(StoreError::OperationPaused(operation_id.into())),
        OperationState::Cancelled => Err(StoreError::OperationCancelled(operation_id.into())),
        _ => Ok(()),
    }
}

fn download_metadata_matches(path: &Path, expected: &DownloadMetadata) -> StoreResult<bool> {
    if !path.is_file() {
        return Ok(false);
    }
    let actual: DownloadMetadata = serde_json::from_slice(&fs::read(path)?)?;
    Ok(actual.url == expected.url
        && actual.identity_hash == expected.identity_hash
        && actual.kind == expected.kind
        && actual.download_size_bytes == expected.download_size_bytes
        && actual
            .download_sha256
            .eq_ignore_ascii_case(&expected.download_sha256))
}

fn payload_path_for_kind(payload_root: &Path, artifact_kind: ArtifactKind) -> PathBuf {
    match artifact_kind {
        ArtifactKind::File => payload_root.join("payload.bin"),
        ArtifactKind::Directory | ArtifactKind::Archive => payload_root.to_path_buf(),
    }
}

fn component_artifact_hash(component: &CatalogComponent) -> StoreResult<String> {
    component
        .artifact
        .sha256
        .clone()
        .or_else(|| component.artifact.file_manifest_sha256.clone())
        .ok_or_else(|| {
            StoreError::InvalidInstall(format!(
                "{} 缺少安装后 artifact hash",
                component.component_key()
            ))
        })
}

fn ensure_staging_path(store: &Store, operation_id: &str, staging_path: &Path) -> StoreResult<()> {
    let expected_parent = store.root().join(STAGING_DIR);
    if staging_path.parent() != Some(expected_parent.as_path())
        || staging_path.file_name().and_then(|name| name.to_str()) != Some(operation_id)
    {
        return Err(StoreError::InvalidOperation(
            "stagingPath 必须是 Store staging 下与 operationId 同名的目录".into(),
        ));
    }
    Ok(())
}

fn cleanup_staging_path(store: &Store, staging_path: Option<&Path>) -> StoreResult<()> {
    let Some(staging_path) = staging_path else {
        return Ok(());
    };
    let path = staging_path;
    if path.exists() {
        let operation_id = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| StoreError::InvalidOperation("stagingPath 名称无效".into()))?;
        ensure_staging_path(store, operation_id, path)?;
        fs::remove_dir_all(path)?;
    }
    Ok(())
}

fn reset_file(path: &Path) -> StoreResult<()> {
    if path.exists() {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> StoreResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let partial = path.with_extension("json.part");
    fs::write(&partial, serde_json::to_vec_pretty(value)?)?;
    replace_file_atomic(&partial, path)?;
    Ok(())
}

fn generate_operation_id() -> String {
    let counter = OPERATION_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("install-{}-{}", now_ms(), counter)
}

fn redact_url(url: &str) -> String {
    Url::parse(url)
        .map(|parsed| {
            let mut sanitized = parsed;
            let _ = sanitized.set_username("");
            let _ = sanitized.set_password(None);
            sanitized.to_string()
        })
        .unwrap_or_else(|_| "<invalid-url>".into())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::{DOWNLOAD_PROGRESS_PERSIST_BYTES, should_persist_download_progress};

    #[test]
    fn download_progress_persists_at_bounded_intervals_and_completion() {
        let last = 10;
        assert!(!should_persist_download_progress(
            last,
            last + DOWNLOAD_PROGRESS_PERSIST_BYTES - 1,
            u64::MAX,
        ));
        assert!(should_persist_download_progress(
            last,
            last + DOWNLOAD_PROGRESS_PERSIST_BYTES,
            u64::MAX,
        ));
        assert!(should_persist_download_progress(last, 100, 100));
    }
}
