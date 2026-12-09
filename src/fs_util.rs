//! Safe filesystem helpers enforcing private birth permissions (`0600`/`0700`),
//! symlink refusal (`O_NOFOLLOW`), atomic replacement, and root/`sudo -s` persistence guards.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Return `false` when running as root (`is_root == true`) against a state directory whose
/// closest existing ancestor is owned by a non-root user (e.g. `sudo -s` inheriting `$HOME`),
/// preventing Lumos from creating root-owned `0600` files inside a regular user's state dir.
pub fn should_persist_state(state_dir: &Path, is_root: bool) -> bool {
    if !is_root {
        return true;
    }
    #[cfg(unix)]
    {
        let mut cur = Some(state_dir);
        while let Some(dir) = cur {
            if let Ok(meta) = fs::symlink_metadata(dir) {
                return meta.uid() == 0;
            }
            cur = dir.parent();
        }
        false
    }
    #[cfg(not(unix))]
    {
        let _ = state_dir;
        true
    }
}

/// Create `dir` (and missing parents) with mode `0700`, rejecting symlinks on `dir`.
pub fn ensure_private_state_dir(dir: &Path) -> io::Result<()> {
    if let Ok(meta) = fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to use symlink as state directory",
            ));
        }
        if !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "state path exists and is not a directory",
            ));
        }
    } else {
        let mut builder = DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        builder.mode(0o700);
        builder.create(dir)?;
    }
    #[cfg(unix)]
    {
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Atomically write `contents` to `target` via a unique sibling temp file created with birth
/// permissions `mode` (`O_CREAT | O_EXCL | O_NOFOLLOW`).
pub fn atomic_write_with_mode(
    target: &Path,
    contents: &[u8],
    mode: u32,
    tag: &str,
) -> io::Result<()> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("lumos");
    let pid = std::process::id();

    let mut last_err = None;
    for _ in 0..8 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(".{file_name}.{tag}.{pid}.{seq}"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(mode).custom_flags(libc::O_NOFOLLOW);

        match opts.open(&tmp) {
            Ok(mut file) => {
                if let Err(err) = file.write_all(contents) {
                    let _ = fs::remove_file(&tmp);
                    return Err(err);
                }
                let _ = file.sync_data();
                drop(file);
                if let Err(err) = fs::rename(&tmp, target) {
                    let _ = fs::remove_file(&tmp);
                    return Err(err);
                }
                return Ok(());
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                last_err = Some(err);
            }
            Err(err) => return Err(err),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::AlreadyExists, "temp collision")))
}

/// Atomically write a private (`0600`) Lumos state file, creating its parent directory as `0700`
/// and refusing to overwrite a symlink target.
pub fn atomic_write_private_state(target: &Path, contents: &[u8], tag: &str) -> io::Result<()> {
    if let Some(parent) = target.parent() {
        ensure_private_state_dir(parent)?;
    }
    if let Ok(meta) = fs::symlink_metadata(target)
        && meta.file_type().is_symlink()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to overwrite symlink state file",
        ));
    }
    atomic_write_with_mode(target, contents, 0o600, tag)
}

/// Open a private (`0600`) state file for append without following symlinks (`O_NOFOLLOW`).
pub fn open_private_append(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent() {
        ensure_private_state_dir(parent)?;
    }
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    let file = opts.open(path)?;
    #[cfg(unix)]
    {
        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
    }
    Ok(file)
}

/// Atomically write a user config file, following symlinks so dotfiles links stay intact
/// and preserving existing file permissions (defaulting to `0644` for new files).
/// Returns the resolved path that was written.
pub fn atomic_write_config_preserving_symlink(
    target: &Path,
    contents: &[u8],
    tag: &str,
) -> io::Result<PathBuf> {
    let resolved = resolve_config_write_target(target)?;
    if let Some(parent) = resolved.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    let mode = fs::metadata(&resolved).map_or(0o644, |m| m.permissions().mode() & 0o777);
    #[cfg(not(unix))]
    let mode = 0o644;

    atomic_write_with_mode(&resolved, contents, mode, tag)?;
    Ok(resolved)
}

fn resolve_config_write_target(target: &Path) -> io::Result<PathBuf> {
    match fs::symlink_metadata(target) {
        Ok(meta) if meta.file_type().is_symlink() => match fs::canonicalize(target) {
            Ok(real) => Ok(real),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let link_target = fs::read_link(target)?;
                if link_target.is_absolute() {
                    Ok(link_target)
                } else {
                    Ok(target
                        .parent()
                        .unwrap_or_else(|| Path::new("."))
                        .join(link_target))
                }
            }
            Err(err) => Err(err),
        },
        Ok(_) => Ok(target.to_path_buf()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(target.to_path_buf()),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn atomic_write_and_append_enforce_0600_and_reject_symlinks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("state").join("data.tsv");
        atomic_write_private_state(&target, b"hello\n", "test").expect("atomic write");
        let mode = fs::metadata(&target).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dir_mode = fs::metadata(target.parent().expect("parent"))
            .expect("dir meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);

        let link = dir.path().join("state").join("link.tsv");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        assert!(open_private_append(&link).is_err());
        assert!(atomic_write_private_state(&link, b"bad", "test").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn should_persist_state_rejects_non_root_dir_when_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        let nested = dir.path().join("lumos");
        // Non-root shells can always persist to their own state directory.
        assert!(should_persist_state(&nested, false));
        // When the test itself runs as a non-root user, dir is owned by uid != 0,
        // so a root shell inheriting this path must not persist there.
        let owner_uid = fs::metadata(dir.path()).expect("meta").uid();
        if owner_uid != 0 {
            assert!(!should_persist_state(&nested, true));
        }
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_config_follows_symlink_and_preserves_mode() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dotfiles = dir.path().join("dotfiles");
        let config_dir = dir.path().join("config");
        fs::create_dir_all(&dotfiles).expect("dotfiles dir");
        fs::create_dir_all(&config_dir).expect("config dir");

        let real_file = dotfiles.join("config.toml");
        fs::write(&real_file, "[features]\nhighlight = true\n").expect("write real");
        fs::set_permissions(&real_file, fs::Permissions::from_mode(0o644)).expect("chmod 644");

        let symlink = config_dir.join("config.toml");
        std::os::unix::fs::symlink(&real_file, &symlink).expect("symlink");

        let written = atomic_write_config_preserving_symlink(
            &symlink,
            b"[features]\nhighlight = true\n# auto_probe = false\n",
            "config-sync",
        )
        .expect("write through symlink");

        assert!(
            fs::symlink_metadata(&symlink)
                .expect("lstat")
                .file_type()
                .is_symlink(),
            "symlink itself must remain a symlink"
        );
        assert_eq!(written, fs::canonicalize(&real_file).expect("canon"));
        assert_eq!(
            fs::read_to_string(&real_file).expect("read real"),
            "[features]\nhighlight = true\n# auto_probe = false\n"
        );
        let mode = fs::metadata(&real_file).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);
    }
}
