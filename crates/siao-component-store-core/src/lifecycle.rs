use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use fs2::FileExt;

use crate::{
    catalog::{
        ComponentRef, ComponentRequirement, validate_consumer_id, validate_identifier,
        validate_sha256,
    },
    error::{StoreError, StoreResult},
    install::component_identity_hash,
    lease::{Lease, RemoveResult, invalid_lease, read as read_lease, validate_component_ref},
    manifest::{InstallationKind, ManifestEntry},
    store::{
        AssessmentStatus, LeasedComponent, PACKAGES_DIR, ResolveRequest, Store, add_consumer,
        assess_component,
    },
};

const LEASES_DIR: &str = "leases";
const LEASE_LOCK_FILE: &str = "leases.lock";
const IDENTITY_LOCK_PREFIX: &str = "identity-";
const IDENTITY_LOCK_SUFFIX: &str = ".lock";

static LEASE_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
struct LeaseTarget {
    entry: ManifestEntry,
}

pub(crate) fn resolve_and_acquire(
    store: &Store,
    request: ResolveRequest,
) -> StoreResult<LeasedComponent> {
    validate_consumer_id(&request.consumer_id)?;
    validate_requirement(&request.requirement)?;
    if request.ttl_ms == 0 {
        return Err(StoreError::InvalidLease("ttlMs 必须大于 0".into()));
    }
    let component_ref = request.requirement.component_ref();
    let component = store.component(&component_ref)?.clone();
    for capability in &request.requirement.capabilities {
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
    let identity_hash = component.identity_hash()?;
    let identity_lock = acquire_identity_lock(store, &identity_hash)?;
    let lease_lock = acquire_lease_lock(store)?;
    let (entry, consumer_added) = store.with_manifest(|manifest| {
        let mut candidates = Vec::new();
        for (index, entry) in manifest
            .entries
            .iter_mut()
            .enumerate()
            .filter(|(_, entry)| {
                entry.component_id == component_ref.component_id
                    && entry.version == component_ref.version
                    && entry.variant == component_ref.variant
            })
        {
            let path = store.entry_path(entry)?;
            let assessment = assess_component(&component, &path)?;
            entry.verification_status = assessment.status.clone().into();
            entry.last_verified_at_ms = Some(now_ms());
            if assessment.status == AssessmentStatus::Verified {
                candidates.push((index, entry.clone()));
            }
        }
        let pick = choose_source(&candidates, &request.consumer_id)?;
        let Some((selected_index, selected)) = pick else {
            return Err(StoreError::ComponentUnavailable(format!(
                "{} 没有可用的 verified component",
                component.component_key()
            )));
        };
        let consumer_added = !manifest.entries[selected_index]
            .consumers
            .iter()
            .any(|consumer| consumer == &request.consumer_id);
        for (index, entry) in manifest
            .entries
            .iter_mut()
            .enumerate()
            .filter(|(_, entry)| {
                entry.component_id == component_ref.component_id
                    && entry.version == component_ref.version
                    && entry.variant == component_ref.variant
            })
        {
            if index != selected_index {
                entry
                    .consumers
                    .retain(|consumer| consumer != &request.consumer_id);
            }
        }
        add_consumer(
            &mut manifest.entries[selected_index].consumers,
            &request.consumer_id,
        );
        Ok((selected, consumer_added))
    })?;
    let lease = Lease::new(
        next_lease_id(store)?,
        request.consumer_id.clone(),
        component_ref.clone(),
        &entry,
        request.ttl_ms,
        now_ms(),
    )?;
    let lease_path = lease_path(store, &lease.lease_id)?;
    if let Err(error) = lease.write_atomic(&lease_path) {
        if consumer_added {
            let _ = store.with_manifest(|manifest| {
                if let Some(entry) = manifest
                    .entries
                    .iter_mut()
                    .find(|candidate| lease.matches_entry(candidate))
                {
                    entry
                        .consumers
                        .retain(|consumer| consumer != &request.consumer_id);
                }
                Ok(())
            });
        }
        drop(lease_lock);
        drop(identity_lock);
        return Err(error);
    }
    let resolved = store.resolved_entry_for(&component_ref, &entry)?;
    drop(lease_lock);
    drop(identity_lock);
    Ok(LeasedComponent {
        component_id: resolved.component_id,
        version: resolved.version,
        variant: resolved.variant,
        identity_hash,
        root_path: resolved.root_path,
        entrypoints: resolved.entrypoints,
        lease,
    })
}

fn validate_requirement(requirement: &ComponentRequirement) -> StoreResult<()> {
    if requirement.component_id.trim().is_empty() || requirement.version.trim().is_empty() {
        return Err(StoreError::InvalidComponentReference(
            "component requirement 缺少 componentId 或 version".into(),
        ));
    }
    if requirement.variant.is_empty() {
        return Err(StoreError::InvalidComponentReference(
            "component requirement 缺少 variant".into(),
        ));
    }
    Ok(())
}

fn choose_source(
    candidates: &[(usize, ManifestEntry)],
    consumer_id: &str,
) -> StoreResult<Option<(usize, ManifestEntry)>> {
    let bound_managed = candidates
        .iter()
        .filter(|(_, entry)| {
            entry.installation == InstallationKind::Managed
                && entry
                    .consumers
                    .iter()
                    .any(|consumer| consumer == consumer_id)
        })
        .cloned()
        .collect::<Vec<_>>();
    if bound_managed.len() > 1 {
        return Err(StoreError::AmbiguousSource(
            "consumer 绑定了多个 managed 来源".into(),
        ));
    }
    if let Some(candidate) = bound_managed.into_iter().next() {
        return Ok(Some(candidate));
    }
    let bound_external = candidates
        .iter()
        .filter(|(_, entry)| {
            entry.installation == InstallationKind::External
                && entry
                    .consumers
                    .iter()
                    .any(|consumer| consumer == consumer_id)
        })
        .cloned()
        .collect::<Vec<_>>();
    if bound_external.len() > 1 {
        return Err(StoreError::AmbiguousSource(
            "consumer 绑定了多个 external 来源".into(),
        ));
    }
    if let Some(candidate) = bound_external.into_iter().next() {
        return Ok(Some(candidate));
    }
    let managed = candidates
        .iter()
        .filter(|(_, entry)| entry.installation == InstallationKind::Managed)
        .cloned()
        .collect::<Vec<_>>();
    if managed.len() > 1 {
        return Err(StoreError::AmbiguousSource(
            "存在多个未绑定 managed 来源".into(),
        ));
    }
    Ok(managed.into_iter().next())
}

pub(crate) fn acquire(
    store: &Store,
    consumer_id: &str,
    component_ref: &ComponentRef,
    ttl_ms: u64,
) -> StoreResult<Lease> {
    validate_consumer_id(consumer_id)?;
    validate_component_ref(component_ref).map_err(invalid_lease)?;
    if ttl_ms == 0 {
        return Err(StoreError::InvalidLease("ttlMs 必须大于 0".into()));
    }
    let component = store.component(component_ref)?.clone();
    let identity_hash = component_identity_hash(&component)?;
    let identity_lock = acquire_identity_lock(store, &identity_hash)?;
    let lease_lock = acquire_lease_lock(store)?;
    let (target, consumer_added) = store.with_manifest(|manifest| {
        let mut target = None;
        let mut consumer_added = false;
        for entry in manifest.entries.iter_mut().filter(|entry| {
            entry.component_id == component_ref.component_id
                && entry.version == component_ref.version
                && entry.variant == component_ref.variant
        }) {
            let path = store.entry_path(entry)?;
            let assessment = assess_component(&component, &path)?;
            entry.verification_status = assessment.status.clone().into();
            entry.last_verified_at_ms = Some(now_ms());
            if assessment.status != AssessmentStatus::Verified || target.is_some() {
                continue;
            }
            if entry.installation == InstallationKind::Managed && entry.package_id.is_none() {
                return Err(StoreError::InvalidManifest(
                    "managed entry 缺少 packageId，不能创建租约".into(),
                ));
            }
            consumer_added = !entry.consumers.iter().any(|item| item == consumer_id);
            add_consumer(&mut entry.consumers, consumer_id);
            target = Some(LeaseTarget {
                entry: entry.clone(),
            });
        }
        let target = target.ok_or_else(|| {
            StoreError::ComponentUnavailable(format!(
                "{} 没有可用的 verified component",
                component.component_key()
            ))
        })?;
        Ok((target, consumer_added))
    })?;

    let lease = Lease::new(
        next_lease_id(store)?,
        consumer_id.to_owned(),
        component_ref.clone(),
        &target.entry,
        ttl_ms,
        now_ms(),
    )?;
    let lease_path = lease_path(store, &lease.lease_id)?;
    if let Err(error) = lease.write_atomic(&lease_path) {
        if consumer_added {
            let _ = store.with_manifest(|manifest| {
                if let Some(entry) = manifest
                    .entries
                    .iter_mut()
                    .find(|entry| lease.matches_entry(entry))
                {
                    entry.consumers.retain(|item| item != consumer_id);
                }
                Ok(())
            });
        }
        drop(lease_lock);
        drop(identity_lock);
        return Err(error);
    }
    drop(lease_lock);
    drop(identity_lock);
    Ok(lease)
}

pub(crate) fn heartbeat(store: &Store, lease_id: &str) -> StoreResult<Lease> {
    let lease_lock = acquire_lease_lock(store)?;
    let path = lease_path(store, lease_id)?;
    let mut lease = read_lease(&path)?;
    let now = now_ms();
    if !lease.is_active_at(now) {
        remove_lease_file(&path)?;
        drop(lease_lock);
        return Err(StoreError::InvalidLease(format!(
            "租约已过期：{}",
            lease_id
        )));
    }
    lease.last_heartbeat_at_ms = now;
    lease.expires_at_ms = now.saturating_add(lease.ttl_ms);
    lease.validate()?;
    lease.write_atomic(path)?;
    drop(lease_lock);
    Ok(lease)
}

pub(crate) fn release(store: &Store, lease_id: &str) -> StoreResult<()> {
    let lease_lock = acquire_lease_lock(store)?;
    let path = lease_path(store, lease_id)?;
    if path.is_file() {
        remove_lease_file(&path)?;
    }
    drop(lease_lock);
    Ok(())
}

pub(crate) fn release_consumer(
    store: &Store,
    consumer_id: &str,
    component_ref: &ComponentRef,
) -> StoreResult<usize> {
    validate_consumer_id(consumer_id)?;
    validate_component_ref(component_ref).map_err(invalid_lease)?;
    let component = store.component(component_ref)?.clone();
    let identity_lock = acquire_identity_lock(store, &component_identity_hash(&component)?)?;
    let lease_lock = acquire_lease_lock(store)?;
    let removed = store.with_manifest(|manifest| {
        let mut removed = 0;
        for entry in manifest.entries.iter_mut().filter(|entry| {
            entry.component_id == component_ref.component_id
                && entry.version == component_ref.version
                && entry.variant == component_ref.variant
        }) {
            let before = entry.consumers.len();
            entry.consumers.retain(|item| item != consumer_id);
            if entry.consumers.len() != before {
                removed += before - entry.consumers.len();
            }
        }
        Ok(removed)
    })?;
    drop(lease_lock);
    drop(identity_lock);
    Ok(removed)
}

pub(crate) fn list_leases(store: &Store) -> StoreResult<Vec<Lease>> {
    let lease_lock = acquire_lease_lock(store)?;
    let mut reaped = Vec::new();
    reap_expired_leases_unlocked(store, now_ms(), &mut reaped)?;
    let leases = read_leases_unlocked(store)?;
    drop(lease_lock);
    Ok(leases)
}

pub(crate) fn reap_expired_leases(store: &Store) -> StoreResult<Vec<String>> {
    let lease_lock = acquire_lease_lock(store)?;
    let mut reaped = Vec::new();
    reap_expired_leases_unlocked(store, now_ms(), &mut reaped)?;
    drop(lease_lock);
    Ok(reaped)
}

pub(crate) fn has_active_managed_leases(store: &Store) -> StoreResult<bool> {
    let leases = list_leases(store)?;
    Ok(leases
        .iter()
        .any(|lease| lease.installation == InstallationKind::Managed))
}

pub(crate) fn remove_if_unused(
    store: &Store,
    component_ref: &ComponentRef,
) -> StoreResult<RemoveResult> {
    validate_component_ref(component_ref).map_err(invalid_lease)?;
    let component = store.component(component_ref)?.clone();
    let identity_lock = acquire_identity_lock(store, &component_identity_hash(&component)?)?;
    let lease_lock = acquire_lease_lock(store)?;
    let mut reaped_lease_ids = Vec::new();
    reap_expired_leases_unlocked(store, now_ms(), &mut reaped_lease_ids)?;
    let active_leases = read_leases_unlocked(store)?;
    let mut managed_packages = Vec::new();
    let mut external_paths = Vec::new();
    store.with_manifest(|manifest| {
        let matching = manifest
            .entries
            .iter()
            .filter(|entry| entry_matches_component(entry, component_ref))
            .cloned()
            .collect::<Vec<_>>();
        if matching.is_empty() {
            return Err(StoreError::ComponentUnavailable(format!(
                "{} 没有可移除的登记",
                component.component_key()
            )));
        }
        let consumers = matching
            .iter()
            .flat_map(|entry| entry.consumers.iter().cloned())
            .collect::<HashSet<_>>();
        let leases = active_leases
            .iter()
            .filter(|lease| matching.iter().any(|entry| lease.matches_entry(entry)))
            .map(|lease| lease.lease_id.clone())
            .collect::<Vec<_>>();
        if !consumers.is_empty() || !leases.is_empty() {
            let mut details = Vec::new();
            if !consumers.is_empty() {
                details.push(format!("consumers={}", sorted_join(consumers.into_iter())));
            }
            if !leases.is_empty() {
                details.push(format!("leases={}", leases.join(",")));
            }
            return Err(StoreError::ComponentInUse(details.join("; ")));
        }
        let removing_package_keys = matching
            .iter()
            .filter_map(|entry| {
                entry
                    .package_id
                    .as_ref()
                    .map(|package_id| (entry.component_id.clone(), package_id.clone()))
            })
            .collect::<HashSet<_>>();
        let referenced_elsewhere = manifest.entries.iter().any(|entry| {
            !entry_matches_component(entry, component_ref)
                && entry.installation == InstallationKind::Managed
                && entry.package_id.as_ref().is_some_and(|package_id| {
                    removing_package_keys
                        .contains(&(entry.component_id.clone(), package_id.clone()))
                })
        });
        for entry in &matching {
            match entry.installation {
                InstallationKind::Managed => {
                    let package_id = entry.package_id.as_deref().ok_or_else(|| {
                        StoreError::InvalidManifest(
                            "managed entry 缺少 packageId，拒绝删除未知目录".into(),
                        )
                    })?;
                    validate_sha256(Some(package_id), "entry.packageId").map_err(invalid_lease)?;
                    if !referenced_elsewhere {
                        let package_path = store
                            .root()
                            .join(PACKAGES_DIR)
                            .join(&entry.component_id)
                            .join(package_id);
                        if !managed_package_is_within_store(store, &package_path)? {
                            return Err(StoreError::InvalidLocation(
                                "managed package 路径越出 Store 根目录".into(),
                            ));
                        }
                        if !managed_packages
                            .iter()
                            .any(|path: &PathBuf| path == &package_path)
                        {
                            managed_packages.push(package_path);
                        }
                    }
                }
                InstallationKind::External => {
                    if let Some(path) = &entry.external_path {
                        external_paths.push(path.clone());
                    }
                }
            }
        }
        manifest
            .entries
            .retain(|entry| !entry_matches_component(entry, component_ref));
        Ok(())
    })?;
    for package_path in &managed_packages {
        remove_managed_package(package_path)?;
    }
    drop(lease_lock);
    drop(identity_lock);
    Ok(RemoveResult {
        component: component_ref.clone(),
        removed_managed_packages: managed_packages
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect(),
        unregistered_external_paths: external_paths,
        reaped_lease_ids,
    })
}

pub(crate) fn unregister_external(
    store: &Store,
    component_ref: &ComponentRef,
    path: impl AsRef<Path>,
) -> StoreResult<bool> {
    validate_component_ref(component_ref).map_err(invalid_lease)?;
    let component = store.component(component_ref)?.clone();
    let normalized_path = normalize_external_path(path.as_ref())?;
    let identity_lock = acquire_identity_lock(store, &component_identity_hash(&component)?)?;
    let lease_lock = acquire_lease_lock(store)?;
    let leases = read_leases_unlocked(store)?;
    let removed = store.with_manifest(|manifest| {
        let Some(entry) = manifest.entries.iter().find(|entry| {
            entry_matches_component(entry, component_ref)
                && entry.installation == InstallationKind::External
                && entry.external_path.as_deref() == Some(normalized_path.as_str())
        }) else {
            return Ok(false);
        };
        let consumer_count = entry.consumers.len();
        let lease_count = leases
            .iter()
            .filter(|lease| lease.matches_entry(entry) && lease.is_active_at(now_ms()))
            .count();
        if consumer_count > 0 || lease_count > 0 {
            return Err(StoreError::ComponentInUse(format!(
                "external entry 仍有引用或租约：consumers={}, leases={}",
                consumer_count, lease_count
            )));
        }
        let before = manifest.entries.len();
        manifest.entries.retain(|candidate| {
            !(entry_matches_component(candidate, component_ref)
                && candidate.installation == InstallationKind::External
                && candidate.external_path.as_deref() == Some(normalized_path.as_str()))
        });
        Ok(manifest.entries.len() != before)
    })?;
    drop(lease_lock);
    drop(identity_lock);
    Ok(removed)
}

fn read_leases_unlocked(store: &Store) -> StoreResult<Vec<Lease>> {
    let directory = store.root().join(LEASES_DIR);
    let mut leases = Vec::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        leases.push(read_lease(path)?);
    }
    leases.sort_by(|left, right| left.lease_id.cmp(&right.lease_id));
    Ok(leases)
}

