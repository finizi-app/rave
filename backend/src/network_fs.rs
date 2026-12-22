//! A warning at start when `DATA_DIR` is on a network file system.
//!
//! Rave's databases are SQLite in WAL mode, whose locks and shared-memory
//! file (`-shm`) need a local disk: on NFS or SMB connections end up locked or
//! very slow, and Rave can fail to start (#144). The blobs of Files can live
//! on a share (`FILES_DIR`); the databases cannot.

/// The network file system with this `statfs` type, if it is one.
fn network_fs_name(f_type: i64) -> Option<&'static str> {
    match f_type {
        0x6969 => Some("NFS"),
        0x517B => Some("SMB"),
        0xFF53_4D42 => Some("SMB (CIFS)"),
        0xFE53_4D42 => Some("SMB"),
        0x0102_1997 => Some("9P"),
        _ => None,
    }
}

/// The network file system `path` is on, if it is one (Linux only).
#[cfg(target_os = "linux")]
fn network_fs(path: &std::path::Path) -> Option<&'static str> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a NUL-terminated path and `st` a properly sized buffer.
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    network_fs_name(st.f_type as i64)
}

#[cfg(not(target_os = "linux"))]
fn network_fs(_: &std::path::Path) -> Option<&'static str> {
    None
}

/// Logs a warning when `data_dir` is on a network file system.
pub fn warn_if_network(data_dir: &str) {
    if let Some(fs) = network_fs(std::path::Path::new(data_dir)) {
        tracing::warn!(
            data_dir,
            file_system = fs,
            "DATA_DIR is on a network file system ({fs}). Rave's databases (SQLite) need a local disk: on a network share they get locked or very slow, and Rave may not start. Keep DATA_DIR local; Files' contents can go on the share with FILES_DIR."
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfs_and_smb_are_network_file_systems() {
        assert_eq!(network_fs_name(0x6969), Some("NFS"));
        assert_eq!(network_fs_name(0xFF53_4D42), Some("SMB (CIFS)"));
        assert_eq!(network_fs_name(0xFE53_4D42), Some("SMB"));
        // ext4, xfs, btrfs, zfs, overlayfs, tmpfs: local.
        for local in [0xEF53, 0x5846_5342, 0x9123_683E, 0x2FC1_2FC1, 0x794C_7630, 0x0102_1994] {
            assert_eq!(network_fs_name(local), None, "{local:#x}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_local_directory_is_not_a_network_file_system() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(network_fs(dir.path()), None);
    }
}
