//! PDFs that a model reads. They go as they are, after a look at what every provider would refuse.
//!
//! Whether one needs a password is translated from opencode's `packages/core/src/pdf.ts` (MIT).

use std::collections::HashMap;

use aes::Aes128;
use aes::cipher::{BlockCipherEncrypt, KeyInit};
use md5::Md5;
use regex::bytes::Regex;
use sha2::{Digest, Sha256, Sha384, Sha512};

use crate::media::Media;

pub const MIME: &str = "application/pdf";
/// In base64 it is a third longer, and has to fit into `Takes::room`.
const MAX_BYTES: usize = 19_000_000;

/// The standard security handler pads every password to 32 bytes with this, so it also stands for an
/// empty one.
const PADDING: [u8; 32] = *b"\x28\xbf\x4e\x5e\x4e\x75\x8a\x41\x64\x00\x4e\x56\xff\xfa\x01\x08\
    \x2e\x2e\x00\xb6\xd0\x68\x3e\x80\x2f\x0c\xa9\xfe\x64\x53\x69\x7a";
/// A file that means harm can nest its values as deep as it is long.
const MAX_DEPTH: usize = 32;
/// Longer than any value that is looked for, and short enough to try again elsewhere.
const MAX_VALUE: usize = 64 * 1024;
const MAX_TRIES: usize = 16;

pub fn is_pdf(bytes: &[u8]) -> bool {
    bytes.starts_with(b"%PDF-")
}

pub(crate) fn checked(name: String, bytes: Vec<u8>) -> Result<Media, String> {
    if bytes.len() > MAX_BYTES {
        let (size, most) = (bytes.len().div_ceil(1_000_000), MAX_BYTES / 1_000_000);
        return Err(format!("it has {size} MB, and {most} MB is the most"));
    }
    if needs_password(&bytes) {
        return Err("it needs a password. Save a copy without one".into());
    }
    Ok(Media {
        name,
        mime: MIME,
        pages: pages(&bytes),
        bytes,
        ..Media::default()
    })
}

/// None are found in a file that keeps them compressed.
fn pages(bytes: &[u8]) -> u32 {
    let page = Regex::new(r"/Type\s*/Page\b").expect("a fixed pattern");
    u32::try_from(page.find_iter(bytes).count()).unwrap_or(u32::MAX)
}

/// Whether it can only be opened with a password. One that only forbids something, such as printing,
/// opens without, and providers read it. What cannot be understood here is assumed to open.
fn needs_password(bytes: &[u8]) -> bool {
    encryption(bytes).is_some_and(|found| locked(bytes, &found).unwrap_or(false))
}

fn locked(bytes: &[u8], encrypt: &HashMap<&[u8], Value>) -> Option<bool> {
    let number = |key: &str| match encrypt.get(key.as_bytes()) {
        Some(Value::Number(number)) => Some(*number),
        _ => None,
    };
    let text = |key: &str| match encrypt.get(key.as_bytes()) {
        Some(Value::Text(text)) => Some(text.as_slice()),
        _ => None,
    };
    if let Some(Value::Name(filter)) = encrypt.get(&b"Filter"[..])
        && *filter != b"Standard"
    {
        // These open only with the certificate of whom it is for.
        return Some(true);
    }
    let (revision, owner, user) = (number("R")?, text("O")?, text("U")?);
    if revision >= 5 {
        let hash = hardened(user.get(32..40)?, revision)?;
        return Some(hash != user[..32]);
    }
    let first = last_value(bytes, b"/ID", |value| match value {
        Value::List(mut list) if !list.is_empty() => match list.swap_remove(0) {
            Value::Text(id) => Some(id),
            _ => None,
        },
        _ => None,
    });
    let first = first.unwrap_or_default();
    let length = match (number("V"), number("Length")) {
        (Some(4), _) => 16,
        (_, Some(bits)) if revision != 2 => usize::try_from(bits / 8).ok()?.clamp(5, 16),
        _ => 5,
    };
    let plain_info = matches!(
        encrypt.get(&b"EncryptMetadata"[..]),
        Some(Value::Bool(false))
    );
    // Algorithm 2 of ISO 32000-1, for the empty password.
    let mut hash = Md5::new();
    hash.update(PADDING);
    hash.update(owner.get(..32)?);
    // Written as a signed or an unsigned number. The low 32 bits are the same.
    #[allow(clippy::cast_possible_truncation)]
    hash.update((number("P").unwrap_or(0) as i32).to_le_bytes());
    hash.update(&first);
    if revision >= 4 && plain_info {
        hash.update([0xff; 4]);
    }
    let mut key = hash.finalize()[..length].to_vec();
    if revision < 3 {
        return Some(rc4(&key, &PADDING) != user.get(..32)?);
    }
    for _ in 0..50 {
        key = Md5::digest(&key)[..length].to_vec();
    }
    let start = Md5::new().chain_update(PADDING).chain_update(&first);
    let check = (0..20).fold(start.finalize().to_vec(), |data, round| {
        let key: Vec<u8> = key.iter().map(|byte| byte ^ round).collect();
        rc4(&key, &data)
    });
    Some(check != user.get(..16)?)
}

