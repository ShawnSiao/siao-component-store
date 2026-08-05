use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use fs2::FileExt;
use serde::Serialize;

use crate::{
    catalog::ComponentRef,
    error::{StoreError, StoreResult},
    location::{LocationConfig, config_path, read_config, replace_file_atomic, write_config},
    manifest::{InstallationKind, StoreManifest},
    operation::{OperationJournal, OperationState, OperationType},
    store::{AssessmentStatus, PACKAGES_DIR, Store, StoreConfig, assess_component},
};

const OPERATIONS_DIR: &str = "operations";
const LOCKS_DIR: &str = "locks";
const LEASES_DIR: &str = "leases";
const STAGING_DIR: &str = "staging";
const MIGRATION_LOCK_FILE: &str = "migration.lock";
const MANIFEST_FILE: &str = "store-manifest.json";
const OPERATION_COUNTER_START: u64 = 1;

static OPERATION_COUNTER: AtomicU64 = AtomicU64::new(OPERATION_COUNTER_START);

#[derive(Clone, Debug)]
pub struct MigrationRequest {
    pub target_root: PathBuf,
    pub location_config_path: Option<PathBuf>,
    pub operation_id: Option<String>,
}

impl MigrationRequest {
    pub fn new(target_root: impl Into<PathBuf>) -> Self {
        Self {
            target_root: target_root.into(),
            location_config_path: None,
            operation_id: None,
        }
    }

