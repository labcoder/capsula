//! The opaque `ChatGPT` host identifier for a fresh authority, not an authentication credential.

use std::fmt::Write as _;

use kumochi_protocol::Secret;
use rusqlite::{Connection, OptionalExtension as _};
use zeroize::Zeroizing;

use super::AuthorityError;

pub(super) const VERSION: i64 = 6;
pub(super) const ENABLED: bool = false;

#[derive(Clone, Copy)]
pub(in crate::connections) enum Policy {
    Legacy,
    ReadInline,
    CreateInline,
}

pub(super) type Id = Secret<Zeroizing<String>>;

pub(super) fn initialize(conn: &Connection) -> Result<(), AuthorityError> {
    conn.execute_batch(
        "CREATE TABLE profile_host (
            singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
            host_id TEXT NOT NULL CHECK (length(CAST(host_id AS BLOB)) = 45)
        ) STRICT;",
    )?;
    let host = fresh()?;
    conn.execute(
        "INSERT INTO profile_host (singleton, host_id) VALUES (1, ?1)",
        [host.expose().as_str()],
    )?;
    Ok(())
}

pub(super) fn read(conn: &Connection) -> Result<Id, AuthorityError> {
    conn.query_row(
        "SELECT host_id FROM profile_host
         WHERE singleton = 1 AND typeof(host_id) = 'text' AND length(CAST(host_id AS BLOB)) = 45",
        [],
        |row| row.get::<_, String>(0).map(Zeroizing::new),
    )
    .optional()?
    .filter(|id| valid(id))
    .map(Secret::new)
    .ok_or(AuthorityError::Corrupt)
}

pub(in crate::connections) fn fresh() -> Result<Id, getrandom::Error> {
    let mut bytes = Zeroizing::new([0u8; 16]);
    getrandom::fill(&mut *bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut host = Zeroizing::new(String::with_capacity(45));
    host.push_str("urn:uuid:");
    for (index, byte) in bytes.iter().enumerate() {
        if [4, 6, 8, 10].contains(&index) {
            host.push('-');
        }
        write!(&mut *host, "{byte:02x}").expect("writing into a String cannot fail");
    }
    Ok(Secret::new(host))
}

pub(in crate::connections) fn valid(host: &str) -> bool {
    host.len() == 45
        && host.starts_with("urn:uuid:")
        && host.bytes().enumerate().skip(9).all(|(index, byte)| {
            if [17, 22, 27, 32].contains(&index) {
                byte == b'-'
            } else {
                byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
            }
        })
        && host.as_bytes()[23] == b'4'
        && b"89ab".contains(&host.as_bytes()[28])
}
