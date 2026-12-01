use super::*;
use std::{
    os::unix::process::CommandExt,
    process::{Child, Command},
};

#[derive(Default)]
pub struct Serial {
    ports: RefCell<BTreeMap<i16, (String, Option<Child>)>>,
}

impl Serial {
    pub fn stop(&self) {
        for (_, (_, mut child)) in std::mem::take(&mut *self.ports.borrow_mut()) {
            if let Some(child) = &mut child {
                // Each configured script has its own process group, as in Blueman.
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGHUP);
                }
            }
        }
    }
}

async fn command(args: &[&str]) -> Result<String> {
    let args: Vec<_> = args.iter().map(std::ffi::OsStr::new).collect();
    let process = gio::Subprocess::newv(
        &args,
        gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_PIPE,
    )?;
    let (out, err) = futures_lite::future::race(process.communicate_utf8_future(None), async {
        glib::timeout_future_seconds(30).await;
        process.force_exit();
        Err(glib::Error::new(
            gio::IOErrorEnum::TimedOut,
            "SDP lookup timed out",
        ))
    })
    .await?;
    if !process.is_successful() {
        return Err(err
            .unwrap_or_else(|| "Bluetooth helper failed".into())
            .to_string()
            .into());
    }
    Ok(out.unwrap_or_default().to_string())
}

fn rfcomm_channel(output: &str) -> Option<u8> {
    output
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix("Channel:")
                .and_then(|channel| channel.trim().parse::<u8>().ok())
        })
        .filter(|channel| (1..=30).contains(channel))
}

impl App {
    pub async fn serial_connect(&self, path: &str, device: &Properties, uuid: &str) -> Result<()> {
        let script = self.config("serial").value("script", String::new());
        let script_args = if script.is_empty() {
            None
        } else {
            Some(glib::shell_parse_argv(&script)?)
        };
        let address: String = get(device, "Address");
        let uuid16 = short_uuid(uuid).ok_or("serial service has no short UUID")?;
        let output = command(&[
            "sdptool",
            "search",
            "--bdaddr",
            &address,
            &format!("0x{uuid16:04x}"),
        ])
        .await?;
        let channel =
            rfcomm_channel(&output).ok_or("device did not advertise an RFCOMM channel")?;
        let adapter_path = device
            .get("Adapter")
            .and_then(|value| value.get::<glib::variant::ObjectPath>())
            .ok_or("missing device adapter")?;
        let adapter = self
            .properties(adapter_path.as_str(), ADAPTER)
            .ok_or("adapter is unavailable")?;
        let local_address: String = get(&adapter, "Address");
        let remote = address.clone();
        let port = gio::spawn_blocking(move || create_port(&local_address, &remote, channel))
            .await
            .map_err(|_| "RFCOMM worker panicked")??;
        let node = format!("/dev/rfcomm{port}");
        if let Err(error) = call(
            &self.system,
            "org.blueman.Mechanism",
            "/org/blueman/mechanism",
            "org.blueman.Mechanism",
            "OpenRFCOMM",
            (f64::from(port),).to_variant(),
        )
        .await
        {
            let _ = release_port(port);
            return Err(error);
        }
        self.notify(
            "Serial port connected",
            &format!("{} is available at {node}", get::<String>(device, "Alias")),
            "blueman-serial",
        );
        let child = if let Some(args) = script_args {
            let mut command = Command::new(args.first().ok_or("empty serial script")?);
            command.args(&args[1..]).args([
                &address,
                &get::<String>(device, "Alias"),
                "Serial Port",
                &format!("{uuid16:#x}"),
                &node,
            ]);
            command.process_group(0);
            match command.spawn() {
                Ok(child) => Some(child),
                Err(error) => {
                    self.report(error);
                    None
                }
            }
        } else {
            None
        };
        let script_pid = child.as_ref().map(Child::id);
        self.serial
            .ports
            .borrow_mut()
            .insert(port, (path.into(), child));
        if let Some(pid) = script_pid {
            glib::source::child_watch_add_local(glib::Pid(pid as i32), move |_, _| {
                with_app(|app| {
                    if let Some((_, child)) = app.serial.ports.borrow_mut().get_mut(&port) {
                        if child.as_ref().is_some_and(|child| child.id() == pid) {
                            child.take();
                        }
                    }
                })
            });
        }
        Ok(())
    }

