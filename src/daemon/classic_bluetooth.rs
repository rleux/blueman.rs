use super::{address, get, App, Properties, Result, ADAPTER, DEVICE};
use gtk::{gio, glib, prelude::*};
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};

const SOL_BLUETOOTH: libc::c_int = 274;
const BT_SECURITY: libc::c_int = 4;
const BT_SECURITY_HIGH: u8 = 3;
const BT_SECURITY_LOW: u8 = 1;
const SDP_PSM: u16 = 1;

pub(super) struct Peer {
    pub local: String,
    pub remote: String,
}

// Linux sockaddr_l2, with a Classic address (l2_bdaddr_type = 0).
#[repr(C)]
pub(super) struct SocketAddress {
    family: libc::sa_family_t,
    psm: u16,
    address: [u8; 6],
    cid: u16,
    kind: u8,
    padding: u8,
}

impl SocketAddress {
    pub(super) fn new(address: &str, psm: u16) -> io::Result<Self> {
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

    pub(super) fn device_path(&self, adapter: &str) -> String {
        let parts: Vec<_> = self
            .address
            .iter()
            .rev()
            .map(|byte| format!("{byte:02X}"))
            .collect();
        format!("{adapter}/dev_{}", parts.join("_"))
    }
}

fn socket(local: &str, psm: u16, level: u8) -> io::Result<OwnedFd> {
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
    let security = [level, 0];
    if unsafe { libc::setsockopt(fd, SOL_BLUETOOTH, BT_SECURITY, security.as_ptr().cast(), 2) } < 0
        || unsafe { libc::bind(fd, local.as_ptr(), SocketAddress::len()) } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(socket)
}

pub(super) fn check_security(socket: &OwnedFd) -> io::Result<()> {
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

pub(super) fn accept(fd: &OwnedFd) -> io::Result<(OwnedFd, SocketAddress)> {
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

pub(super) fn trusted_classic(device: &Properties, bearer: Option<&Properties>) -> bool {
    // Older BlueZ has no per-bearer objects. The companion socket independently
    // verifies Classic transport and authenticated encryption before waking.
    trusted_classic_bond(device, bearer) && get::<bool>(bearer.unwrap_or(device), "Connected")
}

fn trusted_classic_bond(device: &Properties, bearer: Option<&Properties>) -> bool {
    get::<bool>(device, "Trusted")
        && !get::<bool>(device, "Blocked")
        && get::<bool>(bearer.unwrap_or(device), "Bonded")
}

pub(super) fn trusted_bond(device: &Properties) -> bool {
    trusted_classic_bond(device, None)
}

pub(super) fn listen(local: &str, psm: u16) -> io::Result<OwnedFd> {
    let fd = socket(local, psm, BT_SECURITY_HIGH)?;
    if unsafe { libc::listen(fd.as_raw_fd(), 4) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

pub(super) fn connect(peer: &Peer, psm: u16) -> io::Result<(OwnedFd, bool)> {
    connect_l2cap(peer, psm, BT_SECURITY_HIGH)
}

pub(super) fn connect_sdp(peer: &Peer) -> io::Result<(OwnedFd, bool)> {
    connect_l2cap(peer, SDP_PSM, BT_SECURITY_LOW)
}

fn connect_l2cap(peer: &Peer, psm: u16, level: u8) -> io::Result<(OwnedFd, bool)> {
    let remote = SocketAddress::new(&peer.remote, psm)?;
    let socket = socket(&peer.local, 0, level)?;
    if unsafe { libc::connect(socket.as_raw_fd(), remote.as_ptr(), SocketAddress::len()) } == 0 {
        return Ok((socket, false));
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::EINPROGRESS) {
        Ok((socket, true))
    } else {
        Err(error)
    }
}

pub(super) fn finish_connect(socket: &OwnedFd) -> io::Result<()> {
    let mut result = 0_i32;
    let mut len = std::mem::size_of_val(&result) as libc::socklen_t;
    if unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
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
    Ok(())
}

impl App {
    // The accepted Classic socket establishes the transport and security.
    // Query the current bond independently of cached bearer connection state.
    pub(super) async fn bluetooth_bond(
        &self,
        owner: &str,
        adapter: &str,
        path: &str,
    ) -> Result<Properties> {
        let parameters = (DEVICE,).to_variant();
        let (properties,) = self
            .system
            .call_future(
                Some(owner),
                path,
                "org.freedesktop.DBus.Properties",
                "GetAll",
                Some(&parameters),
                None,
                gio::DBusCallFlags::NONE,
                2000,
            )
            .await?
            .get::<(Properties,)>()
            .ok_or("Invalid BlueZ device properties")?;
        if *self.bluez_owner.borrow() != owner
            || !trusted_bond(&properties)
            || properties
                .get("Adapter")
                .and_then(|v| v.get::<glib::variant::ObjectPath>())
                .is_none_or(|path| path.as_str() != adapter)
        {
            return Err(
                "The Bluetooth requester is not a trusted bonded device on this adapter".into(),
            );
        }
        Ok(properties)
    }

    pub(super) fn trusted_classic(&self, path: &str, device: &Properties) -> bool {
        trusted_classic(
            device,
            self.properties(path, "org.bluez.Bearer.BREDR1").as_ref(),
        )
    }

    pub(super) fn authenticated_classic_peer(&self, path: &str) -> Option<Peer> {
        let device = self.properties(path, DEVICE)?;
        if !trusted_bond(&device) {
            return None;
        }
        let remote = address(&get::<String>(&device, "Address"))?;
        let adapter_path = device.get("Adapter")?.get::<glib::variant::ObjectPath>()?;
        let adapter = self.properties(adapter_path.as_str(), ADAPTER)?;
        if !get::<bool>(&adapter, "Powered") {
            return None;
        }
        let local = address(&get::<String>(&adapter, "Address"))?;
        // Use the existing Classic ACL when BlueZ lacks optional or current
        // bearer details. The connected socket must still pass BT_SECURITY.
        let reported =
            self.trusted_classic(path, &device) && get::<u8>(&device, "SecurityLevel") >= 3;
        if !reported
            && !super::bluetooth_link::classic_authenticated(adapter_path.as_str(), &remote)
                .unwrap_or(false)
        {
            return None;
        }
        Some(Peer { local, remote })
    }

    pub(super) fn secure_classic_peer(&self, path: &str) -> Option<Peer> {
        let device = self.properties(path, DEVICE)?;
        if !self.trusted_classic(path, &device) {
            return None;
        }
        let remote = address(&get::<String>(&device, "Address"))?;
        let adapter = device.get("Adapter")?.get::<glib::variant::ObjectPath>()?;
        // Older BlueZ does not report SecurityLevel. Check the existing Classic
        // link instead of trying to initiate pairing or upgrade link security.
        let secure = match device.get("SecurityLevel") {
            Some(level) => level.get::<u8>().is_some_and(|level| level >= 3),
            None => {
                super::bluetooth_link::classic_secure(adapter.as_str(), &remote).unwrap_or(false)
            }
        };
        if !secure {
            return None;
        }
        let adapter = self.properties(adapter.as_str(), ADAPTER)?;
        if !get::<bool>(&adapter, "Powered") {
            return None;
        }
        let local = address(&get::<String>(&adapter, "Address"))?;
        Some(Peer { local, remote })
    }
}
