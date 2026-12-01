use super::*;

// Independently encoded from published AAP wire descriptions; no LibrePods code is linked.
pub(super) const HANDSHAKE: &[u8] = &[0, 0, 4, 0, 1, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0];
pub(super) const FEATURES: &[u8] = &[4, 0, 4, 0, 0x4d, 0, 0xd7, 0, 0, 0, 0, 0, 0, 0];
pub(super) const NOTIFICATIONS: &[u8] = &[4, 0, 4, 0, 0x0f, 0, 0xff, 0xff, 0xff, 0xff];

#[derive(Debug, PartialEq)]
pub(super) enum Event {
    Handshake,
    Features,
    State(Updates),
}

pub(super) fn parse(bytes: &[u8]) -> Option<Event> {
    if bytes.starts_with(&[1, 0, 4, 0]) {
        return Some(Event::Handshake);
    }
    if bytes.starts_with(&[4, 0, 4, 0, 0x2b, 0]) {
        return Some(Event::Features);
    }
    if !bytes.starts_with(&[4, 0, 4, 0]) {
        return None;
    }
    let updates = match bytes.get(4..6)? {
        [4, 0] => {
            let count = usize::from(*bytes.get(6)?);
            if !(1..=3).contains(&count) || bytes.len() != 7 + 5 * count {
                return None;
            }
            let mut seen = BTreeSet::new();
            let mut updates = vec![];
            for entry in bytes[7..].chunks_exact(5) {
                let part = match entry[0] {
                    1 => "headset",
                    2 => "right",
                    4 => "left",
                    8 => "case",
                    _ => continue,
                };
                if !seen.insert(part) {
                    return None;
                }
                let status = match entry[3] {
                    1 => Some("Charging"),
                    2 => Some("On battery"),
                    5 => Some("Charging paused"),
                    _ => None,
                };
                let level = status
                    .and_then(|_| (entry[2] <= 100).then_some(Value::Number(i32::from(entry[2]))));
                updates.push((format!("battery-{part}"), level));
                updates.push((
                    format!("charging-{part}"),
                    status.map(|s| Value::Text(s.into())),
                ));
            }
            updates
        }
        [9, 0] if bytes.len() == 11 && bytes[6] == 0x0d && (1..=4).contains(&bytes[7]) => {
            vec![("noise".into(), Some(Value::Number(i32::from(bytes[7]))))]
        }
        [0x1d, 0] => {
            let mut fields = bytes.get(11..)?.split(|b| *b == 0);
            let name = std::str::from_utf8(fields.next()?).ok()?;
            let model = std::str::from_utf8(fields.next()?).ok()?;
            if name.len() > 128
                || model.len() != 5
                || !model.starts_with('A')
                || !model.as_bytes()[1..].iter().all(u8::is_ascii_digit)
            {
                return None;
            }
            vec![("model".into(), Some(Value::Text(model.into())))]
        }
        _ => return None,
    };
    Some(Event::State(updates))
}
