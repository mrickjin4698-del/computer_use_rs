//! Only the trusted host can opt an owned browser into either transfer.
//! Chrome receives private snapshots of upload files. It never receives the
//! authorized upload root or a caller-selected final download filename.
use crate::{Error, Result};
use std::{
    env,
    fs::{self, File},
    io::{self, Read},
    path::{Component, Path, PathBuf},
};
use tempfile::TempDir;

const MAX_UPLOAD_BYTES: u64 = 64 * 1024 * 1024;
const MAX_UPLOAD_FILES: usize = 128;
pub(crate) const MAX_DOWNLOAD_BYTES: u64 = 32 * 1024 * 1024;

pub(crate) fn denied() -> Error {
    Error::new(
        "BROWSER_FILE_DENIED",
        "Use an authorized directory and regular files in a driver-owned browser",
    )
}

pub(crate) fn valid_path(value: &str) -> bool {
    let path = Path::new(value);
    if value.len() > 4096
        || value.chars().any(char::is_control)
        || !path.is_absolute()
        || path.components().any(|c| c == Component::ParentDir)
    {
        return false;
    }
    #[cfg(windows)]
    {
        // Local drive paths only. Avoid UNC shares, device paths, DOS aliases
        // with trailing spaces/dots and alternate data streams.
        use std::path::Prefix;
        if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_)))
            || path.components().any(|c| {
                matches!(c,Component::Normal(v) if {
                    let s = v.to_string_lossy();
                    let base = s.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
                    s.contains(':') || s.ends_with([' ','.']) ||
                        matches!(base.as_str(),"CON"|"PRN"|"AUX"|"NUL"|"CONIN$"|"CONOUT$") ||
                        base.strip_prefix("COM").or_else(|| base.strip_prefix("LPT"))
                            .is_some_and(|n|n.chars().count()==1 && "0123456789¹²³".contains(n))
                })
            })
        {
            return false;
        }
    }
    true
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

struct Root {
    path: PathBuf,
    canonical: PathBuf,
}

impl Root {
    fn configured(key: &str) -> Option<Self> {
        Self::open(PathBuf::from(env::var_os(key)?))
    }

    fn open(path: PathBuf) -> Option<Self> {
        if !valid_path(path.to_str()?) || path.parent().is_none() {
            return None;
        }
        let path: PathBuf = path.components().collect();
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_dir() || is_link(&meta) {
            return None;
        }
        let canonical = path.canonicalize().ok()?;
        Some(Self { path, canonical })
    }

    fn relative<'a>(&self, raw: &'a str) -> Result<&'a Path> {
        let path = Path::new(raw);
        if !valid_path(raw) || self.path.canonicalize().ok().as_ref() != Some(&self.canonical) {
            return Err(denied());
        }
        path.strip_prefix(&self.path)
            .or_else(|_| path.strip_prefix(&self.canonical))
            .map_err(|_| denied())
    }

    fn directory(&self, relative: &Path) -> Result<PathBuf> {
        let mut path = self.path.clone();
        for part in relative {
            path.push(part);
            let meta = path.symlink_metadata().map_err(|_| denied())?;
            if !meta.is_dir() || is_link(&meta) {
                return Err(denied());
            }
        }
        if path.canonicalize().map_err(|_| denied())? != self.canonical.join(relative) {
            return Err(denied());
        }
        Ok(path)
    }

    // Pin each directory while opening the next component. Non-blocking open
    // also protects the adapter when a FIFO is supplied in place of a file.
    #[cfg(unix)]
    fn input(&self, relative: &Path) -> Result<File> {
        use rustix::fs::{open, openat, Mode, OFlags};
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let mut dir = open(&self.canonical, flags | OFlags::DIRECTORY, Mode::empty())
            .map_err(|_| denied())?;
        for part in relative.parent().ok_or_else(denied)? {
            dir = openat(&dir, part, flags | OFlags::DIRECTORY, Mode::empty())
                .map_err(|_| denied())?;
        }
        let file = File::from(
            openat(
                &dir,
                relative.file_name().ok_or_else(denied)?,
                flags,
                Mode::empty(),
            )
            .map_err(|_| denied())?,
        );
        use std::os::unix::fs::MetadataExt;
        if file.metadata().map_err(|_| denied())?.nlink() != 1 {
            return Err(denied());
        }
        Ok(file)
    }

    #[cfg(not(unix))]
    fn input(&self, relative: &Path) -> Result<File> {
        let parent = self.directory(relative.parent().ok_or_else(denied)?)?;
        let path = parent.join(relative.file_name().ok_or_else(denied)?);
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
            options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        if path.canonicalize().map_err(|_| denied())? != self.canonical.join(relative) {
            return Err(denied());
        }
        let file = options.open(path).map_err(|_| denied())?;
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::{
                GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
            };
            let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
            // SAFETY: file owns the handle through the call. A nonzero return
            // initializes the entire output record before the second check.
            let success =
                unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) };
            if success == 0 || unsafe { info.assume_init() }.nNumberOfLinks != 1 {
                return Err(denied());
            }
        }
        Ok(file)
    }
}

