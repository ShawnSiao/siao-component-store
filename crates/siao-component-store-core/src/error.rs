use std::path::PathBuf;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("文件系统错误：{0}")]
    FileSystem(#[from] std::io::Error),
    #[error("JSON 错误：{0}")]
    Json(#[from] serde_json::Error),
    #[error("组件清单无效：{0}")]
    InvalidCatalog(String),
    #[error("Store manifest 无效：{0}")]
    InvalidManifest(String),
    #[error("操作日志无效：{0}")]
    InvalidOperation(String),
    #[error("组件租约无效：{0}")]
    InvalidLease(String),
    #[error("托管安装失败：{0}")]
    InvalidInstall(String),
    #[error("组件下载失败：{0}")]
    Download(String),
    #[error("组件归档无效：{0}")]
    InvalidArchive(String),
    #[error("操作已暂停：{0}")]
    OperationPaused(String),
    #[error("操作已取消：{0}")]
    OperationCancelled(String),
    #[error("组件目录位置配置无效：{0}")]
    InvalidLocation(String),
    #[error("未知组件：{0}")]
    UnknownComponent(String),
    #[error("组件引用无效：{0}")]
    InvalidComponentReference(String),
    #[error("消费者 ID 无效：{0}")]
    InvalidConsumerId(String),
    #[error("路径不存在：{0}")]
    PathNotFound(PathBuf),
    #[error("组件未安装或未通过校验：{0}")]
    ComponentUnavailable(String),
    #[error("组件仍在使用：{0}")]
    ComponentInUse(String),
    #[error("组件来源选择冲突：{0}")]
    AmbiguousSource(String),
    #[error("操作由其他进程持有：{0}")]
    OperationOwned(String),
    #[error("操作与当前 catalog 不兼容：{0}")]
    ForeignOrIncompatibleOperation(String),
    #[error("Store 根目录已过期：打开时为 {opened_root}，当前为 {current_root}")]
    StaleStoreRoot {
        opened_root: PathBuf,
        current_root: PathBuf,
    },
}

pub type StoreResult<T> = Result<T, StoreError>;
