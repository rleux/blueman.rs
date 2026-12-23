use super::super::classic_bluetooth;
use gtk::glib;
use std::{
    future::Future,
    io,
    os::fd::{AsRawFd, OwnedFd},
    time::Duration,
};

pub(super) const PSM: u16 = 0xd0b9;
pub(super) const MAX_BYTES: usize = 8 * 1024 * 1024;
pub(super) const BYTES_PER_SECOND: usize = 64 * 1024;
const MAGIC: &[u8; 4] = b"BTC1";
const PACKET: usize = 512;
const WINDOW: usize = PACKET * 8;
const IO_TIMEOUT: Duration = Duration::from_secs(8);
pub(super) const OFFER_TIMEOUT: Duration = Duration::from_secs(60);
pub(super) const TRANSFER_TIMEOUT: Duration = Duration::from_secs(180);
const READY: u8 = 1;
const APPLIED: u8 = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Kind {
    Text = 1,
    Png = 2,
}

pub(super) struct Offer {
    pub kind: Kind,
    pub size: usize,
}

impl Offer {
    pub fn from_packet(packet: [u8; 9]) -> io::Result<Self> {
        let kind = match packet[4] {
            1 => Kind::Text,
            2 => Kind::Png,
            _ => return Err(invalid("Unsupported clipboard format")),
        };
        let size = u32::from_be_bytes(packet[5..9].try_into().unwrap()) as usize;
        if &packet[..4] != MAGIC || !(1..=MAX_BYTES).contains(&size) {
            return Err(invalid("Invalid clipboard offer"));
        }
        Ok(Self { kind, size })
    }

    fn packet(&self) -> [u8; 9] {
        let mut packet = [0; 9];
        packet[..4].copy_from_slice(MAGIC);
        packet[4] = self.kind as u8;
        packet[5..].copy_from_slice(&(self.size as u32).to_be_bytes());
        packet
    }

    pub fn needs_confirmation(&self) -> bool {
        self.size > BYTES_PER_SECOND
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(super) async fn timeout<T>(
    duration: Duration,
    operation: impl Future<Output = io::Result<T>>,
) -> io::Result<T> {
    futures_lite::future::race(operation, async {
        glib::timeout_future(duration).await;
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Bluetooth clipboard request timed out",
        ))
    })
    .await
}

pub(super) async fn ready(socket: &OwnedFd, condition: glib::IOCondition) {
    let fd = socket.as_raw_fd();
    glib::SourceFuture::new(move |sender| {
        let mut sender = Some(sender);
        glib::source::unix_fd_source_new(
            fd,
            condition | glib::IOCondition::HUP | glib::IOCondition::ERR,
            None,
            glib::Priority::DEFAULT,
            move |_, _| {
                if let Some(sender) = sender.take() {
                    let _ = sender.send(());
                }
                glib::ControlFlow::Break
            },
        )
    })
    .await
}

pub(super) async fn connect(peer: &classic_bluetooth::Peer) -> io::Result<OwnedFd> {
    let (fd, connecting) = classic_bluetooth::connect(peer, PSM)?;
    if connecting {
        timeout(IO_TIMEOUT, async {
            ready(&fd, glib::IOCondition::OUT).await;
            classic_bluetooth::finish_connect(&fd)
        })
        .await?;
    }
    classic_bluetooth::check_security(&fd)?;
    Ok(fd)
}

async fn packet_io(
    socket: &OwnedFd,
    condition: glib::IOCondition,
    size: usize,
    mut operation: impl FnMut() -> isize,
) -> io::Result<()> {
    loop {
        let length = operation();
        if length == size as isize {
            return Ok(());
        }
        if length == 0 && condition == glib::IOCondition::IN {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "The peer closed the clipboard transfer",
            ));
        }
        if length >= 0 {
            return Err(invalid("Invalid Bluetooth clipboard packet length"));
        }
        let error = io::Error::last_os_error();
        match error.kind() {
            io::ErrorKind::Interrupted => continue,
            io::ErrorKind::WouldBlock => ready(socket, condition).await,
            _ => return Err(error),
        }
    }
}

pub(super) async fn send(socket: &OwnedFd, packet: &[u8]) -> io::Result<()> {
    timeout(
        IO_TIMEOUT,
        packet_io(socket, glib::IOCondition::OUT, packet.len(), || unsafe {
            libc::send(
                socket.as_raw_fd(),
                packet.as_ptr().cast(),
                packet.len(),
                libc::MSG_NOSIGNAL,
            )
        }),
    )
    .await
}

async fn recv(socket: &OwnedFd, packet: &mut [u8]) -> io::Result<()> {
    packet_io(socket, glib::IOCondition::IN, packet.len(), || unsafe {
        libc::recv(
            socket.as_raw_fd(),
            packet.as_mut_ptr().cast(),
            packet.len(),
            libc::MSG_TRUNC,
        )
    })
    .await
}

async fn expect(socket: &OwnedFd, expected: u8) -> io::Result<()> {
    let mut reply = [0];
    recv(socket, &mut reply).await?;
    if reply != [expected] {
        return Err(invalid("Unexpected Bluetooth clipboard reply"));
    }
    Ok(())
}

