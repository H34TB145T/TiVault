use crate::{
    chunker::{
        ENCRYPTED_FRAME_OVERHEAD_BYTES, ENCRYPTED_MAGIC_BYTES, PREVIEW_BLOCK_BYTES,
        TELEGRAM_SAFE_CHUNK_BYTES,
    },
    core::Core,
    error::{AppError, AppResult},
    models::UploadOptions,
};
use serde::Serialize;
use std::{collections::HashMap, path::Path, sync::Mutex};
use walkdir::WalkDir;

pub(crate) const UPLOAD_DISK_RESERVE: u64 = 256 * 1024 * 1024;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageReport {
    pub cloud_bytes: u64,
    pub recycle_bin_bytes: u64,
    pub preview_bytes: u64,
    pub temporary_bytes: u64,
    pub staging_bytes: u64,
    pub application_bytes: u64,
    pub disk_free_bytes: u64,
    pub disk_total_bytes: u64,
    pub reserved_upload_bytes: u64,
    pub cache_limit_bytes: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadPreflight {
    pub file_count: usize,
    pub total_bytes: u64,
    pub temporary_bytes: u64,
    pub reserved_bytes: u64,
    pub safety_reserve_bytes: u64,
    pub available_bytes: u64,
    pub required_bytes: u64,
    pub can_upload: bool,
}

pub(crate) fn temporary_upload_bytes(size: u64, encrypted: bool) -> u64 {
    if !encrypted && size <= TELEGRAM_SAFE_CHUNK_BYTES {
        return 0;
    }
    if !encrypted {
        return TELEGRAM_SAFE_CHUNK_BYTES;
    }
    size.saturating_add(
        size.div_ceil(PREVIEW_BLOCK_BYTES)
            .saturating_mul(ENCRYPTED_FRAME_OVERHEAD_BYTES),
    )
    .saturating_add(ENCRYPTED_MAGIC_BYTES)
    .min(TELEGRAM_SAFE_CHUNK_BYTES)
}

fn size_of(path: &Path) -> u64 {
    WalkDir::new(path)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.metadata().ok())
        .fold(0u64, |n, m| n.saturating_add(m.len()))
}

pub(crate) struct UploadReservation<'a> {
    reservations: &'a Mutex<HashMap<String, u64>>,
    id: String,
}
impl Drop for UploadReservation<'_> {
    fn drop(&mut self) {
        self.reservations.lock().unwrap().remove(&self.id);
    }
}

impl Core {
    pub fn storage_report(&self) -> AppResult<StorageReport> {
        self.ensure_unlocked()?;
        let d = self
            .catalog
            .dashboard(self.master.is_ready(), self.master.keychain_backed())?;
        let preview_bytes = size_of(&self.work_dir.join("previews"))
            .saturating_add(size_of(&self.work_dir.join("avatars")));
        let staging_bytes = size_of(&self.staging_dir());
        let work = size_of(&self.work_dir);
        let data = self
            .work_dir
            .parent()
            .ok_or_else(|| AppError::Message("Application storage is unavailable".into()))?;
        Ok(StorageReport {
            cloud_bytes: d.stored_bytes,
            recycle_bin_bytes: d
                .files
                .iter()
                .filter(|f| f.status == "trashed")
                .map(|f| f.size)
                .sum(),
            preview_bytes,
            temporary_bytes: work
                .saturating_sub(preview_bytes)
                .saturating_sub(staging_bytes),
            staging_bytes,
            application_bytes: size_of(data).saturating_sub(work),
            disk_free_bytes: fs2::available_space(data)?,
            disk_total_bytes: fs2::total_space(data)?,
            reserved_upload_bytes: self.upload_reservations.lock().unwrap().values().sum(),
            cache_limit_bytes: d.cache_limit,
        })
    }

    pub fn upload_preflight(&self, options: &UploadOptions) -> AppResult<UploadPreflight> {
        self.ensure_unlocked()?;
        let paths = self.expand_upload_paths(options.paths.clone())?;
        let mut total = 0u64;
        let mut temporary = Vec::new();
        for path in &paths {
            let m = std::fs::metadata(path)?;
            total = total.saturating_add(m.len());
            temporary.push(temporary_upload_bytes(m.len(), options.encrypt));
        }
        // The maximum profile can run four uploads simultaneously. Reserving the
        // four largest chunks remains safe if the user changes profile in queue.
        temporary.sort_unstable_by(|a, b| b.cmp(a));
        let temporary_bytes = temporary.iter().take(4).sum::<u64>();
        let reserved_bytes = self
            .upload_reservations
            .lock()
            .unwrap()
            .values()
            .sum::<u64>();
        let available_bytes = fs2::available_space(&self.work_dir)?;
        let required_bytes = temporary_bytes
            .saturating_add(reserved_bytes)
            .saturating_add(UPLOAD_DISK_RESERVE);
        Ok(UploadPreflight {
            file_count: paths.len(),
            total_bytes: total,
            temporary_bytes,
            reserved_bytes,
            safety_reserve_bytes: UPLOAD_DISK_RESERVE,
            available_bytes,
            required_bytes,
            can_upload: !paths.is_empty() && available_bytes >= required_bytes,
        })
    }

    pub(crate) fn reserve_upload(
        &self,
        id: &str,
        size: u64,
        encrypted: bool,
    ) -> AppResult<UploadReservation<'_>> {
        let mut reserved = self.upload_reservations.lock().unwrap();
        let needed = temporary_upload_bytes(size, encrypted);
        let required = reserved
            .values()
            .sum::<u64>()
            .saturating_add(needed)
            .saturating_add(UPLOAD_DISK_RESERVE);
        if fs2::available_space(&self.work_dir)? < required {
            return Err(AppError::Message(format!("Not enough disk space for this upload: need approximately {} MiB free including active transfers and a 256 MiB safety reserve. Clear cache or free disk space, then resume.",required.div_ceil(1024*1024))));
        }
        reserved.insert(id.into(), needed);
        Ok(UploadReservation {
            reservations: &self.upload_reservations,
            id: id.into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reservation_releases_on_scope_exit() {
        let reservations = Mutex::new(HashMap::from([("test".into(), 123)]));
        {
            let _guard = UploadReservation {
                reservations: &reservations,
                id: "test".into(),
            };
        }
        assert!(reservations.lock().unwrap().is_empty());
    }
    #[test]
    fn disk_measurement_handles_missing_paths_and_ignores_symlinks() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(size_of(&root.path().join("missing")), 0);
        std::fs::write(root.path().join("file"), b"12345").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.path().join("file"), root.path().join("link")).unwrap();
        assert_eq!(size_of(root.path()), 5);
    }
    #[test]
    fn large_files_need_one_chunk_not_a_full_copy() {
        assert_eq!(
            temporary_upload_bytes(43_000_000_000, true),
            TELEGRAM_SAFE_CHUNK_BYTES
        );
        assert_eq!(
            temporary_upload_bytes(43_000_000_000, false),
            TELEGRAM_SAFE_CHUNK_BYTES
        );
    }
    #[test]
    fn direct_upload_and_encryption_overhead_are_distinct() {
        assert_eq!(temporary_upload_bytes(1_000_000, false), 0);
        assert_eq!(temporary_upload_bytes(1_000_000, true), 1_000_000 + 44 + 8);
        assert_eq!(temporary_upload_bytes(0, true), 8);
    }
}