fn reap_expired_leases_unlocked(
    store: &Store,
    now: u64,
    reaped: &mut Vec<String>,
) -> StoreResult<()> {
    let leases = read_leases_unlocked(store)?;
    for lease in leases {
        if !lease.is_active_at(now) {
            remove_lease_file(&lease_path(store, &lease.lease_id)?)?;
            reaped.push(lease.lease_id);
        }
    }
    Ok(())
}

fn entry_matches_component(entry: &ManifestEntry, component_ref: &ComponentRef) -> bool {
    entry.component_id == component_ref.component_id
        && entry.version == component_ref.version
        && entry.variant == component_ref.variant
}

fn sorted_join(values: impl IntoIterator<Item = String>) -> String {
    let mut values = values.into_iter().collect::<Vec<_>>();
    values.sort();
    values.join(",")
}

fn managed_package_is_within_store(store: &Store, package_path: &Path) -> StoreResult<bool> {
    let root = store.root().canonicalize()?;
    let package_parent = package_path
        .parent()
        .ok_or_else(|| StoreError::InvalidLocation("无法确定 package 父目录".into()))?;
    let parent = if package_parent.exists() {
        package_parent.canonicalize()?
    } else {
        package_parent.to_path_buf()
    };
    Ok(parent.starts_with(&root))
}

