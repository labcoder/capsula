use std::fmt::Write as _;
use std::io::Cursor;

use super::*;

/// One entry of a hand-built archive: its raw name, its bytes, the size its headers claim, whether
/// it's deflated, and the Unix mode it records, if any.
pub(in crate::voice::download) struct Entry {
    name: &'static str,
    data: Vec<u8>,
    claimed: u32,
    deflated: bool,
    mode: Option<u32>,
}

pub(in crate::voice::download) fn entry(name: &'static str, data: &[u8]) -> Entry {
    Entry {
        name,
        data: data.to_vec(),
        claimed: u32::try_from(data.len()).expect("a small entry"),
        deflated: false,
        mode: None,
    }
}

/// As [`entry`], compressed with deflate as one stored block, the way the real archive is deflated.
pub(in crate::voice::download) fn deflated(name: &'static str, data: &[u8]) -> Entry {
    Entry {
        deflated: true,
        ..entry(name, data)
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0_u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// An archive with exactly these entries, names written as given.
pub(in crate::voice::download) fn archive(entries: &[Entry]) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut central = Vec::new();
    for entry in entries {
        let offset = u32::try_from(bytes.len()).expect("a small archive");
        let name = entry.name.as_bytes();
        let name_len = u16::try_from(name.len()).expect("a short name");
        let mut payload = Vec::new();
        if entry.deflated {
            let length = u16::try_from(entry.data.len()).expect("one stored block");
            payload.push(1);
            payload.extend_from_slice(&length.to_le_bytes());
            payload.extend_from_slice(&(!length).to_le_bytes());
        }
        payload.extend_from_slice(&entry.data);
        let stored = u32::try_from(payload.len()).expect("a small entry");
        let crc = crc32(&entry.data);
        let mut fields = Vec::new();
        fields.extend_from_slice(&20_u16.to_le_bytes());
        fields.extend_from_slice(&0_u16.to_le_bytes());
        fields.extend_from_slice(&(u16::from(entry.deflated) * 8).to_le_bytes());
        fields.extend_from_slice(&0_u32.to_le_bytes());
        fields.extend_from_slice(&crc.to_le_bytes());
        fields.extend_from_slice(&stored.to_le_bytes());
        fields.extend_from_slice(&entry.claimed.to_le_bytes());
        fields.extend_from_slice(&name_len.to_le_bytes());
        fields.extend_from_slice(&0_u16.to_le_bytes());
        bytes.extend_from_slice(&0x0403_4b50_u32.to_le_bytes());
        bytes.extend_from_slice(&fields);
        bytes.extend_from_slice(name);
        bytes.extend_from_slice(&payload);
        central.extend_from_slice(&0x0201_4b50_u32.to_le_bytes());
        let made_by: u16 = if entry.mode.is_some() { 0x0314 } else { 20 };
        central.extend_from_slice(&made_by.to_le_bytes());
        central.extend_from_slice(&fields);
        central.extend_from_slice(&[0; 6]);
        central.extend_from_slice(&(entry.mode.unwrap_or(0) << 16).to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name);
    }
    let count = u16::try_from(entries.len()).expect("a few entries");
    let start = u32::try_from(bytes.len()).expect("a small archive");
    let size = u32::try_from(central.len()).expect("a small archive");
    bytes.extend_from_slice(&central);
    bytes.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
    bytes.extend_from_slice(&[0; 4]);
    bytes.extend_from_slice(&count.to_le_bytes());
    bytes.extend_from_slice(&count.to_le_bytes());
    bytes.extend_from_slice(&size.to_le_bytes());
    bytes.extend_from_slice(&start.to_le_bytes());
    bytes.extend_from_slice(&0_u16.to_le_bytes());
    bytes
}

pub(in crate::voice::download) fn hex(data: &[u8]) -> String {
    let mut hex = String::new();
    for byte in Sha256::digest(data) {
        write!(hex, "{byte:02x}").expect("a String takes writes");
    }
    hex
}

pub(in crate::voice::download) fn pin(name: &'static str, data: &[u8]) -> NativeFile {
    NativeFile {
        name,
        bytes: u64::try_from(data.len()).expect("a small entry"),
        sha256: Box::leak(hex(data).into_boxed_str()),
    }
}

pub(in crate::voice::download) const A: &[u8] = b"first library";
pub(in crate::voice::download) const B: &[u8] = b"second library, longer";

/// Extracts `bytes` against its own size and hash into one writer per native.
fn run(bytes: &[u8], natives: &[NativeFile]) -> (Result<(), DownloadError>, Vec<Vec<u8>>) {
    let length = u64::try_from(bytes.len()).expect("a small archive");
    run_pinned(bytes, (length, &hex(bytes)), natives)
}

fn run_pinned(
    bytes: &[u8],
    archive_pin: (u64, &str),
    natives: &[NativeFile],
) -> (Result<(), DownloadError>, Vec<Vec<u8>>) {
    let (_cancel, cancel) = watch::channel(false);
    let mut writers = vec![Vec::new(); natives.len()];
    let result = extract(
        &mut Cursor::new(bytes),
        archive_pin,
        natives,
        &mut writers,
        &cancel,
    );
    (result, writers)
}

#[test]
fn every_pinned_entry_is_copied_and_the_rest_are_never_read() {
    let bytes = archive(&[
        entry("llama.exe", b"a program"),
        entry("b.dll", B),
        entry("LICENSE", b"text"),
        entry("a.dll", A),
    ]);
    let (result, writers) = run(&bytes, &[pin("a.dll", A), pin("b.dll", B)]);
    assert_eq!(result, Ok(()));
    assert_eq!(writers, [A.to_vec(), B.to_vec()]);
}

#[test]
fn an_archive_of_the_wrong_size_or_hash_or_truncated_is_refused_unopened() {
    let bytes = archive(&[entry("a.dll", A)]);
    let natives = [pin("a.dll", A)];
    let length = u64::try_from(bytes.len()).expect("a small archive");
    let hash = hex(&bytes);
    assert_eq!(
        run_pinned(&bytes, (length + 1, &hash), &natives),
        (Err(DownloadError::Size), vec![Vec::new()])
    );
    assert_eq!(
        run_pinned(&bytes, (length, &hex(b"another archive")), &natives),
        (Err(DownloadError::Hash), vec![Vec::new()])
    );
    let truncated = &bytes[..bytes.len() - 1];
    assert_eq!(
        run_pinned(truncated, (length, &hash), &natives),
        (Err(DownloadError::Size), vec![Vec::new()])
    );
}

#[test]
fn a_deflated_entry_comes_out_byte_for_byte() {
    let bytes = archive(&[deflated("a.dll", A), entry("b.dll", B)]);
    assert_eq!(
        run(&bytes, &[pin("a.dll", A), pin("b.dll", B)]),
        (Ok(()), vec![A.to_vec(), B.to_vec()])
    );
}

#[test]
fn a_cancelled_extraction_ends_with_nothing_written() {
    let bytes = archive(&[entry("a.dll", A)]);
    let length = u64::try_from(bytes.len()).expect("a small archive");
    let (_cancel, cancel) = watch::channel(true);
    let mut writers = vec![Vec::new()];
    assert_eq!(
        extract(
            &mut Cursor::new(&bytes),
            (length, &hex(&bytes)),
            &[pin("a.dll", A)],
            &mut writers,
            &cancel,
        ),
        Err(DownloadError::Cancelled)
    );
    assert_eq!(writers, [Vec::<u8>::new()]);
}

#[test]
fn a_pinned_name_that_isnt_a_plain_file_is_never_read() {
    let link = Entry {
        mode: Some(0o120_777),
        ..entry("a.dll", A)
    };
    assert_eq!(
        run(&archive(&[link]), &[pin("a.dll", A)]),
        (Err(DownloadError::Size), vec![Vec::new()])
    );
    assert_eq!(
        run(&archive(&[entry("a.dll/", b"")]), &[pin("a.dll", A)]),
        (Err(DownloadError::Hash), vec![Vec::new()])
    );
}

#[test]
fn a_missing_pinned_entry_is_refused() {
    let bytes = archive(&[entry("a.dll", A)]);
    let (result, _) = run(&bytes, &[pin("a.dll", A), pin("b.dll", B)]);
    assert_eq!(result, Err(DownloadError::Hash));
}

#[test]
fn an_entry_of_the_wrong_size_or_hash_is_refused() {
    let bytes = archive(&[entry("a.dll", A)]);
    let wrong_hash = NativeFile {
        sha256: Box::leak(hex(b"first librarx").into_boxed_str()),
        ..pin("a.dll", A)
    };
    assert_eq!(run(&bytes, &[wrong_hash]).0, Err(DownloadError::Hash));
    let wrong_size = NativeFile {
        bytes: 14,
        ..pin("a.dll", A)
    };
    assert_eq!(
        run(&bytes, &[wrong_size]),
        (Err(DownloadError::Size), vec![Vec::new()])
    );
}

/// A canary on zip's own declared-size limit, which stops this entry before the writer sees a byte.
#[test]
fn an_entry_longer_than_its_pin_is_refused_before_anything_is_written() {
    let long = vec![7_u8; 4096];
    let bytes = archive(&[Entry {
        claimed: 13,
        ..entry("a.dll", &long)
    }]);
    let short = NativeFile {
        bytes: 13,
        ..pin("a.dll", &long)
    };
    assert_eq!(
        run(&bytes, &[short]),
        (Err(DownloadError::Hash), vec![Vec::new()])
    );
}

#[test]
fn a_name_that_differs_from_a_pin_only_in_case_is_never_written() {
    for entries in [
        [entry("llama.dll", A), entry("LLAMA.DLL", B)],
        [entry("LLAMA.DLL", B), entry("llama.dll", A)],
    ] {
        assert_eq!(
            run(&archive(&entries), &[pin("llama.dll", A)]),
            (Ok(()), vec![A.to_vec()])
        );
    }
}

#[test]
fn duplicate_names_are_refused_before_anything_is_read() {
    let bytes = archive(&[entry("a.dll", A), entry("a.dll", A)]);
    assert_eq!(
        run(&bytes, &[pin("a.dll", A)]),
        (Err(DownloadError::Hash), vec![Vec::new()])
    );
}

#[test]
fn a_name_with_a_folder_or_drive_is_never_written_even_when_it_ends_in_a_pin() {
    let hostile = [
        "x/a.dll",
        "../a.dll",
        "..\\a.dll",
        "x\\a.dll",
        "/a.dll",
        "C:a.dll",
        "C:\\a.dll",
        "C:/a.dll",
    ];
    let entries = hostile
        .iter()
        .map(|&name| entry(name, b"hostile bytes"))
        .collect::<Vec<_>>();
    let bytes = archive(&entries);
    assert_eq!(
        run(&bytes, &[pin("a.dll", A)]),
        (Err(DownloadError::Hash), vec![Vec::new()]),
        "only hostile names: the pin is missing"
    );
    let mut entries = entries;
    entries.push(entry("a.dll", A));
    let bytes = archive(&entries);
    assert_eq!(
        run(&bytes, &[pin("a.dll", A)]),
        (Ok(()), vec![A.to_vec()]),
        "only the top-level entry is copied"
    );
}
