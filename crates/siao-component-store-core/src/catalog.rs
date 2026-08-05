use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::Path,
};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::{
    error::{StoreError, StoreResult},
    hash::file_manifest_sha256,
};

pub const LEGACY_CATALOG_SCHEMA_VERSION: u32 = 1;
pub const CATALOG_SCHEMA_VERSION: u32 = 2;
pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogDocument {
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema_url: Option<String>,
    pub schema_version: u32,
    pub protocol_version: u32,
    pub catalog_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumer_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_catalog_id: Option<String>,
    #[serde(default)]
    pub components: Vec<CatalogComponent>,
    #[serde(default)]
    pub requirements: Vec<ComponentRequirement>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogComponent {
    pub component_id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub version: String,
    pub kind: ComponentKind,
    pub variant: BTreeMap<String, String>,
    pub source: Source,
    pub artifact: Artifact,
    pub licenses: Vec<License>,
    pub capabilities: Vec<String>,
    pub entrypoints: BTreeMap<String, String>,
    #[serde(default)]
    pub metadata: serde_json::Map<String, serde_json::Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ComponentKind {
    Runtime,
    Model,
    Tool,
    Plugin,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    pub url: String,
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub contract: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Artifact {
    pub kind: ArtifactKind,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub installed_size_bytes: Option<u64>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub file_manifest_sha256: Option<String>,
    #[serde(default)]
    pub files: Vec<FileEntry>,
    #[serde(default)]
    pub distribution: Option<Distribution>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Distribution {
    pub kind: DistributionKind,
    pub url: String,
    pub download_size_bytes: u64,
    pub download_sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    File,
    Archive,
    Directory,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DistributionKind {
    File,
    Archive,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    pub path: String,
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct License {
    pub spdx: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub notice_file: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ComponentRef {
    pub component_id: String,
    pub version: String,
    pub variant: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentRequirement {
    pub component_id: String,
    pub version: String,
    pub variant: BTreeMap<String, String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub optional: bool,
}

impl CatalogDocument {
    pub fn from_path(path: impl AsRef<Path>) -> StoreResult<Self> {
        let document: Self = serde_json::from_slice(&fs::read(path)?)?;
        document.validate()?;
        Ok(document)
    }

    pub fn from_json(bytes: &[u8]) -> StoreResult<Self> {
        let document: Self = serde_json::from_slice(bytes)?;
        document.validate()?;
        Ok(document)
    }

    pub fn validate(&self) -> StoreResult<()> {
        if !matches!(
            self.schema_version,
            LEGACY_CATALOG_SCHEMA_VERSION | CATALOG_SCHEMA_VERSION
        ) {
            return Err(StoreError::InvalidCatalog(format!(
                "不支持的 schemaVersion：{}",
                self.schema_version
            )));
        }
        if self.protocol_version != PROTOCOL_VERSION {
            return Err(StoreError::InvalidCatalog(format!(
                "不支持的 protocolVersion：{}",
                self.protocol_version
            )));
        }
        validate_identifier(&self.catalog_id, "catalogId")?;
        if let Some(consumer_id) = &self.consumer_id {
            validate_identifier(consumer_id, "consumerId")?;
        }
        if let Some(base_catalog_id) = &self.base_catalog_id {
            validate_identifier(base_catalog_id, "baseCatalogId")?;
        }
        if self.consumer_id.is_some() && self.base_catalog_id.is_none() {
            return Err(StoreError::InvalidCatalog(
                "消费者清单必须声明 baseCatalogId".into(),
            ));
        }
        if self.components.is_empty() && self.requirements.is_empty() {
            return Err(StoreError::InvalidCatalog(
                "components 和 requirements 不能同时为空".into(),
            ));
        }

        let mut component_keys = HashSet::new();
        for component in &self.components {
            component.validate(self.schema_version)?;
            if !component_keys.insert(component.component_key()) {
                return Err(StoreError::InvalidCatalog(format!(
                    "组件身份重复：{}",
                    component.component_key()
                )));
            }
        }

        let mut requirement_keys = HashSet::new();
        for requirement in &self.requirements {
            requirement.validate()?;
            if !requirement_keys.insert(requirement.component_key()) {
                return Err(StoreError::InvalidCatalog(format!(
                    "组件需求重复：{}",
                    requirement.component_key()
                )));
            }
        }
        if !self.components.is_empty() && self.consumer_id.is_some() && self.requirements.is_empty()
        {
            return Err(StoreError::InvalidCatalog(
                "消费者清单需要 requirements，不能只复制公共组件定义".into(),
            ));
        }
        Ok(())
    }

    pub fn find_component(&self, component_ref: &ComponentRef) -> Option<&CatalogComponent> {
        self.components.iter().find(|component| {
            component.component_id == component_ref.component_id
                && component.version == component_ref.version
                && component.variant == component_ref.variant
        })
    }

    /// Returns the digest of the canonical JSON representation used in
    /// operation provenance.  The digest is deliberately calculated from
    /// the parsed document so equivalent JSON formatting does not change it.
    pub fn digest(&self) -> StoreResult<String> {
        self.validate()?;
        let encoded = serde_json::to_vec(self)?;
        Ok(crate::hash::sha256_bytes(&encoded))
    }

    pub fn validate_requirements_against(&self, common: &CatalogDocument) -> StoreResult<()> {
        self.validate()?;
        common.validate()?;
        if let Some(base_catalog_id) = &self.base_catalog_id {
            if base_catalog_id != &common.catalog_id {
                return Err(StoreError::InvalidCatalog(format!(
                    "{} 的 baseCatalogId 与公共清单 {} 不一致",
                    self.catalog_id, common.catalog_id
                )));
            }
        }
        for requirement in &self.requirements {
            let component_ref = requirement.component_ref();
            let component = common.find_component(&component_ref).ok_or_else(|| {
                StoreError::InvalidCatalog(format!(
                    "{} 中找不到需求对应的公共组件：{}",
                    self.catalog_id,
                    requirement.component_key()
                ))
            })?;
            for capability in &requirement.capabilities {
                if !component.capabilities.iter().any(|item| item == capability) {
                    return Err(StoreError::InvalidCatalog(format!(
                        "组件 {} 缺少能力 {}",
                        requirement.component_key(),
                        capability
                    )));
                }
            }
        }
        Ok(())
    }
}

/// A validated common catalog and one consumer requirement catalog.
///
/// The bundle keeps the common catalog as the single source of component
/// identities while validating that every consumer requirement resolves
/// against the same catalog before a product can use the pair.
#[derive(Clone, Debug)]
pub struct CatalogBundle {
    pub common: CatalogDocument,
    pub consumer: CatalogDocument,
}

impl CatalogBundle {
    pub fn new(common: CatalogDocument, consumer: CatalogDocument) -> StoreResult<Self> {
        consumer.validate_requirements_against(&common)?;
        Ok(Self { common, consumer })
    }

    pub fn from_paths(
        common_path: impl AsRef<Path>,
        consumer_path: impl AsRef<Path>,
    ) -> StoreResult<Self> {
        Self::new(
            CatalogDocument::from_path(common_path)?,
            CatalogDocument::from_path(consumer_path)?,
        )
    }

    /// Returns a deterministic digest for both validated catalog documents.
    pub fn digest(&self) -> StoreResult<String> {
        self.common.validate()?;
        self.consumer.validate_requirements_against(&self.common)?;
        Ok(crate::hash::sha256_bytes(&serde_json::to_vec(&(
            &self.common,
            &self.consumer,
        ))?))
    }
}

impl CatalogComponent {
    pub fn component_ref(&self) -> ComponentRef {
        ComponentRef {
            component_id: self.component_id.clone(),
            version: self.version.clone(),
            variant: self.variant.clone(),
        }
    }

    /// The stable identity of an installed component.  Distribution URL and
    /// download metadata are included through the artifact hash, while the
    /// complete component key and installed size prevent accidental aliasing
    /// between materially different payloads.
    pub fn identity_hash(&self) -> StoreResult<String> {
        let artifact_hash = self
            .artifact
            .sha256
            .clone()
            .or_else(|| self.artifact.file_manifest_sha256.clone())
            .ok_or_else(|| {
                StoreError::InvalidCatalog(format!(
                    "{} 缺少 artifact.sha256 或 artifact.fileManifestSha256",
                    self.component_key()
                ))
            })?;
        let payload = format!(
            "{}\n{}\n{}",
            self.component_key(),
            artifact_hash,
            self.artifact.installed_size()?
        );
        Ok(crate::hash::sha256_bytes(payload.as_bytes()))
    }

    pub fn component_key(&self) -> String {
        component_key(&self.component_id, &self.version, &self.variant)
    }

    fn validate(&self, schema_version: u32) -> StoreResult<()> {
        validate_identifier(&self.component_id, "componentId")?;
        if self.name.trim().is_empty() {
            return Err(StoreError::InvalidCatalog(format!(
                "组件 {} 的 name 不能为空",
                self.component_id
            )));
        }
        if self.version.trim().is_empty() || self.version.len() > 128 {
            return Err(StoreError::InvalidCatalog(format!(
                "组件 {} 的 version 无效",
                self.component_id
            )));
        }
        validate_variant(&self.variant, "variant")?;
        self.source.validate()?;
        self.artifact.validate(schema_version)?;
        if self.licenses.is_empty() {
            return Err(StoreError::InvalidCatalog(format!(
                "组件 {} 缺少 licenses",
                self.component_id
            )));
        }
        for license in &self.licenses {
            if license.spdx.trim().is_empty() {
                return Err(StoreError::InvalidCatalog(format!(
                    "组件 {} 的 SPDX 许可证为空",
                    self.component_id
                )));
            }
            if let Some(notice_file) = &license.notice_file {
                validate_safe_relative_path(notice_file, "noticeFile")?;
            }
        }
        if self.capabilities.is_empty() {
            return Err(StoreError::InvalidCatalog(format!(
                "组件 {} 缺少 capabilities",
                self.component_id
            )));
        }
        let mut capabilities = HashSet::new();
        for capability in &self.capabilities {
            if capability.trim().is_empty() || !capabilities.insert(capability) {
                return Err(StoreError::InvalidCatalog(format!(
                    "组件 {} 的 capabilities 无效或重复",
                    self.component_id
                )));
            }
        }
        if self.entrypoints.is_empty() {
            return Err(StoreError::InvalidCatalog(format!(
                "组件 {} 缺少 entrypoints",
                self.component_id
            )));
        }
        for (name, path) in &self.entrypoints {
            if name.trim().is_empty() {
                return Err(StoreError::InvalidCatalog(format!(
                    "组件 {} 存在空入口名称",
                    self.component_id
                )));
            }
            validate_safe_relative_path(path, "entrypoint")?;
        }
        Ok(())
    }
}

impl Source {
    fn validate(&self) -> StoreResult<()> {
        let parsed = Url::parse(&self.url).map_err(|error| {
            StoreError::InvalidCatalog(format!("来源 URL 无效：{}：{}", self.url, error))
        })?;
        if parsed.scheme() != "https" || parsed.host_str().is_none() {
            return Err(StoreError::InvalidCatalog(format!(
                "来源 URL 必须是 HTTPS：{}",
                self.url
            )));
        }
        Ok(())
    }
}

impl Artifact {
    pub fn installed_size(&self) -> StoreResult<u64> {
        let size = self.installed_size_bytes.unwrap_or(self.size_bytes);
        if size == 0 {
            return Err(StoreError::InvalidCatalog(
                "artifact.installedSizeBytes 或 artifact.sizeBytes 必须大于 0".into(),
            ));
        }
        Ok(size)
    }

    fn validate(&self, schema_version: u32) -> StoreResult<()> {
        let installed_size = self.installed_size()?;
        if schema_version == CATALOG_SCHEMA_VERSION {
            if self.installed_size_bytes.is_none() {
                return Err(StoreError::InvalidCatalog(
                    "catalog schema v2 缺少 artifact.installedSizeBytes".into(),
                ));
            }
            let distribution = self.distribution.as_ref().ok_or_else(|| {
                StoreError::InvalidCatalog("catalog schema v2 缺少 artifact.distribution".into())
            })?;
            distribution.validate()?;
            match (&self.kind, &distribution.kind) {
                (ArtifactKind::File, DistributionKind::File)
                | (ArtifactKind::Directory, DistributionKind::Archive) => {}
                (artifact_kind, distribution_kind) => {
                    return Err(StoreError::InvalidCatalog(format!(
                        "catalog schema v2 的 artifact.kind {:?} 与 distribution.kind {:?} 不匹配",
                        artifact_kind, distribution_kind
                    )));
                }
            }
        }
        match self.kind {
            ArtifactKind::File | ArtifactKind::Archive => {
                if schema_version == LEGACY_CATALOG_SCHEMA_VERSION {
                    let url = self.url.as_deref().ok_or_else(|| {
                        StoreError::InvalidCatalog("文件或归档组件缺少 artifact.url".into())
                    })?;
                    validate_https_url(url, "artifact.url")?;
                }
                validate_sha256(self.sha256.as_deref(), "artifact.sha256")?;
            }
            ArtifactKind::Directory => {
                let manifest = self.file_manifest_sha256.as_deref().ok_or_else(|| {
                    StoreError::InvalidCatalog("目录组件缺少 artifact.fileManifestSha256".into())
                })?;
                validate_sha256(Some(manifest), "artifact.fileManifestSha256")?;
                if self.files.is_empty() {
                    return Err(StoreError::InvalidCatalog(
                        "目录组件的 artifact.files 不能为空".into(),
                    ));
                }
            }
        }
        let mut paths = HashSet::new();
        for file in &self.files {
            validate_safe_relative_path(&file.path, "artifact.files.path")?;
            validate_sha256(Some(&file.sha256), "artifact.files.sha256")?;
            if !paths.insert(&file.path) {
                return Err(StoreError::InvalidCatalog(format!(
                    "artifact.files 存在重复路径：{}",
                    file.path
                )));
            }
        }
        if self.kind == ArtifactKind::Directory {
            let total_file_size = self.files.iter().map(|file| file.size_bytes).sum::<u64>();
            if total_file_size != installed_size {
                return Err(StoreError::InvalidCatalog(format!(
                    "目录 artifact.installedSizeBytes 不匹配，期望文件总大小 {}，实际 {}",
                    total_file_size, installed_size
                )));
            }
            let expected = file_manifest_sha256(&self.files);
            if self
                .file_manifest_sha256
                .as_deref()
                .is_none_or(|value| !value.eq_ignore_ascii_case(&expected))
            {
                return Err(StoreError::InvalidCatalog(format!(
                    "fileManifestSha256 不匹配，期望 {}，实际 {:?}",
                    expected, self.file_manifest_sha256
                )));
            }
        }
        Ok(())
    }
}

impl Distribution {
    fn validate(&self) -> StoreResult<()> {
        validate_https_url(&self.url, "distribution.url")?;
        if self.download_size_bytes == 0 {
            return Err(StoreError::InvalidCatalog(
                "distribution.downloadSizeBytes 必须大于 0".into(),
            ));
        }
        validate_sha256(Some(&self.download_sha256), "distribution.downloadSha256")
    }
}

impl ComponentRequirement {
    pub fn component_ref(&self) -> ComponentRef {
        ComponentRef {
            component_id: self.component_id.clone(),
            version: self.version.clone(),
            variant: self.variant.clone(),
        }
    }

    pub fn component_key(&self) -> String {
        component_key(&self.component_id, &self.version, &self.variant)
    }

    fn validate(&self) -> StoreResult<()> {
        validate_identifier(&self.component_id, "requirements.componentId")?;
        if self.version.trim().is_empty() || self.version.len() > 128 {
            return Err(StoreError::InvalidCatalog(format!(
                "组件需求 {} 的 version 无效",
                self.component_id
            )));
        }
        validate_variant(&self.variant, "requirements.variant")?;
        let mut capabilities = HashSet::new();
        for capability in &self.capabilities {
            if capability.trim().is_empty() || !capabilities.insert(capability) {
                return Err(StoreError::InvalidCatalog(format!(
                    "组件需求 {} 的 capabilities 无效或重复",
                    self.component_id
                )));
            }
        }
        Ok(())
    }
}

pub(crate) fn validate_identifier(value: &str, field: &str) -> StoreResult<()> {
    if value.is_empty()
        || value.len() > 64
        || !value.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || byte == b'.'
                || byte == b'_'
                || byte == b'-' && index > 0
        })
        || !value.as_bytes()[0].is_ascii_lowercase() && !value.as_bytes()[0].is_ascii_digit()
    {
        return Err(StoreError::InvalidCatalog(format!(
            "{} 不是有效的小写标识符：{}",
            field, value
        )));
    }
    Ok(())
}

pub(crate) fn validate_consumer_id(value: &str) -> StoreResult<()> {
    validate_identifier(value, "consumerId").map_err(|error| match error {
        StoreError::InvalidCatalog(message) => StoreError::InvalidConsumerId(message),
        other => other,
    })
}

pub(crate) fn validate_variant(variant: &BTreeMap<String, String>, field: &str) -> StoreResult<()> {
    if variant.is_empty() {
        return Err(StoreError::InvalidCatalog(format!("{} 不能为空", field)));
    }
    for (key, value) in variant {
        validate_identifier(key, &format!("{}.key", field))?;
        validate_identifier(value, &format!("{}.value", field))?;
    }
    Ok(())
}

pub(crate) fn validate_sha256(value: Option<&str>, field: &str) -> StoreResult<()> {
    let Some(value) = value else {
        return Err(StoreError::InvalidCatalog(format!("{} 缺失", field)));
    };
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(StoreError::InvalidCatalog(format!(
            "{} 不是 SHA-256：{}",
            field, value
        )));
    }
    Ok(())
}

pub(crate) fn validate_safe_relative_path(value: &str, field: &str) -> StoreResult<()> {
    if value.trim().is_empty() || Path::new(value).is_absolute() {
        return Err(StoreError::InvalidCatalog(format!(
            "{} 必须是非空相对路径：{}",
            field, value
        )));
    }
    for component in Path::new(value).components() {
        if !matches!(component, std::path::Component::Normal(_)) {
            return Err(StoreError::InvalidCatalog(format!(
                "{} 含有不安全路径成分：{}",
                field, value
            )));
        }
    }
    Ok(())
}

fn validate_https_url(value: &str, field: &str) -> StoreResult<()> {
    let parsed = Url::parse(value).map_err(|error| {
        StoreError::InvalidCatalog(format!("{} 无效：{}：{}", field, value, error))
    })?;
    if parsed.scheme() != "https" || parsed.host_str().is_none() {
        return Err(StoreError::InvalidCatalog(format!(
            "{} 必须是 HTTPS：{}",
            field, value
        )));
    }
    Ok(())
}

pub(crate) fn component_key(
    component_id: &str,
    version: &str,
    variant: &BTreeMap<String, String>,
) -> String {
    let variant_key = variant
        .iter()
        .map(|(key, value)| format!("{}={}", key, value))
        .collect::<Vec<_>>()
        .join(",");
    format!("{}@{}[{}]", component_id, version, variant_key)
}