    pub fn with_location_config_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.location_config_path = Some(path.into());
        self
    }

    pub fn with_operation_id(mut self, operation_id: impl Into<String>) -> Self {
        self.operation_id = Some(operation_id.into());
        self
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationProgressEvent {
    pub operation_id: String,
    pub state: OperationState,
    pub source_root: String,
    pub target_root: String,
    pub processed_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub current_path: Option<String>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub can_resume: bool,
    pub can_cancel: bool,
}

#[derive(Clone, Debug)]
pub struct MigrationResult {
    pub operation_id: String,
    pub source_root: PathBuf,
    pub target_root: PathBuf,
    pub location_config_path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrationCleanupResult {
    pub operation_id: String,
    pub source_root: PathBuf,
    pub target_root: PathBuf,
    pub removed: bool,
}

pub(crate) fn migrate(
    store: &Store,
    request: MigrationRequest,
    observer: Option<&mut dyn FnMut(MigrationProgressEvent)>,
) -> StoreResult<MigrationResult> {
    let source_root = store.root().to_path_buf();
    let target_root = request.target_root;
    validate_migration_paths(&source_root, &target_root)?;
    let migration_lock = acquire_migration_lock(&source_root)?;
    let location_config_path = match request.location_config_path {
        Some(path) => path,
        None => config_path()?,
    };
    if !location_config_path.is_absolute() {
        return Err(StoreError::InvalidLocation(format!(
            "location config 路径必须是绝对路径：{}",
            location_config_path.display()
        )));
    }
    preflight_target_root(&target_root)?;
    let manifest = store.read_manifest()?;
    reject_active_operations(store)?;
    let total_bytes = managed_payload_size(store, &manifest)?;
    ensure_target_space(&target_root, total_bytes)?;
    let operation_id = request.operation_id.unwrap_or_else(generate_operation_id);
    let operation_lock = store.acquire_operation_owner(&operation_id)?;
    let operation_path = source_root
        .join(OPERATIONS_DIR)
        .join(format!("{}.json", operation_id));
    if operation_path.exists() {
        return Err(StoreError::InvalidOperation(format!(
            "migration operationId 已存在：{}",
            operation_id
        )));
    }
    let mut operation =
        OperationJournal::new_migration(operation_id, source_root.clone(), target_root.clone())?;
    operation.catalog_id = Some(store.catalog().catalog_id.clone());
    operation.catalog_digest = Some(store.catalog().digest()?);
    operation.owner_id = Some(format!("pid-{}", std::process::id()));
    operation.owner_process_id = Some(std::process::id());
    operation.location_config_path = Some(location_config_path.to_string_lossy().into_owned());
    operation.total_bytes = (total_bytes > 0).then_some(total_bytes);
    store.write_operation(&operation)?;
    let mut observer = observer;
    persist_progress(&operation, &source_root, &target_root, None, &mut observer);

    if let Err(error) = execute_migration(
        MigrationExecution {
            store,
            manifest: &manifest,
            operation: &mut operation,
            source_root: &source_root,
            target_root: &target_root,
            location_config_path: &location_config_path,
            resume: false,
        },
        &mut observer,
    ) {
        mark_target_operation_recoverable(
            &target_root,
            &operation.operation_id,
            "migration-failed",
            error.to_string(),
        );
        operation.mark_recoverable("migration-failed", error.to_string());
        let _ = store.write_operation(&operation);
        persist_progress(&operation, &source_root, &target_root, None, &mut observer);
        drop(migration_lock);
        drop(operation_lock);
        return Err(error);
    }
    drop(operation_lock);
    drop(migration_lock);
    Ok(MigrationResult {
        operation_id: operation.operation_id,
        source_root,
        target_root,
        location_config_path,
    })
}

pub(crate) fn resume(
    store: &Store,
    operation_id: &str,
    observer: Option<&mut dyn FnMut(MigrationProgressEvent)>,
) -> StoreResult<MigrationResult> {
    let mut operation = store.read_operation(operation_id)?;
    validate_resumable_migration(&operation)?;
    let source_root = migration_root(&operation, true)?;
    let target_root = migration_root(&operation, false)?;
    if !paths_equal(store.root(), &source_root)? {
        return Err(StoreError::InvalidOperation(
            "resume_migration 必须从 migration 的 sourceRoot 调用".into(),
        ));
    }
    validate_migration_paths(&source_root, &target_root)?;
    let location_config_path = migration_config_path(&operation)?;
    let migration_lock = acquire_migration_lock(&source_root)?;
    let operation_lock = store.acquire_operation_owner(operation_id)?;
    operation = store.read_operation(operation_id)?;
    validate_resumable_migration(&operation)?;
    reject_other_operations_for_resume(store, operation_id)?;
    let manifest = store.read_manifest()?;
    let config_points_to_target = config_points_to_target(&location_config_path, &target_root)?;
    if config_points_to_target && migration_target_is_valid(store, &source_root, &target_root) {
        complete_migration_journals(store, &operation, &source_root, &target_root)?;
        drop(operation_lock);
        drop(migration_lock);
        return Ok(MigrationResult {
            operation_id: operation.operation_id,
            source_root,
            target_root,
            location_config_path,
        });
    }
    if operation.total_bytes.is_none() {
        let total_bytes = managed_payload_size(store, &manifest)?;
        operation.total_bytes = (total_bytes > 0).then_some(total_bytes);
    }

    let mut observer = observer;
    if let Err(error) = execute_migration(
        MigrationExecution {
            store,
            manifest: &manifest,
            operation: &mut operation,
            source_root: &source_root,
            target_root: &target_root,
            location_config_path: &location_config_path,
            resume: true,
        },
        &mut observer,
    ) {
        mark_target_operation_recoverable(
            &target_root,
            &operation.operation_id,
            "migration-resume-failed",
            error.to_string(),
        );
        operation.mark_recoverable("migration-resume-failed", error.to_string());
        let _ = store.write_operation(&operation);
        persist_progress(&operation, &source_root, &target_root, None, &mut observer);
        drop(operation_lock);
        drop(migration_lock);
        return Err(error);
    }
    drop(operation_lock);
    drop(migration_lock);
    Ok(MigrationResult {
        operation_id: operation.operation_id,
        source_root,
        target_root,
        location_config_path,
    })
}

pub(crate) fn cleanup_source(
    store: &Store,
    operation_id: &str,
) -> StoreResult<MigrationCleanupResult> {
    let operation = store.read_operation(operation_id)?;
    validate_completed_migration(&operation)?;
    let source_root = migration_root(&operation, true)?;
    let target_root = migration_root(&operation, false)?;
    validate_migration_paths(&source_root, &target_root)?;
    if !paths_equal(store.root(), &target_root)? {
        return Err(StoreError::InvalidOperation(
            "cleanup_migration_source 必须从 migration 的 targetRoot 调用".into(),
        ));
    }
    let location_config_path = migration_config_path(&operation)?;
    if !config_points_to_target(&location_config_path, &target_root)? {
        return Err(StoreError::InvalidLocation(
            "location config 尚未指向 migration targetRoot，不能清理旧 root".into(),
        ));
    }

    let source_exists = source_root.exists();
    if source_exists {
        let metadata = fs::symlink_metadata(&source_root)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(StoreError::InvalidLocation(format!(
                "migration sourceRoot 不是普通目录：{}",
                source_root.display()
            )));
        }
    }
    let target_lock = acquire_migration_lock(&target_root)?;
    let source_lock = if source_exists {
        Some(acquire_migration_lock(&source_root)?)
    } else {
        None
    };
    reject_operations_for_cleanup(store, operation_id)?;
    let target_manifest = store.read_manifest()?;
    verify_managed_packages(store, &target_manifest)?;

    if source_exists {
        let source_store = Store::open_existing(StoreConfig::new(
            source_root.clone(),
            store.catalog().clone(),
        ))?;
        reject_operations_for_cleanup(&source_store, operation_id)?;
        let source_manifest = source_store.read_manifest()?;
        verify_managed_packages(&source_store, &source_manifest)?;
        verify_cleanup_state(&source_manifest, &target_manifest)?;
    }

    drop(source_lock);
    drop(target_lock);
    if source_exists {
        fs::remove_dir_all(&source_root)?;
    }
    Ok(MigrationCleanupResult {
        operation_id: operation_id.to_owned(),
        source_root,
        target_root,
        removed: source_exists,
    })
}

pub(crate) fn recover_migrations(store: &Store) -> StoreResult<()> {
    for operation in store.list_operations()? {
        if operation.operation_type != OperationType::Migration || operation.is_terminal() {
            continue;
        }
        let Ok(operation_lock) = store.acquire_operation_owner(&operation.operation_id) else {
            continue;
        };
        if store.ensure_operation_compatible(&operation).is_ok() {
            recover_migration(store, &operation)?;
        }
        drop(operation_lock);
    }
    Ok(())
}

fn recover_migration(store: &Store, operation: &OperationJournal) -> StoreResult<()> {
    let source_root = operation
        .source_root
        .as_deref()
        .map(PathBuf::from)
        .ok_or_else(|| StoreError::InvalidOperation("migration 缺少 sourceRoot".into()))?;
    let target_root = operation
        .target_root
        .as_deref()
        .map(PathBuf::from)
        .ok_or_else(|| StoreError::InvalidOperation("migration 缺少 targetRoot".into()))?;
    let migration_lock = acquire_migration_lock(&source_root)?;
    let source_operation_path = source_root
        .join(OPERATIONS_DIR)
        .join(format!("{}.json", operation.operation_id));
    let target_operation_path = target_root
        .join(OPERATIONS_DIR)
        .join(format!("{}.json", operation.operation_id));
    let mut source_operation = read_operation_if_present(&source_operation_path)?;
    let mut target_operation = read_operation_if_present(&target_operation_path)?;
    let config_path = operation
        .location_config_path
        .as_deref()
        .map(PathBuf::from)
        .map(Ok)
        .unwrap_or_else(config_path)?;
    let config_points_to_target = read_config(&config_path)?
        .map(|config| paths_equal(Path::new(&config.root_path), &target_root))
        .transpose()?
        .unwrap_or(false);
    let target_valid = migration_target_is_valid(store, &source_root, &target_root);

    if config_points_to_target && target_valid {
        if target_operation.is_none() {
            target_operation = Some(operation.clone());
        }
        complete_recovered_operation(&mut source_operation)?;
        complete_recovered_operation(&mut target_operation)?;
    } else {
        mark_recoverable_operation(&mut source_operation, "migration-recovery-needed");
        mark_recoverable_operation(&mut target_operation, "migration-recovery-needed");
    }
    if let Some(operation) = source_operation {
        operation.write_atomic(&source_operation_path)?;
    }
    if let Some(operation) = target_operation {
        operation.write_atomic(&target_operation_path)?;
    }
    drop(migration_lock);
    Ok(())
}

fn migration_target_is_valid(store: &Store, source_root: &Path, target_root: &Path) -> bool {
    if !source_root.join(MANIFEST_FILE).is_file() || !target_root.join(MANIFEST_FILE).is_file() {
        return false;
    }
    let source_store = if paths_equal(store.root(), source_root).unwrap_or(false) {
        store.clone()
    } else {
        match Store::open_existing(StoreConfig::new(
            source_root.to_path_buf(),
            store.catalog().clone(),
        )) {
            Ok(store) => store,
            Err(_) => return false,
        }
    };
    let target_store = match Store::open_existing(StoreConfig::new(
        target_root.to_path_buf(),
        store.catalog().clone(),
    )) {
        Ok(store) => store,
        Err(_) => return false,
    };
    let source_manifest = match source_store.read_manifest() {
        Ok(manifest) => manifest,
        Err(_) => return false,
    };
    verify_target_store(&target_store, &source_manifest).is_ok()
}

fn read_operation_if_present(path: &Path) -> StoreResult<Option<OperationJournal>> {
    if path.is_file() {
        Ok(Some(OperationJournal::read(path)?))
    } else {
        Ok(None)
    }
}

fn complete_recovered_operation(operation: &mut Option<OperationJournal>) -> StoreResult<()> {
    let Some(operation) = operation else {
        return Ok(());
    };
    if operation.is_terminal() {
        return Ok(());
    }
    operation.state = OperationState::Committing;
    operation.can_resume = false;
    operation.can_cancel = false;
    operation.transition(OperationState::Completed)
}

fn mark_recoverable_operation(operation: &mut Option<OperationJournal>, code: &str) {
    if let Some(operation) = operation.as_mut() {
        if !operation.is_terminal() {
            operation.mark_recoverable(code, "迁移未完成，需要显式恢复或重新迁移");
        }
    }
}

fn validate_resumable_migration(operation: &OperationJournal) -> StoreResult<()> {
    if operation.operation_type != OperationType::Migration {
        return Err(StoreError::InvalidOperation(
            "只有 migration 操作可以 resume_migration".into(),
        ));
    }
    if operation.state != OperationState::Recoverable || !operation.can_resume {
        return Err(StoreError::InvalidOperation(format!(
            "migration 操作当前不能 resume：{:?}",
            operation.state
        )));
    }
    Ok(())
}

fn validate_completed_migration(operation: &OperationJournal) -> StoreResult<()> {
    if operation.operation_type != OperationType::Migration {
        return Err(StoreError::InvalidOperation(
            "只有 migration 操作可以清理旧 root".into(),
        ));
    }
    if operation.state != OperationState::Completed || operation.can_resume || operation.can_cancel
    {
        return Err(StoreError::InvalidOperation(
            "只有已完成且不可恢复的 migration 才能清理旧 root".into(),
        ));
    }
    Ok(())
}

fn migration_root(operation: &OperationJournal, source: bool) -> StoreResult<PathBuf> {
    let field = if source { "sourceRoot" } else { "targetRoot" };
    let value = if source {
        operation.source_root.as_deref()
    } else {
        operation.target_root.as_deref()
    }
    .ok_or_else(|| StoreError::InvalidOperation(format!("migration 缺少 {}", field)))?;
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        return Err(StoreError::InvalidOperation(format!(
            "migration {} 必须是绝对路径",
            field
        )));
    }
    Ok(path)
}

