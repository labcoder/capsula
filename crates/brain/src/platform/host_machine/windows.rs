//! Custody on fixed local volumes. A live file handle denies deletion without blocking SQLite.

use std::fs::{self, File};
use std::io::{self, Write as _};
use std::os::windows::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf, Prefix};

use kumochi_protocol::constants::HOST_ANCHOR_DIR;
use kumochi_storage::checked::{Aces, Kind, Security, Trusted, check, open};
use kumochi_storage::{Untrusted, hold_chain, owner_only_dir};
use sha2::{Digest as _, Sha256};
use windows_sys::Win32::Storage::FileSystem::{FILE_LIST_DIRECTORY, FILE_READ_DATA, GetDriveTypeW};
use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;

use super::{ANCHOR, Access, Machine, load_anchor, stage_name};
use crate::platform::windows::{check_marker, file_id, hold_plain, private_dir, publish_file};

#[cfg(not(test))]
pub(super) fn local_root() -> Option<PathBuf> {
    kumochi_storage::known_folder(windows_sys::Win32::UI::Shell::FOLDERID_LocalAppData).ok()
}

pub(super) fn in_root(authority_path: &Path, root: &Path, access: Access) -> Option<Machine> {
    let parent = authority_path.parent()?;
    fixed_volume(parent)?;
    fixed_volume(root)?;
    let authority_chain = hold_chain(parent).ok()?;
    let authority = hold_plain(authority_path).ok()??;
    let root_chain = hold_chain(root).ok()?;
    let directory_path = root.join(HOST_ANCHOR_DIR);
    if access == Access::Ordinary {
        owner_only_dir(&directory_path).ok()?;
    }
    let directory = private_folder(&directory_path).ok()?;
    let held = Held {
        authority,
        authority_path: authority_path.to_path_buf(),
        directory,
        directory_path,
        _authority_chain: authority_chain,
        _root_chain: root_chain,
    };
    let custody = held.custody()?;
    let anchor = load_anchor(
        access,
        || read_anchor(&held.directory_path.join(ANCHOR)),
        |bytes| publish(&held.directory_path, bytes),
    )
    .ok();
    if access == Access::Ordinary && anchor.is_none() {
        return None;
    }
    Some(Machine {
        anchor,
        custody,
        held: Some(held),
    })
}

pub(super) struct Held {
    authority: File,
    authority_path: PathBuf,
    directory: File,
    directory_path: PathBuf,
    _authority_chain: Vec<File>,
    _root_chain: Vec<File>,
}

impl Held {
    pub(super) fn custody(&self) -> Option<[u8; 32]> {
        let authority = hold_plain(&self.authority_path).ok()??;
        let directory = private_folder(&self.directory_path).ok()?;
        if file_id(&authority).ok()? != file_id(&self.authority).ok()?
            || file_id(&directory).ok()? != file_id(&self.directory).ok()?
        {
            return None;
        }
        let mut hash = Sha256::new_with_prefix(b"kumochi/profile-custody/windows/v1\0");
        hash_object(&mut hash, &self.directory)?;
        hash_object(&mut hash, &self.authority)?;
        Some(hash.finalize().into())
    }
}

#[expect(unsafe_code, reason = "query the drive backing a checked Windows path")]
fn fixed_volume(path: &Path) -> Option<()> {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return None;
    };
    let Prefix::Disk(drive) = prefix.kind() else {
        return None;
    };
    let root = [u16::from(drive), u16::from(b':'), u16::from(b'\\'), 0];
    // SAFETY: the four units are a live, NUL-terminated drive root.
    (unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_FIXED).then_some(())
}

fn private_folder(path: &Path) -> Result<File, Untrusted> {
    let dir = open(path, Kind::Folder, FILE_LIST_DIRECTORY)?;
    check(&dir, path, Kind::Folder, &Trusted::new()?)?;
    private_dir(&dir)?;
    if !dir.metadata().map_err(|_| Untrusted::Io)?.is_dir()
        || Security::read(&dir)?.others_may(
            FILE_LIST_DIRECTORY,
            &Trusted::readers()?,
            Aces::Effective,
        )?
    {
        return Err(Untrusted::Unsafe);
    }
    Ok(dir)
}

fn hash_object(hash: &mut Sha256, file: &File) -> Option<()> {
    let (volume, id) = file_id(file).ok()?;
    let birth = file.metadata().ok()?.creation_time();
    if volume == 0 || id == [0; 16] || birth == 0 {
        return None;
    }
    hash.update(volume.to_le_bytes());
    hash.update(id);
    hash.update(birth.to_le_bytes());
    Some(())
}

fn read_anchor(path: &Path) -> io::Result<File> {
    let file = open(path, Kind::File, 0).map_err(|error| {
        if error == Untrusted::Missing {
            io::ErrorKind::NotFound
        } else {
            io::ErrorKind::PermissionDenied
        }
    })?;
    check_marker(&file, path).map_err(|_| io::ErrorKind::PermissionDenied)?;
    let readers = Trusted::readers().map_err(|_| io::ErrorKind::PermissionDenied)?;
    let readable_by_others = Security::read(&file)
        .and_then(|security| security.others_may(FILE_READ_DATA, &readers, Aces::Effective))
        .map_err(|_| io::ErrorKind::PermissionDenied)?;
    if readable_by_others {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(file)
}

pub(super) fn publish(parent: &Path, bytes: &[u8; 32]) -> io::Result<()> {
    let stage = parent.join(stage_name()?);
    let mut file = File::options().write(true).create_new(true).open(&stage)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| publish_file(&stage, &parent.join(ANCHOR)));
    if result.is_err() {
        fs::remove_file(stage)?;
    }
    result
}
