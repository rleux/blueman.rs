use crate::tray::{Controller, Item, Result, State};
use gtk::{glib, prelude::*};
use std::{cell::RefCell, rc::Rc};

// gtk-rs omits this deprecated GTK3 type; keep its binding limited to construction.
glib::wrapper! {
    pub struct StatusIcon(Object<gtk::ffi::GtkStatusIcon, gtk::ffi::GtkStatusIconClass>);
    match fn { type_ => || gtk::ffi::gtk_status_icon_get_type(), }
}

pub struct Legacy {
    icon: StatusIcon,
    menu: Rc<RefCell<gtk::Menu>>,
}

impl Legacy {
    pub fn new(controller: &Controller, state: &State) -> Result<Self> {
        gtk::init()?;
        let icon: StatusIcon = glib::Object::builder().property("title", "blueman").build();
        let menu = Rc::new(RefCell::new(gtk::Menu::new()));
        let popup = menu.clone();
        icon.connect_local("popup-menu", false, move |_| {
            popup.borrow().popup_at_pointer(None::<&gtk::gdk::Event>);
            None
        });
        let activate = controller.clone();
        icon.connect_local("activate", false, move |_| {
            activate.activate(crate::daemon::model::Action::Manager);
            None
        });
        let tray = Self { icon, menu };
        tray.update_status(state);
        tray.update_menu(controller, &state.menu);
        Ok(tray)
    }

    pub fn update_status(&self, state: &State) {
        self.icon.set_property("icon-name", &state.icon);
        self.icon.set_property("visible", state.visible);
        let tooltip = if state.text.is_empty() {
            state.title.clone()
        } else {
            format!("{}\n{}", state.title, state.text)
        };
        self.icon.set_property("tooltip-markup", tooltip);
    }

    pub fn update_menu(&self, controller: &Controller, items: &[Item]) {
        *self.menu.borrow_mut() = build_menu(items, controller);
    }
}

fn build_menu(items: &[Item], controller: &Controller) -> gtk::Menu {
    let menu = gtk::Menu::new();
    let mut radio_group: Option<gtk::RadioMenuItem> = None;
    let mut bindings = vec![];
    for item in items {
        let Some(text) = item.text.as_ref() else {
            menu.append(&gtk::SeparatorMenuItem::new());
            radio_group = None;
            continue;
        };
        let row: gtk::MenuItem = match item.toggle_type.as_deref() {
            Some("radio") => {
                let radio = match radio_group.as_ref() {
                    Some(group) => gtk::RadioMenuItem::from_widget(group),
                    None => gtk::RadioMenuItem::new(),
                };
                radio.set_active(item.toggle_state == 1);
                radio.set_inconsistent(item.toggle_state == -1);
                radio_group = Some(radio.clone());
                radio.upcast()
            }
            Some("checkmark") => {
                radio_group = None;
                let check = gtk::CheckMenuItem::new();
                check.set_active(item.toggle_state == 1);
                check.set_inconsistent(item.toggle_state == -1);
                check.upcast()
            }
            _ => {
                radio_group = None;
                gtk::MenuItem::new()
            }
        };
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        if !item.icon.is_empty() {
            content.pack_start(
                &gtk::Image::from_icon_name(Some(&item.icon), gtk::IconSize::Menu),
                false,
                false,
                0,
            );
        }
        let label = gtk::Label::new(None);
        if item.markup {
            label.set_markup_with_mnemonic(text);
        } else {
            label.set_text_with_mnemonic(text);
        }
        label.set_xalign(0.0);
        label.set_mnemonic_widget(Some(&row));
        content.pack_start(&label, true, true, 0);
        row.add(&content);
        row.set_sensitive(item.sensitive);
        row.set_tooltip_text(item.tooltip.as_deref());
        if !item.children.is_empty() {
            row.set_submenu(Some(&build_menu(&item.children, controller)));
        } else {
            bindings.push((row.clone(), item.action.clone()));
        }
        menu.append(&row);
    }
    // Setting radio state during construction can emit activation; bind only after the group is built.
    for (row, action) in bindings {
        let controller = controller.clone();
        row.connect_activate(move |row| {
            if row
                .downcast_ref::<gtk::RadioMenuItem>()
                .is_some_and(|radio| !radio.is_active())
            {
                return;
            }
            controller.activate(action.clone());
        });
    }
    menu.show_all();
    menu
}

impl Drop for Legacy {
    fn drop(&mut self) {
        self.icon.set_property("visible", false);
        // Destroy the GTK popup when switching backends, including an open menu.
        unsafe {
            self.menu.borrow().destroy();
        }
    }
}
