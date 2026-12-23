use super::model::address;
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};

// Linux HCIGETCONNLIST is a local, read-only query; it sends no radio probes.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Connection {
    handle: u16,
    address: [u8; 6],
    kind: u8,
    outgoing: u8,
    state: u16,
    mode: u32,
}

const CLASSIC_ACL: u8 = 0x01;
const LE_LINK: u8 = 0x80;
const AUTHENTICATED: u32 = 0x02;
const ENCRYPTED: u32 = 0x04;
const SECURE: u32 = 0x20;
const FIPS: u32 = 0x40;

pub(super) fn le_connected(adapter: &str, remote: &str, encrypted: bool) -> io::Result<bool> {
    Ok(connected_mode(adapter, remote, LE_LINK)?
        .is_some_and(|mode| !encrypted || mode & ENCRYPTED != 0))
}

pub(super) fn classic_secure(adapter: &str, remote: &str) -> io::Result<bool> {
    Ok(connected_mode(adapter, remote, CLASSIC_ACL)?.is_some_and(secure_mode))
}

pub(super) fn classic_authenticated(adapter: &str, remote: &str) -> io::Result<bool> {
    Ok(connected_mode(adapter, remote, CLASSIC_ACL)?.is_some_and(authenticated_mode))
}

fn authenticated_mode(mode: u32) -> bool {
    mode & (AUTHENTICATED | ENCRYPTED) == (AUTHENTICATED | ENCRYPTED)
}

fn secure_mode(mode: u32) -> bool {
    authenticated_mode(mode) && mode & (SECURE | FIPS) != 0
}

fn connected_mode(adapter: &str, remote: &str, kind: u8) -> io::Result<Option<u32>> {
    #[repr(C)]
    struct Connections {
        adapter: u16,
        count: u16,
        links: [Connection; 64],
    }
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "Invalid Bluetooth identity");
    let adapter = adapter
        .rsplit('/')
        .next()
        .and_then(|a| a.strip_prefix("hci"))
        .and_then(|a| a.parse::<u16>().ok())
        .ok_or_else(invalid)?;
    let remote = address(remote).ok_or_else(invalid)?;
    let mut bytes = [0; 6];
    for (out, part) in bytes.iter_mut().rev().zip(remote.split(':')) {
        *out = u8::from_str_radix(part, 16).map_err(|_| invalid())?;
    }
    let raw = unsafe { libc::socket(libc::AF_BLUETOOTH, libc::SOCK_RAW | libc::SOCK_CLOEXEC, 1) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let mut request = Connections {
        adapter,
        count: 64,
        links: [Connection::default(); 64],
    };
    if unsafe {
        libc::ioctl(
            fd.as_raw_fd(),
            libc::_IOR::<libc::c_int>(b'H' as _, 212),
            &mut request,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(request
        .links
        .iter()
        .take(usize::from(request.count).min(64))
        .find(|link| link.address == bytes && link.kind == kind && link.state == 1)
        .map(|link| link.mode))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn linux_connection_layout_and_invalid_inputs() {
        assert_eq!(std::mem::size_of::<Connection>(), 16);
        assert_eq!(std::mem::offset_of!(Connection, kind), 8);
        assert_eq!(std::mem::offset_of!(Connection, mode), 12);
        assert!(le_connected("/org/bluez/not-an-adapter", "01:23:45:67:89:AB", false).is_err());
        assert!(le_connected("/org/bluez/hci0", "invalid", false).is_err());
    }
    #[test]
    fn classic_fallback_requires_an_authenticated_encrypted_secure_link() {
        assert!(secure_mode(AUTHENTICATED | ENCRYPTED | SECURE));
        assert!(secure_mode(AUTHENTICATED | ENCRYPTED | FIPS));
        assert!(!secure_mode(AUTHENTICATED | ENCRYPTED));
        assert!(!secure_mode(ENCRYPTED | SECURE));
        assert!(!secure_mode(AUTHENTICATED | FIPS));
    }
}
