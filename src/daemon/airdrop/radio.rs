//! Caller-owned radio leases with bounded cleanup and Wi-Fi restoration.
use std::collections::HashMap;
use std::error::Error;
use std::net::Ipv6Addr;
use std::time::{Duration, Instant};
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const OWLY: &str = "org.blueman.AirDropRadio";
const OWLY_PATH: &str = "/org/blueman/AirDropRadio";
const RADIO: &str = "org.blueman.AirDropRadio.Radio1";
const NM: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Exclusive,
    Concurrent,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Self::Exclusive => "exclusive",
            Self::Concurrent => "concurrent",
        }
    }
}

fn connect() -> Result<Connection> {
    Ok(zbus::blocking::connection::Builder::system()?
        .method_timeout(Duration::from_secs(120))
        .build()?)
}

fn owner(connection: &Connection, name: &str) -> Result<String> {
    let dbus = Proxy::new(
        connection,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    )?;
    // GetNameOwner does not auto-start an absent system service.
    Ok(dbus.call("GetNameOwner", &(name,))?)
}

fn proxy(
    connection: &Connection,
    owner: &str,
    path: &str,
    interface: &str,
) -> Result<Proxy<'static>> {
    Ok(zbus::blocking::proxy::Builder::<Proxy<'_>>::new(connection)
        .destination(owner.to_owned())?
        .path(path.to_owned())?
        .interface(interface.to_owned())?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()?)
}

fn validate_probe(text: &str, mode: Mode) -> Result<String> {
    if text.len() > 65536 {
        return Err("AirDrop radio probe response is oversized".into());
    }
    let report: serde_json::Value = serde_json::from_str(text)?;
    if let Some(problem) = report["missing"]
        .as_array()
        .and_then(|items| items.first())
        .and_then(|problem| problem["say"].as_str())
    {
        return Err(problem.into());
    }
    let configured = report["station"]
        .as_str()
        .ok_or("AirDrop radio service found no Wi-Fi station")?;
    if report["mode"].as_str() != Some(mode.name()) {
        return Err(format!(
            "AirDrop radio service did not offer {} mode for {configured}",
            mode.name()
        )
        .into());
    }
    let supported = match mode {
        Mode::Exclusive => report["status"] == "tested",
        Mode::Concurrent => {
            matches!(report["status"].as_str(), Some("tested" | "untested"))
                && report["card"]["go_beside_station"] == true
        }
    };
    if report["hardware"] != true
        || !supported
        || !report["missing"].as_array().is_some_and(Vec::is_empty)
    {
        return Err(format!(
            "AirDrop radio service cannot start {} mode on {configured}",
            mode.name()
        )
        .into());
    }
    Ok(configured.into())
}

struct Wifi {
    manager: Proxy<'static>,
    device: Proxy<'static>,
    connection: Connection,
    owner: String,
    settings: OwnedObjectPath,
    device_path: OwnedObjectPath,
}
impl Wifi {
    fn snapshot(connection: &Connection, station: &str) -> Result<Self> {
        let name = owner(connection, NM)?;
        let manager = proxy(connection, &name, NM_PATH, NM)?;
        let paths: Vec<OwnedObjectPath> = manager.call("GetDevices", &())?;
        for path in paths {
            let device = proxy(connection, &name, path.as_str(), DEVICE)?;
            if device.get_property::<String>("Interface")? != station {
                continue;
            }
            if device.get_property::<u32>("DeviceType")? != 2
                || !device.get_property::<bool>("Managed")?
                || device.get_property::<u32>("State")? != 100
            {
                return Err("exclusive sessions require the selected Wi-Fi station already connected and managed by NetworkManager, so its original state can be restored".into());
            }
            let active: OwnedObjectPath = device.get_property("ActiveConnection")?;
            let active = proxy(connection, &name, active.as_str(), ACTIVE)?;
            let settings = active.get_property("Connection")?;
            return Ok(Self {
                manager,
                device,
                connection: connection.clone(),
                owner: name,
                settings,
                device_path: path,
            });
        }
        Err("selected station is not a NetworkManager Wi-Fi device".into())
    }

    fn original_active(&self) -> Result<bool> {
        if self.device.get_property::<u32>("State")? != 100 {
            return Ok(false);
        }
        let path: OwnedObjectPath = self.device.get_property("ActiveConnection")?;
        if path.as_str() == "/" {
            return Ok(false);
        }
        let active = proxy(&self.connection, &self.owner, path.as_str(), ACTIVE)?;
        Ok(active.get_property::<OwnedObjectPath>("Connection")? == self.settings)
    }

