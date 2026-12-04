//! Custody on the local, ownership-enforcing APFS volumes admitted by storage.

use std::fs::{File, Metadata};
use std::io;
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use kumochi_protocol::constants::HOST_ANCHOR_DIR;
use kumochi_storage::{Seal, Untrusted, create_private_dir, hold_private_chain, open_sealed};
use rustix::fs::{AtFlags, Mode, OFlags, statat};
use sha2::{Digest as _, Sha256};

use super::{ANCHOR, Access, Machine, load_anchor, unix};

/// A dataless file placeholder, from Darwin's sys/stat.h.
const SF_DATALESS: u32 = 0x4000_0000;

#[cfg(not(test))]
pub(super) fn local_root() -> Option<PathBuf> {
    kumochi_storage::application_support_dir().ok()
}

pub(super) fn in_root(authority_path: &Path, root: &Path, access: Access) -> Option<Machine> {
    let authority_parent = authority_path.parent()?.to_path_buf();
    let authority_chain = hold_private_chain(root, &authority_parent).ok()?;
    let parent = authority_chain.last()?;
    let authority_name = authority_path.file_name()?.to_os_string();
    let named = statat(parent, &authority_name, AtFlags::SYMLINK_NOFOLLOW).ok()?;
    if named.st_flags & SF_DATALESS != 0
        || named.st_mode & libc::S_IFMT != libc::S_IFREG
        || named.st_nlink != 1
    {
        return None;
    }
    let authority = File::from(
        rustix::fs::openat(
            parent,
            &authority_name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .ok()?,
    );
    let directory_path = root.join(HOST_ANCHOR_DIR);
    let directory_chain = if access == Access::Ordinary {
        create_private_dir(root, &directory_path)
    } else {
        hold_private_chain(root, &directory_path)
    }
    .ok()?;
    let held = Held {
        authority,
        authority_parent,
        authority_name,
        authority_chain,
        directory_chain,
        directory_path,
        root: root.to_path_buf(),
    };
    let custody = held.custody()?;
    let directory = held.directory_chain.last()?;
    let canonical = held.directory_path.join(ANCHOR);
    let anchor = load_anchor(
        access,
        || read_anchor(root, &canonical, directory),
        |bytes| unix::publish(directory, bytes),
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
    authority_parent: PathBuf,
    authority_name: std::ffi::OsString,
    authority_chain: Vec<File>,
    directory_chain: Vec<File>,
    directory_path: PathBuf,
    root: PathBuf,
}

impl Held {
    pub(super) fn custody(&self) -> Option<[u8; 32]> {
        let parent = self.authority_chain.last()?;
        let directory = self.directory_chain.last()?;
        for (name, held) in [
            (&self.authority_parent, parent),
            (&self.directory_path, directory),
        ] {
            let named = hold_private_chain(&self.root, name).ok()?;
            if !same_object(&held.metadata().ok()?, &named.last()?.metadata().ok()?) {
                return None;
            }
        }
        // Closing another descriptor to the authority could release SQLite's POSIX locks.
        let named = statat(parent, &self.authority_name, AtFlags::SYMLINK_NOFOLLOW).ok()?;
        let metadata = self.authority.metadata().ok()?;
        let parent_metadata = parent.metadata().ok()?;
        if !metadata.is_file()
            || metadata.nlink() != 1
            || named.st_flags & SF_DATALESS != 0
            || u64::try_from(named.st_dev).ok()? != metadata.dev()
            || named.st_ino != metadata.ino()
            || metadata.dev() != parent_metadata.dev()
            || metadata.uid() != parent_metadata.uid()
            || metadata.mode() & 0o022 != 0
        {
            return None;
        }
        let mut hash = Sha256::new_with_prefix(b"kumochi/profile-custody/macos/v1\0");
        hash_object(&mut hash, directory, &directory.metadata().ok()?)?;
        hash_object(&mut hash, &self.authority, &metadata)?;
        Some(hash.finalize().into())
    }
}

fn same_object(left: &Metadata, right: &Metadata) -> bool {
    left.ino() == right.ino() && left.dev() == right.dev()
}

fn read_anchor(root: &Path, name: &Path, directory: &File) -> io::Result<File> {
    let file = open_sealed(root, name, Seal::ReadOnly).map_err(|error| {
        if error == Untrusted::Missing {
            io::ErrorKind::NotFound
        } else {
            io::ErrorKind::PermissionDenied
        }
    })?;
    let named = statat(directory, ANCHOR, AtFlags::SYMLINK_NOFOLLOW)?;
    let metadata = file.metadata()?;
    if u64::try_from(named.st_dev).ok() != Some(metadata.dev()) || named.st_ino != metadata.ino() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    rustix::fs::fsync(directory)?;
    Ok(file)
}

fn hash_object(hash: &mut Sha256, file: &File, metadata: &Metadata) -> Option<()> {
    let birth = metadata.created().ok()?.duration_since(UNIX_EPOCH).ok()?;
    if birth.is_zero() || metadata.ino() == 0 {
        return None;
    }
    hash.update(volume_uuid(file)?);
    hash.update(metadata.ino().to_le_bytes());
    hash.update(birth.as_secs().to_le_bytes());
    hash.update(birth.subsec_nanos().to_le_bytes());
    Some(())
}

#[expect(unsafe_code, reason = "Darwin volume UUID from a held object")]
fn volume_uuid(file: &File) -> Option<[u8; 16]> {
    #[repr(C)]
    struct VolumeId {
        length: u32,
        uuid: [u8; 16],
    }
    let mut attributes = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut volume = VolumeId {
        length: 0,
        uuid: [0; 16],
    };
    // SAFETY: the descriptor is held and both records are initialized and writable for the call.
    let result = unsafe {
        libc::fgetattrlist(
            file.as_raw_fd(),
            (&raw mut attributes).cast(),
            (&raw mut volume).cast(),
            size_of::<VolumeId>(),
            0,
        )
    };
    (result == 0 && volume.length as usize == size_of::<VolumeId>() && volume.uuid != [0; 16])
        .then_some(volume.uuid)
}