fn migration_config_path(operation: &OperationJournal) -> StoreResult<PathBuf> {
    let path = operation
        .location_config_path
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or(config_path()?);
    if !path.is_absolute() {
        return Err(StoreError::InvalidLocation(format!(
            "location config 路径必须是绝对路径：{}",
            path.display()
        )));
    }
    Ok(path)
}

fn config_points_to_target(config_path: &Path, target_root: &Path) -> StoreResult<bool> {
    Ok(read_config(config_path)?
        .map(|config| paths_equal(Path::new(&config.root_path), target_root))
        .transpose()?
        .unwrap_or(false))
}

fn complete_migration_journals(
    store: &Store,
    operation: &OperationJournal,
    source_root: &Path,
    target_root: &Path,
) -> StoreResult<()> {
    let source_path = store.operation_path(&operation.operation_id)?;
    let mut source_operation = store.read_operation(&operation.operation_id)?;
    if source_operation.operation_type != OperationType::Migration {
        return Err(StoreError::InvalidOperation(
            "source operation 不是 migration".into(),
        ));
    }
    let target_path = target_root
        .join(OPERATIONS_DIR)
        .join(format!("{}.json", operation.operation_id));
    let mut target_operation =
        read_operation_if_present(&target_path)?.unwrap_or_else(|| source_operation.clone());
    ensure_migration_operation_matches(&target_operation, &source_operation)?;
    ensure_migration_operation_roots(&source_operation, source_root, target_root)?;
    ensure_migration_operation_roots(&target_operation, source_root, target_root)?;
    source_operation = completed_operation(source_operation)?;
    target_operation = completed_operation(target_operation)?;
    source_operation.write_atomic(source_path)?;
    target_operation.write_atomic(target_path)?;
    Ok(())
}

