//! Exchange the AirDrop endpoint and certificate pin over a bonded Classic link.
use std::{
    cell::Cell,
    io,
    net::{Ipv6Addr, SocketAddrV6},
    os::fd::{AsRawFd, OwnedFd},
    rc::Rc,
};

use owly_airdrop::driver::tls::CertificateFingerprint;
use tokio::io::unix::AsyncFd;

use super::{discovery::APPLET_PORT, *};
use crate::daemon::classic_bluetooth::{
    accept, check_security, connect, finish_connect, listen, Peer,
};

#[cfg(test)]
use crate::daemon::classic_bluetooth::{trusted_classic, SocketAddress};

// Applet-private Classic L2CAP PSM. One packet: version, IPv6 octets, SHA-256 pin.
const PSM: u16 = 0xd0b7;
const VERSION: &[u8; 4] = b"BTA1";
const SIZE: usize = 4 + 16 + 32;

pub(super) struct Listener {
    adapter: String,
    owner: String,
    source: Option<glib::SourceId>,
    finished: Rc<Cell<bool>>,
}

#[derive(Clone, Copy)]
pub(super) struct Endpoint {
    pub ip: Ipv6Addr,
    pub pin: CertificateFingerprint,
}

pub(super) struct Binding {
    pub address: SocketAddrV6,
    pub pin: CertificateFingerprint,
}

fn register(socket: OwnedFd) -> io::Result<AsyncFd<OwnedFd>> {
    // The fd is owned by AsyncFd and socket() made it nonblocking.
    unsafe { AsyncFd::register(socket) }.map_err(io::Error::other)
}

pub(super) async fn request(peer: &Peer, scope: u32) -> io::Result<Binding> {
    let (fd, connecting) = connect(peer, PSM)?;
    let socket = register(fd)?;
    if connecting {
        let _ready = socket.writable().await?;
        finish_connect(socket.get_ref())?;
    }
    check_security(socket.get_ref())?;
    let mut packet = [0; SIZE];
    loop {
        let mut ready = socket.readable().await?;
        match ready.try_io(|fd| {
            let length = unsafe {
                libc::recv(
                    fd.as_raw_fd(),
                    packet.as_mut_ptr().cast(),
                    SIZE,
                    libc::MSG_TRUNC,
                )
            };
            if length < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(length as usize)
            }
        }) {
            Ok(Ok(SIZE)) => return binding(&packet, scope),
            Ok(Ok(_)) => return Err(io::Error::other("Invalid AirDrop Bluetooth binding length")),
            Ok(Err(error)) => return Err(error),
            Err(_) => {}
        }
    }
}

fn binding(packet: &[u8; SIZE], scope: u32) -> io::Result<Binding> {
    let ip = Ipv6Addr::from(<[u8; 16]>::try_from(&packet[4..20]).unwrap());
    if !packet.starts_with(VERSION) || !ip.is_unicast_link_local() {
        return Err(io::Error::other("Invalid AirDrop Bluetooth binding"));
    }
    Ok(Binding {
        address: SocketAddrV6::new(ip, APPLET_PORT, 0, scope),
        pin: packet[20..].try_into().unwrap(),
    })
}

pub(super) fn trusted_bond(device: &Properties) -> bool {
    get::<bool>(device, "Trusted")
        && !get::<bool>(device, "Blocked")
        && get::<bool>(device, "Bonded")
}

impl App {
    pub(super) fn update_airdrop_companion(self: &Rc<Self>) {
        let owner = self.bluez_owner.borrow().clone();
        let wanted = if self.enabled("AirDrop")
            && self.airdrop.daemon_available.get()
            && !owner.is_empty()
        {
            // The listener must be ready even when BlueZ has not yet published
            // the connected device. Authenticate each request before waking AWDL.
            self.airdrop_adapter()
        } else {
            None
        };
        let mut listener = self.airdrop.companion.borrow_mut();
        if listener.as_ref().is_some_and(|listener| {
            listener.owner == owner
                && wanted.as_ref() == Some(&listener.adapter)
                && !listener.finished.get()
        }) {
            return;
        }
        listener.take();
        if let Some(adapter) = wanted {
            let address = self
                .properties(&adapter, ADAPTER)
                .map(|props| get::<String>(&props, "Address"))
                .unwrap_or_default();
            *listener = Some(Listener::start(&address, adapter, owner));
        }
    }
}