pub(super) async fn send_offer(socket: &OwnedFd, offer: &Offer) -> io::Result<()> {
    send(socket, &offer.packet()).await?;
    timeout(OFFER_TIMEOUT, expect(socket, READY)).await
}

pub(super) async fn read_offer(socket: &OwnedFd) -> io::Result<Offer> {
    let mut packet = [0; 9];
    timeout(IO_TIMEOUT, recv(socket, &mut packet)).await?;
    Offer::from_packet(packet)
}

pub(super) async fn closed_before_accept(socket: &OwnedFd) -> io::Result<gtk::ResponseType> {
    // The peer must wait for READY before sending any clipboard bytes.
    recv(socket, &mut [0]).await?;
    Err(invalid("Clipboard data arrived before acceptance"))
}

pub(super) async fn send_payload(
    socket: &OwnedFd,
    bytes: &[u8],
    allowed: impl Fn() -> bool,
) -> io::Result<()> {
    for chunk in bytes.chunks(WINDOW) {
        if !allowed() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Clipboard sharing permission changed during transfer",
            ));
        }
        for packet in chunk.chunks(PACKET) {
            send(socket, packet).await?;
        }
        // Keep only a small window in flight on basic-mode L2CAP.
        timeout(IO_TIMEOUT, expect(socket, READY)).await?;
    }
    timeout(IO_TIMEOUT, expect(socket, APPLIED)).await
}

pub(super) async fn receive_payload(socket: &OwnedFd, size: usize) -> io::Result<Vec<u8>> {
    send(socket, &[READY]).await?;
    let mut bytes = vec![0; size];
    for chunk in bytes.chunks_mut(WINDOW) {
        for packet in chunk.chunks_mut(PACKET) {
            timeout(IO_TIMEOUT, recv(socket, packet)).await?;
        }
        send(socket, &[READY]).await?;
    }
    Ok(bytes)
}

pub(super) async fn applied(socket: &OwnedFd) -> io::Result<()> {
    send(socket, &[APPLIED]).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::FromRawFd;

    fn pair() -> (OwnedFd, OwnedFd) {
        let mut fds = [-1; 2];
        assert_eq!(
            unsafe {
                libc::socketpair(
                    libc::AF_UNIX,
                    libc::SOCK_SEQPACKET | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                    0,
                    fds.as_mut_ptr(),
                )
            },
            0
        );
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    }

    #[test]
    fn validates_offer_and_confirms_over_one_second() {
        let mut offer = Offer {
            kind: Kind::Text,
            size: BYTES_PER_SECOND,
        };
        assert!(!Offer::from_packet(offer.packet())
            .unwrap()
            .needs_confirmation());
        offer.size += 1;
        assert!(Offer::from_packet(offer.packet())
            .unwrap()
            .needs_confirmation());

        for size in [0, MAX_BYTES + 1] {
            offer.size = size;
            assert!(Offer::from_packet(offer.packet()).is_err());
        }
        let mut packet = Offer {
            kind: Kind::Png,
            size: 1,
        }
        .packet();
        packet[0] = 0;
        assert!(Offer::from_packet(packet).is_err());
        packet[0] = MAGIC[0];
        packet[4] = 0;
        assert!(Offer::from_packet(packet).is_err());
    }

    #[test]
    fn transfers_multiple_windows_and_reports_applied() {
        glib::MainContext::new().block_on(async {
            let (sender, receiver) = pair();
            let bytes = vec![0x6a; WINDOW * 3 + 77];
            let offer = Offer {
                kind: Kind::Png,
                size: bytes.len(),
            };
            futures_lite::future::zip(
                async {
                    send_offer(&sender, &offer).await.unwrap();
                    send_payload(&sender, &bytes, || true).await.unwrap();
                },
                async {
                    let received = read_offer(&receiver).await.unwrap();
                    assert_eq!(received.kind, Kind::Png);
                    assert_eq!(received.size, bytes.len());
                    assert_eq!(
                        receive_payload(&receiver, received.size).await.unwrap(),
                        bytes
                    );
                    applied(&receiver).await.unwrap();
                },
            )
            .await;
        });
    }

    #[test]
    fn rejected_offer_sends_no_clipboard_data() {
        glib::MainContext::new().block_on(async {
            let (sender, receiver) = pair();
            let offer = Offer {
                kind: Kind::Text,
                size: 16,
            };
            futures_lite::future::zip(
                async {
                    assert!(send_offer(&sender, &offer).await.is_err());
                },
                async {
                    assert_eq!(read_offer(&receiver).await.unwrap().size, offer.size);
                    let mut unexpected = [0];
                    assert_eq!(
                        unsafe {
                            libc::recv(receiver.as_raw_fd(), unexpected.as_mut_ptr().cast(), 1, 0)
                        },
                        -1
                    );
                    assert_eq!(io::Error::last_os_error().kind(), io::ErrorKind::WouldBlock);
                    drop(receiver);
                },
            )
            .await;
        });
    }
}
