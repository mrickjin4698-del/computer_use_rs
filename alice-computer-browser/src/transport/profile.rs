//! Managed Chromium user-data directories. A persistent profile must be
//! provisioned here, beneath the trusted host's private, existing root.

use crate::{files::valid_path, request::valid_profile_name, Error, Result};
use std::{
    env,
    fs::{self, DirBuilder, File, Metadata, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use tempfile::TempDir;

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::ERROR_SHARING_VIOLATION,
    Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT},
};

pub(super) const PORT_FILE: &str = "DevToolsActivePort";
const MARKER: &str = ".alice-browser-profile";

pub(super) enum Profile {
    Temporary(TempDir),
    Named {
        path: PathBuf,
        // The profile marker doubles as an OS lock, released even on crash.
        _lock: File,
    },
}

#[cfg(unix)]
impl Drop for Profile {
    fn drop(&mut self) {
        if let Self::Named { _lock, .. } = self {
            // A concurrently spawned child may briefly share the open file
            // description until exec. End our lease explicitly on shutdown.
            let _ = rustix::fs::flock(_lock, rustix::fs::FlockOperation::Unlock);
        }
    }
}

impl Profile {
    pub(super) fn path(&self) -> &Path {
        match self {
            Self::Temporary(dir) => dir.path(),
            Self::Named { path, .. } => path,
        }
    }

    pub(super) fn temporary() -> Result<Self> {
        let mut builder = tempfile::Builder::new();
        builder.prefix("alice-chromium-");
        #[cfg(unix)]
        builder.permissions(fs::Permissions::from_mode(0o700));
        std::path::absolute(env::temp_dir())
            .and_then(|base| builder.tempdir_in(base))
            .map(Self::Temporary)
            .map_err(|_| super::launch_failed())
    }

    pub(super) fn named(name: &str) -> Result<Self> {
        let root = env::var_os("ALICE_COMPUTER_BROWSER_PROFILE_ROOT").ok_or_else(denied)?;
        Self::named_at(Path::new(&root), name)
    }

    pub(super) fn named_at(root: &Path, name: &str) -> Result<Self> {
        if !valid_profile_name(name)
            || !root.to_str().is_some_and(valid_path)
            || root.parent().is_none()
        {
            return Err(denied());
        }
        // Strip trailing separators before checking the final component.
        // lstat("link/") would otherwise report the target directory.
        let root: PathBuf = root.components().collect();
        private_directory(&root)?;
        let path = root.join(directory_name(name));
        let created = match create_private_directory(&path) {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
            Err(_) => return Err(denied()),
        };
        private_directory(&path)?;
        // Never adopt an unmarked, pre-existing directory, even an empty one.
        let lock = lock_marker(&path.join(MARKER), name, created)?;
        // A persistent profile can still have the last process's endpoint.
        // Do this only under the lock, before starting a new child.
        let port = path.join(PORT_FILE);
        match port.symlink_metadata() {
            Ok(meta) if regular_file(&meta) => fs::remove_file(port).map_err(|_| denied())?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            _ => return Err(denied()),
        }
        Ok(Self::Named { path, _lock: lock })
    }
}

fn directory_name(name: &str) -> String {
    // Avoid case folding, Windows device names and special path components.
    let mut directory = String::from("alice-chromium-");
    for byte in name.bytes() {
        use std::fmt::Write;
        write!(directory, "{byte:02x}").expect("writing to a String cannot fail");
    }
    directory
}

fn denied() -> Error {
    Error::new(
        "BROWSER_PROFILE_DENIED",
        "A named profile requires an authorized private browser profile root",
    )
}

fn lock_error(error: io::Error) -> Error {
    #[cfg(windows)]
    let busy = error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32);
    #[cfg(not(windows))]
    let busy = error.kind() == io::ErrorKind::WouldBlock;
    if busy {
        Error::new(
            "BROWSER_PROFILE_BUSY",
            "The named browser profile is in use",
        )
    } else {
        denied()
    }
}

fn private_directory(path: &Path) -> Result<()> {
    let meta = path.symlink_metadata().map_err(|_| denied())?;
    if !meta.is_dir() || !private(&meta) || linked(&meta) {
        return Err(denied());
    }
    Ok(())
}

fn create_private_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    return DirBuilder::new().mode(0o700).create(path);
    #[cfg(not(unix))]
    DirBuilder::new().create(path)
}

fn private(meta: &Metadata) -> bool {
    #[cfg(unix)]
    {
        meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o077 == 0
    }
    #[cfg(not(unix))]
    {
        // Windows relies on the ACL inherited from the host-provisioned root.
        !meta.permissions().readonly()
    }
}

fn linked(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        meta.is_symlink()
    }
}

fn regular_file(meta: &Metadata) -> bool {
    #[cfg(unix)]
    if meta.nlink() != 1 {
        return false;
    }
    meta.is_file() && !linked(meta)
}

fn no_follow() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        options.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
    }
    #[cfg(windows)]
    options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    options
}

pub(super) fn open_port_file(path: &Path) -> io::Result<File> {
    let file = no_follow().open(path)?;
    if !regular_file(&file.metadata()?) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(file)
}

