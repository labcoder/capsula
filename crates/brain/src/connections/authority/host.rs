//! The opaque `ChatGPT` host identifier for a fresh authority, not an authentication credential.

use std::fmt::Write as _;

use kumochi_protocol::Secret;
use rusqlite::{Connection, OptionalExtension as _, params};
use zeroize::Zeroizing;

use super::AuthorityError;
use crate::platform::host_machine::Machine;

pub(super) const VERSION: i64 = 6;

#[derive(Clone, Copy)]
pub(super) enum Policy {
    Legacy,
    ReadInline,
    CreateInline,
}

pub(super) type Id = Secret<Zeroizing<String>>;

pub(super) fn refuse_legacy_header(conn: &Connection) -> Result<(), AuthorityError> {
    let inline: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'profile_host' COLLATE NOCASE)",
        [],
        |row| row.get(0),
    )?;
    if inline {
        return Err(AuthorityError::Corrupt);
    }
    Ok(())
}

pub(super) struct Row {
    id: Id,
    binding: [u8; 32],
}

impl Row {
    pub(super) fn into_id(self) -> Id {
        self.id
    }

    pub(super) fn matches_machine(&self, machine: &Machine) -> bool {
        Some(self.binding) == machine.binding(self.id.expose())
    }

    pub(super) fn same_as(&self, other: &Self) -> bool {
        self.binding == other.binding && self.id.expose() == other.id.expose()
    }
}

pub(super) fn initialize(conn: &Connection, machine: &Machine) -> Result<Row, AuthorityError> {
    conn.execute_batch(
        "CREATE TABLE profile_host (
            singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
            host_id TEXT NOT NULL CHECK (octet_length(host_id) = 45),
            binding BLOB NOT NULL CHECK (octet_length(binding) = 32)
        ) STRICT;",
    )?;
    replace(conn, machine)
}

pub(super) fn replace(conn: &Connection, machine: &Machine) -> Result<Row, AuthorityError> {
    let id = fresh()?;
    let binding = machine
        .binding(id.expose())
        .ok_or(AuthorityError::HostMachine)?;
    conn.execute(
        "INSERT INTO profile_host (singleton, host_id, binding) VALUES (1, ?1, ?2)
         ON CONFLICT(singleton) DO UPDATE SET host_id = excluded.host_id, binding = excluded.binding",
        params![id.expose().as_str(), binding.as_slice()],
    )?;
    Ok(Row { id, binding })
}

pub(super) fn read(conn: &Connection) -> Result<Option<Row>, AuthorityError> {
    let raw = conn
        .query_row(
            "SELECT CAST(host_id AS BLOB), binding FROM profile_host
         WHERE singleton = 1 AND typeof(host_id) = 'text' AND octet_length(host_id) = 45
             AND typeof(binding) = 'blob' AND octet_length(binding) = 32
             AND (SELECT count(*) FROM profile_host) = 1",
            [],
            |row| {
                Ok((
                    Zeroizing::new(row.get::<_, [u8; 45]>(0)?),
                    row.get::<_, [u8; 32]>(1)?,
                ))
            },
        )
        .optional()?;
    Ok(raw.and_then(|(bytes, binding)| {
        let id = std::str::from_utf8(bytes.as_ref()).ok()?;
        valid(id).then(|| Row {
            id: Secret::new(Zeroizing::new(id.to_owned())),
            binding,
        })
    }))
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