impl Listener {
    fn start(address: &str, adapter: String, owner: String) -> Self {
        let finished = Rc::new(Cell::new(false));
        let source = match listen(address, PSM) {
            Ok(fd) => {
                eprintln!("AirDrop: Bluetooth companion listening on {adapter}");
                let adapter = adapter.clone();
                let owner = owner.clone();
                let finished = finished.clone();
                Some(glib::source::unix_fd_add_local(
                    fd.as_raw_fd(),
                    glib::IOCondition::IN | glib::IOCondition::ERR | glib::IOCondition::HUP,
                    move |_, condition| {
                        if condition.intersects(glib::IOCondition::ERR | glib::IOCondition::HUP) {
                            finished.set(true);
                            return glib::ControlFlow::Break;
                        }
                        if let Ok((socket, peer)) = accept(&fd) {
                            match check_security(&socket) {
                                Ok(()) => with_app(|app| {
                                    if *app.bluez_owner.borrow() == owner {
                                        app.wake_airdrop_companion(
                                            adapter.clone(),
                                            peer.device_path(&adapter),
                                            socket,
                                        );
                                    }
                                }),
                                Err(error) => {
                                    eprintln!("AirDrop: Bluetooth wake rejected: {error}")
                                }
                            }
                        }
                        glib::ControlFlow::Continue
                    },
                ))
            }
            Err(error) => {
                eprintln!("AirDrop: Bluetooth companion listener unavailable: {error}");
                None
            }
        };
        Self {
            adapter,
            owner,
            source,
            finished,
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        if let Some(source) = self.source.take().filter(|_| !self.finished.get()) {
            source.remove();
        }
    }
}

pub(super) fn reply(socket: OwnedFd, endpoint: Endpoint) -> io::Result<()> {
    check_security(&socket)?;
    let mut packet = [0; SIZE];
    packet[..4].copy_from_slice(VERSION);
    packet[4..20].copy_from_slice(&endpoint.ip.octets());
    packet[20..].copy_from_slice(&endpoint.pin);
    // One seqpacket fits the L2CAP MTU. A dropped response keeps confirmation enabled.
    let length = unsafe {
        libc::send(
            socket.as_raw_fd(),
            packet.as_ptr().cast(),
            SIZE,
            libc::MSG_NOSIGNAL,
        )
    };
    if length == SIZE as isize {
        Ok(())
    } else if length < 0 {
        Err(io::Error::last_os_error())
    } else {
        Err(io::Error::other("Incomplete AirDrop Bluetooth binding"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_bluez_can_authorize_a_bond_without_a_bearer_object() {
        let mut device = Properties::from([
            ("Trusted".into(), true.to_variant()),
            ("Bonded".into(), true.to_variant()),
            ("Connected".into(), true.to_variant()),
        ]);
        assert!(trusted_classic(&device, None));
        assert!(trusted_bond(&device));
        let classic = Properties::from([
            ("Bonded".into(), true.to_variant()),
            ("Connected".into(), false.to_variant()),
        ]);
        assert!(!trusted_classic(&device, Some(&classic)));
        device.insert("Trusted".into(), false.to_variant());
        assert!(!trusted_classic(&device, None));
        assert!(!trusted_bond(&device));
    }

    #[test]
    fn only_a_versioned_link_local_binding_is_accepted() {
        let mut packet = [0x2a; SIZE];
        packet[..4].copy_from_slice(VERSION);
        packet[4..20].copy_from_slice(&"fe80::1234".parse::<Ipv6Addr>().unwrap().octets());
        let target = binding(&packet, 7).unwrap();
        assert_eq!(target.address, "[fe80::1234%7]:8771".parse().unwrap());
        assert_eq!(target.pin, [0x2a; 32]);
        let peer = SocketAddress::new("01:23:45:67:89:AB", PSM).unwrap();
        assert_eq!(
            peer.device_path("/org/bluez/hci0"),
            "/org/bluez/hci0/dev_01_23_45_67_89_AB"
        );
        packet[0] = 0;
        assert!(binding(&packet, 7).is_err());
        packet[..4].copy_from_slice(VERSION);
        packet[4..20].fill(0);
        assert!(binding(&packet, 7).is_err());
    }
}
