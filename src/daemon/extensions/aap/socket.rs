use super::*;
use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    time::Duration,
};

// Linux sockaddr_l2, including its explicit trailing alignment byte.
#[repr(C)]
struct Address {
    family: libc::sa_family_t,
    psm: u16,
    address: [u8; 6],
    cid: u16,
    kind: u8,
    padding: u8,
}

fn address(text: &str, psm: u16) -> io::Result<Address> {
    let parts = text.split(':').collect::<Vec<_>>();
    let mut bytes = [0; 6];
    if parts.len() != 6 || parts.iter().any(|p| p.len() != 2) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid Bluetooth address",
        ));
    }
    for (index, part) in parts.iter().rev().enumerate() {
        bytes[index] = u8::from_str_radix(part, 16).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "Invalid Bluetooth address")
        })?;
    }
    Ok(Address {
        family: libc::AF_BLUETOOTH as _,
        psm: psm.to_le(),
        address: bytes,
        cid: 0,
        kind: 0,
        padding: 0,
    })
}

struct Watch {
    source: Option<glib::SourceId>,
    fired: Rc<Cell<bool>>,
}
impl Drop for Watch {
    fn drop(&mut self) {
        if !self.fired.get() {
            if let Some(source) = self.source.take() {
                source.remove();
            }
        }
    }
}

async fn ready(fd: i32, condition: glib::IOCondition) -> Result<()> {
    let (sender, receiver) = futures_channel::oneshot::channel();
    let mut sender = Some(sender);
    let fired = Rc::new(Cell::new(false));
    let done = fired.clone();
    let source = glib::source::unix_fd_add_local(
        fd,
        condition | glib::IOCondition::HUP | glib::IOCondition::ERR | glib::IOCondition::NVAL,
        move |_, _| {
            done.set(true);
            if let Some(sender) = sender.take() {
                let _ = sender.send(());
            }
            glib::ControlFlow::Break
        },
    );
    let _watch = Watch {
        source: Some(source),
        fired,
    };
    receiver.await?;
    Ok(())
}

pub(super) async fn timeout<T>(
    future: impl Future<Output = Result<T>>,
    duration: Duration,
) -> Result<T> {
    futures_lite::future::race(future, async {
        glib::timeout_future(duration).await;
        Err("AirPods protocol operation timed out".into())
    })
    .await
}

pub(super) struct Socket {
    fd: OwnedFd,
    alive: Cell<bool>,
}

impl Socket {
    pub fn open(local: &str, remote: &str) -> Result<Self> {
        let local = address(local, 0)?;
        let remote = address(remote, 0x1001)?;
        // SOCK_SEQPACKET preserves AAP message boundaries. All operations stay nonblocking.
        let fd = unsafe {
            libc::socket(
                libc::AF_BLUETOOTH,
                libc::SOCK_SEQPACKET | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                0,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        let socket = Self {
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
            alive: Cell::new(true),
        };
        let bind = unsafe {
            libc::bind(
                fd,
                &local as *const Address as *const libc::sockaddr,
                std::mem::size_of::<Address>() as _,
            )
        };
        if bind < 0 {
            return Err(io::Error::last_os_error().into());
        }
        let result = unsafe {
            libc::connect(
                fd,
                &remote as *const Address as *const libc::sockaddr,
                std::mem::size_of::<Address>() as _,
            )
        };
        if result < 0 && io::Error::last_os_error().raw_os_error() != Some(libc::EINPROGRESS) {
            return Err(io::Error::last_os_error().into());
        }
        Ok(socket)
    }

    fn check(&self) -> Result<()> {
        if self.alive.get() {
            Ok(())
        } else {
            Err("AirPods connection was closed".into())
        }
    }

    pub async fn connected(&self) -> Result<()> {
        ready(self.fd.as_raw_fd(), glib::IOCondition::OUT).await?;
        self.check()?;
        let mut error = 0i32;
        let mut length = std::mem::size_of_val(&error) as libc::socklen_t;
        if unsafe {
            libc::getsockopt(
                self.fd.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                &mut error as *mut _ as _,
                &mut length,
            )
        } < 0
        {
            return Err(io::Error::last_os_error().into());
        }
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error).into());
        }
        Ok(())
    }

    pub async fn send(&self, packet: &[u8]) -> Result<()> {
        loop {
            self.check()?;
            let size = unsafe {
                libc::send(
                    self.fd.as_raw_fd(),
                    packet.as_ptr() as _,
                    packet.len(),
                    libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
                )
            };
            if size >= 0 {
                return if size as usize == packet.len() {
                    Ok(())
                } else {
                    Err("Incomplete AirPods packet write".into())
                };
            }
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if error.kind() != io::ErrorKind::WouldBlock {
                return Err(error.into());
            }
            ready(self.fd.as_raw_fd(), glib::IOCondition::OUT).await?;
        }
    }

    pub async fn receive(&self) -> Result<Vec<u8>> {
        let mut bytes = vec![0; 4096];
        loop {
            self.check()?;
            let size = unsafe {
                libc::recv(
                    self.fd.as_raw_fd(),
                    bytes.as_mut_ptr() as _,
                    bytes.len(),
                    libc::MSG_DONTWAIT | libc::MSG_TRUNC,
                )
            };
            if size > 0 {
                if size as usize > bytes.len() {
                    return Err("Oversized AirPods packet".into());
                }
                bytes.truncate(size as usize);
                return Ok(bytes);
            }
            if size == 0 {
                return Err("AirPods disconnected".into());
            }
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if error.kind() != io::ErrorKind::WouldBlock {
                return Err(error.into());
            }
            ready(self.fd.as_raw_fd(), glib::IOCondition::IN).await?;
        }
    }

    pub fn close(&self) {
        if self.alive.replace(false) {
            unsafe {
                libc::shutdown(self.fd.as_raw_fd(), libc::SHUT_RDWR);
            }
        }
    }
}

#[cfg(test)]
pub(super) fn pair() -> (Rc<Socket>, Rc<Socket>) {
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
    let wrap = |fd| {
        Rc::new(Socket {
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
            alive: Cell::new(true),
        })
    };
    (wrap(fds[0]), wrap(fds[1]))
}

#[cfg(test)]
pub(super) fn check_address_layout() {
    let addr = address("01:23:45:67:89:AB", 0x1001).unwrap();
    assert_eq!(addr.address, [0xab, 0x89, 0x67, 0x45, 0x23, 1]);
    assert_eq!(u16::from_le(addr.psm), 0x1001);
    assert_eq!(std::mem::size_of::<Address>(), 14);
    for text in [
        "",
        "01:23:45:67:89",
        "1:23:45:67:89:AB",
        "01:23:45:67:89:ZZ",
    ] {
        assert!(address(text, 0).is_err());
    }
}
