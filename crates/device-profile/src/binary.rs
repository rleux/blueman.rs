//! Version 1 records: BTDB, u16 LE version, u8 kind, zero reserved byte,
//! u32 LE payload length, u32 LE CRC32 (header without CRC + payload), Postcard payload.
//! Changing the schema's field/variant order requires a format version bump.

use crate::{DeviceIndex, Profile};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{fmt, io::Read};

mod validate;

pub const VERSION: u16 = 1;
pub const MAX_PROFILE_BYTES: usize = 256 * 1024;
pub const MAX_INDEX_BYTES: usize = 1024 * 1024;
pub const MAX_ITEMS: usize = 256;
pub const MAX_DEVICES: usize = 4096;
const HEADER: usize = 16;

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Header,
    Version(u16),
    WrongKind,
    TooLarge,
    Checksum,
    TrailingData,
    Payload(postcard::Error),
    Invalid(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "Profile I/O: {error}"),
            Self::Header => f.write_str("Invalid profile record header"),
            Self::Version(version) => write!(f, "Unsupported profile format version {version}"),
            Self::WrongKind => f.write_str("Wrong profile record kind"),
            Self::TooLarge => f.write_str("Profile record exceeds size limit"),
            Self::Checksum => f.write_str("Profile record checksum mismatch"),
            Self::TrailingData => f.write_str("Trailing data in profile record"),
            Self::Payload(error) => write!(f, "Invalid profile payload: {error}"),
            Self::Invalid(reason) => write!(f, "Invalid device description: {reason}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<postcard::Error> for Error {
    fn from(error: postcard::Error) -> Self {
        Self::Payload(error)
    }
}

pub fn encode_profile(profile: &Profile) -> Result<Vec<u8>, Error> {
    validate::profile(profile)?;
    encode(profile, 2, MAX_PROFILE_BYTES)
}

pub fn decode_profile(bytes: &[u8]) -> Result<Profile, Error> {
    read_profile(bytes)
}

/// Reads exactly one record; rejects oversized lengths before allocating its payload.
pub fn read_profile(reader: impl Read) -> Result<Profile, Error> {
    let profile = read(reader, 2, MAX_PROFILE_BYTES)?;
    validate::profile(&profile)?;
    Ok(profile)
}

pub fn encode_index(index: &DeviceIndex) -> Result<Vec<u8>, Error> {
    validate::index(index)?;
    encode(index, 1, MAX_INDEX_BYTES)
}

pub fn decode_index(bytes: &[u8]) -> Result<DeviceIndex, Error> {
    read_index(bytes)
}

pub fn read_index(reader: impl Read) -> Result<DeviceIndex, Error> {
    let index = read(reader, 1, MAX_INDEX_BYTES)?;
    validate::index(&index)?;
    Ok(index)
}

fn checksum(header: &[u8], payload: &[u8]) -> u32 {
    let mut crc = crc32fast::Hasher::new();
    crc.update(header);
    crc.update(payload);
    crc.finalize()
}

pub(crate) fn encode(value: &impl Serialize, kind: u8, limit: usize) -> Result<Vec<u8>, Error> {
    let size = postcard::serialize_with_flavor(value, postcard::ser_flavors::Size::default())?;
    if size > limit {
        return Err(Error::TooLarge);
    }
    let mut bytes = vec![0; HEADER + size];
    bytes[..4].copy_from_slice(b"BTDB");
    bytes[4..6].copy_from_slice(&VERSION.to_le_bytes());
    bytes[6] = kind;
    bytes[8..12].copy_from_slice(&(size as u32).to_le_bytes());
    postcard::to_slice(value, &mut bytes[HEADER..])?;
    let crc = checksum(&bytes[..12], &bytes[HEADER..]);
    bytes[12..HEADER].copy_from_slice(&crc.to_le_bytes());
    Ok(bytes)
}

pub(crate) fn read<T: DeserializeOwned>(
    mut reader: impl Read,
    kind: u8,
    limit: usize,
) -> Result<T, Error> {
    let mut header = [0; HEADER];
    reader.read_exact(&mut header)?;
    if &header[..4] != b"BTDB" || header[7] != 0 {
        return Err(Error::Header);
    }
    let version = u16::from_le_bytes([header[4], header[5]]);
    if version != VERSION {
        return Err(Error::Version(version));
    }
    if header[6] != kind {
        return Err(Error::WrongKind);
    }
    let length = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
    if length > limit {
        return Err(Error::TooLarge);
    }
    let mut payload = vec![0; length];
    reader.read_exact(&mut payload)?;
    let mut extra = [0];
    if reader.read(&mut extra)? != 0 {
        return Err(Error::TrailingData);
    }
    if checksum(&header[..12], &payload) != u32::from_le_bytes(header[12..].try_into().unwrap()) {
        return Err(Error::Checksum);
    }
    let (value, rest) = postcard::take_from_bytes(&payload)?;
    if !rest.is_empty() {
        return Err(Error::TrailingData);
    }
    Ok(value)
}

// Postcard borrows strings from the already size-limited payload before copying.
// Sequences also need an item limit: their elements can consume zero wire bytes.
fn sequence<'de, D, T, const LIMIT: usize>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Visitor<T, const LIMIT: usize>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>, const LIMIT: usize> serde::de::Visitor<'de> for Visitor<T, LIMIT> {
        type Value = Vec<T>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "at most {LIMIT} items")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<T>, A::Error> {
            use serde::de::Error;
            if seq.size_hint().is_some_and(|length| length > LIMIT) {
                return Err(A::Error::custom("too many items"));
            }
            let mut values = Vec::new();
            while let Some(value) = seq.next_element()? {
                if values.len() == LIMIT {
                    return Err(A::Error::custom("too many items"));
                }
                values.push(value);
            }
            Ok(values)
        }
    }
    deserializer.deserialize_seq(Visitor::<T, LIMIT>(std::marker::PhantomData))
}

fn serialize_sequence<S: serde::Serializer, T: Serialize>(
    values: &[T],
    serializer: S,
    limit: usize,
) -> Result<S::Ok, S::Error> {
    if values.len() > limit {
        return Err(serde::ser::Error::custom("too many items"));
    }
    values.serialize(serializer)
}

pub(crate) mod items {
    use super::*;
    pub fn serialize<S: serde::Serializer, T: Serialize>(
        values: &[T],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serialize_sequence(values, serializer, MAX_ITEMS)
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
        deserializer: D,
    ) -> Result<Vec<T>, D::Error> {
        sequence::<D, T, MAX_ITEMS>(deserializer)
    }
}

pub(crate) mod entries {
    use super::*;
    pub fn serialize<S: serde::Serializer, T: Serialize>(
        values: &[T],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serialize_sequence(values, serializer, MAX_DEVICES)
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
        deserializer: D,
    ) -> Result<Vec<T>, D::Error> {
        sequence::<D, T, MAX_DEVICES>(deserializer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_limit_applies_even_when_elements_consume_no_bytes() {
        let mut decoder = postcard::Deserializer::from_bytes(&[255, 255, 255, 255, 15]);
        assert!(items::deserialize::<_, ()>(&mut decoder).is_err());
    }
}