fn completed_operation(mut operation: OperationJournal) -> StoreResult<OperationJournal> {
    if operation.is_terminal() {
        return Ok(operation);
    }
    operation.state = OperationState::Committing;
    operation.can_resume = false;
    operation.can_cancel = false;
    operation.transition(OperationState::Completed)?;
    Ok(operation)
}

fn ensure_migration_operation_matches(
    actual: &OperationJournal,
    expected: &OperationJournal,
) -> StoreResult<()> {
    if actual.operation_id != expected.operation_id
        || actual.operation_type != OperationType::Migration
        || actual.source_root != expected.source_root
        || actual.target_root != expected.target_root
    {
        return Err(StoreError::InvalidOperation(
            "target operation 与 source migration 不匹配".into(),
        ));
    }
    Ok(())
}

fn ensure_migration_operation_roots(
    operation: &OperationJournal,
    source_root: &Path,
    target_root: &Path,
) -> StoreResult<()> {
    let actual_source = migration_root(operation, true)?;
    let actual_target = migration_root(operation, false)?;
    if !paths_equal(&actual_source, source_root)? || !paths_equal(&actual_target, target_root)? {
        return Err(StoreError::InvalidOperation(
            "migration operation 的 sourceRoot 或 targetRoot 不匹配".into(),
        ));
    }
    Ok(())
}

fn persist_migration_operation(
    store: &Store,
    target_root: &Path,
    operation: &OperationJournal,
) -> StoreResult<()> {
    store.write_operation(operation)?;
    operation.write_atomic(
        target_root
            .join(OPERATIONS_DIR)
            .join(format!("{}.json", operation.operation_id)),
    )?;
    Ok(())
}

fn persist_migration_operation_after_cutover(
    source_root: &Path,
    target_root: &Path,
    operation: &OperationJournal,
) -> StoreResult<()> {
    let operation_file_name = format!("{}.json", operation.operation_id);
    operation.write_atomic(source_root.join(OPERATIONS_DIR).join(&operation_file_name))?;
    operation.write_atomic(target_root.join(OPERATIONS_DIR).join(operation_file_name))?;
    Ok(())
}

fn reject_other_operations_for_resume(store: &Store, operation_id: &str) -> StoreResult<()> {
    for operation in store.list_operations()? {
        if operation.operation_id == operation_id {
            continue;
        }
        if !operation.is_terminal() {
            return Err(StoreError::InvalidOperation(format!(
                "存在其他未完成操作，不能恢复迁移：{}",
                operation.operation_id
            )));
        }
    }
    if has_active_managed_leases_if_present(store)? {
        return Err(StoreError::InvalidOperation(
            "存在活动租约，不能恢复 Store 根目录迁移".into(),
        ));
    }
    Ok(())
}

fn reject_operations_for_cleanup(store: &Store, operation_id: &str) -> StoreResult<()> {
    for operation in store.list_operations()? {
        if !operation.is_terminal() {
            return Err(StoreError::InvalidOperation(format!(
                "存在未完成操作，不能清理迁移 root：{}",
                operation.operation_id
            )));
        }
        if operation.operation_id == operation_id
            && (operation.operation_type != OperationType::Migration
                || operation.state != OperationState::Completed)
        {
            return Err(StoreError::InvalidOperation(
                "迁移清理 operation 状态无效".into(),
            ));
        }
    }
    if has_active_managed_leases_if_present(store)? {
        return Err(StoreError::InvalidOperation(
            "存在活动租约，不能清理迁移 root".into(),
        ));
    }
    Ok(())
}

