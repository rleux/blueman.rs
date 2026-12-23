use crate::daemon::{
    self,
    model::{Action, Row, View},
};
use crate::{legacy::Legacy, sni::Sni};
use futures_channel::mpsc::{unbounded, UnboundedSender};
use futures_lite::StreamExt;
use std::{
    rc::Rc,
    sync::{Arc, Mutex},
};
use zbus::blocking::Connection;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone, Debug, Default)]
pub struct Item {
    pub id: i32,
    pub text: Option<String>,
    pub icon: String,
    pub sensitive: bool,
    pub markup: bool,
    pub tooltip: Option<String>,
    pub children: Vec<Item>,
    pub toggle_type: Option<String>,
    pub toggle_state: i32,
    pub action: Action,
}

impl From<&Row> for Item {
    fn from(row: &Row) -> Self {
        Self {
            id: row.id,
            text: row.text.clone(),
            icon: row.icon.clone(),
            sensitive: row.sensitive,
            markup: row.markup,
            tooltip: row.tooltip.clone(),
            children: row.children.iter().map(Self::from).collect(),
            toggle_type: row.toggle_type.map(str::to_string),
            toggle_state: row.toggle_state.map(i32::from).unwrap_or(-1),
            action: row.action.clone(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub icon: String,
    pub title: String,
    pub text: String,
    pub visible: bool,
    pub menu: Arc<[Item]>,
    pub revision: u32,
}

impl State {
    fn from_view(view: &View, revision: u32) -> Self {
        Self {
            icon: view.icon.clone(),
            title: view.title.clone(),
            text: view.text.clone(),
            visible: view.visible,
            menu: view
                .menu
                .iter()
                .map(|row| Item::from(row.as_ref()))
                .collect(),
            revision,
        }
    }
}

#[derive(Clone)]
pub struct Controller {
    pub connection: Connection,
    actions: UnboundedSender<Action>,
}

impl Controller {
    fn new() -> Result<Self> {
        let connection = Connection::session()?;
        let (actions, mut receiver) = unbounded();
        // SNI methods run on zbus threads; dispatch actions on the GTK main context.
        gtk::glib::MainContext::default().spawn_local(async move {
            while let Some(action) = receiver.next().await {
                daemon::with_app(|app| daemon::spawn(async move { app.activate(action).await }));
            }
        });
        Ok(Self {
            connection,
            actions,
        })
    }

    pub fn activate(&self, action: Action) {
        let _ = self.actions.unbounded_send(action);
    }
}

pub struct Tray {
    controller: Controller,
    state: Arc<Mutex<State>>,
    sni: Option<Sni>,
    legacy: Option<Legacy>,
    pub sni_enabled: bool,
}

impl Tray {
    pub fn new(view: &View, sni_enabled: bool) -> Result<Self> {
        let controller = Controller::new()?;
        let state = Arc::new(Mutex::new(State::from_view(view, 1)));
        let sni = if sni_enabled {
            match Sni::new(&controller, state.clone()) {
                Ok(sni) => Some(sni),
                Err(error) => {
                    crate::logging::write(6, format!("StatusNotifierItem unavailable: {error}"));
                    None
                }
            }
        } else {
            None
        };
        let legacy = if sni.is_none() {
            Some(Legacy::new(&controller, &state.lock().unwrap())?)
        } else {
            None
        };
        Ok(Self {
            controller,
            state,
            sni,
            legacy,
            sni_enabled,
        })
    }

    pub fn update(&self, view: &View, previous: &View) -> Result<()> {
        let menu_changed = !Rc::ptr_eq(&view.menu, &previous.menu);
        let tooltip_changed = view.title != previous.title || view.text != previous.text;
        let icon_changed = view.icon != previous.icon;
        let visibility_changed = view.visible != previous.visible;
        if !menu_changed && !tooltip_changed && !icon_changed && !visibility_changed {
            return Ok(());
        }
        let (next, previous_menu) = {
            let mut state = self.state.lock().unwrap();
            let previous_menu = if menu_changed {
                state.revision = state.revision.wrapping_add(1);
                Some(std::mem::replace(
                    &mut state.menu,
                    view.menu
                        .iter()
                        .map(|row| Item::from(row.as_ref()))
                        .collect(),
                ))
            } else {
                None
            };
            state.icon.clone_from(&view.icon);
            state.title.clone_from(&view.title);
            state.text.clone_from(&view.text);
            state.visible = view.visible;
            (state.clone(), previous_menu)
        };
        if let Some(sni) = &self.sni {
            for (changed, signal) in [
                (icon_changed, "NewIcon"),
                (tooltip_changed, "NewToolTip"),
                (visibility_changed, "NewStatus"),
                (menu_changed, "LayoutUpdated"),
            ] {
                if changed {
                    sni.update(&next, signal, previous_menu.as_deref())?;
                }
            }
        }
        if let Some(legacy) = &self.legacy {
            if tooltip_changed || icon_changed || visibility_changed {
                legacy.update_status(&next);
            }
            if menu_changed {
                legacy.update_menu(&self.controller, &next.menu);
            }
        }
        Ok(())
    }
}