    pub async fn serial_disconnect(&self, port: i16) -> Result<()> {
        call(
            &self.system,
            "org.blueman.Mechanism",
            "/org/blueman/mechanism",
            "org.blueman.Mechanism",
            "CloseRFCOMM",
            (f64::from(port),).to_variant(),
        )
        .await?;
        if let Some((_, Some(child))) = self.serial.ports.borrow_mut().remove(&port) {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGHUP);
            }
        }
        Ok(())
    }

    pub fn serial_disconnected(self: &Rc<Self>, path: &str) {
        let ports: Vec<_> = self
            .serial
            .ports
            .borrow()
            .iter()
            .filter(|(_, (device, _))| device == path)
            .map(|(port, _)| *port)
            .collect();
        for port in ports {
            let app = self.clone();
            spawn(async move { app.serial_disconnect(port).await });
        }
    }
}

#[repr(C)]
struct SockAddr {
    family: u16,
    address: [u8; 6],
    channel: u8,
}
#[repr(C)]
struct PortRequest {
    id: i16,
    flags: u32,
    source: [u8; 6],
    destination: [u8; 6],
    channel: u8,
}

fn bdaddr(address_: &str) -> std::io::Result<[u8; 6]> {
    let address_ = address(address_).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid Bluetooth address",
        )
    })?;
    let mut bytes = [0; 6];
    for (out, pair) in bytes.iter_mut().rev().zip(address_.split(':')) {
        *out = u8::from_str_radix(pair, 16).unwrap();
    }
    Ok(bytes)
}

fn create_port(source: &str, destination: &str, channel: u8) -> std::io::Result<i16> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let source = bdaddr(source)?;
    let destination = bdaddr(destination)?;
    // Linux RFCOMM ABI: connected sockets can create reusable TTYs without a Python extension.
    unsafe {
        let raw = libc::socket(
            libc::AF_BLUETOOTH,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC,
            3,
        );
        if raw < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let socket = OwnedFd::from_raw_fd(raw);
        let timeout = libc::timeval {
            tv_sec: 30,
            tv_usec: 0,
        };
        if libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_SNDTIMEO,
            &timeout as *const _ as *const libc::c_void,
            std::mem::size_of_val(&timeout) as u32,
        ) < 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let local = SockAddr {
            family: libc::AF_BLUETOOTH as u16,
            address: source,
            channel: 0,
        };
        let remote = SockAddr {
            family: libc::AF_BLUETOOTH as u16,
            address: destination,
            channel,
        };
        if libc::bind(
            socket.as_raw_fd(),
            &local as *const _ as *const libc::sockaddr,
            std::mem::size_of::<SockAddr>() as u32,
        ) < 0
            || libc::connect(
                socket.as_raw_fd(),
                &remote as *const _ as *const libc::sockaddr,
                std::mem::size_of::<SockAddr>() as u32,
            ) < 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let mut request = PortRequest {
            id: -1,
            flags: (1 << 0) | (1 << 1),
            source,
            destination,
            channel,
        };
        // BlueZ ABI: https://github.com/bluez/bluez/blob/master/lib/bluetooth/rfcomm.h
        let result = libc::ioctl(
            socket.as_raw_fd(),
            libc::_IOW::<libc::c_int>(b'R' as u32, 200),
            &mut request,
        );
        if result < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            i16::try_from(result).map_err(|_| std::io::Error::other("invalid RFCOMM port"))
        }
    }
}

fn release_port(port: i16) -> std::io::Result<()> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    unsafe {
        let raw = libc::socket(libc::AF_BLUETOOTH, libc::SOCK_RAW | libc::SOCK_CLOEXEC, 3);
        if raw < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let socket = OwnedFd::from_raw_fd(raw);
        let mut request = PortRequest {
            id: port,
            flags: 1 << 2,
            source: [0; 6],
            destination: [0; 6],
            channel: 0,
        };
        if libc::ioctl(
            socket.as_raw_fd(),
            libc::_IOW::<libc::c_int>(b'R' as u32, 201),
            &mut request,
        ) < 0
        {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn channels_and_linux_address_layout() {
        assert_eq!(
            rfcomm_channel("Service Name: Serial\n    Channel: 7\n"),
            Some(7)
        );
        assert_eq!(rfcomm_channel("Channel: 0"), None);
        assert_eq!(
            bdaddr("01:23:45:67:89:AB").unwrap(),
            [0xAB, 0x89, 0x67, 0x45, 0x23, 0x01]
        );
        assert_eq!(std::mem::size_of::<SockAddr>(), 10);
        assert_eq!(std::mem::size_of::<PortRequest>(), 24);
    }
}