#[derive(Default)]
pub(crate) struct Transfers {
    upload: Option<Root>,
    download: Option<Root>,
    // Chromium reads a selected file lazily, including on later form submit.
    staged: Vec<TempDir>,
    bytes: u64,
    count: usize,
}

pub(crate) struct Selection {
    dir: TempDir,
    pub files: Vec<String>,
    bytes: u64,
}

impl Transfers {
    pub fn configured() -> Self {
        Self {
            upload: Root::configured("ALICE_COMPUTER_BROWSER_UPLOAD_ROOT"),
            download: Root::configured("ALICE_COMPUTER_BROWSER_DOWNLOAD_ROOT"),
            ..Self::default()
        }
    }
    pub fn can_upload(&self) -> bool {
        self.upload.is_some()
    }
    pub fn can_download(&self) -> bool {
        self.download.is_some()
    }

    pub fn stage(&self, files: &[String]) -> Result<Selection> {
        let root = self.upload.as_ref().ok_or_else(denied)?;
        if self.count + files.len() > MAX_UPLOAD_FILES {
            return Err(denied());
        }
        let dir = private_dir(&std::path::absolute(env::temp_dir()).map_err(|_| denied())?)?;
        let mut paths = Vec::new();
        let mut bytes = 0;
        for (index, raw) in files.iter().enumerate() {
            let relative = root.relative(raw)?;
            let input = root.input(relative)?;
            let meta = input.metadata().map_err(|_| denied())?;
            let remaining = MAX_UPLOAD_BYTES - self.bytes - bytes;
            if !meta.is_file() || is_link(&meta) || meta.len() > remaining {
                return Err(denied());
            }
            let folder = dir.path().join(index.to_string());
            fs::create_dir(&folder).map_err(|_| denied())?;
            let copy = folder.join(relative.file_name().ok_or_else(denied)?);
            let mut out = File::create_new(&copy).map_err(|_| denied())?;
            let written =
                io::copy(&mut input.take(meta.len() + 1), &mut out).map_err(|_| denied())?;
            if written != meta.len() {
                return Err(denied());
            }
            bytes += written;
            paths.push(copy.to_str().ok_or_else(denied)?.to_owned());
        }
        Ok(Selection {
            dir,
            files: paths,
            bytes,
        })
    }

    pub fn retain(&mut self, selection: Selection) {
        self.count += selection.files.len();
        self.bytes += selection.bytes;
        self.staged.push(selection.dir);
    }

    pub fn destination(&self, raw: &str) -> Result<TempDir> {
        let root = self.download.as_ref().ok_or_else(denied)?;
        let dir = root.directory(root.relative(raw)?)?;
        private_dir(&dir)
    }
}

fn private_dir(parent: &Path) -> Result<TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("alice-transfer-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir_in(parent).map_err(|_| denied())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn path(p: &Path) -> String {
        p.to_str().unwrap().into()
    }
    #[test]
    fn uploads_are_private_bounded_copies_with_original_names() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("输入.txt");
        fs::write(&data, b"private test").unwrap();
        let mut t = Transfers {
            upload: Root::open(root.path().into()),
            ..Default::default()
        };
        let s = t.stage(&[path(&data)]).unwrap();
        let copy = PathBuf::from(&s.files[0]);
        assert_eq!(copy.file_name(), data.file_name());
        assert_ne!(copy, data);
        fs::write(&data, b"changed").unwrap();
        assert_eq!(fs::read(&copy).unwrap(), b"private test");
        t.retain(s);
        assert!(copy.exists());
        t.bytes = MAX_UPLOAD_BYTES;
        assert!(t.stage(&[path(&data)]).is_err());
        drop(t);
        assert!(!copy.exists());
    }

    #[test]
    fn transfer_grants_are_separate_and_confined() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let mut t = Transfers::default();
        assert!(!t.can_upload() && !t.can_download());
        t.download = Root::open(root.path().into());
        assert!(!t.can_upload());
        assert!(t.destination(&path(root.path())).is_ok());
        assert!(t.destination(&path(outside.path())).is_err());
        assert!(t.destination(&path(&root.path().join("missing"))).is_err());
        t.upload = Root::open(root.path().into());
        assert!(t.stage(&[path(root.path())]).is_err());
        assert!(t.stage(&[path(&root.path().join("../outside"))]).is_err());
        #[cfg(unix)]
        {
            let link = root.path().join("link");
            std::os::unix::fs::symlink(outside.path(), &link).unwrap();
            fs::write(outside.path().join("item"), b"test").unwrap();
            assert!(t.destination(&path(&link)).is_err());
            assert!(t.stage(&[path(&link.join("item"))]).is_err());
            let alias = root.path().join("alias");
            fs::hard_link(outside.path().join("item"), &alias).unwrap();
            assert!(t.stage(&[path(&alias)]).is_err());
        }
    }
}