fn has_active_managed_leases_if_present(store: &Store) -> StoreResult<bool> {
    if store.root().join(LEASES_DIR).is_dir() {
        crate::lifecycle::has_active_managed_leases(store)
    } else {
        Ok(false)
    }
}

struct MigrationExecution<'a> {
    store: &'a Store,
    manifest: &'a StoreManifest,
    operation: &'a mut OperationJournal,
    source_root: &'a Path,
    target_root: &'a Path,
    location_config_path: &'a Path,
    resume: bool,
}

fn execute_migration(
    context: MigrationExecution<'_>,
    observer: &mut Option<&mut dyn FnMut(MigrationProgressEvent)>,
) -> StoreResult<()> {
    let MigrationExecution {
        store,
        manifest,
        operation,
        source_root,
        target_root,
        location_config_path,
        resume,
    } = context;
    if resume {
        prepare_resume_target_root(target_root, operation, manifest)?;
    } else {
        prepare_target_root(target_root)?;
    }
    persist_migration_operation(store, target_root, operation)?;
    operation.transition(OperationState::Preparing)?;
    persist_migration_operation(store, target_root, operation)?;
    persist_progress(operation, source_root, target_root, None, observer);
    let target_operations = target_root.join(OPERATIONS_DIR);
    fs::create_dir_all(&target_operations)?;
    operation.transition(OperationState::Extracting)?;
    persist_migration_operation(store, target_root, operation)?;
    persist_progress(
        operation,
        source_root,
        target_root,
        Some(target_root),
        observer,
    );
    copy_managed_packages(store, manifest, target_root, operation, resume, observer)?;
    write_manifest_copy(target_root, manifest)?;
    operation.transition(OperationState::VerifyingPayload)?;
    persist_migration_operation(store, target_root, operation)?;
    let target_store = Store::open_existing(StoreConfig::new(
        target_root.to_path_buf(),
        store.catalog().clone(),
    ))?;
    verify_target_store(&target_store, manifest)?;
    persist_progress(
        operation,
        source_root,
        target_root,
        Some(&target_store.manifest_path()),
        observer,
    );
    operation.transition(OperationState::Committing)?;
    persist_migration_operation(store, target_root, operation)?;
    persist_progress(
        operation,
        source_root,
        target_root,
        Some(location_config_path),
        observer,
    );
    // Serialize the config cutover with every new task/lease entry point and
    // recheck active operations under the same lock.
    let location_lock = crate::location::acquire_location_lock(location_config_path)?;
    reject_active_operations_except(store, &operation.operation_id)?;
    write_config(
        location_config_path,
        &LocationConfig::new(target_root.to_string_lossy()),
    )?;
    drop(location_lock);
    operation.transition(OperationState::Completed)?;
    // The location cutover makes the source Store handle stale by design. Write
    // both journals by their already validated absolute roots instead of
    // calling Store::write_operation, which intentionally rejects stale roots.
    persist_migration_operation_after_cutover(source_root, target_root, operation)?;
    persist_progress(
        operation,
        source_root,
        target_root,
        Some(target_root),
        observer,
    );
    Ok(())
}

fn copy_managed_packages(
    store: &Store,
    manifest: &crate::manifest::StoreManifest,
    target_root: &Path,
    operation: &mut OperationJournal,
    resume: bool,
    observer: &mut Option<&mut dyn FnMut(MigrationProgressEvent)>,
) -> StoreResult<()> {
    let mut copied_packages = HashSet::new();
    let mut processed = 0_u64;
    for entry in &manifest.entries {
        if entry.installation != InstallationKind::Managed {
            continue;
        }
        let package_id = entry.package_id.as_deref().ok_or_else(|| {
            StoreError::InvalidInstall(format!(
                "managed entry 缺少 packageId：{}",
                entry.component_id
            ))
        })?;
        validate_identity_hash(package_id)?;
        let source_package = store
            .root()
            .join(PACKAGES_DIR)
            .join(&entry.component_id)
            .join(package_id);
        if !source_package.is_dir() {
            return Err(StoreError::PathNotFound(source_package));
        }
        let key = format!("{}:{}", entry.component_id, package_id);
        if !copied_packages.insert(key) {
            continue;
        }
        let target_package = target_root
            .join(PACKAGES_DIR)
            .join(&entry.component_id)
            .join(package_id);
        if resume && target_package.exists() {
            remove_resume_package(&target_package)?;
        }
        copy_tree(&source_package, &target_package)?;
        processed = processed.saturating_add(directory_size(&source_package)?);
        operation.processed_bytes = Some(processed.min(operation.total_bytes.unwrap_or(processed)));
        persist_progress(
            operation,
            store.root(),
            target_root,
            Some(&target_package),
            observer,
        );
    }
    Ok(())
}

fn verify_target_store(
    target_store: &Store,
    source_manifest: &crate::manifest::StoreManifest,
) -> StoreResult<()> {
    let target_manifest = target_store.read_manifest()?;
    if target_manifest != *source_manifest {
        return Err(StoreError::InvalidManifest(
            "迁移后的 manifest 与 source 不一致".into(),
        ));
    }
    verify_managed_packages(target_store, &target_manifest)
}

