use super::*;

const AGENT_PATH: &str = "/org/bluez/agent/blueman";
const XML: &str = r#"<node><interface name="org.bluez.Agent1">
<method name="Release"/>
<method name="RequestPinCode"><arg type="o" direction="in"/><arg type="s" direction="out"/></method>
<method name="DisplayPinCode"><arg type="o" direction="in"/><arg type="s" direction="in"/></method>
<method name="RequestPasskey"><arg type="o" direction="in"/><arg type="u" direction="out"/></method>
<method name="DisplayPasskey"><arg type="o" direction="in"/><arg type="u" direction="in"/><arg type="q" direction="in"/></method>
<method name="RequestConfirmation"><arg type="o" direction="in"/><arg type="u" direction="in"/></method>
<method name="RequestAuthorization"><arg type="o" direction="in"/></method>
<method name="AuthorizeService"><arg type="o" direction="in"/><arg type="s" direction="in"/></method>
<method name="Cancel"/>
</interface></node>"#;

#[derive(Default)]
pub struct Agent {
    pending: RefCell<Vec<Pending>>,
    display: RefCell<Option<(String, gtk::MessageDialog)>>,
    registered: Cell<bool>,
}

struct Pending {
    path: String,
    dialog: gtk::Dialog,
    invocation: gio::DBusMethodInvocation,
    method: String,
    entry: Option<gtk::Entry>,
}

