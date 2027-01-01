//! AgentLink 受限文件服务与可恢复原子传输（里程碑 C：C01–C03）。
//! - C01：授权目录边界、相对路径防穿越、符号链接逃逸拦截、Windows 保留名/ADS 拒绝与敏感项过滤
//! - C02：分块写入、游标断点恢复、临时文件配额
//! - C03：覆盖预览、并发修改版本冲突检查、源文件变更校验与原子替换/取消清理

pub mod batch;
pub mod directory_bundle;
pub mod local_browser;
pub mod local_io;
pub mod private_staging;
mod progress_slots;
mod protected_install;
pub mod scope;
mod sensitive_path;
mod stream_digest;
pub use stream_digest::{
    digest_pipeline_stats, read_file_digests, DigestPipelineStats, FileDigest, FileDigests,
};
pub mod transfer;
mod transfer_fs;

pub use scope::{sha256_file, sha256_hex, FileEntry, FileScope};
pub use transfer::{
    OverwritePreview, TransferCheckpoint, TransferManager, TransferOffer, TransferState,
    DEFAULT_MAX_TEMP_BYTES,
};
