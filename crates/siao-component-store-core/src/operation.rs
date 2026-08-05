use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::{
    catalog::{
        ComponentRef, PROTOCOL_VERSION, validate_consumer_id, validate_identifier, validate_variant,
    },
    error::{StoreError, StoreResult},
    location::replace_file_atomic,
};

pub const LEGACY_OPERATION_SCHEMA_VERSION: u32 = 1;
pub const OPERATION_SCHEMA_VERSION: u32 = 2;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OperationType {
    Install,
    Migration,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OperationState {
    Queued,
    Preparing,
    Downloading,
    Paused,
    VerifyingDownload,
    Extracting,
    VerifyingPayload,
    Committing,
    Completed,
    Cancelled,
    Failed,
    Recoverable,
}

impl OperationState {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled | Self::Failed)
    }

    fn can_transition_to(self, next: Self) -> bool {
        match self {
            Self::Queued => matches!(next, Self::Preparing | Self::Cancelled | Self::Failed),
            Self::Preparing => matches!(
                next,
                Self::Downloading
                    | Self::Extracting
                    | Self::VerifyingPayload
                    | Self::Committing
                    | Self::Cancelled
                    | Self::Failed
                    | Self::Recoverable
            ),
            Self::Downloading => matches!(
                next,
                Self::Paused
                    | Self::VerifyingDownload
                    | Self::Cancelled
                    | Self::Failed
                    | Self::Recoverable
            ),
            Self::Paused => matches!(
                next,
                Self::Downloading | Self::Cancelled | Self::Failed | Self::Recoverable
            ),
            Self::VerifyingDownload => matches!(
                next,
                Self::Extracting | Self::Cancelled | Self::Failed | Self::Recoverable
            ),
            Self::Extracting => matches!(
                next,
                Self::VerifyingPayload | Self::Cancelled | Self::Failed | Self::Recoverable
            ),
            Self::VerifyingPayload => matches!(
                next,
                Self::Committing | Self::Cancelled | Self::Failed | Self::Recoverable
            ),
            Self::Committing => matches!(next, Self::Completed | Self::Failed | Self::Recoverable),
            Self::Recoverable => matches!(
                next,
                Self::Preparing
                    | Self::Downloading
                    | Self::Extracting
                    | Self::VerifyingPayload
                    | Self::Committing
                    | Self::Cancelled
                    | Self::Failed
            ),
            Self::Completed | Self::Cancelled | Self::Failed => false,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationJournal {
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema_url: Option<String>,
    pub schema_version: u32,
    pub protocol_version: u32,
    pub operation_id: String,
    pub operation_type: OperationType,
    pub state: OperationState,
    #[serde(default)]
    pub catalog_id: Option<String>,
    #[serde(default)]
    pub catalog_digest: Option<String>,
    #[serde(default)]
    pub component_identity_hash: Option<String>,
    #[serde(default)]
    pub owner_id: Option<String>,
    #[serde(default)]
    pub owner_process_id: Option<u32>,
    #[serde(default)]
    pub component: Option<ComponentRef>,
    #[serde(default)]
    pub consumer_id: Option<String>,
    #[serde(default)]
    pub staging_path: Option<String>,
    #[serde(default)]
    pub source_root: Option<String>,
    #[serde(default)]
    pub target_root: Option<String>,
    #[serde(default)]
    pub location_config_path: Option<String>,
    #[serde(default)]
    pub processed_bytes: Option<u64>,
    #[serde(default)]
    pub total_bytes: Option<u64>,
    #[serde(default)]
    pub error_code: Option<String>,
    #[serde(default)]
    pub error_message: Option<String>,
    pub can_resume: bool,
    pub can_cancel: bool,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

impl OperationJournal {
    pub fn new_install(
        operation_id: impl Into<String>,
        component: ComponentRef,
        staging_path: impl Into<PathBuf>,
        consumer_id: Option<String>,
    ) -> StoreResult<Self> {
        let operation = Self {
            schema_url: None,
            schema_version: OPERATION_SCHEMA_VERSION,
            protocol_version: PROTOCOL_VERSION,
            operation_id: operation_id.into(),
            operation_type: OperationType::Install,
            state: OperationState::Queued,
            catalog_id: None,
            catalog_digest: None,
            component_identity_hash: None,
            owner_id: None,
            owner_process_id: None,
            component: Some(component),
            consumer_id,
            staging_path: Some(path_string(staging_path.into())),
            source_root: None,
            target_root: None,
            location_config_path: None,
            processed_bytes: Some(0),
            total_bytes: None,
            error_code: None,
            error_message: None,
            can_resume: true,
            can_cancel: true,
            created_at_ms: now_ms(),
            updated_at_ms: now_ms(),
        };
        operation.validate()?;
        Ok(operation)
    }

    pub fn new_migration(
        operation_id: impl Into<String>,
        source_root: impl Into<PathBuf>,
        target_root: impl Into<PathBuf>,
    ) -> StoreResult<Self> {
        let operation = Self {
            schema_url: None,
            schema_version: OPERATION_SCHEMA_VERSION,
            protocol_version: PROTOCOL_VERSION,
            operation_id: operation_id.into(),
            operation_type: OperationType::Migration,
            state: OperationState::Queued,
            catalog_id: None,
            catalog_digest: None,
            component_identity_hash: None,
            owner_id: None,
            owner_process_id: None,
            component: None,
            consumer_id: None,
            staging_path: None,
            source_root: Some(path_string(source_root.into())),
            target_root: Some(path_string(target_root.into())),
            location_config_path: None,
            processed_bytes: Some(0),
            total_bytes: None,
            error_code: None,
            error_message: None,
            can_resume: true,
            can_cancel: true,
            created_at_ms: now_ms(),
            updated_at_ms: now_ms(),
        };
        operation.validate()?;
        Ok(operation)
    }

    pub fn validate(&self) -> StoreResult<()> {
        if !matches!(
            self.schema_version,
            LEGACY_OPERATION_SCHEMA_VERSION | OPERATION_SCHEMA_VERSION
        ) {
            return Err(StoreError::InvalidOperation(format!(
                "不支持的 schemaVersion：{}",
                self.schema_version
            )));
        }
        if self.protocol_version != PROTOCOL_VERSION {
            return Err(StoreError::InvalidOperation(format!(
                "不支持的 protocolVersion：{}",
                self.protocol_version
            )));
        }
        if let Some(catalog_id) = &self.catalog_id {
            validate_identifier(catalog_id, "catalogId").map_err(invalid_operation_error)?;
        }
        for (field, value) in [
            ("catalogDigest", self.catalog_digest.as_deref()),
            (
                "componentIdentityHash",
                self.component_identity_hash.as_deref(),
            ),
        ] {
            if let Some(value) = value {
                if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err(StoreError::InvalidOperation(format!(
                        "{} 必须是 SHA-256",
                        field
                    )));
                }
            }
        }
        if let Some(owner_id) = &self.owner_id {
            validate_identifier(owner_id, "ownerId").map_err(invalid_operation_error)?;
        }
        if self.owner_process_id == Some(0) {
            return Err(StoreError::InvalidOperation(
                "ownerProcessId 必须大于 0".into(),
            ));
        }
        validate_identifier(&self.operation_id, "operationId").map_err(invalid_operation_error)?;
        if self.created_at_ms > self.updated_at_ms {
            return Err(StoreError::InvalidOperation(
                "createdAtMs 不能晚于 updatedAtMs".into(),
            ));
        }
        if let (Some(processed), Some(total)) = (self.processed_bytes, self.total_bytes) {
            if processed > total {
                return Err(StoreError::InvalidOperation(
                    "processedBytes 不能大于 totalBytes".into(),
                ));
            }
        }
        if self.total_bytes == Some(0) {
            return Err(StoreError::InvalidOperation("totalBytes 必须大于 0".into()));
        }
        if let Some(component) = &self.component {
            validate_component_ref(component)?;
        }
        if let Some(consumer_id) = &self.consumer_id {
            validate_consumer_id(consumer_id).map_err(invalid_operation_error)?;
        }
        for (name, value) in [
            ("stagingPath", self.staging_path.as_deref()),
            ("sourceRoot", self.source_root.as_deref()),
            ("targetRoot", self.target_root.as_deref()),
            ("locationConfigPath", self.location_config_path.as_deref()),
        ] {
            if let Some(value) = value {
                validate_absolute_path(value, name)?;
            }
        }
        match self.operation_type {
            OperationType::Install => {
                if self.component.is_none() {
                    return Err(StoreError::InvalidOperation(
                        "install 操作缺少 component".into(),
                    ));
                }
                if self.staging_path.is_none() {
                    return Err(StoreError::InvalidOperation(
                        "install 操作缺少 stagingPath".into(),
                    ));
                }
                if self.source_root.is_some() || self.target_root.is_some() {
                    return Err(StoreError::InvalidOperation(
                        "install 操作不能包含 sourceRoot 或 targetRoot".into(),
                    ));
                }
                if self.location_config_path.is_some() {
                    return Err(StoreError::InvalidOperation(
                        "install 操作不能包含 locationConfigPath".into(),
                    ));
                }
            }
            OperationType::Migration => {
                if self.source_root.is_none() || self.target_root.is_none() {
                    return Err(StoreError::InvalidOperation(
                        "migration 操作需要 sourceRoot 和 targetRoot".into(),
                    ));
                }
                if self.component.is_some() || self.staging_path.is_some() {
                    return Err(StoreError::InvalidOperation(
                        "migration 操作不能包含 component 或 stagingPath".into(),
                    ));
                }
            }
        }
        if let Some(error_code) = &self.error_code {
            if error_code.trim().is_empty() || error_code.len() > 128 {
                return Err(StoreError::InvalidOperation(
                    "errorCode 不能为空且长度不能超过 128".into(),
                ));
            }
        }
        if let Some(error_message) = &self.error_message {
            if error_message.trim().is_empty() || error_message.len() > 4096 {
                return Err(StoreError::InvalidOperation(
                    "errorMessage 不能为空且长度不能超过 4096".into(),
                ));
            }
        }
        if matches!(
            self.state,
            OperationState::Failed | OperationState::Recoverable
        ) && self.error_code.is_none()
            && self.error_message.is_none()
        {
            return Err(StoreError::InvalidOperation(
                "failed 或 recoverable 操作需要 errorCode 或 errorMessage".into(),
            ));
        }
        if self.state == OperationState::Committing && self.can_cancel {
            return Err(StoreError::InvalidOperation(
                "committing 操作不能取消".into(),
            ));
        }
        if self.state.is_terminal() && (self.can_resume || self.can_cancel) {
            return Err(StoreError::InvalidOperation(
                "终态操作不能恢复或取消".into(),
            ));
        }
        Ok(())
    }

    pub fn transition(&mut self, next: OperationState) -> StoreResult<()> {
        if !self.state.can_transition_to(next) {
            return Err(StoreError::InvalidOperation(format!(
                "不允许的操作状态迁移：{:?} -> {:?}",
                self.state, next
            )));
        }
        self.state = next;
        self.updated_at_ms = now_ms().max(self.created_at_ms);
        self.can_cancel = !matches!(next, OperationState::Committing) && !next.is_terminal();
        self.can_resume = matches!(
            next,
            OperationState::Queued
                | OperationState::Preparing
                | OperationState::Downloading
                | OperationState::Paused
                | OperationState::VerifyingDownload
                | OperationState::Extracting
                | OperationState::VerifyingPayload
                | OperationState::Recoverable
        );
        if next == OperationState::Completed || next == OperationState::Cancelled {
            self.error_code = None;
            self.error_message = None;
        }
        self.validate()
    }

    pub fn fail(&mut self, error_code: impl Into<String>, error_message: impl Into<String>) {
        self.state = OperationState::Failed;
        self.error_code = Some(error_code.into());
        self.error_message = Some(error_message.into());
        self.can_resume = false;
        self.can_cancel = false;
        self.updated_at_ms = now_ms().max(self.created_at_ms);
    }

    pub fn mark_recoverable(
        &mut self,
        error_code: impl Into<String>,
        error_message: impl Into<String>,
    ) {
        self.state = OperationState::Recoverable;
        self.error_code = Some(error_code.into());
        self.error_message = Some(error_message.into());
        self.can_resume = true;
        self.can_cancel = true;
        self.updated_at_ms = now_ms().max(self.created_at_ms);
    }

    pub fn is_terminal(&self) -> bool {
        self.state.is_terminal()
    }

    pub fn read(path: impl AsRef<Path>) -> StoreResult<Self> {
        let operation: Self = serde_json::from_slice(&fs::read(path)?)?;
        match operation.validate() {
            Ok(()) => {}
            Err(StoreError::InvalidOperation(message))
                if message.contains("不支持的 schemaVersion")
                    || message.contains("不支持的 protocolVersion") =>
            {
                return Err(StoreError::ForeignOrIncompatibleOperation(message));
            }
            Err(error) => return Err(error),
        }
        Ok(operation)
    }

    pub fn write_atomic(&self, path: impl AsRef<Path>) -> StoreResult<()> {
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
}

pub(crate) fn validate_operation_id(operation_id: &str) -> StoreResult<()> {
    validate_identifier(operation_id, "operationId").map_err(invalid_operation_error)
}

fn validate_component_ref(component: &ComponentRef) -> StoreResult<()> {
    validate_identifier(&component.component_id, "component.componentId")
        .map_err(invalid_operation_error)?;
    if component.version.trim().is_empty() || component.version.len() > 128 {
        return Err(StoreError::InvalidOperation(
            "component.version 无效".into(),
        ));
    }
    validate_variant(&component.variant, "component.variant").map_err(invalid_operation_error)
}

fn validate_absolute_path(value: &str, field: &str) -> StoreResult<()> {
    if value.trim().is_empty() || !Path::new(value).is_absolute() {
        return Err(StoreError::InvalidOperation(format!(
            "{} 必须是绝对路径",
            field
        )));
    }
    Ok(())
}

fn invalid_operation_error(error: StoreError) -> StoreError {
    match error {
        StoreError::InvalidCatalog(message)
        | StoreError::InvalidConsumerId(message)
        | StoreError::InvalidManifest(message) => StoreError::InvalidOperation(message),
        other => other,
    }
}

fn path_string(path: PathBuf) -> String {
    path.to_string_lossy().into_owned()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}
