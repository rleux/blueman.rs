//! Exchange the AirDrop endpoint and certificate pin over a bonded Classic link.
use std::{
    cell::Cell,
    io,
    net::{Ipv6Addr, SocketAddrV6},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    rc::Rc,
};

use owly_airdrop::driver::tls::CertificateFingerprint;
use tokio::io::unix::AsyncFd;

use super::{discovery::APPLET_PORT, *};

// Applet-private Classic L2CAP PSM. One packet: version, IPv6 octets, SHA-256 pin.
const PSM: u16 = 0xd0b7;
const VERSION: &[u8; 4] = b"BTA1";
const SIZE: usize = 4 + 16 + 32;
const SOL_BLUETOOTH: libc::c_int = 274;
const BT_SECURITY: libc::c_int = 4;
const BT_SECURITY_HIGH: u8 = 3;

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

pub(super) struct Peer {
    pub local: String,
    pub remote: String,
}

pub(super) struct Binding {
    pub address: SocketAddrV6,
    pub pin: CertificateFingerprint,
}

// Linux sockaddr_l2, with a Classic address (l2_bdaddr_type = 0).
#[repr(C)]
struct SocketAddress {
    family: libc::sa_family_t,
    psm: u16,
    address: [u8; 6],
    cid: u16,
    kind: u8,
    padding: u8,
}

impl SocketAddress {
    fn new(address: &str, psm: u16) -> io::Result<Self> {
        let address = crate::daemon::address(address)
            .ok_or_else(|| io::Error::other("Invalid Bluetooth address"))?;
        let mut bytes = [0; 6];
        for (byte, part) in bytes.iter_mut().zip(address.rsplit(':')) {
            *byte = u8::from_str_radix(part, 16).map_err(io::Error::other)?;
        }
        Ok(Self {
            family: libc::AF_BLUETOOTH as _,
            psm: psm.to_le(),
            address: bytes,
            cid: 0,
            kind: 0,
            padding: 0,
        })
    }

    fn as_ptr(&self) -> *const libc::sockaddr {
        std::ptr::from_ref(self).cast()
    }

    fn len() -> libc::socklen_t {
        std::mem::size_of::<Self>() as _
    }

    fn device_path(&self, adapter: &str) -> String {
        let parts: Vec<_> = self
            .address
            .iter()
            .rev()
            .map(|byte| format!("{byte:02X}"))
            .collect();
        format!("{adapter}/dev_{}", parts.join("_"))
    }
}

fn socket(local: &str, psm: u16) -> io::Result<OwnedFd> {
    let local = SocketAddress::new(local, psm)?;
    let fd = unsafe {
        libc::socket(
            libc::AF_BLUETOOTH,
            libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0, // BTPROTO_L2CAP
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let socket = unsafe { OwnedFd::from_raw_fd(fd) };
    // level, key_size, mic_len. Older kernels accept the first two bytes.
    let security = [BT_SECURITY_HIGH, 0];
    if unsafe { libc::setsockopt(fd, SOL_BLUETOOTH, BT_SECURITY, security.as_ptr().cast(), 2) } < 0
        || unsafe { libc::bind(fd, local.as_ptr(), SocketAddress::len()) } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(socket)
}

fn register(socket: OwnedFd) -> io::Result<AsyncFd<OwnedFd>> {
    // The fd is owned by AsyncFd and socket() made it nonblocking.
    unsafe { AsyncFd::register(socket) }.map_err(io::Error::other)
}

fn check_security(socket: &OwnedFd) -> io::Result<()> {
    // On a connected L2CAP socket Linux reports the real link security and key size.
    let mut security = [0_u8; 2];
    let mut len = 2;
    if unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            SOL_BLUETOOTH,
            BT_SECURITY,
            security.as_mut_ptr().cast(),
            &mut len,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    if len != 2 || security[0] < BT_SECURITY_HIGH || security[1] < 16 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Unauthenticated Bluetooth channel",
        ));
    }
    Ok(())
}

pub(super) async fn request(peer: &Peer, scope: u32) -> io::Result<Binding> {
    let remote = SocketAddress::new(&peer.remote, PSM)?;
    let socket = register(socket(&peer.local, 0)?)?;
    let fd = socket.as_raw_fd();
    if unsafe { libc::connect(fd, remote.as_ptr(), SocketAddress::len()) } < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINPROGRESS) {
            return Err(error);
        }
        let _ready = socket.writable().await?;
        let mut result = 0_i32;
        let mut len = std::mem::size_of_val(&result) as libc::socklen_t;
        if unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                std::ptr::from_mut(&mut result).cast(),
                &mut len,
            )
        } < 0
        {
            return Err(io::Error::last_os_error());
        }
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result));
        }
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

pub(super) fn trusted_classic(device: &Properties, bearer: Option<&Properties>) -> bool {
    // Older BlueZ has no per-bearer objects. The companion socket independently
    // verifies Classic transport and authenticated encryption before waking.
    let link = bearer.unwrap_or(device);
    get::<bool>(device, "Trusted")
        && !get::<bool>(device, "Blocked")
        && get::<bool>(link, "Bonded")
        && get::<bool>(link, "Connected")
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
        let source = match socket(address, PSM).and_then(|fd| {
            if unsafe { libc::listen(fd.as_raw_fd(), 4) } < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(fd)
            }
        }) {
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

fn accept(fd: &OwnedFd) -> io::Result<(OwnedFd, SocketAddress)> {
    let mut peer = SocketAddress::new("00:00:00:00:00:00", 0)?;
    let mut length = SocketAddress::len();
    let socket = unsafe {
        libc::accept4(
            fd.as_raw_fd(),
            std::ptr::from_mut(&mut peer).cast(),
            &mut length,
            libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
        )
    };
    if socket < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((unsafe { OwnedFd::from_raw_fd(socket) }, peer))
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
