//! The GPU voice's native libraries, out of their pinned release archive. The archive is a trust
//! boundary: it's checked whole before it's opened, and each library is matched by its exact
//! top-level name and checked against its own pin before anything keeps it.

#[cfg(test)]
pub(super) mod tests;

use std::io::{Read, Seek, SeekFrom, Write};

use kumochi_protocol::voice::NativeFile;
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use super::{DownloadError, check_cancel, hash_matches};

/// Checks `archive` against its size and SHA-256, then copies each of `natives` out of it into the
/// writer at the same index. No entry is read past its pin plus one byte, and an entry that isn't
/// pinned, including one whose name has a folder, is never read. On a refusal the writers hold
/// partial bytes, which the caller discards.
pub(super) fn extract<R: Read + Seek, W: Write>(
    archive: &mut R,
    (bytes, sha256): (u64, &str),
    natives: &[NativeFile],
    writers: &mut [W],
    cancel: &watch::Receiver<bool>,
) -> Result<(), DownloadError> {
    if archive
        .seek(SeekFrom::End(0))
        .map_err(|_| DownloadError::Io)?
        != bytes
    {
        return Err(DownloadError::Size);
    }
    archive.rewind().map_err(|_| DownloadError::Io)?;
    let mut hash = Sha256::new();
    copy(
        archive,
        &mut std::io::sink(),
        &mut hash,
        cancel,
        DownloadError::Io,
    )?;
    if !hash_matches(hash, sha256) {
        return Err(DownloadError::Hash);
    }
    archive.rewind().map_err(|_| DownloadError::Io)?;
    let mut zip = zip::ZipArchive::new(archive).map_err(|_| DownloadError::Hash)?;
    if zip.has_duplicate_names() {
        return Err(DownloadError::Hash);
    }
    let mut seen = vec![false; natives.len()];
    for index in 0..zip.len() {
        check_cancel(cancel)?;
        let Some(Ok(name)) = zip.name_for_index(index) else {
            return Err(DownloadError::Hash);
        };
        let Some(at) = natives.iter().position(|native| native.name == name) else {
            continue;
        };
        seen[at] = true;
        let pin = &natives[at];
        let entry = zip.by_index(index).map_err(|_| DownloadError::Hash)?;
        if !entry.is_file() || entry.size() != pin.bytes {
            return Err(DownloadError::Size);
        }
        let mut hash = Sha256::new();
        let mut entry = entry.take(pin.bytes + 1);
        let read = copy(
            &mut entry,
            &mut writers[at],
            &mut hash,
            cancel,
            DownloadError::Hash,
        )?;
        if read != pin.bytes {
            return Err(DownloadError::Size);
        }
        if !hash_matches(hash, pin.sha256) {
            return Err(DownloadError::Hash);
        }
    }
    if seen.contains(&false) {
        return Err(DownloadError::Hash);
    }
    Ok(())
}

/// Copies `from` to its end into `to` and `hash`, and returns the bytes read. A read that fails
/// is `unreadable`.
fn copy(
    from: &mut impl Read,
    to: &mut impl Write,
    hash: &mut Sha256,
    cancel: &watch::Receiver<bool>,
    unreadable: DownloadError,
) -> Result<u64, DownloadError> {
    let mut buffer = vec![0; 64 * 1024];
    let mut read = 0;
    loop {
        check_cancel(cancel)?;
        let count = from.read(&mut buffer).map_err(|_| unreadable)?;
        if count == 0 {
            return Ok(read);
        }
        hash.update(&buffer[..count]);
        to.write_all(&buffer[..count])
            .map_err(|_| DownloadError::Io)?;
        read += u64::try_from(count).map_err(|_| DownloadError::Size)?;
    }
}