fn remove_managed_package(path: &Path) -> StoreResult<()> {
    if !path.exists() {
        return Ok(());
    }
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(StoreError::InvalidInstall(format!(
            "拒绝删除非托管 package 目录：{}",
            path.display()
        )));
    }
    fs::remove_dir_all(path)?;
    Ok(())
}

fn normalize_external_path(path: &Path) -> StoreResult<String> {
    if !path.is_absolute() {
        return Err(StoreError::InvalidLocation(format!(
            "externalPath 必须是绝对路径：{}",
            path.display()
        )));
    }
    let path = if path.exists() {
        path.canonicalize()?
    } else {
        path.to_path_buf()
    };
    Ok(path.to_string_lossy().into_owned())
}

fn acquire_lease_lock(store: &Store) -> StoreResult<File> {
    let path = store.root().join("locks").join(LEASE_LOCK_FILE);
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    lock.lock_exclusive()?;
    Ok(lock)
}

pub(crate) fn acquire_identity_lock(store: &Store, identity_hash: &str) -> StoreResult<File> {
    let path = store.root().join("locks").join(format!(
        "{}{}{}",
        IDENTITY_LOCK_PREFIX, identity_hash, IDENTITY_LOCK_SUFFIX
    ));
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    lock.lock_exclusive()?;
    Ok(lock)
}

fn lease_path(store: &Store, lease_id: &str) -> StoreResult<PathBuf> {
    validate_identifier(lease_id, "leaseId").map_err(invalid_lease)?;
    Ok(store
        .root()
        .join(LEASES_DIR)
        .join(format!("{}.json", lease_id)))
}

fn remove_lease_file(path: &Path) -> StoreResult<()> {
    if path.is_file() {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn next_lease_id(store: &Store) -> StoreResult<String> {
    loop {
        let counter = LEASE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let lease_id = format!("lease-{}-{}", now_ms(), counter);
        if !lease_path(store, &lease_id)?.exists() {
            return Ok(lease_id);
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}
