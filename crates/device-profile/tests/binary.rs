#![cfg(feature = "binary")]

use blueman_rs_profile::{binary::*, *};
use std::{io::Read, rc::Rc};

include!("../../../tests/fixtures/extension-profile.rs");

fn record(payload: &[u8], kind: u8) -> Vec<u8> {
    let mut bytes = b"BTDB\x01\x00\x00\x00".to_vec();
    bytes[6] = kind;
    bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    let mut crc = crc32fast::Hasher::new();
    crc.update(&bytes);
    crc.update(payload);
    bytes.extend_from_slice(&crc.finalize().to_le_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

#[test]
fn roundtrip_profile_and_small_index_for_hundreds_of_devices() {
    let profile = fixture_profile();
    let bytes = encode_profile(&profile).unwrap();
    // Freeze a nonempty v1 record as well as the empty-index golden below.
    assert_eq!(bytes.len(), 781);
    assert_eq!(&bytes[12..16], &[211, 203, 9, 117]);
    let decoded = decode_profile(&bytes).unwrap();
    assert_eq!(&decoded, profile.as_ref());
    assert_eq!(encode_profile(&decoded).unwrap(), bytes);
    let index = DeviceIndex {
        entries: (0..500)
            .map(|i| IndexEntry {
                id: format!("device-{i}"),
                plugin: "Edifier".into(),
                matching: MatchKey::Service(format!("{i:08x}-0000-4000-8000-000000000001")),
            })
            .collect(),
    };
    let index_bytes = encode_index(&index).unwrap();
    assert_eq!(decode_index(&index_bytes).unwrap(), index);
    assert!(index_bytes.len() / 500 < 100);
    assert_eq!(
        IndexEntry::from_profile(&decoded).matching,
        MatchKey::Service("f00d0001-0000-4000-8000-000000000001".into())
    );
}

#[test]
fn empty_index_has_stable_version_one_bytes() {
    let golden = [
        66, 84, 68, 66, 1, 0, 1, 0, 1, 0, 0, 0, 166, 136, 106, 157, 0,
    ];
    let index = DeviceIndex { entries: vec![] };
    assert_eq!(encode_index(&index).unwrap(), golden);
    assert_eq!(decode_index(&golden).unwrap(), index);
}

#[test]
fn damaged_wrong_version_and_wrong_kind_records_are_rejected() {
    let bytes = encode_profile(&fixture_profile()).unwrap();
    for length in 0..bytes.len() {
        assert!(
            decode_profile(&bytes[..length]).is_err(),
            "accepted truncation at {length}"
        );
    }
    let mut changed = bytes.clone();
    changed[0] ^= 1;
    assert!(matches!(decode_profile(&changed), Err(Error::Header)));
    changed = bytes.clone();
    changed[7] = 1;
    assert!(matches!(decode_profile(&changed), Err(Error::Header)));
    changed = bytes.clone();
    changed[4] = 2;
    assert!(matches!(decode_profile(&changed), Err(Error::Version(2))));
    assert!(matches!(decode_index(&bytes), Err(Error::WrongKind)));
    changed = bytes.clone();
    changed[20] ^= 1;
    assert!(matches!(decode_profile(&changed), Err(Error::Checksum)));
    changed = bytes.clone();
    changed[12] ^= 1;
    assert!(matches!(decode_profile(&changed), Err(Error::Checksum)));
    changed = bytes.clone();
    changed.push(0);
    assert!(matches!(decode_profile(&changed), Err(Error::TrailingData)));
    let mut payload = bytes[16..].to_vec();
    payload.push(0);
    assert!(matches!(
        decode_profile(&record(&payload, 2)),
        Err(Error::TrailingData)
    ));
}

#[test]
fn oversized_lengths_are_rejected_before_reading_payload() {
    struct HeaderOnly(std::io::Cursor<Vec<u8>>);
    impl Read for HeaderOnly {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            assert!(
                self.0.position() < 16,
                "attempted to read oversized payload"
            );
            self.0.read(buf)
        }
    }
    let mut bytes = encode_profile(&fixture_profile()).unwrap();
    bytes[8..12].copy_from_slice(&((MAX_PROFILE_BYTES + 1) as u32).to_le_bytes());
    assert!(matches!(
        read_profile(HeaderOnly(std::io::Cursor::new(bytes))),
        Err(Error::TooLarge)
    ));
    let mut profile = fixture_profile().as_ref().clone();
    profile.name = "x".repeat(MAX_PROFILE_BYTES);
    assert!(matches!(encode_profile(&profile), Err(Error::TooLarge)));
}

#[test]
fn hostile_collection_lengths_and_unknown_tags_are_rejected() {
    // Index count of u32::MAX, with no storage for the claimed entries.
    assert!(decode_index(&record(&[255, 255, 255, 255, 15], 1)).is_err());
    let mut profile = fixture_profile().as_ref().clone();
    profile.menu = vec![MenuItem::Separator; MAX_ITEMS + 1];
    assert!(encode_profile(&profile).is_err());
    assert!(decode_profile(&record(&[255; 20], 2)).is_err());
}

#[test]
fn bad_references_and_policies_fail_on_both_sides_of_the_boundary() {
    let original = fixture_profile();
    let mutations: Vec<fn(&mut Profile)> = vec![
        |p| p.id = "../escape".into(),
        |p| p.controls.push(p.controls[0].clone()),
        |p| p.controls[1].kind = Kind::Number { min: 5, max: 1 },
        |p| p.controls[0].readback.retries = 1000,
        |p| p.query_timeout_ms = u64::MAX,
        |p| p.controls[0].writes[0].bytes = vec![],
        |p| {
            p.controls[0].writes[0].bytes = vec![Byte::Value {
                source: Source::Requested,
                add: i32::MAX,
            }]
        },
        |p| p.controls[0].expected.early_by = -1,
        |p| {
            p.menu.push(MenuItem::Toggle {
                control: "missing".into(),
                tooltip: None,
                unknown_tip: None,
            })
        },
        |p| {
            p.menu.push(MenuItem::Toggle {
                control: "alert-level".into(),
                tooltip: None,
                unknown_tip: None,
            })
        },
        |p| p.backend = Backend::Hidpp(1),
    ];
    for mutate in mutations {
        let mut profile = original.as_ref().clone();
        mutate(&mut profile);
        assert!(matches!(encode_profile(&profile), Err(Error::Invalid(_))));
        let raw = postcard::to_allocvec(&profile).unwrap();
        assert!(matches!(
            decode_profile(&record(&raw, 2)),
            Err(Error::Invalid(_))
        ));
    }
    let entry = IndexEntry::from_profile(&original);
    for duplicate in [
        entry.clone(),
        IndexEntry {
            id: "other".into(),
            ..entry.clone()
        },
    ] {
        assert!(encode_index(&DeviceIndex {
            entries: vec![entry.clone(), duplicate]
        })
        .is_err());
    }
}
