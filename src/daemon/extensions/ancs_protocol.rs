const LIMITS: &[(u8, usize)] = &[(0, 256), (1, 256), (2, 256), (3, 2048)];
const MAX_RESPONSE: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Event {
    pub kind: u8,
    pub flags: u8,
    pub category: u8,
    pub uid: u32,
}

impl Event {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let [kind @ 0..=2, flags, category, _, a, b, c, d] = *bytes else {
            return None;
        };
        Some(Self {
            kind,
            flags,
            category,
            uid: u32::from_le_bytes([a, b, c, d]),
        })
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct Attributes {
    pub app: String,
    pub title: String,
    pub subtitle: String,
    pub message: String,
}

pub(super) fn request(uid: u32) -> Vec<u8> {
    let mut bytes = vec![0];
    bytes.extend(uid.to_le_bytes());
    for &(id, limit) in LIMITS {
        bytes.push(id);
        if matches!(id, 1..=3) {
            bytes.extend((limit as u16).to_le_bytes());
        }
    }
    bytes
}

// ANCS responses have no frame length and may be split at any byte boundary.
// We know the expected UID, attribute order, and maximum size from our request.
pub(super) struct Decoder {
    uid: u32,
    bytes: Vec<u8>,
}

impl Decoder {
    pub fn new(uid: u32) -> Self {
        Self {
            uid,
            bytes: Vec::new(),
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Result<Option<Attributes>, String> {
        if bytes.len() > MAX_RESPONSE.saturating_sub(self.bytes.len()) {
            return Err("ANCS response exceeds the size limit".into());
        }
        self.bytes.extend_from_slice(bytes);
        let bytes = &self.bytes;
        if bytes.len() < 5 {
            return Ok(None);
        }
        if bytes[0] != 0 || bytes[1..5] != self.uid.to_le_bytes() {
            return Err("Unexpected ANCS response identifier".into());
        }
        let mut offset = 5;
        let mut values = Vec::with_capacity(4);
        for &(id, limit) in LIMITS {
            if bytes.len() < offset + 3 {
                return Ok(None);
            }
            let length = u16::from_le_bytes([bytes[offset + 1], bytes[offset + 2]]) as usize;
            if bytes[offset] != id || length > limit {
                return Err("Invalid ANCS attribute or length".into());
            }
            offset += 3;
            if bytes.len() < offset + length {
                return Ok(None);
            }
            values.push(String::from_utf8_lossy(&bytes[offset..offset + length]).into_owned());
            offset += length;
        }
        if offset != bytes.len() {
            return Err("Trailing data in ANCS response".into());
        }
        let mut values = values.into_iter();
        Ok(Some(Attributes {
            app: values.next().unwrap(),
            title: values.next().unwrap(),
            subtitle: values.next().unwrap(),
            message: values.next().unwrap(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn response(uid: u32) -> Vec<u8> {
        let mut bytes = vec![0];
        bytes.extend(uid.to_le_bytes());
        for (id, text) in [(0, "app"), (1, "Title"), (2, ""), (3, "Hello 👋")] {
            bytes.push(id);
            bytes.extend((text.len() as u16).to_le_bytes());
            bytes.extend(text.as_bytes());
        }
        bytes
    }
    #[test]
    fn events_and_requests_use_little_endian_uids_and_bounded_attributes() {
        assert_eq!(
            Event::parse(&[1, 5, 6, 2, 4, 3, 2, 1]).unwrap().uid,
            0x01020304
        );
        assert!(Event::parse(&[3, 0, 0, 0, 0, 0, 0, 0]).is_none());
        assert!(Event::parse(&[0; 7]).is_none());
        assert_eq!(
            request(0x01020304),
            [0, 4, 3, 2, 1, 0, 1, 0, 1, 2, 0, 1, 3, 0, 8]
        );
    }
    #[test]
    fn responses_accept_every_fragment_boundary_including_utf8() {
        let bytes = response(42);
        for split in 0..bytes.len() {
            let mut d = Decoder::new(42);
            assert_eq!(d.feed(&bytes[..split]).unwrap(), None);
            assert_eq!(
                d.feed(&bytes[split..]).unwrap().unwrap().message,
                "Hello 👋"
            );
        }
        let mut d = Decoder::new(42);
        for b in &bytes[..bytes.len() - 1] {
            assert_eq!(d.feed(&[*b]).unwrap(), None);
        }
        assert_eq!(
            d.feed(&bytes[bytes.len() - 1..]).unwrap().unwrap().title,
            "Title"
        );
    }
    #[test]
    fn malformed_responses_are_rejected_without_retaining_unbounded_data() {
        assert!(Decoder::new(43).feed(&response(42)).is_err());
        let mut bytes = response(42);
        bytes[5] = 2;
        assert!(Decoder::new(42).feed(&bytes).is_err());
        let mut bytes = response(42);
        bytes[6..8].copy_from_slice(&257u16.to_le_bytes());
        assert!(Decoder::new(42).feed(&bytes).is_err());
        let mut bytes = response(42);
        bytes.push(0);
        assert!(Decoder::new(42).feed(&bytes).is_err());
        assert!(Decoder::new(42).feed(&vec![0; MAX_RESPONSE + 1]).is_err());
    }
}
