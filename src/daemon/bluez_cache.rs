//! Order asynchronous snapshots and refreshes against live BlueZ signals.
use super::model::{Interfaces, Objects, Properties};
use std::collections::BTreeMap;

#[derive(Clone)]
pub enum Change {
    Added(String, Interfaces),
    Removed(String, Vec<String>),
    Properties(String, String, Properties, Vec<String>),
}

impl Change {
    fn apply(self, objects: &mut Objects) {
        match self {
            Self::Added(path, interfaces) => objects.entry(path).or_default().extend(interfaces),
            Self::Removed(path, interfaces) => {
                if let Some(object) = objects.get_mut(&path) {
                    for interface in interfaces {
                        object.remove(&interface);
                    }
                }
            }
            Self::Properties(path, interface, changed, invalidated) => {
                let props = objects
                    .entry(path)
                    .or_default()
                    .entry(interface)
                    .or_default();
                props.extend(changed);
                for key in invalidated {
                    props.remove(&key);
                }
            }
        }
    }
}

#[derive(Default)]
pub struct Ordering {
    generation: u64,
    revision: u64,
    interfaces: BTreeMap<(String, String), u64>,
    pending: Option<Vec<Change>>,
    properties: BTreeMap<(String, String, String), u64>,
}

impl Ordering {
    pub fn begin_snapshot(&mut self) -> u64 {
        self.reset();
        self.pending = Some(Vec::new());
        self.generation
    }

    pub fn reset(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.interfaces.clear();
        self.properties.clear();
        self.pending = None;
    }

    pub fn record(&mut self, change: Change) {
        self.revision = self.revision.wrapping_add(1);
        let (path, interfaces): (&String, Vec<String>) = match &change {
            Change::Added(path, interfaces) => (path, interfaces.keys().cloned().collect()),
            Change::Removed(path, interfaces) => (path, interfaces.clone()),
            Change::Properties(path, interface, changed, invalidated) => {
                for key in changed.keys().chain(invalidated.iter()) {
                    self.properties.insert(
                        (path.clone(), interface.clone(), key.clone()),
                        self.revision,
                    );
                }
                (path, vec![])
            }
        };
        for interface in interfaces {
            self.interfaces
                .insert((path.clone(), interface), self.revision);
        }
        if let Some(pending) = &mut self.pending {
            pending.push(change);
        }
    }

    pub fn version(&self, path: &str, interface: &str) -> (u64, u64) {
        (
            self.generation,
            self.interfaces
                .get(&(path.into(), interface.into()))
                .copied()
                .unwrap_or(0),
        )
    }

    pub fn property_version(&self, path: &str, interface: &str, key: &str) -> (u64, u64) {
        let (generation, interface_revision) = self.version(path, interface);
        let property_revision = self
            .properties
            .get(&(path.into(), interface.into(), key.into()))
            .copied()
            .unwrap_or(0);
        (generation, interface_revision.max(property_revision))
    }

    pub fn cancel_snapshot(&mut self, generation: u64) {
        if generation == self.generation {
            self.pending = None;
        }
    }

    pub fn finish_snapshot(&mut self, generation: u64, mut snapshot: Objects) -> Option<Objects> {
        if generation != self.generation {
            return None;
        }
        for change in self.pending.take().unwrap_or_default() {
            change.apply(&mut snapshot);
        }
        Some(snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gtk::glib::variant::ToVariant;

    #[test]
    fn delayed_snapshot_replays_property_changes_and_removals() {
        let mut ordering = Ordering::default();
        let token = ordering.begin_snapshot();
        let initial = Properties::from([("Connected".into(), true.to_variant())]);
        let interfaces = Interfaces::from([("device".into(), initial)]);
        let snapshot = Objects::from([
            ("phone".into(), interfaces.clone()),
            ("mouse".into(), interfaces),
        ]);
        ordering.record(Change::Properties(
            "phone".into(),
            "device".into(),
            Properties::from([("Connected".into(), false.to_variant())]),
            vec![],
        ));
        ordering.record(Change::Removed("mouse".into(), vec!["device".into()]));
        let current = ordering.finish_snapshot(token, snapshot).unwrap();
        assert_eq!(
            current["phone"]["device"]["Connected"].get::<bool>(),
            Some(false)
        );
        assert!(!current["mouse"].contains_key("device"));
    }

    #[test]
    fn refresh_versions_are_specific_to_invalidated_properties() {
        let mut ordering = Ordering::default();
        let old = ordering.property_version("phone", "device", "Connected");
        ordering.record(Change::Properties(
            "phone".into(),
            "device".into(),
            Properties::from([("RSSI".into(), (-40_i16).to_variant())]),
            vec![],
        ));
        assert_eq!(
            old,
            ordering.property_version("phone", "device", "Connected")
        );
        ordering.record(Change::Properties(
            "phone".into(),
            "device".into(),
            Properties::new(),
            vec!["Connected".into()],
        ));
        assert_ne!(
            old,
            ordering.property_version("phone", "device", "Connected")
        );
    }

    #[test]
    fn refresh_versions_reject_changes_removal_recreation_and_owner_restarts() {
        let mut ordering = Ordering::default();
        let old = ordering.version("phone", "device");
        ordering.record(Change::Removed("phone".into(), vec!["device".into()]));
        ordering.record(Change::Added(
            "phone".into(),
            Interfaces::from([("device".into(), Properties::new())]),
        ));
        assert_ne!(old, ordering.version("phone", "device"));
        let token = ordering.begin_snapshot();
        ordering.reset();
        assert!(ordering.finish_snapshot(token, Objects::new()).is_none());
    }
}