fn verify_cleanup_state(
    source_manifest: &StoreManifest,
    target_manifest: &StoreManifest,
) -> StoreResult<()> {
    for source_entry in source_manifest
        .entries
        .iter()
        .filter(|entry| entry.installation == InstallationKind::Managed)
    {
        let matches = target_manifest.entries.iter().any(|target_entry| {
            target_entry.installation == InstallationKind::Managed
                && target_entry.component_id == source_entry.component_id
                && target_entry.version == source_entry.version
                && target_entry.variant == source_entry.variant
                && target_entry.artifact_sha256 == source_entry.artifact_sha256
                && target_entry.file_manifest_sha256 == source_entry.file_manifest_sha256
                && target_entry.distribution_sha256 == source_entry.distribution_sha256
                && target_entry.installed_size_bytes == source_entry.installed_size_bytes
                && target_entry.package_id == source_entry.package_id
                && target_entry.relative_path == source_entry.relative_path
        });
        if !matches {
            return Err(StoreError::InvalidManifest(format!(
                "迁移后的 target 缺少 source managed entry：{}",
                StoreManifest::key(source_entry)
            )));
        }
    }
    Ok(())
}

fn verify_managed_packages(
    target_store: &Store,
    target_manifest: &StoreManifest,
) -> StoreResult<()> {
    for entry in &target_manifest.entries {
        if entry.installation != InstallationKind::Managed {
            continue;
        }
        let component = target_store.component(&ComponentRef {
            component_id: entry.component_id.clone(),
            version: entry.version.clone(),
            variant: entry.variant.clone(),
        })?;
        let path = target_store.entry_path(entry)?;
        if assess_component(component, &path)?.status != AssessmentStatus::Verified {
            return Err(StoreError::InvalidInstall(format!(
                "迁移后的 managed package 校验失败：{}",
                path.display()
            )));
        }
    }
    Ok(())
}

fn prepare_target_root(target_root: &Path) -> StoreResult<()> {
    preflight_target_root(target_root)?;
    if !target_root.exists() {
        fs::create_dir_all(target_root)?;
    }
    for directory in [
        PACKAGES_DIR,
        STAGING_DIR,
        OPERATIONS_DIR,
        LOCKS_DIR,
        LEASES_DIR,
    ] {
        fs::create_dir_all(target_root.join(directory))?;
    }
    Ok(())
}

fn prepare_resume_target_root(
    target_root: &Path,
    operation: &OperationJournal,
    source_manifest: &StoreManifest,
) -> StoreResult<()> {
    if target_root.exists() && !target_root.is_dir() {
        return Err(StoreError::InvalidLocation(format!(
            "迁移恢复目标必须是目录：{}",
            target_root.display()
        )));
    }
    if !target_root.exists() {
        fs::create_dir_all(target_root)?;
    }
    let allowed = [
        PACKAGES_DIR,
        STAGING_DIR,
        OPERATIONS_DIR,
        LOCKS_DIR,
        LEASES_DIR,
        MANIFEST_FILE,
        "store-manifest.json.part",
    ];
    for entry in fs::read_dir(target_root)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !allowed.iter().any(|allowed_name| *allowed_name == name) {
            return Err(StoreError::InvalidLocation(format!(
                "迁移恢复目标包含未知内容：{}",
                entry.path().display()
            )));
        }
    }
    for directory in [
        PACKAGES_DIR,
        STAGING_DIR,
        OPERATIONS_DIR,
        LOCKS_DIR,
        LEASES_DIR,
    ] {
        fs::create_dir_all(target_root.join(directory))?;
    }
    if target_root.join(MANIFEST_FILE).is_file() {
        let existing: StoreManifest =
            serde_json::from_slice(&fs::read(target_root.join(MANIFEST_FILE))?)?;
        existing.validate()?;
        if existing != *source_manifest {
            return Err(StoreError::InvalidLocation(
                "迁移恢复目标已有不匹配的 store manifest".into(),
            ));
        }
    }
    let operation_path = target_root
        .join(OPERATIONS_DIR)
        .join(format!("{}.json", operation.operation_id));
    let partial_operation_path = operation_path.with_extension("json.part");
    if partial_operation_path.exists() {
        fs::remove_file(partial_operation_path)?;
    }
    for entry in fs::read_dir(target_root.join(OPERATIONS_DIR))? {
        let entry = entry?;
        let path = entry.path();
        if path == operation_path {
            let existing = OperationJournal::read(&path)?;
            ensure_migration_operation_matches(&existing, operation)?;
        } else {
            return Err(StoreError::InvalidLocation(format!(
                "迁移恢复目标包含其他 operation：{}",
                path.display()
            )));
        }
    }
    reject_non_empty_directory(&target_root.join(STAGING_DIR), STAGING_DIR)?;
    reject_non_empty_directory(&target_root.join(LEASES_DIR), LEASES_DIR)?;
    validate_resume_packages(target_root.join(PACKAGES_DIR), source_manifest)?;
    Ok(())
}

