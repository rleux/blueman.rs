use super::*;
use catalogue::{Catalogue, Locations};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Default)]
pub(super) struct Reload {
    monitors: RefCell<Vec<gio::FileMonitor>>,
    timer: RefCell<Option<glib::SourceId>>,
    running: Cell<bool>,
    dirty: Cell<bool>,
    stopped: Cell<bool>,
}

fn relevant(root: &Path, source: bool, changed: &Path) -> bool {
    root.starts_with(changed)
        || if source {
            changed.parent() == Some(root) && changed.extension().is_some_and(|ext| ext == "kdl")
        } else {
            changed == root.join("current")
        }
}

impl App {
    /// Monitor the nearest existing ancestor as well, so missing/replaced directories recover.
    pub fn watch_profile_database(self: &Rc<Self>) {
        let reload = &self.extensions.reload;
        if reload.stopped.get() {
            return;
        }
        for monitor in reload.monitors.borrow_mut().drain(..) {
            monitor.cancel();
        }
        let locations = Locations::discover();
        for (root, source) in Locations::source_candidates()
            .into_iter()
            .map(|p| (p, true))
            .chain(std::iter::once((locations.cache, false)))
        {
            let root = std::path::absolute(&root).unwrap_or(root);
            let Some(directory) = root.ancestors().find(|path| path.is_dir()) else {
                continue;
            };
            let mut directories = BTreeSet::from([directory.to_owned()]);
            if root.is_dir() {
                if let Some(parent) = root.parent() {
                    directories.insert(parent.to_owned());
                }
            }
            for directory in directories {
                let result = gio::File::for_path(&directory).monitor_directory(
                    gio::FileMonitorFlags::WATCH_MOVES,
                    None::<&gio::Cancellable>,
                );
                match result {
                    Ok(monitor) => {
                        let app = Rc::downgrade(self);
                        let root = root.clone();
                        monitor.connect_changed(move |_, file, other, _| {
                            let changed = file
                                .path()
                                .into_iter()
                                .chain(other.and_then(|file| file.path()));
                            if changed
                                .into_iter()
                                .any(|path| relevant(&root, source, &path))
                            {
                                if let Some(app) = app.upgrade() {
                                    app.schedule_profile_reload();
                                }
                            }
                        });
                        reload.monitors.borrow_mut().push(monitor);
                    }
                    Err(error) => crate::logging::write(
                        4,
                        format!(
                            "Cannot monitor device profile directory {}: {error}",
                            root.display()
                        ),
                    ),
                }
            }
        }
    }

    pub fn schedule_profile_reload(self: &Rc<Self>) {
        let reload = &self.extensions.reload;
        if reload.stopped.get() {
            return;
        }
        reload.dirty.set(true);
        if reload.running.get() {
            return;
        }
        if let Some(timer) = reload.timer.borrow_mut().take() {
            timer.remove();
        }
        let app = Rc::downgrade(self);
        *reload.timer.borrow_mut() = Some(glib::timeout_add_local_once(
            Duration::from_millis(250),
            move || {
                if let Some(app) = app.upgrade() {
                    app.extensions.reload.timer.borrow_mut().take();
                    app.reload_profiles();
                }
            },
        ));
    }

    fn reload_profiles(self: &Rc<Self>) {
        let reload = &self.extensions.reload;
        if reload.stopped.get() || reload.running.replace(true) {
            return;
        }
        reload.dirty.set(false);
        let locations = Locations::discover();
        let (sender, receiver) = futures_channel::oneshot::channel();
        std::thread::spawn(move || {
            let _ = sender.send(locations.refresh());
        });
        let app = self.clone();
        spawn(async move {
            // Await before touching the GTK-owned catalogue; only paths/errors cross threads.
            let result = receiver
                .await
                .unwrap_or_else(|_| Err("Device profile reload worker stopped".into()));
            let reload = &app.extensions.reload;
            reload.running.set(false);
            if reload.stopped.get() {
                return Ok(());
            }
            match result.and_then(|path| {
                app.extensions
                    .replace_catalogue(path)
                    .map_err(|e| e.to_string())
            }) {
                Ok(true) => {
                    app.update_extensions();
                    app.refresh();
                    // The old Store lease has been released; collect it on the worker's next pass.
                    reload.dirty.set(true);
                }
                Ok(false) => {}
                Err(error) => crate::logging::write(
                    4,
                    format!("Device profile reload failed; keeping current catalogue: {error}"),
                ),
            }
            app.watch_profile_database();
            if reload.dirty.get() {
                app.schedule_profile_reload();
            }
            Ok(())
        });
    }

    pub fn stop_profile_reload(&self) {
        let reload = &self.extensions.reload;
        reload.stopped.set(true);
        if let Some(timer) = reload.timer.borrow_mut().take() {
            timer.remove();
        }
        for monitor in reload.monitors.borrow_mut().drain(..) {
            monitor.cancel();
        }
    }
}

impl Extensions {
    fn replace_catalogue(&self, path: PathBuf) -> Result<bool> {
        if self.profiles.borrow().generation() == Some(path.as_path()) {
            return Ok(false);
        }
        let store = blueman_rs_profile::database::Store::open(path)?;
        *self.profiles.borrow_mut() = Catalogue::compiled(store);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watches_only_source_files_current_pointer_and_directory_replacement() {
        let root = Path::new("/data/profiles");
        assert!(relevant(root, true, Path::new("/data/profiles/device.kdl")));
        assert!(relevant(root, true, root));
        assert!(relevant(root, true, Path::new("/data")));
        assert!(!relevant(
            root,
            true,
            Path::new("/data/profiles/editor.tmp")
        ));
        assert!(!relevant(
            root,
            true,
            Path::new("/data/profiles/nested/device.kdl")
        ));
        assert!(relevant(root, false, Path::new("/data/profiles/current")));
        assert!(!relevant(root, false, Path::new("/data/profiles/.lock")));
        assert!(!relevant(
            root,
            false,
            Path::new("/data/profiles/.current-tmp")
        ));
        assert!(!relevant(root, false, Path::new("/data/other")));
    }
}
