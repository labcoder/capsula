//! Local evidence for host ID continuity. The native identifier is never persisted or sent.

use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

pub(crate) const SUPPORTED: bool = cfg!(any(windows, target_os = "macos"));

pub(crate) struct Machine(Zeroizing<[u8; 32]>);

impl Machine {
    #[cfg(any(windows, target_os = "macos", test))]
    fn from_os(source: &[u8], id: &[u8]) -> Self {
        let mut hash = Sha256::new_with_prefix(b"kumochi/host-machine/v1\0");
        hash.update(source);
        hash.update([0]);
        hash.update(id);
        Self(Zeroizing::new(hash.finalize().into()))
    }

    pub(crate) fn binding(&self, host: &str) -> [u8; 32] {
        let mut hash = Sha256::new_with_prefix(b"kumochi/profile-host/v1\0");
        hash.update(self.0.as_ref());
        hash.update(host.as_bytes());
        hash.finalize().into()
    }

    #[cfg(test)]
    pub(crate) fn test(id: u8) -> Self {
        Self::from_os(b"test", &[id])
    }
}

#[cfg(windows)]
pub(crate) fn current() -> Option<Machine> {
    use windows::Storage::Streams::DataReader;
    use windows::System::Profile::{SystemIdentification, SystemIdentificationSource};

    let info = SystemIdentification::GetSystemIdForPublisher().ok()?;
    let source: &[u8] = match info.Source().ok()? {
        SystemIdentificationSource::Tpm => b"windows-tpm",
        SystemIdentificationSource::Uefi => b"windows-uefi",
        SystemIdentificationSource::Registry => b"windows-registry",
        _ => return None,
    };
    let buffer = info.Id().ok()?;
    let size = usize::try_from(buffer.Length().ok()?).ok()?;
    let mut bytes = Zeroizing::new([0; 128]);
    if size == 0 || size > bytes.len() {
        return None;
    }
    let bytes = &mut bytes[..size];
    DataReader::FromBuffer(&buffer)
        .ok()?
        .ReadBytes(bytes)
        .ok()?;
    bytes
        .iter()
        .any(|&byte| byte != 0)
        .then(|| Machine::from_os(source, bytes))
}

#[cfg(target_os = "macos")]
#[expect(unsafe_code, reason = "the bounded Darwin host UUID call")]
pub(crate) fn current() -> Option<Machine> {
    let mut id = Zeroizing::new([0; 16]);
    let timeout = libc::timespec {
        tv_sec: 1,
        tv_nsec: 0,
    };
    // SAFETY: Darwin writes a 16-byte UUID into id and reads the initialized timeout.
    let result = unsafe { libc::gethostuuid(id.as_mut_ptr(), &raw const timeout) };
    (result == 0 && id.iter().any(|&byte| byte != 0))
        .then(|| Machine::from_os(b"macos", id.as_ref()))
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) const fn current() -> Option<Machine> {
    None
}

#[cfg(all(test, any(windows, target_os = "macos")))]
mod tests {
    use super::*;

    #[test]
    fn the_os_reports_stable_machine_evidence() {
        let before = current().expect("the OS supplies machine evidence");
        let after = current().expect("the OS supplies machine evidence again");
        let stable = before.binding("host") == after.binding("host");
        let scoped = before.binding("host") != before.binding("other host");
        assert!(stable, "two reads bind the same host identically");
        assert!(scoped, "different hosts do not share a binding");
    }
}
