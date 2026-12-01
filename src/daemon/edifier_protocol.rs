use std::time::{Duration, Instant};

use blueman_rs_profile::EdifierCodec;

pub(super) fn encode(codec: EdifierCodec, payload: &[u8]) -> Vec<u8> {
    if codec == EdifierCodec::V1 {
        return packet(payload);
    }
    let (&command, data) = payload.split_first().expect("command required");
    let length = data.len() as u16;
    let mut bytes = vec![0xAA, 0xEC, command, (length >> 8) as u8, length as u8];
    bytes.extend(data.iter().map(|byte| byte ^ 0xA5));
    bytes.push(bytes.iter().fold(0_u8, |sum, byte| sum.wrapping_add(*byte)));
    bytes
}

// Protocol reference: wh201906/mEDIFIER, commit 10056b51 (see THIRD_PARTY_NOTICES).
pub(super) fn packet(payload: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0xAA, payload.len() as u8];
    bytes.extend_from_slice(payload);
    let checksum = bytes
        .iter()
        .fold(8217_u16, |sum, byte| sum.wrapping_add(*byte as u16));
    bytes.extend_from_slice(&checksum.to_be_bytes());
    bytes
}

#[derive(Default)]
pub(super) struct Decoder {
    model: EdifierCodec,
    bytes: Vec<u8>,
    last: Option<Instant>,
}