fn passkey(value: &str) -> Option<u32> {
    if value.is_empty() || value.len() > 6 || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

impl App {
    pub fn export_agent(&self) -> Result<()> {
        let node = gio::DBusNodeInfo::for_xml(XML)?;
        self.system.register_object(
            AGENT_PATH,
            &node.interfaces()[0],
            |_, sender, _, _, method, args, invocation| {
                with_app(|app| {
                    if *app.bluez_owner.borrow() != sender || !app.enabled("AuthAgent") {
                        invocation.return_dbus_error(
                            "org.bluez.Error.Rejected",
                            "Only the active BlueZ service may use this agent",
                        );
                        return;
                    }
                    app.agent_method(method, args, invocation);
                });
            },
            |_, _, _, _, _| ().to_variant(),
            |_, _, _, _, _, _| false,
        )?;
        Ok(())
    }

    pub async fn register_agent(&self) -> Result<()> {
        if self.agent.registered.get() {
            return Ok(());
        }
        call(
            &self.system,
            "org.bluez",
            "/org/bluez",
            "org.bluez.AgentManager1",
            "RegisterAgent",
            (object_path(AGENT_PATH)?, "KeyboardDisplay").to_variant(),
        )
        .await?;
        self.agent.registered.set(true);
        if let Err(error) = call(
            &self.system,
            "org.bluez",
            "/org/bluez",
            "org.bluez.AgentManager1",
            "RequestDefaultAgent",
            (object_path(AGENT_PATH)?,).to_variant(),
        )
        .await
        {
            let _ = self.unregister_agent().await;
            return Err(error);
        }
        Ok(())
    }

    pub async fn unregister_agent(&self) -> Result<()> {
        self.cancel_pairing();
        if self.agent.registered.replace(false) {
            call(
                &self.system,
                "org.bluez",
                "/org/bluez",
                "org.bluez.AgentManager1",
                "UnregisterAgent",
                (object_path(AGENT_PATH)?,).to_variant(),
            )
            .await?;
        }
        Ok(())
    }

    pub fn cancel_pairing(&self) {
        let pending = std::mem::take(&mut *self.agent.pending.borrow_mut());
        for pending in pending {
            pending
                .invocation
                .return_dbus_error("org.bluez.Error.Canceled", "Pairing was canceled");
            dismiss(&pending.dialog);
        }
        let display = self.agent.display.borrow_mut().take();
        if let Some((_, dialog)) = display {
            dismiss(&dialog);
        }
    }

    pub fn cancel_pairing_for(&self, path: &str, include_services: bool) {
        let (canceled, keep): (Vec<_>, Vec<_>) =
            std::mem::take(&mut *self.agent.pending.borrow_mut())
                .into_iter()
                .partition(|pending| {
                    pending.path == path
                        && (include_services || pending.method != "AuthorizeService")
                });
        *self.agent.pending.borrow_mut() = keep;
        for pending in canceled {
            pending
                .invocation
                .return_dbus_error("org.bluez.Error.Canceled", "Pairing was canceled");
            dismiss(&pending.dialog);
        }
        let display = self
            .agent
            .display
            .borrow()
            .as_ref()
            .is_some_and(|(device, _)| device == path);
        if display {
            if let Some((_, dialog)) = self.agent.display.borrow_mut().take() {
                dismiss(&dialog);
            }
        }
    }

    pub fn bluez_agent_lost(&self) {
        self.agent.registered.set(false);
        self.cancel_pairing();
    }

    fn agent_method(
        self: &Rc<Self>,
        method: &str,
        args: glib::Variant,
        invocation: gio::DBusMethodInvocation,
    ) {
        if matches!(method, "Cancel" | "Release") {
            self.cancel_pairing();
            if method == "Release" {
                self.agent.registered.set(false);
            }
            invocation.return_value(Some(&().to_variant()));
            return;
        }
        let Some(path) = args
            .try_child_value(0)
            .and_then(|value| value.get::<glib::variant::ObjectPath>())
        else {
            invocation.return_dbus_error("org.bluez.Error.Rejected", "Invalid pairing request");
            return;
        };
        let name = self
            .properties(path.as_str(), DEVICE)
            .map(|props| get::<String>(&props, "Alias"))
            .unwrap_or_else(|| path.to_string());
        if method == "DisplayPasskey" || method == "DisplayPinCode" {
            let code = if method == "DisplayPasskey" {
                format!(
                    "{:06}",
                    args.child_value(1).get::<u32>().unwrap_or_default()
                )
            } else {
                args.child_value(1).get::<String>().unwrap_or_default()
            };
            let display = self.agent.display.borrow_mut().take();
            if let Some((_, dialog)) = display {
                dismiss(&dialog);
            }
            let dialog = gtk::MessageDialog::builder()
                .text(format!("Pairing with {name}"))
                .secondary_text(format!("Enter this code on the device: {code}"))
                .buttons(gtk::ButtonsType::Close)
                .build();
            dialog.connect_response(|dialog, _| dismiss(dialog));
            dialog.show();
            *self.agent.display.borrow_mut() = Some((path.to_string(), dialog));
            invocation.return_value(Some(&().to_variant()));
            return;
        }
        if method != "AuthorizeService"
            && self
                .agent
                .pending
                .borrow()
                .iter()
                .any(|pending| pending.method != "AuthorizeService")
        {
            invocation.return_dbus_error(
                "org.bluez.Error.Rejected",
                "Another pairing request is pending",
            );
            return;
        }
        let message = match method {
            "RequestPinCode" => "Enter the device PIN:".to_string(),
            "RequestPasskey" => "Enter a passkey (0–999999):".to_string(),
            "RequestConfirmation" => format!(
                "Does the device display {:06}?",
                args.child_value(1).get::<u32>().unwrap_or_default()
            ),
            "RequestAuthorization" => "Allow this device to pair?".to_string(),
            "AuthorizeService" => format!(
                "Allow this device to use service {}?",
                args.child_value(1).get::<String>().unwrap_or_default()
            ),
            _ => {
                invocation.return_dbus_error("org.bluez.Error.Rejected", "Unknown agent method");
                return;
            }
        };
        let dialog = gtk::Dialog::with_buttons(
            Some(&format!("Bluetooth: {name}")),
            None::<&gtk::Window>,
            gtk::DialogFlags::MODAL,
            &[
                ("Reject", gtk::ResponseType::Reject),
                ("Accept", gtk::ResponseType::Accept),
            ],
        );
        dialog.content_area().set_border_width(12);
        if method == "AuthorizeService" {
            dialog.add_button("Always accept", gtk::ResponseType::Other(1));
        }
        let label = gtk::Label::new(Some(&message));
        label.set_line_wrap(true);
        dialog.content_area().add(&label);
        let entry = if matches!(method, "RequestPinCode" | "RequestPasskey") {
            let entry = gtk::Entry::new();
            entry.set_max_length(if method == "RequestPasskey" { 6 } else { 16 });
            entry.set_activates_default(true);
            dialog.content_area().add(&entry);
            Some(entry)
        } else {
            None
        };
        dialog.set_default_response(gtk::ResponseType::Accept);
        dialog.connect_response(|dialog, response| {
            with_app(|app| {
                let index = app
                    .agent
                    .pending
                    .borrow()
                    .iter()
                    .position(|pending| pending.dialog == *dialog);
                let Some(index) = index else {
                    return;
                };
                let pending = app.agent.pending.borrow_mut().remove(index);
                if response == gtk::ResponseType::Other(1) && pending.method == "AuthorizeService" {
                    dismiss(&pending.dialog);
                    spawn(async move {
                        match app
                            .set_property(&pending.path, DEVICE, "Trusted", true.to_variant())
                            .await
                        {
                            Ok(()) => pending.invocation.return_value(Some(&().to_variant())),
                            Err(error) => pending
                                .invocation
                                .return_dbus_error("org.bluez.Error.Rejected", &error.to_string()),
                        }
                        Ok(())
                    });
                    return;
                }
                let result = if response != gtk::ResponseType::Accept {
                    None
                } else if pending.method == "RequestPasskey" {
                    pending
                        .entry
                        .as_ref()
                        .and_then(|entry| passkey(entry.text().as_str()))
                        .map(|value| (value,).to_variant())
                } else if pending.method == "RequestPinCode" {
                    pending
                        .entry
                        .as_ref()
                        .map(|entry| entry.text().to_string())
                        .filter(|value| !value.is_empty() && value.len() <= 16)
                        .map(|value| (value,).to_variant())
                } else {
                    Some(().to_variant())
                };
                match result {
                    Some(reply) => pending.invocation.return_value(Some(&reply)),
                    None => pending.invocation.return_dbus_error(
                        "org.bluez.Error.Rejected",
                        "Pairing rejected or invalid input",
                    ),
                }
                dismiss(&pending.dialog);
            })
        });
        self.agent.pending.borrow_mut().push(Pending {
            path: path.to_string(),
            dialog: dialog.clone(),
            invocation,
            method: method.into(),
            entry,
        });
        dialog.show_all();
        dialog.present();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn passkeys_are_six_decimal_digits_at_most() {
        assert_eq!(passkey("000000"), Some(0));
        assert_eq!(passkey("999999"), Some(999999));
        for invalid in ["", "1000000", "-1", "123x", "１２３"] {
            assert_eq!(passkey(invalid), None);
        }
    }
}
