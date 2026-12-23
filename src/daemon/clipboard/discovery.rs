//! The SDP service UUID identifies the version-one clipboard protocol.
use super::{classic_bluetooth, wire, *};

const UUID: &str = "e53ec5af-85f2-4c73-b037-a6c82d34fda7";
const UUID_BYTES: [u8; 16] = 0xe53e_c5af_85f2_4c73_b037_a6c8_2d34_fda7_u128.to_be_bytes();
const PROFILE_PATH: &str = "/org/blueman/Applet/Clipboard";
const REFRESH_INTERVAL: Duration = Duration::from_secs(45);
const PROFILE_XML: &str = r#"<node><interface name="org.bluez.Profile1">
<method name="Release"/>
<method name="NewConnection">
  <arg type="o" direction="in"/><arg type="h" direction="in"/><arg type="a{sv}" direction="in"/>
</method>
<method name="RequestDisconnection"><arg type="o" direction="in"/></method>
</interface></node>"#;

fn advertised(device: &Properties) -> bool {
    get::<Vec<String>>(device, "UUIDs")
        .iter()
        .any(|uuid| uuid.eq_ignore_ascii_case(UUID))
}

pub(super) struct Discovery {
    result: Rc<Cell<Option<bool>>>,
    task: glib::JoinHandle<()>,
}

impl Drop for Discovery {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl App {
    pub(super) fn clipboard_supported(&self, path: &str, device: &Properties) -> bool {
        self.clipboard
            .discoveries
            .borrow()
            .get(path)
            .and_then(|discovery| discovery.result.get())
            .unwrap_or_else(|| advertised(device))
    }

    pub(super) fn update_clipboard_discovery(self: &Rc<Self>) {
        let mut discoveries = self.clipboard.discoveries.borrow_mut();
        discoveries.retain(|path, _| {
            self.properties(path, DEVICE)
                .is_some_and(|props| get::<bool>(&props, "Connected") && trusted_bond(&props))
        });
        for (path, device) in self.devices() {
            if discoveries.contains_key(&path)
                || !get::<bool>(&device, "Connected")
                || !trusted_bond(&device)
                || get::<String>(&device, "AddressType") == "random"
            {
                continue;
            }
            let app = Rc::downgrade(self);
            let remote = path.clone();
            let result = Rc::new(Cell::new(None));
            let observed = result.clone();
            let task = glib::MainContext::default().spawn_local(async move {
                loop {
                    let Some(app) = app.upgrade() else { break };
                    if let Some(peer) = app.clipboard_peer(&remote) {
                        if let Ok(supported) = discover(&peer).await {
                            if observed.replace(Some(supported)) != Some(supported) {
                                app.refresh_view(None);
                            }
                        }
                    }
                    drop(app);
                    glib::timeout_future(REFRESH_INTERVAL).await;
                }
            });
            discoveries.insert(path, Discovery { result, task });
        }
    }
}

pub(super) fn register(app: &App, owner: String) -> Result<gio::RegistrationId> {
    let path = object_path(PROFILE_PATH)?;
    let node = gio::DBusNodeInfo::for_xml(PROFILE_XML)?;
    let owner_for_calls = owner.clone();
    let export = app.system.register_object(
        PROFILE_PATH,
        &node.interfaces()[0],
        move |_, sender, _, _, method, _, invocation| {
            if sender == owner_for_calls && method == "Release" {
                invocation.return_value(None);
            } else {
                invocation.return_dbus_error(
                    "org.bluez.Error.Rejected",
                    "Clipboard uses its own authenticated L2CAP listener",
                );
            }
        },
        |_, _, _, _, _| ().to_variant(),
        |_, _, _, _, _, _| false,
    )?;
    // The PSM inside the SDP record describes our listener. Deliberately omit
    // the ProfileManager PSM option so BlueZ does not bind a second socket.
    let record = format!(
        r#"<?xml version="1.0" encoding="UTF-8" ?>
<record>
  <attribute id="0x0001"><sequence><uuid value="{UUID}"/></sequence></attribute>
  <attribute id="0x0004"><sequence><sequence>
    <uuid value="0x0100"/><uint16 value="0x{:04x}"/>
  </sequence></sequence></attribute>
  <attribute id="0x0005"><sequence><uuid value="0x1002"/></sequence></attribute>
  <attribute id="0x0100"><text value="blueman.rs Clipboard"/></attribute>
</record>"#,
        wire::PSM,
    );
    let options = Properties::from([
        ("Name".into(), "blueman.rs Clipboard".to_variant()),
        ("Role".into(), "server".to_variant()),
        ("ServiceRecord".into(), record.to_variant()),
    ]);
    let bus = app.system.clone();
    spawn(async move {
        call(
            &bus,
            &owner,
            "/org/bluez",
            "org.bluez.ProfileManager1",
            "RegisterProfile",
            (path, UUID, options).to_variant(),
        )
        .await
        .map_err(|error| format!("Clipboard SDP advertisement: {error}"))?;
        Ok(())
    });
    Ok(export)
}

fn search_request() -> [u8; 27] {
    // ServiceSearchRequest, transaction 1, 22-byte body, one UUID128,
    // maximum one record, and no continuation state.
    let mut packet = [0; 27];
    packet[..8].copy_from_slice(&[0x02, 0, 1, 0, 22, 0x35, 17, 0x1c]);
    packet[8..24].copy_from_slice(&UUID_BYTES);
    packet[25] = 1;
    packet
}

fn search_result(packet: &[u8]) -> io::Result<bool> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Invalid clipboard SDP reply");
    if packet.len() < 10 || packet[..3] != [0x03, 0, 1] {
        return Err(invalid());
    }
    let body_len = usize::from(u16::from_be_bytes([packet[3], packet[4]]));
    let total = u16::from_be_bytes([packet[5], packet[6]]);
    let current = u16::from_be_bytes([packet[7], packet[8]]);
    let continuation = 9 + usize::from(current) * 4;
    if body_len + 5 != packet.len()
        || current > 1
        || current > total
        || packet
            .get(continuation)
            .is_none_or(|length| continuation + 1 + usize::from(*length) != packet.len())
    {
        return Err(invalid());
    }
    match (total, current, packet[continuation]) {
        (0, 0, 0) => Ok(false),
        (_, 1, _) => Ok(true),
        _ => Err(invalid()),
    }
}