fn lock_marker(path: &Path, name: &str, created: bool) -> Result<File> {
    let mut options = no_follow();
    options.write(true).create_new(created);
    #[cfg(unix)]
    options.mode(0o600);
    #[cfg(windows)]
    options.share_mode(0);
    let mut file = options.open(path).map_err(lock_error)?;
    let meta = file.metadata().map_err(|_| denied())?;
    if !regular_file(&meta) || !private(&meta) {
        return Err(denied());
    }
    #[cfg(unix)]
    rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive)
        .map_err(|e| lock_error(e.into()))?;
    let marker = format!("alice-chromium-v1\n{name}\n");
    if created {
        file.write_all(marker.as_bytes()).map_err(|_| denied())?;
    } else {
        let mut contents = vec![0; marker.len()];
        if meta.len() != marker.len() as u64
            || file.read_exact(&mut contents).is_err()
            || contents != marker.as_bytes()
        {
            return Err(denied());
        }
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_denied(root: &Path, name: &str) {
        let err = Profile::named_at(root, name).err().unwrap();
        assert_eq!(err.code, "BROWSER_PROFILE_DENIED");
        assert!(!err.message.contains(&*root.to_string_lossy()));
    }

    #[test]
    #[cfg(unix)]
    fn closing_the_profile_releases_a_temporarily_duplicated_descriptor() {
        let root = Profile::temporary().unwrap();
        let profile = Profile::named_at(root.path(), "Work").unwrap();
        let Profile::Named { _lock, .. } = &profile else {
            unreachable!()
        };
        let duplicate = _lock.try_clone().unwrap();
        assert_eq!(
            Profile::named_at(root.path(), "Work").err().unwrap().code,
            "BROWSER_PROFILE_BUSY"
        );
        drop(profile);
        let reopened = Profile::named_at(root.path(), "Work").unwrap();
        drop(duplicate);
        assert_eq!(
            Profile::named_at(root.path(), "Work").err().unwrap().code,
            "BROWSER_PROFILE_BUSY"
        );
        drop(reopened);
    }

    #[test]
    fn profiles_are_persistent_case_sensitive_and_exclusive() {
        let root = Profile::temporary().unwrap();
        let root = root.path();
        let profile = Profile::named_at(root, "Work").unwrap();
        let dir = profile.path().to_owned();
        let other = Profile::named_at(root, "work").unwrap();
        assert_ne!(other.path(), dir);
        assert_eq!(dir.parent(), Some(root));
        let state = dir.join("state");
        let port = dir.join(PORT_FILE);
        fs::write(&state, b"retained").unwrap();
        fs::write(&port, b"stale").unwrap();
        let err = Profile::named_at(root, "Work").err().unwrap();
        assert_eq!(err.code, "BROWSER_PROFILE_BUSY");
        assert!(port.is_file());
        drop(profile);
        let reopened = Profile::named_at(root, "Work").unwrap();
        assert_eq!(reopened.path(), dir);
        assert_eq!(fs::read(state).unwrap(), b"retained");
        assert!(!port.exists());
    }

    #[test]
    fn never_adopt_foreign_directories_or_mismatched_markers() {
        let root = Profile::temporary().unwrap();
        let root = root.path();
        assert_denied(Path::new("relative"), "work");
        assert_denied(root.ancestors().last().unwrap(), "work");
        assert_denied(&root.join("absent"), "work");
        assert_denied(&root.join("absent/.."), "work");
        assert!(!root.join("absent").exists());
        for name in ["", "..", "../outside", "/absolute", "name\\sub", "name.ext"] {
            assert_denied(root, name);
        }
        let dir = root.join(directory_name("work"));
        create_private_directory(&dir).unwrap();
        let port = dir.join(PORT_FILE);
        fs::write(&port, b"external").unwrap();
        assert_denied(root, "work");
        assert!(!dir.join(MARKER).exists());
        fs::write(dir.join(MARKER), b"alice-chromium-v1\nhome\n").unwrap();
        assert_denied(root, "work");
        assert_eq!(fs::read(port).unwrap(), b"external");
    }

    #[test]
    fn unsafe_port_entries_are_neither_reused_nor_removed() {
        let root = Profile::temporary().unwrap();
        let root = root.path();
        let named = Profile::named_at(root, "work").unwrap();
        let port = named.path().join(PORT_FILE);
        drop(named);
        fs::create_dir(&port).unwrap();
        assert_denied(root, "work");
        assert!(port.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn reject_public_profile_roots_directories_and_markers() {
        let root = Profile::temporary().unwrap();
        let root = root.path();
        let dir = Profile::named_at(root, "work").unwrap().path().to_owned();
        for path in [root, dir.as_path(), &dir.join(MARKER)] {
            let original = path.metadata().unwrap().permissions();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
            assert_denied(root, "work");
            fs::set_permissions(path, original).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn never_follow_symlinks_or_reuse_hard_links() {
        use std::os::unix::fs::symlink;
        let root = Profile::temporary().unwrap();
        let root = root.path();
        let external = Profile::temporary().unwrap();
        let path = Profile::named_at(external.path(), "work")
            .unwrap()
            .path()
            .to_owned();
        let port = path.join(PORT_FILE);
        fs::write(&port, b"external").unwrap();
        let alias = root.join("alias");
        symlink(external.path(), &alias).unwrap();
        assert_denied(&alias, "work");
        assert_denied(&alias.join(""), "work");
        symlink(&path, root.join(directory_name("work"))).unwrap();
        assert_denied(root, "work");
        let local = Profile::named_at(root, "other").unwrap().path().to_owned();
        let local_port = local.join(PORT_FILE);
        symlink(&port, &local_port).unwrap();
        assert!(open_port_file(&local_port).is_err());
        assert_denied(root, "other");
        fs::remove_file(&local_port).unwrap();
        fs::hard_link(&port, &local_port).unwrap();
        assert!(open_port_file(&local_port).is_err());
        assert_denied(root, "other");
        fs::remove_file(&local_port).unwrap();
        let marker = local.join(MARKER);
        let renamed = root.join("saved-marker");
        fs::rename(&marker, &renamed).unwrap();
        symlink(renamed, marker).unwrap();
        assert_denied(root, "other");
        assert_eq!(fs::read(port).unwrap(), b"external");
    }
}
