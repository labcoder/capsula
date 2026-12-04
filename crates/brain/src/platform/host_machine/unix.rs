//! No-replacement anchor publication relative to a held directory.

use std::fs::File;
use std::io::{self, Write as _};

use rustix::fs::{self, AtFlags, Mode, OFlags, RenameFlags};

use super::{ANCHOR, stage_name};

pub(super) fn publish(parent: &File, bytes: &[u8; 32]) -> io::Result<()> {
    let name = stage_name()?;
    let mut file = File::from(fs::openat(
        parent,
        name.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
        Mode::RUSR,
    )?);
    let renamed = (|| -> io::Result<()> {
        fs::fchmod(&file, Mode::RUSR)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::renameat_with(
            parent,
            name.as_str(),
            parent,
            ANCHOR,
            RenameFlags::NOREPLACE,
        )?;
        Ok(())
    })();
    if let Err(error) = renamed {
        fs::unlinkat(parent, name.as_str(), AtFlags::empty())?;
        return Err(error);
    }
    fs::fsync(parent)?;
    Ok(())
}