/// The hash of the empty password for AES-256: SHA-256 at revision 5, and algorithm 2.B of ISO 32000-2
/// at 6.
fn hardened(salt: &[u8], revision: i64) -> Option<Vec<u8>> {
    let mut key = Sha256::digest(salt).to_vec();
    if revision == 5 {
        return Some(key);
    }
    let (mut round, mut last) = (0, 0);
    while round < 64 || last > round - 32 {
        let cipher = Aes128::new_from_slice(&key[..16]).ok()?;
        let mut before: [u8; 16] = key[16..32].try_into().ok()?;
        let mut data = key.repeat(64);
        for block in data.as_chunks_mut::<16>().0 {
            for (byte, before) in block.iter_mut().zip(before) {
                *byte ^= before;
            }
            cipher.encrypt_block(block.into());
            before = *block;
        }
        let sum: u32 = data[..16].iter().map(|byte| u32::from(*byte)).sum();
        key = match sum % 3 {
            0 => Sha256::digest(&data).to_vec(),
            1 => Sha384::digest(&data).to_vec(),
            _ => Sha512::digest(&data).to_vec(),
        };
        last = i32::from(*data.last()?);
        round += 1;
    }
    key.truncate(32);
    Some(key)
}

fn rc4(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut state: [u8; 256] = std::array::from_fn(|at| at.to_le_bytes()[0]);
    let mut j = 0_u8;
    for i in 0..256 {
        j = j.wrapping_add(state[i]).wrapping_add(key[i % key.len()]);
        state.swap(i, j.into());
    }
    let (mut i, mut j) = (0_u8, 0_u8);
    let coded = data.iter().map(|byte| {
        i = i.wrapping_add(1);
        j = j.wrapping_add(state[usize::from(i)]);
        state.swap(i.into(), j.into());
        let sum = state[usize::from(i)].wrapping_add(state[usize::from(j)]);
        byte ^ state[usize::from(sum)]
    });
    coded.collect()
}