pub(super) async fn discover(peer: &Peer) -> io::Result<bool> {
    wire::timeout(Duration::from_secs(3), async {
        let (socket, connecting) = classic_bluetooth::connect_sdp(peer)?;
        if connecting {
            wire::ready(&socket, glib::IOCondition::OUT).await;
            classic_bluetooth::finish_connect(&socket)?;
        }
        wire::send(&socket, &search_request()).await?;

        let mut packet = [0; 64];
        loop {
            let size = unsafe {
                libc::recv(
                    socket.as_raw_fd(),
                    packet.as_mut_ptr().cast(),
                    packet.len(),
                    libc::MSG_TRUNC,
                )
            };
            if size >= 0 {
                let reply = packet
                    .get(..size as usize)
                    .ok_or_else(|| io::Error::other("Oversized clipboard SDP reply"))?;
                return search_result(reply);
            }
            let error = io::Error::last_os_error();
            match error.kind() {
                io::ErrorKind::WouldBlock => wire::ready(&socket, glib::IOCondition::IN).await,
                io::ErrorKind::Interrupted => continue,
                _ => return Err(error),
            }
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_matching_complete_sdp_response_establishes_support() {
        let absent = [3, 0, 1, 0, 5, 0, 0, 0, 0, 0];
        let present = [3, 0, 1, 0, 9, 0, 1, 0, 1, 0, 1, 0, 0, 0];
        assert!(!search_result(&absent).unwrap());
        assert!(search_result(&present).unwrap());
        assert!(search_result(&present[..13]).is_err());
        let mut no_continuation = present;
        no_continuation[4] = 8;
        assert!(search_result(&no_continuation[..13]).is_err());
        let mut wrong_transaction = present;
        wrong_transaction[2] = 2;
        assert!(search_result(&wrong_transaction).is_err());
    }
}
