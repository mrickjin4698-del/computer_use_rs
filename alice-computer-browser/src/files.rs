//! Only the trusted host can opt an owned browser into file transfers.
//! Chrome receives private snapshots of upload files. It never receives the
//! authorized upload root or a caller-selected final download filename.
use crate::{Error, Result};
pub(crate) use alice_computer_files::valid_path;
use alice_computer_files::{FileStore, Root, Selection};
use tempfile::TempDir;

pub(crate) const MAX_DOWNLOAD_BYTES: u64 = 32 * 1024 * 1024;

pub(crate) fn denied() -> Error {
    Error::new(
        "BROWSER_FILE_DENIED",
        "Use an authorized directory and regular files in a driver-owned browser",
    )
}

#[derive(Default)]
pub(crate) struct Transfers {
    upload: Option<Root>,
    drop_root: Option<Root>,
    download: Option<Root>,
    // Chromium reads a selected file lazily, including on later form submit.
    staged: FileStore,
}

impl Transfers {
    pub fn configured() -> Self {
        Self {
            upload: Root::configured("ALICE_COMPUTER_BROWSER_UPLOAD_ROOT"),
            drop_root: Root::configured("ALICE_COMPUTER_BROWSER_DROP_ROOT"),
            download: Root::configured("ALICE_COMPUTER_BROWSER_DOWNLOAD_ROOT"),
            ..Self::default()
        }
    }
    pub fn can_upload(&self) -> bool {
        self.upload.is_some()
    }
    pub fn can_drop(&self) -> bool {
        self.drop_root.is_some()
    }
    pub fn can_download(&self) -> bool {
        self.download.is_some()
    }

    pub fn stage(&self, files: &[String]) -> Result<Selection> {
        self.staged
            .stage(self.upload.as_ref().ok_or_else(denied)?, files)
            .map_err(|_| denied())
    }

    pub fn stage_drop(&self, files: &[String]) -> Result<Selection> {
        self.staged
            .stage(self.drop_root.as_ref().ok_or_else(denied)?, files)
            .map_err(|_| denied())
    }

    pub fn retain(&mut self, selection: Selection) {
        self.staged.retain(selection);
    }

    pub fn destination(&self, raw: &str) -> Result<TempDir> {
        self.download
            .as_ref()
            .ok_or_else(denied)?
            .destination(raw)
            .map_err(|_| denied())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        path::{Path, PathBuf},
    };
    fn path(p: &Path) -> String {
        p.to_str().unwrap().into()
    }
    #[test]
    fn drop_and_file_input_grants_are_separate_with_one_session_budget() {
        let uploads = tempfile::tempdir().unwrap();
        let drops = tempfile::tempdir().unwrap();
        let a = uploads.path().join("a");
        let b = drops.path().join("b");
        fs::write(&a, b"upload").unwrap();
        fs::write(&b, b"drop").unwrap();
        let mut transfers = Transfers {
            upload: Root::open(uploads.path().into()),
            ..Transfers::default()
        };
        assert!(!transfers.can_drop());
        assert!(transfers.stage_drop(&[path(&a)]).is_err());
        transfers.drop_root = Root::open(drops.path().into());
        assert!(transfers.can_drop());
        assert!(transfers.stage_drop(&[path(&a)]).is_err());
        assert!(transfers.stage(&[path(&b)]).is_err());
        let staged = transfers.stage_drop(&[path(&b)]).unwrap();
        fs::write(&b, b"changed").unwrap();
        assert_eq!(fs::read(&staged.files[0]).unwrap(), b"drop");
        transfers.retain(staged);
        assert_eq!((transfers.staged.count(), transfers.staged.bytes()), (1, 4));
        for _ in 1..128 {
            transfers.retain(transfers.stage(&[path(&a)]).unwrap());
        }
        assert!(transfers.stage(&[path(&a)]).is_err());
        assert!(transfers.stage_drop(&[path(&b)]).is_err());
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