impl Decoder {
    pub fn new(model: EdifierCodec) -> Self {
        Self {
            model,
            ..Self::default()
        }
    }
    pub(super) fn push(&mut self, bytes: &[u8]) -> Vec<(u8, Vec<u8>)> {
        if self
            .last
            .is_some_and(|last| last.elapsed() > Duration::from_secs(2))
            || self.bytes.len() + bytes.len() > 4096
        {
            self.bytes.clear();
        }
        self.last = Some(Instant::now());
        if bytes.len() > 4096 {
            return vec![];
        }
        self.bytes.extend_from_slice(bytes);
        let mut frames = vec![];
        while let Some(&head) = self.bytes.first() {
            if !matches!(head, 0xBB | 0xCC) {
                self.bytes.remove(0);
                continue;
            }
            if self.model == EdifierCodec::V2 {
                if self.bytes.len() < 5 {
                    break;
                }
                if self.bytes[1] != 0xEC {
                    self.bytes.remove(0);
                    continue;
                }
                let length = u16::from_be_bytes([self.bytes[3], self.bytes[4]]) as usize;
                if length > 2048 {
                    self.bytes.remove(0);
                    continue;
                }
                let size = length + 6;
                if self.bytes.len() < size {
                    break;
                }
                let sum = self.bytes[..size - 1]
                    .iter()
                    .fold(0_u8, |sum, byte| sum.wrapping_add(*byte));
                if self.bytes[size - 1] != sum {
                    self.bytes.remove(0);
                    continue;
                }
                let mut payload = vec![self.bytes[2]];
                payload.extend(self.bytes[5..size - 1].iter().map(|byte| byte ^ 0xA5));
                frames.push((head, payload));
                self.bytes.drain(..size);
                continue;
            }
            if self.bytes.len() < 2 {
                break;
            }
            let size = self.bytes[1] as usize + 4;
            if size == 4 {
                self.bytes.remove(0);
                continue;
            }
            if self.bytes.len() < size {
                break;
            }
            let sum = self.bytes[..size - 2]
                .iter()
                .fold(8217_u16, |sum, byte| sum.wrapping_add(*byte as u16));
            if self.bytes[size - 2..size] != sum.to_be_bytes() {
                self.bytes.remove(0);
                continue;
            }
            frames.push((head, self.bytes[2..size - 2].to_vec()));
            self.bytes.drain(..size);
        }
        frames
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Reply {
    Noise(u8, Option<u8>),
    Game(bool),
    OtherScene,
    Prompt(u8),
    Address(String),
    Firmware([u8; 3]),
    Battery(u8),
    Sleep(Sleep),
    Idle(bool),
    Equalizer(Vec<u16>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Sleep {
    Off,
    Minutes(u8),
    On,
}

pub(super) fn reply(model: EdifierCodec, payload: &[u8]) -> Option<Reply> {
    if model == EdifierCodec::V2 {
        match payload {
            [0xCC | 0xC1, 16, mode @ 1..=5] => return Some(Reply::Noise(*mode, None)),
            [0xCC | 0xC1, 16, mode @ 1..=5, ambient] => {
                return Some(Reply::Noise(*mode, Some(*ambient)))
            }
            [0x08, scene @ 0..=1, 6] => return Some(Reply::Game(*scene == 1)),
            [0x08, _, 6] => return Some(Reply::OtherScene),
            [0x43, 8, 4, bands @ ..] if bands.len() == 24 => {
                return Some(Reply::Equalizer(
                    bands
                        .chunks_exact(6)
                        .map(|band| u16::from_be_bytes([band[2], band[3]]))
                        .collect(),
                ));
            }
            [0xCC | 0xC1 | 0x08 | 0x43, ..] => return None,
            _ => {}
        }
    }
    match payload {
        [0xCC | 0xC1, mode @ 1..=3, ambient] => Some(Reply::Noise(*mode, Some(*ambient))),
        [0x08 | 0x09, enabled @ 0..=1] => Some(Reply::Game(*enabled == 1)),
        [0x05 | 0x06, volume @ 0..=15] => Some(Reply::Prompt(*volume)),
        [0xC6, a, b, c] => Some(Reply::Firmware([*a, *b, *c])),
        [0xD0, percent @ 0..=100] => Some(Reply::Battery(*percent)),
        [0xD7 | 0xD6, enabled @ 0..=1] => Some(Reply::Idle(*enabled == 1)),
        [0xD3, 0] => Some(Reply::Sleep(Sleep::Off)),
        [0xD3, 1] => Some(Reply::Sleep(Sleep::On)),
        [0xD3, 0..=1, minutes @ 1..=180] => Some(Reply::Sleep(Sleep::Minutes(*minutes))),
        [0xC8, a, b, c, d, e, f] => Some(Reply::Address(format!(
            "{a:02X}:{b:02X}:{c:02X}:{d:02X}:{e:02X}:{f:02X}"
        ))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn reply(payload: &[u8]) -> Option<Reply> {
        super::reply(EdifierCodec::V1, payload)
    }

    #[test]
    fn w830_captured_frames_and_separate_codec() {
        let hex = |text: &str| {
            (0..text.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
                .collect::<Vec<_>>()
        };
        for line in include_str!("../../tests/fixtures/w830nb-frames.txt")
            .lines()
            .filter(|line| !line.starts_with('#') && !line.is_empty())
        {
            let mut fields = line.split_whitespace();
            let wire = hex(fields.next().unwrap());
            let plain = hex(fields.next().unwrap());
            let mut decoder = Decoder::new(EdifierCodec::V2);
            assert!(decoder.push(&wire[..2]).is_empty());
            assert_eq!(decoder.push(&wire[2..]), vec![(0xBB, plain)]);
        }
        assert_eq!(
            encode(EdifierCodec::V2, &[0xC6]),
            [0xAA, 0xEC, 0xC6, 0, 0, 0x5C]
        );
        assert_eq!(
            encode(EdifierCodec::V2, &[0x06, 0]),
            [0xAA, 0xEC, 6, 0, 1, 0xA5, 0x42]
        );
        assert_eq!(
            super::reply(EdifierCodec::V2, &[0xCC, 16, 4, 6]),
            Some(Reply::Noise(4, Some(6)))
        );
        assert_eq!(
            super::reply(EdifierCodec::V2, &[0xCC, 16, 5]),
            Some(Reply::Noise(5, None))
        );
        assert_eq!(
            super::reply(EdifierCodec::V2, &[8, 2, 6]),
            Some(Reply::OtherScene)
        );
        let good = [0xBB, 0xEC, 0xD0, 0, 1, 0xC1, 0x39];
        let mut bad = good;
        bad[6] ^= 1;
        let mut decoder = Decoder::new(EdifierCodec::V2);
        assert!(decoder.push(&bad).is_empty());
        assert_eq!(decoder.push(&good), vec![(0xBB, vec![0xD0, 100])]);
        assert_eq!(
            super::reply(EdifierCodec::V2, &[0xD3, 0, 120]),
            Some(Reply::Sleep(Sleep::Minutes(120)))
        );
    }
    #[test]
    fn documented_packets_and_fragmented_responses() {
        assert_eq!(packet(&[0xCC]), [0xAA, 1, 0xCC, 0x21, 0x90]);
        assert_eq!(packet(&[0xC1, 2]), [0xAA, 2, 0xC1, 2, 0x21, 0x88]);
        assert_eq!(packet(&[9, 1]), [0xAA, 2, 9, 1, 0x20, 0xCF]);
        let mut decoder = Decoder::default();
        assert!(decoder.push(&[0xBB]).is_empty());
        assert!(decoder.push(&[3, 0xCC, 2]).is_empty());
        assert_eq!(
            decoder.push(&[6, 0x21, 0xAB]),
            vec![(0xBB, vec![0xCC, 2, 6])]
        );
        assert_eq!(reply(&[0xCC, 2, 6]), Some(Reply::Noise(2, Some(6))));
        assert_eq!(reply(&[8, 0]), Some(Reply::Game(false)));
        assert!(reply(&[0xCC, 4, 6]).is_none());
        assert!(reply(&[8, 2]).is_none());
        assert!(decoder.push(&[0xBB, 2, 8, 0, 0x20, 0xDD]).is_empty());
        assert_eq!(
            decoder.push(&[0xBB, 2, 8, 0, 0x20, 0xDE]),
            vec![(0xBB, vec![8, 0])]
        );
    }

    #[test]
    fn invalid_and_unknown_control_values_are_rejected_by_decoders() {
        assert_eq!(reply(&[5, 0]), Some(Reply::Prompt(0)));
        assert!(reply(&[5, 16]).is_none());
        assert_eq!(reply(&[0xCC, 3, 7]), Some(Reply::Noise(3, Some(7))));
    }

    #[test]
    fn power_and_information_packets_are_validated() {
        assert_eq!(reply(&[0xC6, 1, 0, 1]), Some(Reply::Firmware([1, 0, 1])));
        assert_eq!(reply(&[0xD0, 58]), Some(Reply::Battery(58)));
        assert!(reply(&[0xD0, 101]).is_none());
        assert_eq!(reply(&[0xD3, 0]), Some(Reply::Sleep(Sleep::Off)));
        assert_eq!(reply(&[0xD3, 1]), Some(Reply::Sleep(Sleep::On)));
        assert_eq!(
            reply(&[0xD3, 0, 30]),
            Some(Reply::Sleep(Sleep::Minutes(30)))
        );
        assert!(reply(&[0xD3, 0, 181]).is_none());
        assert_eq!(packet(&[0xCE]), [0xAA, 1, 0xCE, 0x21, 0x92]);
    }
}
