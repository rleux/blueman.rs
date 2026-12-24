use super::Side;
use crate::daemon::bluetooth_packet;
use std::{io, os::fd::OwnedFd, time::Duration};

pub(super) const PSM: u16 = 0xd0bb;
pub(super) const HEARTBEAT: Duration = Duration::from_secs(1);
const READ_TIMEOUT: Duration = Duration::from_secs(4);
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);
const INPUT_DEADLINE: Duration = Duration::from_millis(250);
const VERSION: u8 = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Packet {
    Enter(Side, u16),
    Ready,
    Motion(i16, i16),
    Button(u8, bool),
    Return(u16),
    Heartbeat,
    Ack,
}

impl Packet {
    fn encode(self) -> [u8; 8] {
        let (kind, a, b) = match self {
            Self::Enter(side, y) => (1, side as u16, y),
            Self::Ready => (2, 0, 0),
            Self::Motion(x, y) => (3, x as u16, y as u16),
            Self::Button(button, down) => (4, u16::from(button), u16::from(down)),
            Self::Return(y) => (5, y, 0),
            Self::Heartbeat => (6, 0, 0),
            Self::Ack => (7, 0, 0),
        };
        let [a_hi, a_lo] = a.to_be_bytes();
        let [b_hi, b_lo] = b.to_be_bytes();
        [b'B', b'M', VERSION, kind, a_hi, a_lo, b_hi, b_lo]
    }

    fn decode(bytes: [u8; 8]) -> io::Result<Self> {
        let [b'B', b'M', version, kind, a_hi, a_lo, b_hi, b_lo] = bytes else {
            return Err(invalid());
        };
        if version != VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Incompatible Bluetooth mouse protocol version",
            ));
        }
        let a = u16::from_be_bytes([a_hi, a_lo]);
        let b = u16::from_be_bytes([b_hi, b_lo]);
        match (kind, a, b) {
            (1, 0, y) => Ok(Self::Enter(Side::Left, y)),
            (1, 1, y) => Ok(Self::Enter(Side::Right, y)),
            (2, 0, 0) => Ok(Self::Ready),
            (3, x, y) => Ok(Self::Motion(x as i16, y as i16)),
            (4, button @ 1..=9, down @ 0..=1) => Ok(Self::Button(button as u8, down == 1)),
            (5, y, 0) => Ok(Self::Return(y)),
            (6, 0, 0) => Ok(Self::Heartbeat),
            (7, 0, 0) => Ok(Self::Ack),
            _ => Err(invalid()),
        }
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid Bluetooth mouse packet")
}

pub(super) async fn send(socket: &OwnedFd, packet: Packet) -> io::Result<()> {
    bluetooth_packet::timeout(
        WRITE_TIMEOUT,
        bluetooth_packet::send(socket, &packet.encode()),
    )
    .await
}

pub(super) async fn receive(socket: &OwnedFd) -> io::Result<Packet> {
    let mut bytes = [0; 8];
    bluetooth_packet::timeout(READ_TIMEOUT, bluetooth_packet::recv(socket, &mut bytes)).await?;
    Packet::decode(bytes)
}

pub(super) async fn exchange(socket: &OwnedFd, packet: Packet) -> io::Result<Packet> {
    bluetooth_packet::timeout(INPUT_DEADLINE, async {
        send(socket, packet).await?;
        receive(socket).await
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_versioned_mouse_input_is_accepted() {
        for packet in [
            Packet::Enter(Side::Right, u16::MAX),
            Packet::Motion(-42, 17),
            Packet::Button(4, false),
            Packet::Return(500),
            Packet::Ready,
            Packet::Heartbeat,
            Packet::Ack,
        ] {
            assert_eq!(Packet::decode(packet.encode()).unwrap(), packet);
        }
        assert!(Packet::decode(Packet::Button(10, true).encode()).is_err());
        let mut bad = Packet::Ready.encode();
        bad[2] = 1;
        assert!(Packet::decode(bad).is_err());
    }
}
