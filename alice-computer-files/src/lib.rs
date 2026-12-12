//! Host-granted regular files and private, session-bounded copies.
use std::{
    env,
    fs::{self, File},
    io::{self, Read},
    path::{Component, Path, PathBuf},
};
use tempfile::TempDir;

const MAX_UPLOAD_BYTES: u64 = 64 * 1024 * 1024;
const MAX_UPLOAD_FILES: usize = 128;
#[derive(Debug)]
pub struct Denied;
type Result<T> = std::result::Result<T, Denied>;

pub fn valid_path(value: &str) -> bool {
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

pub struct Root {
    path: PathBuf,
    canonical: PathBuf,
}

impl Root {
    pub fn configured(key: &str) -> Option<Self> {
        Self::open(PathBuf::from(env::var_os(key)?))
    }

    pub fn open(path: PathBuf) -> Option<Self> {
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
            return Err(Denied);
        }
        path.strip_prefix(&self.path)
            .or_else(|_| path.strip_prefix(&self.canonical))
            .map_err(|_| Denied)
    }

    fn directory(&self, relative: &Path) -> Result<PathBuf> {
        let mut path = self.path.clone();
        for part in relative {
            path.push(part);
            let meta = path.symlink_metadata().map_err(|_| Denied)?;
            if !meta.is_dir() || is_link(&meta) {
                return Err(Denied);
            }
        }
        if path.canonicalize().map_err(|_| Denied)? != self.canonical.join(relative) {
            return Err(Denied);
        }
        Ok(path)
    }

    // Pin each directory while opening the next component. Non-blocking open
    // also protects the adapter when a FIFO is supplied in place of a file.
    #[cfg(unix)]
    fn input(&self, relative: &Path) -> Result<File> {
        use rustix::fs::{open, openat, Mode, OFlags};
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let mut dir =
            open(&self.canonical, flags | OFlags::DIRECTORY, Mode::empty()).map_err(|_| Denied)?;
        for part in relative.parent().ok_or(Denied)? {
            dir =
                openat(&dir, part, flags | OFlags::DIRECTORY, Mode::empty()).map_err(|_| Denied)?;
        }
        let file = File::from(
            openat(
                &dir,
                relative.file_name().ok_or(Denied)?,
                flags,
                Mode::empty(),
            )
            .map_err(|_| Denied)?,
        );
        use std::os::unix::fs::MetadataExt;
        if file.metadata().map_err(|_| Denied)?.nlink() != 1 {
            return Err(Denied);
        }
        Ok(file)
    }

    #[cfg(not(unix))]
    fn input(&self, relative: &Path) -> Result<File> {
        let parent = self.directory(relative.parent().ok_or(Denied)?)?;
        let path = parent.join(relative.file_name().ok_or(Denied)?);
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
            options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        if path.canonicalize().map_err(|_| Denied)? != self.canonical.join(relative) {
            return Err(Denied);
        }
        let file = options.open(path).map_err(|_| Denied)?;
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
                return Err(Denied);
            }
        }
        Ok(file)
    }
}

#[derive(Default)]
pub struct FileStore {
    staged: Vec<TempDir>,
    bytes: u64,
    count: usize,
}

pub struct Selection {
    dir: TempDir,
    pub files: Vec<String>,
    bytes: u64,
}

impl FileStore {
    pub fn count(&self) -> usize {
        self.count
    }
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    pub fn stage(&self, root: &Root, files: &[String]) -> Result<Selection> {
        if !(1..=32).contains(&files.len()) || self.count + files.len() > MAX_UPLOAD_FILES {
            return Err(Denied);
        }
        let dir = private_dir(&std::path::absolute(env::temp_dir()).map_err(|_| Denied)?)?;
        let mut paths = Vec::new();
        let mut bytes = 0;
        for (index, raw) in files.iter().enumerate() {
            let relative = root.relative(raw)?;
            let input = root.input(relative)?;
            let meta = input.metadata().map_err(|_| Denied)?;
            let remaining = MAX_UPLOAD_BYTES - self.bytes - bytes;
            if !meta.is_file() || is_link(&meta) || meta.len() > remaining {
                return Err(Denied);
            }
            let folder = dir.path().join(index.to_string());
            fs::create_dir(&folder).map_err(|_| Denied)?;
            let copy = folder.join(relative.file_name().ok_or(Denied)?);
            let mut out = File::create_new(&copy).map_err(|_| Denied)?;
            let written =
                io::copy(&mut input.take(meta.len() + 1), &mut out).map_err(|_| Denied)?;
            if written != meta.len() {
                return Err(Denied);
            }
            bytes += written;
            paths.push(copy.to_str().ok_or(Denied)?.to_owned());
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
}

impl Root {
    pub fn destination(&self, raw: &str) -> Result<TempDir> {
        private_dir(&self.directory(self.relative(raw)?)?)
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
    builder.tempdir_in(parent).map_err(|_| Denied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_over_budget_and_empty_batches() {
        let temp = tempfile::tempdir().unwrap();
        let root = Root::open(temp.path().into()).unwrap();
        let file = temp.path().join("file");
        fs::write(&file, b"x").unwrap();
        let path = file.to_str().unwrap().to_owned();
        let mut store = FileStore::default();
        assert!(store.stage(&root, &[]).is_err());
        assert!(store.stage(&root, &vec![path.clone(); 33]).is_err());
        store.bytes = MAX_UPLOAD_BYTES;
        assert!(store.stage(&root, std::slice::from_ref(&path)).is_err());
        store.bytes = 0;
        store.count = MAX_UPLOAD_FILES;
        assert!(store.stage(&root, &[path]).is_err());
    }
}