/// What the newest trailer says about encryption, there or in an object of its own. That is never
/// compressed, so it is found as plain text.
fn encryption(bytes: &[u8]) -> Option<HashMap<&[u8], Value<'_>>> {
    match last_value(bytes, b"/Encrypt", Some)? {
        Value::Map(map) => Some(map),
        Value::Reference(number, generation) => {
            let head = format!("{number} {generation} obj");
            let is_whole = |at: &usize| *at == 0 || !bytes[at - 1].is_ascii_digit();
            let at = all(bytes, head.as_bytes()).into_iter().rfind(is_whole)?;
            match parse(window(bytes, at + head.len()), 0, 0)?.0 {
                Value::Map(map) => Some(map),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The value after the last `key` that `take` accepts.
fn last_value<'a, T>(
    bytes: &'a [u8],
    key: &[u8],
    take: impl Fn(Value<'a>) -> Option<T>,
) -> Option<T> {
    let is_whole = |at: &usize| {
        let next = bytes.get(at + key.len());
        !next.is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'#')
    };
    let places = all(bytes, key).into_iter().filter(is_whole);
    let values = places.rev().take(MAX_TRIES);
    values
        .filter_map(|at| parse(window(bytes, at + key.len()), 0, 0))
        .find_map(|(value, _)| take(value))
}

fn all(bytes: &[u8], part: &[u8]) -> Vec<usize> {
    let part = regex::escape(&String::from_utf8_lossy(part));
    let found = Regex::new(&part).expect("an escaped text");
    found.find_iter(bytes).map(|one| one.start()).collect()
}

fn window(bytes: &[u8], start: usize) -> &[u8] {
    &bytes[start..bytes.len().min(start + MAX_VALUE)]
}

enum Value<'a> {
    Name(&'a [u8]),
    Number(i64),
    Bool(bool),
    Text(Vec<u8>),
    Map(HashMap<&'a [u8], Value<'a>>),
    List(Vec<Value<'a>>),
    Reference(u64, u64),
    Other,
}

/// The value at `start`, and where it ends.
fn parse(text: &[u8], start: usize, depth: usize) -> Option<(Value<'_>, usize)> {
    if depth > MAX_DEPTH {
        return None;
    }
    let start = skip(text, start);
    let rest = text.get(start..)?;
    if rest.starts_with(b"<<") {
        let (mut map, mut at) = (HashMap::new(), skip(text, start + 2));
        while !text.get(at..)?.starts_with(b">>") {
            let (Value::Name(key), end) = parse(text, at, depth + 1)? else {
                return None;
            };
            let (value, end) = parse(text, end, depth + 1)?;
            map.insert(key, value);
            at = skip(text, end);
        }
        return Some((Value::Map(map), at + 2));
    }
    match rest.first()? {
        b'<' => {
            let end = rest.iter().position(|byte| *byte == b'>')?;
            let digit = |byte: &u8| char::from(*byte).to_digit(16);
            let digits: Vec<u32> = rest[..end].iter().filter_map(digit).collect();
            let pairs = digits.chunks(2);
            let bytes = pairs.map(|pair| pair[0] * 16 + pair.get(1).unwrap_or(&0));
            let bytes = bytes.filter_map(|byte| u8::try_from(byte).ok());
            Some((Value::Text(bytes.collect()), start + end + 1))
        }
        b'(' => literal(text, start),
        b'[' => {
            let (mut list, mut at) = (Vec::new(), skip(text, start + 1));
            while *text.get(at)? != b']' {
                let (value, end) = parse(text, at, depth + 1)?;
                list.push(value);
                at = skip(text, end);
            }
            Some((Value::List(list), at + 1))
        }
        _ => word(text, start),
    }
}

/// A name, a number, `true`, or a reference such as `12 0 R`.
fn word(text: &[u8], start: usize) -> Option<(Value<'_>, usize)> {
    let is_end = |byte: &u8| is_space(*byte) || b"()<>[]{}/%".contains(byte);
    let read = |start: usize| {
        let rest = text.get(start..)?;
        let slash = usize::from(rest.first() == Some(&b'/'));
        let end = rest[slash..].iter().position(is_end);
        let end = end.map_or(rest.len(), |end| end + slash);
        Some((&rest[..end], start + end))
    };
    let (word, end) = read(start)?;
    if word.is_empty() {
        return None;
    }
    if let Some(name) = word.strip_prefix(b"/") {
        return Some((Value::Name(name), end));
    }
    let number = |word: &[u8]| std::str::from_utf8(word).ok()?.parse::<i64>().ok();
    let value = match word {
        b"true" => Value::Bool(true),
        b"false" => Value::Bool(false),
        _ => match number(word) {
            Some(number) => Value::Number(number),
            None => Value::Other,
        },
    };
    if let Value::Number(first) = value
        && let Some((second, after)) = read(skip(text, end))
        && let (Ok(first), Some(Ok(second))) =
            (u64::try_from(first), number(second).map(u64::try_from))
        && let Some((b"R", last)) = read(skip(text, after))
    {
        return Some((Value::Reference(first, second), last));
    }
    Some((value, end))
}

fn literal(text: &[u8], start: usize) -> Option<(Value<'_>, usize)> {
    let (mut bytes, mut depth, mut at) = (Vec::new(), 0, start);
    loop {
        let byte = *text.get(at)?;
        at += 1;
        match byte {
            b'(' => {
                depth += 1;
                if depth == 1 {
                    continue;
                }
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some((Value::Text(bytes), at));
                }
            }
            b'\\' => {
                let next = *text.get(at)?;
                at += 1;
                bytes.push(match next {
                    b'0'..=b'7' => {
                        let digits = text[at - 1..].iter().take(3);
                        let digits: Vec<u8> = digits
                            .take_while(|digit| (b'0'..=b'7').contains(digit))
                            .map(|digit| digit - b'0')
                            .collect();
                        at += digits.len() - 1;
                        digits
                            .iter()
                            .fold(0, |sum: u8, digit| sum.wrapping_mul(8).wrapping_add(*digit))
                    }
                    // A line that goes on.
                    b'\r' | b'\n' => {
                        at += usize::from(next == b'\r' && text.get(at) == Some(&b'\n'));
                        continue;
                    }
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    b'b' => 8,
                    b'f' => 12,
                    other => other,
                });
                continue;
            }
            _ => {}
        }
        bytes.push(byte);
    }
}

fn is_space(byte: u8) -> bool {
    matches!(byte, 0 | b'\t' | b'\n' | 12 | b'\r' | b' ')
}

/// Past spaces and comments.
fn skip(text: &[u8], start: usize) -> usize {
    let mut at = start;
    while let Some(byte) = text.get(at) {
        if *byte == b'%' {
            let is_end = |byte: &u8| matches!(byte, b'\r' | b'\n');
            at += text[at..]
                .iter()
                .position(is_end)
                .unwrap_or(text.len() - at);
        } else if is_space(*byte) {
            at += 1;
        } else {
            break;
        }
    }
    at.min(text.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Made with qpdf (pikepdf 10) and pypdf, each kind once with an empty password to open it and once
    /// with a real one.
    #[test]
    fn a_file_that_needs_a_password_is_told_from_one_that_only_forbids_something() {
        for kind in ["r2", "r3", "r4", "r4m", "r5", "r6"] {
            for (state, locked) in [("open", false), ("locked", true)] {
                let path = format!(
                    "{}/tests/pdf/{kind}_{state}.pdf",
                    env!("CARGO_MANIFEST_DIR")
                );
                let bytes = std::fs::read(path).unwrap();
                assert!(is_pdf(&bytes));
                assert_eq!(needs_password(&bytes), locked, "{kind} {state}");
            }
        }
    }

    #[test]
    fn an_ordinary_file_goes_as_it_is_with_its_pages_counted() {
        let bytes = include_bytes!("../tests/pdf/plain.pdf").to_vec();
        let made = checked("a.pdf".into(), bytes.clone()).unwrap();
        assert_eq!((made.pages, made.mime), (2, MIME));
        assert_eq!(made.bytes, bytes);
        assert_eq!(made.label(), "[PDF a.pdf]");
    }

    #[test]
    fn one_that_is_accepted_fits_into_a_request() {
        let sized = |size: usize| {
            let mut bytes = b"%PDF-1.7".to_vec();
            bytes.resize(size, b' ');
            checked("a.pdf".into(), bytes)
        };
        let room = crate::protocol::Takes::default().room;
        assert!(sized(MAX_BYTES).is_ok() && MAX_BYTES.div_ceil(3) * 4 <= room);
        let why = sized(MAX_BYTES + 1).unwrap_err();
        assert_eq!(why, "it has 20 MB, and 19 MB is the most");
    }

    #[test]
    fn a_hostile_file_ends_the_search_and_not_the_program() {
        let nested = [b"%PDF-1.7 /Encrypt ".as_slice(), &b"[".repeat(3_000_000)].concat();
        let many = b"%PDF-1.7 /Encrypt (".repeat(200_000);
        let cut = b"%PDF-1.7 /Encrypt << /R 4 /O (a\\";
        let short = b"%PDF-1.7 /Encrypt << /Filter /Standard /R 6 /V 5 /O (a) /U (b) >>";
        let odd = b"%PDF-1.7 /Encrypt << /Filter /Standard /R 3 /Length -9 /O (a) /U (b) >>";
        for bytes in [&nested[..], &many, cut, short, odd] {
            assert!(!needs_password(bytes));
        }
    }

    #[test]
    fn every_way_to_write_a_text_is_read() {
        let text = |written: &str| match parse(written.as_bytes(), 0, 0) {
            Some((Value::Text(text), _)) => text,
            _ => panic!("{written}"),
        };
        assert_eq!(
            text("% a comment\n(a(b)\\)\\101\\7z\\\r\nq\\n)"),
            b"a(b))A\x07zq\n"
        );
        assert_eq!(text("<48 6 5F>"), b"\x48\x65\xF0");
    }
}
