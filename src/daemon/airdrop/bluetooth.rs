//! Exchange the AirDrop endpoint and certificate pin over a bonded Classic link.
use std::{
    io,
    net::{Ipv6Addr, SocketAddrV6},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    time::Duration,
};

use owly_airdrop::driver::tls::CertificateFingerprint;
use tokio::{io::unix::AsyncFd, time::timeout};

use super::discovery::APPLET_PORT;

// Applet-private Classic L2CAP PSM. One packet: version, IPv6 octets, SHA-256 pin.
const PSM: u16 = 0xd0b7;
const VERSION: &[u8; 4] = b"BTA1";
const SIZE: usize = 4 + 16 + 32;
const SOL_BLUETOOTH: libc::c_int = 274;
const BT_SECURITY: libc::c_int = 4;
const BT_SECURITY_HIGH: u8 = 3;

pub(super) struct Adapter {
    pub address: String,
    pub path: String,
    pub owner: String,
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

pub(super) async fn serve(
    adapter: Adapter,
    ip: Ipv6Addr,
    pin: CertificateFingerprint,
) -> io::Result<()> {
    let listener = register(socket(&adapter.address, PSM)?)?;
    if unsafe { libc::listen(listener.as_raw_fd(), 4) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let bus = zbus::Connection::system().await.map_err(io::Error::other)?;
    let mut packet = [0; SIZE];
    packet[..4].copy_from_slice(VERSION);
    packet[4..20].copy_from_slice(&ip.octets());
    packet[20..].copy_from_slice(&pin);
    loop {
        let mut ready = listener.readable().await?;
        let accepted = ready.try_io(|fd| {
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
        });
        let (socket, peer) = match accepted {
            Ok(result) => result?,
            Err(_) => continue,
        };
        if check_security(&socket).is_err() {
            continue;
        }
        let path = peer.device_path(&adapter.path);
        let authorized = timeout(
            Duration::from_secs(2),
            trusted_peer(&bus, &adapter.owner, &path),
        )
        .await;
        if matches!(authorized, Ok(Ok(true))) && check_security(&socket).is_ok() {
            // One seqpacket fits the L2CAP MTU. A dropped response keeps confirmation enabled.
            unsafe {
                libc::send(
                    socket.as_raw_fd(),
                    packet.as_ptr().cast(),
                    SIZE,
                    libc::MSG_NOSIGNAL,
                )
            };
        }
    }
}

async fn trusted_peer(bus: &zbus::Connection, owner: &str, path: &str) -> zbus::Result<bool> {
    let device = zbus::Proxy::new(bus, owner, path, "org.bluez.Device1").await?;
    let bearer = zbus::Proxy::new(bus, owner, path, "org.bluez.Bearer.BREDR1").await?;
    Ok(device.get_property::<bool>("Trusted").await?
        && !device.get_property::<bool>("Blocked").await?
        && bearer.get_property::<bool>("Bonded").await?
        && bearer.get_property::<bool>("Connected").await?)
}

#[cfg(test)]
mod tests {
    use super::*;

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