    fn restore(&self) -> Result<()> {
        if !self.device.get_property::<bool>("Managed")? {
            return Err("AirDrop radio service did not return the station to NetworkManager; inspect airdrop-radio's recovery journal".into());
        }
        if self.original_active()? {
            return Ok(());
        }
        eprintln!("Reconnecting the original Wi-Fi connection in the desktop user's session...");
        let root = OwnedObjectPath::try_from("/")?;
        let _: OwnedObjectPath = self.manager.call(
            "ActivateConnection",
            &(&self.settings, &self.device_path, root),
        )?;
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if self.original_active()? {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Err(
            "the original Wi-Fi connection did not recover within 20 seconds; check NetworkManager"
                .into(),
        )
    }
}

fn link_interface(link: &HashMap<String, OwnedValue>) -> Result<String> {
    let interface = link
        .get("interface")
        .ok_or("Owly omitted link interface")?
        .downcast_ref::<String>()?;
    if interface.is_empty()
        || interface.len() >= libc::IFNAMSIZ
        || !interface
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.:".contains(&b))
    {
        return Err("Owly returned an invalid link interface".into());
    }
    let index = link
        .get("index")
        .ok_or("Owly omitted link index")?
        .downcast_ref::<u32>()?;
    let name = std::ffi::CString::new(interface.as_str())?;
    // SAFETY: name is a valid NUL-terminated interface name.
    if index == 0 || unsafe { libc::if_nametoindex(name.as_ptr()) } != index {
        return Err("Owly returned a missing or mismatched link interface".into());
    }
    let address: Ipv6Addr = link
        .get("address")
        .ok_or("Owly omitted link address")?
        .downcast_ref::<String>()?
        .parse()?;
    if address.segments()[0] & 0xffc0 != 0xfe80 {
        return Err("Owly returned a non-link-local AWDL address".into());
    }
    Ok(interface)
}

fn wait_idle(radio: &Proxy<'_>) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(120);
    while Instant::now() < deadline {
        let state: String = radio.get_property("State")?;
        if state == "idle" {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(
        "AirDrop radio service did not finish radio cleanup within 120 seconds; inspect airdrop-radio before changing Wi-Fi"
            .into(),
    )
}

/// Own the caller-bound radio lease through setup, use and complete rollback.
pub fn run_session(
    mode: Mode,
    is_stopped: impl Fn() -> bool,
    receive: impl FnOnce(&str, &zbus::Proxy<'_>, u64) -> Result<()>,
) -> Result<()> {
    if is_stopped() {
        return Ok(());
    }
    let observer = connect()?;
    let name = match owner(&observer, OWLY) {
        Ok(name) => name,
        Err(_) => {
            let dbus = proxy(
                &observer,
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
            )?;
            let _: u32 = dbus.call("StartServiceByName", &(OWLY, 0_u32))?;
            owner(&observer, OWLY)?
        }
    };
    let observing = proxy(&observer, &name, OWLY_PATH, RADIO)?;
    let report: String = observing.call("ProbeMode", &(mode.name(),))?;
    let station = validate_probe(&report, mode)?;
    if observing.get_property::<String>("State")? != "idle" {
        return Err("AirDrop radio is already in use".into());
    }
    let wifi = (mode == Mode::Exclusive)
        .then(|| Wifi::snapshot(&observer, &station))
        .transpose()?;
    if is_stopped() {
        return Ok(());
    }
    if wifi.is_some() {
        eprintln!("EXCLUSIVE AWDL: Wi-Fi on {station} will disconnect for this session.");
    }
    // The lease has its own connection: dropping/closing it cannot leave a detached lease.
    let connection = connect()?;
    let radio = proxy(&connection, &name, OWLY_PATH, RADIO)?;
    // A queued Acquire has no cancellation handle. Keep its owner alive until
    // the reply, even after cancellation, so later setup cannot outlive our Wi-Fi restore.
    let acquired: zbus::Result<(u64, HashMap<String, OwnedValue>)> =
        radio.call("AcquireMode", &(0_u32, mode.name(), &station));
    let acquisition_uncertain =
        matches!(&acquired, Err(error) if !matches!(error, zbus::Error::MethodError(..)));
    let mut lease = None;
    let result: Result<()> = match acquired {
        Ok((id, link)) => {
            lease = Some(id);
            (|| {
                let interface = link_interface(&link)?;
                if is_stopped() {
                    return Ok(());
                }
                eprintln!("AWDL link is up on {interface}.");
                receive(&interface, observing.inner(), id)?;
                Ok(())
            })()
        }
        Err(error) => Err(error.into()),
    };
    let release: Result<()> = if let Some(id) = lease {
        eprintln!("Releasing the AWDL radio...");
        radio
            .call::<_, _, ()>("Release", &(id,))
            .map_err(Into::into)
    } else {
        Ok(())
    };
    drop(radio);
    // Even an Acquire timeout or failed Release ends this caller's ownership.
    let closed = connection
        .close()
        .map_err(|e| -> Box<dyn Error> { e.into() });
    if acquisition_uncertain {
        // Radio1 has no cancellation/barrier for an unacknowledged Acquire.
        // An idle snapshot cannot prove a queued setup will not run later.
        return Err(format!("{}; Acquire completion is unknown. Its caller connection was closed so the radio service must roll back if setup completes, but radio cleanup cannot be confirmed. Inspect airdrop-radio and its recovery journal before retrying.", result.unwrap_err()).into());
    }
    let cleanup_error = |error: Box<dyn Error>| -> Box<dyn Error> {
        match &result {
            Err(primary) => format!("{primary}; radio/Wi-Fi cleanup also failed: {error}").into(),
            Ok(()) => error,
        }
    };
    // Never reconnect while the backend is still changing the station.
    wait_idle(&observing).map_err(&cleanup_error)?;
    if let Some(wifi) = wifi {
        wifi.restore().map_err(cleanup_error)?;
    }
    // StaleLease after a daemon-ended lease is harmless once idle and restored.
    if let Err(error) = release {
        eprintln!("AirDrop Release returned {error}; radio cleanup has completed.");
    }
    if let Err(error) = closed {
        eprintln!("Closing the completed lease connection: {error}");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn probe_requires_tested_exclusive_hardware() {
        let good = r#"{"station":"wlan0","mode":"exclusive","hardware":true,"status":"tested","missing":[]}"#;
        assert_eq!(validate_probe(good, Mode::Exclusive).unwrap(), "wlan0");
        for (before, after) in [
            ("exclusive", "shared"),
            ("tested", "untested"),
            ("true", "false"),
            ("[]", "[{}]"),
        ] {
            assert!(validate_probe(&good.replace(before, after), Mode::Exclusive).is_err());
        }
        for bad in ["{}", "null", "[1]", "{\"station\":"] {
            assert!(validate_probe(bad, Mode::Exclusive).is_err());
        }
    }
}
