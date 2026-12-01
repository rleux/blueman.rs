use super::extensions::{Backend, Profile, Session, Value};
use super::*;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct Logitech {
    devices: RefCell<BTreeMap<String, Rc<Device>>>,
}

impl Logitech {
    pub fn profile(&self, path: &str) -> Option<Rc<Profile>> {
        self.devices
            .borrow()
            .get(path)
            .map(|device| device.state.profile.clone())
    }
}

struct Device {
    address: String,
    product: u16,
    state: Session,
}

#[derive(Default)]
struct Info {
    rows: Vec<(String, String)>,
    battery: Option<u8>,
}

impl App {
    pub fn update_logitech(self: &Rc<Self>) {
        let found: BTreeMap<_, _> = self
            .devices()
            .into_iter()
            .filter_map(|(path, props)| {
                if !get::<bool>(&props, "Connected") {
                    return None;
                }
                let profile = if let Some(profile) = self.extensions.logitech.profile(&path) {
                    profile
                } else {
                    let entry = self.extensions.profile_entry(&props)?;
                    if !matches!(entry.matching, super::extensions::MatchKey::Modalias(_))
                        || !self.enabled(&entry.plugin)
                    {
                        return None;
                    }
                    self.extensions.profile(&props)?
                };
                if !matches!(profile.backend, Backend::Hidpp(_)) {
                    return None;
                }
                (self.enabled(&profile.plugin) && get::<bool>(&props, "Connected"))
                    .then(|| (path, (get::<String>(&props, "Address"), profile)))
            })
            .collect();
        let mut devices = self.extensions.logitech.devices.borrow_mut();
        devices.retain(|path, device| {
            found.get(path).is_some_and(|(address, profile)| {
                address == &device.address && profile.id == device.state.profile.id
            })
        });
        let mut added = vec![];
        for (path, (address, profile)) in found {
            let Backend::Hidpp(product) = profile.backend else {
                continue;
            };
            if devices.contains_key(&path) {
                continue;
            }
            devices.insert(
                path.clone(),
                Rc::new(Device {
                    address,
                    product,
                    state: Session::new(profile),
                }),
            );
            added.push(path);
        }
        drop(devices);
        for path in added {
            self.refresh_logitech(&path);
        }
    }

    pub fn refresh_logitech(self: &Rc<Self>, path: &str) {
        let Some(device) = self.extensions.logitech.devices.borrow().get(path).cloned() else {
            return;
        };
        if !device.state.begin() {
            return;
        }
        device.state.update("details", None);
        device.state.update("battery", None);
        self.refresh();
        let app = self.clone();
        let path = path.to_string();
        spawn(async move {
            // BlueZ can report Connected before the kernel has created hidraw.
            glib::timeout_future(Duration::from_secs(1)).await;
            if !app
                .extensions
                .logitech
                .devices
                .borrow()
                .get(&path)
                .is_some_and(|current| Rc::ptr_eq(current, &device))
            {
                return Ok(());
            }
            let address = device.address.clone();
            let product = device.product;
            let features = device.state.profile.hid_features.clone();
            let (sender, receiver) = futures_channel::oneshot::channel();
            std::thread::spawn(move || {
                let _ = sender.send(
                    read_mouse(&address, product, &features).map_err(|error| error.to_string()),
                );
            });
            let result = receiver
                .await
                .unwrap_or_else(|_| Err("Mouse reader stopped".into()));
            if app
                .extensions
                .logitech
                .devices
                .borrow()
                .get(&path)
                .is_some_and(|current| Rc::ptr_eq(current, &device))
            {
                device.state.finish(result.as_ref().err().cloned());
                if let Ok(info) = result {
                    device.state.update("details", Some(Value::Rows(info.rows)));
                    device.state.update(
                        "battery",
                        info.battery.map(|value| Value::Number(value.into())),
                    );
                }
                app.refresh();
            }
            Ok(())
        });
    }

    pub fn logitech_battery(&self, path: &str) -> Option<u8> {
        self.extensions
            .logitech
            .devices
            .borrow()
            .get(path)?
            .state
            .number("battery")?
            .try_into()
            .ok()
    }

    pub fn logitech_rows(&self) -> Vec<(String, Row)> {
        self.extensions
            .logitech
            .devices
            .borrow()
            .iter()
            .take(256)
            .enumerate()
            .map(|(index, (path, device))| {
                let mut parent = Row::new(
                    (56 << 8) + index as i32,
                    &device.state.profile.name,
                    &device.state.profile.icon,
                    Action::None,
                );
                parent.children = device.state.rows(path, device.state.busy.get());
                (path.clone(), parent)
            })
            .collect()
    }
}

