use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

use fs2::FileExt;
use serde::{Deserialize, Serialize};

use crate::{
    catalog::PROTOCOL_VERSION,
    error::{StoreError, StoreResult},
};

pub const LOCATION_CONFIG_FILE_NAME: &str = "component-store-location.json";
pub const LOCATION_SCHEMA_VERSION: u32 = 1;
pub const LOCATION_LOCK_FILE_NAME: &str = "component-store-location.lock";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocationConfig {
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema_url: Option<String>,
    pub schema_version: u32,
    pub protocol_version: u32,
    pub root_path: String,
}

impl LocationConfig {
    pub fn new(root_path: impl Into<String>) -> Self {
        Self {
            schema_url: None,
            schema_version: LOCATION_SCHEMA_VERSION,
            protocol_version: PROTOCOL_VERSION,
            root_path: root_path.into(),
        }
    }

    pub fn validate(&self) -> StoreResult<()> {
        if self.schema_version != LOCATION_SCHEMA_VERSION {
            return Err(StoreError::InvalidLocation(format!(
                "不支持的 schemaVersion：{}",
                self.schema_version
            )));
        }
        if self.protocol_version != PROTOCOL_VERSION {
            return Err(StoreError::InvalidLocation(format!(
                "不支持的 protocolVersion：{}",
                self.protocol_version
            )));
        }
        if self.root_path.trim().is_empty() || !Path::new(&self.root_path).is_absolute() {
            return Err(StoreError::InvalidLocation(
                "rootPath 必须是绝对路径".into(),
            ));
        }
        Ok(())
    }
}

pub fn default_root() -> StoreResult<PathBuf> {
    let local_app_data = env::var_os("LOCALAPPDATA")
        .or_else(|| {
            env::var_os("USERPROFILE").map(|value| {
                PathBuf::from(value)
                    .join("AppData")
                    .join("Local")
                    .into_os_string()
            })
        })
        .ok_or_else(|| StoreError::InvalidLocation("无法确定 LOCALAPPDATA".into()))?;
    Ok(PathBuf::from(local_app_data)
        .join("Siao")
        .join("component-store"))
}

pub fn config_path() -> StoreResult<PathBuf> {
    let local_app_data = env::var_os("LOCALAPPDATA")
        .or_else(|| {
            env::var_os("USERPROFILE").map(|value| {
                PathBuf::from(value)
                    .join("AppData")
                    .join("Local")
                    .into_os_string()
            })
        })
        .ok_or_else(|| StoreError::InvalidLocation("无法确定 LOCALAPPDATA".into()))?;
    Ok(PathBuf::from(local_app_data)
        .join("Siao")
        .join(LOCATION_CONFIG_FILE_NAME))
}

pub fn read_config(path: impl AsRef<Path>) -> StoreResult<Option<LocationConfig>> {
    let path = path.as_ref();
    if !path.is_file() {
        return Ok(None);
    }
    let config: LocationConfig = serde_json::from_slice(&fs::read(path)?)?;
    config.validate()?;
    Ok(Some(config))
}

pub fn write_config(path: impl AsRef<Path>, config: &LocationConfig) -> StoreResult<()> {
    config.validate()?;
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let partial = path.with_extension("json.part");
    fs::write(&partial, serde_json::to_vec_pretty(config)?)?;
    replace_file_atomic(&partial, path)?;
    Ok(())
}

/// Serializes reads and the location-config cutover across all Siao products.
pub(crate) fn acquire_location_lock(path: &Path) -> StoreResult<fs::File> {
    let lock_path = path.with_file_name(LOCATION_LOCK_FILE_NAME);
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)?;
    lock.lock_exclusive()?;
    Ok(lock)
}

pub(crate) fn paths_equal(left: &Path, right: &Path) -> StoreResult<bool> {
    Ok(comparable_path(left)? == comparable_path(right)?)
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

pub(crate) fn replace_file_atomic(source: &Path, target: &Path) -> StoreResult<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn MoveFileExW(
                existing_file_name: *const u16,
                new_file_name: *const u16,
                flags: u32,
            ) -> i32;
        }

        let source = source
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<_>>();
        let target = target
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<_>>();
        let result =
            unsafe { MoveFileExW(source.as_ptr(), target.as_ptr(), 0x0000_0001 | 0x0000_0008) };
        if result == 0 {
            return Err(StoreError::FileSystem(io::Error::last_os_error()));
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        fs::rename(source, target)?;
        Ok(())
    }
}