fn validate_resume_packages(
    packages_root: PathBuf,
    source_manifest: &StoreManifest,
) -> StoreResult<()> {
    let expected_components = source_manifest
        .entries
        .iter()
        .filter(|entry| entry.installation == InstallationKind::Managed)
        .map(|entry| entry.component_id.clone())
        .collect::<HashSet<_>>();
    let expected = source_manifest
        .entries
        .iter()
        .filter(|entry| entry.installation == InstallationKind::Managed)
        .filter_map(|entry| {
            entry
                .package_id
                .as_ref()
                .map(|package_id| format!("{}/{}", entry.component_id, package_id))
        })
        .collect::<HashSet<_>>();
    for component_entry in fs::read_dir(&packages_root)? {
        let component_entry = component_entry?;
        let metadata = fs::symlink_metadata(component_entry.path())?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(StoreError::InvalidLocation(format!(
                "迁移恢复 packages 包含不支持的项：{}",
                component_entry.path().display()
            )));
        }
        let component_name = component_entry.file_name().to_string_lossy().into_owned();
        if !expected_components.contains(&component_name) {
            return Err(StoreError::InvalidLocation(format!(
                "迁移恢复目标包含未知 component package 目录：{}",
                component_entry.path().display()
            )));
        }
        for package_entry in fs::read_dir(component_entry.path())? {
            let package_entry = package_entry?;
            let metadata = fs::symlink_metadata(package_entry.path())?;
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(StoreError::InvalidLocation(format!(
                    "迁移恢复 package 包含不支持的项：{}",
                    package_entry.path().display()
                )));
            }
            let key = format!(
                "{}/{}",
                component_entry.file_name().to_string_lossy(),
                package_entry.file_name().to_string_lossy()
            );
            if !expected.contains(&key) {
                return Err(StoreError::InvalidLocation(format!(
                    "迁移恢复目标包含未知 package：{}",
                    package_entry.path().display()
                )));
            }
        }
    }
    Ok(())
}

fn reject_non_empty_directory(path: &Path, name: &str) -> StoreResult<()> {
    if let Some(entry) = fs::read_dir(path)?.next() {
        return Err(StoreError::InvalidLocation(format!(
            "迁移恢复目标 {} 目录必须为空：{}",
            name,
            entry?.path().display()
        )));
    }
    Ok(())
}

fn remove_resume_package(path: &Path) -> StoreResult<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(StoreError::InvalidLocation(format!(
            "迁移恢复 package 不是普通目录：{}",
            path.display()
        )));
    }
    fs::remove_dir_all(path)?;
    Ok(())
}

fn preflight_target_root(target_root: &Path) -> StoreResult<()> {
    if target_root.exists() {
        if !target_root.is_dir() {
            return Err(StoreError::InvalidLocation(format!(
                "迁移目标必须是目录：{}",
                target_root.display()
            )));
        }
        let mut entries = fs::read_dir(target_root)?;
        if entries.next().is_some() {
            return Err(StoreError::InvalidLocation(format!(
                "迁移目标目录必须不存在或为空：{}",
                target_root.display()
            )));
        }
    }
    Ok(())
}

fn ensure_target_space(target_root: &Path, required_bytes: u64) -> StoreResult<()> {
    if required_bytes == 0 {
        return Ok(());
    }
    let mut probe = target_root;
    while !probe.exists() {
        probe = probe.parent().ok_or_else(|| {
            StoreError::InvalidLocation(format!(
                "无法检查迁移目标可用空间：{}",
                target_root.display()
            ))
        })?;
    }
    let available_bytes = fs2::available_space(probe)?;
    if available_bytes < required_bytes {
        return Err(StoreError::InvalidLocation(format!(
            "迁移目标可用空间不足：需要 {} 字节，可用 {} 字节",
            required_bytes, available_bytes
        )));
    }
    Ok(())
}

fn validate_migration_paths(source_root: &Path, target_root: &Path) -> StoreResult<()> {
    if !source_root.is_absolute() || !target_root.is_absolute() {
        return Err(StoreError::InvalidLocation(
            "sourceRoot 和 targetRoot 必须是绝对路径".into(),
        ));
    }
    let source = comparable_path(source_root)?;
    let target = comparable_path(target_root)?;
    if source == target || is_within(&source, &target) || is_within(&target, &source) {
        return Err(StoreError::InvalidLocation(
            "迁移 sourceRoot 和 targetRoot 不能互相包含".into(),
        ));
    }
    Ok(())
}

fn comparable_path(path: &Path) -> StoreResult<PathBuf> {
    if path.exists() {
        return Ok(path.canonicalize()?);
    }
    let parent = path.parent().ok_or_else(|| {
        StoreError::InvalidLocation(format!("无法确定路径父目录：{}", path.display()))
    })?;
    let parent = if parent.exists() {
        parent.canonicalize()?
    } else {
        parent.to_path_buf()
    };
    Ok(parent.join(
        path.file_name().ok_or_else(|| {
            StoreError::InvalidLocation(format!("路径名称为空：{}", path.display()))
        })?,
    ))
}

fn paths_equal(left: &Path, right: &Path) -> StoreResult<bool> {
    Ok(comparable_path(left)? == comparable_path(right)?)
}