struct Hid {
    file: File,
    software: u8,
    deadline: Instant,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

// Read-only HID++ requests; never enable diversion, change DPI or acknowledge configuration.
fn getter_allowed(feature: u16, function: u8) -> bool {
    match feature {
        0x0000 | 0x0003 | 0x1004 => function <= 1,
        0x2201 | 0x1B04 => function <= 2,
        0x2130 => function == 0,
        _ => false,
    }
}

fn reply<'a>(bytes: &'a [u8], request: &[u8; 20]) -> io::Result<Option<&'a [u8]>> {
    if !matches!(
        (bytes.first(), bytes.len()),
        (Some(0x10), 7) | (Some(0x11), 20)
    ) || !matches!(bytes[1], 0 | 0xFF)
    {
        return Ok(None);
    }
    if matches!(bytes[2], 0x8F | 0xFF) && bytes[3..5] == request[2..4] {
        return Err(invalid(&format!(
            "Mouse rejected query (HID++ error {:02X})",
            bytes[5]
        )));
    }
    Ok((bytes[2..4] == request[2..4]).then_some(&bytes[4..]))
}

impl Hid {
    fn request(
        &mut self,
        feature: u16,
        index: u8,
        function: u8,
        data: &[u8],
    ) -> io::Result<Vec<u8>> {
        if !getter_allowed(feature, function) || data.len() > 16 {
            return Err(invalid("Not a read-only mouse query"));
        }
        self.software = self.software % 15 + 1;
        let mut request = [0; 20];
        request[..4].copy_from_slice(&[0x11, 0xFF, index, function << 4 | self.software]);
        request[4..4 + data.len()].copy_from_slice(data);
        self.file.write_all(&request)?;
        let deadline = self.deadline.min(Instant::now() + Duration::from_secs(3));
        loop {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Mouse query timed out; wake the mouse and refresh",
                ));
            };
            let mut poll = libc::pollfd {
                fd: self.file.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ready = unsafe { libc::poll(&mut poll, 1, left.as_millis().max(1) as i32) };
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            if ready == 0 {
                continue;
            }
            let mut bytes = [0; 64];
            match self.file.read(&mut bytes) {
                Ok(0) => return Err(invalid("Mouse disconnected")),
                Ok(length) => {
                    if let Some(data) = reply(&bytes[..length], &request)? {
                        return Ok(data.to_vec());
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn feature(&mut self, feature: u16) -> io::Result<Option<u8>> {
        let data = self.request(0, 0, 0, &feature.to_be_bytes())?;
        Ok(data.first().copied().filter(|index| *index != 0))
    }
}

fn open_mouse(address: &str, product: u16) -> io::Result<File> {
    for entry in fs::read_dir("/sys/class/hidraw")? {
        let entry = entry?;
        let properties = fs::read_to_string(entry.path().join("device/uevent"))?;
        let property = |key: &str| properties.lines().find_map(|line| line.strip_prefix(key));
        if property("HID_ID=") != Some(format!("0005:0000046D:{product:08X}").as_str())
            || !property("HID_UNIQ=").is_some_and(|uniq| uniq.eq_ignore_ascii_case(address))
        {
            continue;
        }
        let file = OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(std::path::Path::new("/dev").join(entry.file_name())).map_err(|error| {
                if error.kind() == io::ErrorKind::PermissionDenied {
                    io::Error::new(error.kind(), "HID++ access needs permission. Run tools/install-m650-access.sh as root, then refresh status.")
                } else { error }
            })?;
        let mut identity = [0_u8; 8];
        if unsafe {
            libc::ioctl(
                file.as_raw_fd(),
                0x80084803_u64 as libc::c_ulong,
                identity.as_mut_ptr(),
            )
        } < 0
        {
            return Err(io::Error::last_os_error());
        }
        if u32::from_ne_bytes(identity[..4].try_into().unwrap()) != 5
            || u16::from_ne_bytes(identity[4..6].try_into().unwrap()) != 0x046D
            || u16::from_ne_bytes(identity[6..8].try_into().unwrap()) != product
        {
            return Err(invalid("Raw mouse identity changed"));
        }
        return Ok(file);
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "Mouse raw HID interface is not ready; refresh status",
    ))
}

fn button_name(control: u16) -> String {
    match control {
        0x50 => "Left click".into(),
        0x51 => "Right click".into(),
        0x52 => "Middle click".into(),
        0x53 => "Back".into(),
        0x56 => "Forward".into(),
        0xD7 => "Gesture button".into(),
        _ => format!("Other mouse action ({control:04X})"),
    }
}

fn dpi_range(bytes: &[u8]) -> io::Result<String> {
    if bytes.len() < 7 {
        return Err(invalid("Truncated DPI range"));
    }
    let values: Vec<_> = bytes[1..]
        .chunks_exact(2)
        .map(|b| u16::from_be_bytes([b[0], b[1]]))
        .take_while(|value| *value != 0)
        .collect();
    match values.as_slice() {
        [first, step, last] if step & 0xE000 == 0xE000 && step & 0x1FFF != 0 && first < last => {
            Ok(format!("{first}–{last} DPI, steps of {}", step & 0x1FFF))
        }
        _ if !values.is_empty() && values.iter().all(|value| value & 0xE000 != 0xE000) => {
            Ok(format!(
                "{} DPI",
                values
                    .iter()
                    .map(u16::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        }
        _ => Err(invalid("Unsupported DPI range encoding")),
    }
}

fn read_mouse(address: &str, product: u16, features: &[u16]) -> io::Result<Info> {
    read_info(open_mouse(address, product)?, features)
}

fn read_info(file: File, features: &[u16]) -> io::Result<Info> {
    let mut hid = Hid {
        file,
        software: 7,
        deadline: Instant::now() + Duration::from_secs(20),
    };
    let ping = hid.request(0, 0, 1, &[0, 0, 0xA7])?;
    if ping.len() < 3 || ping[0] < 2 || ping[2] != 0xA7 {
        return Err(invalid("Unexpected HID++ ping reply"));
    }
    let mut info = Info::default();
    for feature in features {
        let Some(index) = hid.feature(*feature)? else {
            continue;
        };
        match *feature {
            0x2201 => {
                let dpi = hid.request(0x2201, index, 2, &[0])?;
                if dpi.len() < 5 || dpi[0] != 0 {
                    return Err(invalid("Invalid DPI reply"));
                }
                let default = u16::from_be_bytes([dpi[3], dpi[4]]);
                let current = u16::from_be_bytes([dpi[1], dpi[2]]);
                info.rows.push((
                    format!(
                        "Sensitivity: {} DPI",
                        if current == 0 { default } else { current }
                    ),
                    format!("Default: {default} DPI. Read-only."),
                ));
                let range = hid.request(0x2201, index, 1, &[0, 0, 0])?;
                info.rows.push((dpi_range(&range)?, String::new()));
            }
            3 => {
                let count = hid.request(3, index, 0, &[])?;
                for layer in 0..count[0].min(16) {
                    let data = hid.request(3, index, 1, &[layer])?;
                    if data.len() < 8 {
                        return Err(invalid("Truncated firmware reply"));
                    }
                    let label = match data[0] & 15 {
                        0 => "Firmware",
                        1 => "Bootloader",
                        _ => continue,
                    };
                    let prefix = String::from_utf8_lossy(&data[1..4]);
                    info.rows.push((
                        format!(
                            "{label}: {prefix} {:02X}.{:02X}.B{:04X}",
                            data[4],
                            data[5],
                            u16::from_be_bytes([data[6], data[7]])
                        ),
                        String::new(),
                    ));
                }
            }
            0x1B04 => {
                let count = hid.request(0x1B04, index, 0, &[])?;
                for key in 0..count[0].min(64) {
                    let data = hid.request(0x1B04, index, 1, &[key])?;
                    if data.len() < 9 {
                        return Err(invalid("Truncated mouse button reply"));
                    }
                    let control = u16::from_be_bytes([data[0], data[1]]);
                    if !matches!(control, 0x52 | 0x53 | 0x56) {
                        continue;
                    }
                    let mapped = hid.request(0x1B04, index, 2, &data[..2])?;
                    if mapped.len() < 6 || mapped[..2] != data[..2] {
                        return Err(invalid("Invalid mouse mapping reply"));
                    }
                    let target = u16::from_be_bytes([mapped[3], mapped[4]]);
                    let flags = mapped[2] as u16 | (mapped[5] as u16) << 8;
                    info.rows.push((
                        format!(
                            "{} button: {}",
                            match control {
                                0x52 => "Middle",
                                0x53 => "Back",
                                _ => "Forward",
                            },
                            button_name(if target == 0 { control } else { target })
                        ),
                        format!(
                            "Diverted to software: {}. Gesture movement reporting: {}. Read-only.",
                            flags & 1 != 0,
                            flags & 0x10 != 0
                        ),
                    ));
                }
            }
            0x2130 => {
                let data = hid.request(0x2130, index, 0, &[])?;
                info.rows.push((
                    format!(
                        "Wheel: {}",
                        if data[0] & 1 == 0 {
                            "Normal scrolling"
                        } else {
                            "Diverted to software"
                        }
                    ),
                    String::new(),
                ));
            }
            0x1004 => {
                let data = hid.request(0x1004, index, 1, &[])?;
                info.battery = (data[0] <= 100).then_some(data[0]);
            }
            _ => return Err(invalid("Unsupported HID++ readout feature")),
        }
    }
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::{fd::OwnedFd, unix::net::UnixDatagram};

    fn hex(text: &str) -> Vec<u8> {
        text.as_bytes()
            .chunks_exact(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    #[test]
    fn captured_dpi_range() {
        assert_eq!(
            dpi_range(&hex("000190e0640fa00000")).unwrap(),
            "400–4000 DPI, steps of 100"
        );
        assert!(dpi_range(&hex("000190e0000fa00000")).is_err());
        assert!(dpi_range(&[0, 1]).is_err());
    }

    #[test]
    fn reject_setters_and_unknown_features() {
        for feature in [0x0000, 0x0003, 0x1004, 0x2201, 0x1B04, 0x2130] {
            assert!(!getter_allowed(feature, 3));
        }
        assert!(!getter_allowed(0x0020, 0));
        assert!(!getter_allowed(0x920A, 0));
        assert!(!getter_allowed(0x2130, 1));
    }

    #[test]
    fn reply_matching_and_errors() {
        let mut request = [0; 20];
        request[..4].copy_from_slice(&[0x11, 0xFF, 0x0C, 0x2B]);
        let data = hex("11ff0c2b0003e803e80000000000000000000000");
        assert_eq!(reply(&data, &request).unwrap(), Some(&data[4..]));
        assert!(reply(&data[..6], &request).unwrap().is_none());
        let mut other = data.clone();
        other[3] ^= 1;
        assert!(reply(&other, &request).unwrap().is_none());
        let error = hex("11ffff0c2b020000000000000000000000000000");
        assert!(reply(&error, &request).is_err());
        assert!(reply(&[], &request).unwrap().is_none());
    }

    #[test]
    fn fake_hid_captured_settings_and_no_setters() {
        let (client, server) = UnixDatagram::pair().unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let worker = std::thread::spawn(move || {
            let mut queries = 0;
            loop {
                let mut request = [0; 20];
                match server.recv(&mut request) {
                    Ok(20) => {}
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    result => panic!("Unexpected fake HID read: {result:?}"),
                }
                let index = request[2];
                let function = request[3] >> 4;
                let feature = match index {
                    0 => 0,
                    2 => 3,
                    7 => 0x1004,
                    8 => 0x1B04,
                    11 => 0x2130,
                    12 => 0x2201,
                    _ => panic!("Unknown feature index"),
                };
                assert!(getter_allowed(feature, function));
                let params = &request[4..];
                let data = match (feature, function) {
                    (0, 1) => vec![4, 5, 0xA7],
                    (0, 0) => vec![match u16::from_be_bytes([params[0], params[1]]) {
                        3 => 2,
                        0x1004 => 7,
                        0x1B04 => 8,
                        0x2130 => 11,
                        0x2201 => 12,
                        _ => panic!("Unknown root query"),
                    }],
                    (3, 0) => vec![2],
                    (3, 1) => {
                        if params[0] == 0 {
                            hex("01424c3138000009")
                        } else {
                            hex("0052424d16000009")
                        }
                    }
                    (0x2201, 1) => hex("000190e0640fa00000"),
                    (0x2201, 2) => hex("0003e803e8"),
                    (0x1B04, 0) => vec![6],
                    (0x1B04, 1) => hex([
                        "005000380100010004",
                        "005100390100010004",
                        "0052003a3100030705",
                        "0053003c310002030d",
                        "0056003e310002030d",
                        "00d700b4a000040003",
                    ][params[0] as usize]),
                    (0x1B04, 2) => vec![params[0], params[1], 0, 0, 0, 0],
                    (0x1004, 1) => vec![65, 8, 0],
                    (0x2130, 0) => vec![0],
                    _ => panic!("Unexpected query"),
                };
                server.send(&[0x02; 8]).unwrap(); // Ordinary input report; ignore it.
                let mut response = request;
                response[1] = 0; // Bluetooth replies may use device index zero.
                response[4..].fill(0);
                response[4..4 + data.len()].copy_from_slice(&data);
                server.send(&response).unwrap();
                queries += 1;
                if feature == 0x1004 {
                    break;
                }
            }
            queries
        });
        let info = read_info(
            File::from(OwnedFd::from(client)),
            &[3, 0x2201, 0x1B04, 0x2130, 0x1004],
        )
        .unwrap();
        assert!(worker.join().unwrap() > 15);
        assert_eq!(info.battery, Some(65));
        assert!(
            info.rows[0].0.starts_with("Bootloader:"),
            "profile feature order was ignored"
        );
        for text in [
            "Sensitivity: 1000 DPI",
            "400–4000 DPI, steps of 100",
            "Firmware: RBM 16.00.B0009",
            "Middle button: Middle click",
            "Back button: Back",
            "Forward button: Forward",
            "Wheel: Normal scrolling",
        ] {
            assert!(
                info.rows.iter().any(|(row, _)| row == text),
                "Missing {text}"
            );
        }
    }
}