fn is_within(child: &Path, parent: &Path) -> bool {
    let child = child.to_string_lossy().to_ascii_lowercase();
    let parent = parent.to_string_lossy().to_ascii_lowercase();
    child == parent
        || child
            .strip_prefix(&parent)
            .is_some_and(|suffix| suffix.starts_with(['\\', '/']))
}

fn reject_active_operations(store: &Store) -> StoreResult<()> {
    reject_active_operations_except(store, "")
}

fn reject_active_operations_except(store: &Store, ignored_operation_id: &str) -> StoreResult<()> {
    for operation in store.list_operations()? {
        if operation.operation_id == ignored_operation_id {
            continue;
        }
        if !operation.is_terminal() && operation.state != OperationState::Recoverable {
            return Err(StoreError::InvalidOperation(format!(
                "存在未完成操作，不能迁移：{}",
                operation.operation_id
            )));
        }
    }
    if crate::lifecycle::has_active_managed_leases(store)? {
        return Err(StoreError::InvalidOperation(
            "存在活动租约，不能迁移 Store 根目录".into(),
        ));
    }
    Ok(())
}

fn mark_target_operation_recoverable(
    target_root: &Path,
    operation_id: &str,
    error_code: &str,
    error_message: String,
) {
    let operation_path = target_root
        .join(OPERATIONS_DIR)
        .join(format!("{}.json", operation_id));
    let Ok(mut operation) = read_operation_if_present(&operation_path) else {
        return;
    };
    let Some(operation) = operation.as_mut() else {
        return;
    };
    if operation.is_terminal() {
        return;
    }
    operation.mark_recoverable(error_code, error_message);
    let _ = operation.write_atomic(operation_path);
}

fn acquire_migration_lock(source_root: &Path) -> StoreResult<File> {
    let lock_path = source_root.join(LOCKS_DIR).join(MIGRATION_LOCK_FILE);
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)?;
    lock.lock_exclusive()?;
    Ok(lock)
}

fn managed_payload_size(
    store: &Store,
    manifest: &crate::manifest::StoreManifest,
) -> StoreResult<u64> {
    let mut total = 0_u64;
    let mut seen = HashSet::new();
    for entry in &manifest.entries {
        if entry.installation != InstallationKind::Managed {
            continue;
        }
        let package_id = entry
            .package_id
            .as_deref()
            .ok_or_else(|| StoreError::InvalidInstall("managed entry 缺少 packageId".into()))?;
        if seen.insert(format!("{}:{}", entry.component_id, package_id)) {
            total = total.saturating_add(directory_size(
                &store
                    .root()
                    .join(PACKAGES_DIR)
                    .join(&entry.component_id)
                    .join(package_id),
            )?);
        }
    }
    Ok(total)
}

fn directory_size(path: &Path) -> StoreResult<u64> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Err(StoreError::InvalidInstall(format!(
            "package 不能包含符号链接：{}",
            path.display()
        )));
    }
    if metadata.is_file() {
        return Ok(metadata.len());
    }
    let mut total = 0_u64;
    for entry in fs::read_dir(path)? {
        total = total.saturating_add(directory_size(&entry?.path())?);
    }
    Ok(total)
}

fn copy_tree(source: &Path, target: &Path) -> StoreResult<()> {
    let metadata = fs::symlink_metadata(source)?;
    if metadata.file_type().is_symlink() {
        return Err(StoreError::InvalidInstall(format!(
            "不能迁移符号链接：{}",
            source.display()
        )));
    }
    if metadata.is_dir() {
        fs::create_dir_all(target)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_tree(&entry.path(), &target.join(entry.file_name()))?;
        }
    } else if metadata.is_file() {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(source, target)?;
    } else {
        return Err(StoreError::InvalidInstall(format!(
            "不能迁移特殊文件：{}",
            source.display()
        )));
    }
    Ok(())
}

fn write_manifest_copy(
    target_root: &Path,
    manifest: &crate::manifest::StoreManifest,
) -> StoreResult<()> {
    write_json_atomic(&target_root.join(MANIFEST_FILE), manifest)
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

fn persist_progress(
    operation: &OperationJournal,
    source_root: &Path,
    target_root: &Path,
    current_path: Option<&Path>,
    observer: &mut Option<&mut dyn FnMut(MigrationProgressEvent)>,
) {
    let Some(observer) = observer.as_deref_mut() else {
        return;
    };
    observer(MigrationProgressEvent {
        operation_id: operation.operation_id.clone(),
        state: operation.state,
        source_root: source_root.to_string_lossy().into_owned(),
        target_root: target_root.to_string_lossy().into_owned(),
        processed_bytes: operation.processed_bytes,
        total_bytes: operation.total_bytes,
        current_path: current_path.map(|path| path.to_string_lossy().into_owned()),
        error_code: operation.error_code.clone(),
        error_message: operation.error_message.clone(),
        can_resume: operation.can_resume,
        can_cancel: operation.can_cancel,
    });
}

fn validate_identity_hash(value: &str) -> StoreResult<()> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(StoreError::InvalidInstall(format!(
            "packageId 不是 SHA-256：{}",
            value
        )));
    }
    Ok(())
}

fn generate_operation_id() -> String {
    let counter = OPERATION_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("migration-{}-{}", now_ms(), counter)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}
