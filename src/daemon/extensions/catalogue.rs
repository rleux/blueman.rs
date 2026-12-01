use super::*;
use blueman_rs_profile::database::{self, Store};
use std::{
    path::{Path, PathBuf},
    process::{Command as Process, Stdio},
};

enum Source {
    Builtin {
        index: DeviceIndex,
        profiles: Vec<Rc<Profile>>,
    },
    Database(Store),
}

pub(super) struct Catalogue {
    source: Source,
    reported: RefCell<BTreeSet<String>>,
}

impl Catalogue {
    pub fn builtin(profiles: Vec<Rc<Profile>>) -> Self {
        let index = DeviceIndex {
            entries: profiles
                .iter()
                .map(|p| IndexEntry::from_profile(p))
                .collect(),
        };
        Self {
            source: Source::Builtin { index, profiles },
            reported: RefCell::new(BTreeSet::new()),
        }
    }

    pub(super) fn compiled(store: Store) -> Self {
        Self {
            source: Source::Database(store),
            reported: RefCell::new(BTreeSet::new()),
        }
    }

    fn index(&self) -> &DeviceIndex {
        match &self.source {
            Source::Builtin { index, .. } => index,
            Source::Database(store) => store.index(),
        }
    }

    fn matching_slot(&self, props: &Properties) -> Option<usize> {
        let uuids: Vec<String> = get(props, "UUIDs");
        let modalias = get::<String>(props, "Modalias").to_ascii_uppercase();
        let matches = |entry: &IndexEntry| match &entry.matching {
            MatchKey::Service(service) => {
                uuids.iter().any(|uuid| uuid.eq_ignore_ascii_case(service))
            }
            MatchKey::Modalias(prefix) => modalias.starts_with(prefix),
            MatchKey::Sdp { service, models } => {
                uuids.iter().any(|uuid| uuid.eq_ignore_ascii_case(service))
                    && (models.is_empty() || models.contains(&get::<String>(props, "AapModel")))
            }
        };
        // Prefer model-specific SDP descriptions over the battery-only fallback.
        self.index()
            .entries
            .iter()
            .position(|e| {
                matches!(&e.matching, MatchKey::Sdp { models, .. } if !models.is_empty())
                    && matches(e)
            })
            .or_else(|| self.index().entries.iter().position(matches))
    }

    fn service_slot(&self, uuid: &str) -> Option<usize> {
        self.index().entries.iter().position(|entry| matches!(&entry.matching, MatchKey::Service(service) if service.eq_ignore_ascii_case(uuid)))
    }

    fn load(&self, slot: usize) -> Option<Rc<Profile>> {
        match &self.source {
            Source::Builtin { profiles, .. } => Some(profiles[slot].clone()),
            Source::Database(store) => match store.load(slot) {
                Ok(profile) => Some(profile),
                Err(error) => {
                    let id = &self.index().entries[slot].id;
                    if self.reported.borrow_mut().insert(id.clone()) {
                        crate::logging::write(
                            4,
                            format!("Cannot load device profile {id}: {error}"),
                        );
                    }
                    None
                }
            },
        }
    }

    pub fn generation(&self) -> Option<&Path> {
        match &self.source {
            Source::Builtin { .. } => None,
            Source::Database(store) => Some(store.generation()),
        }
    }

    pub fn profile(&self, props: &Properties) -> Option<Rc<Profile>> {
        self.load(self.matching_slot(props)?)
    }
    pub fn service(&self, uuid: &str) -> Option<Rc<Profile>> {
        self.load(self.service_slot(uuid)?)
    }
    pub fn has_service(&self, uuid: &str) -> bool {
        self.service_slot(uuid).is_some()
    }
    pub fn profile_entry(&self, props: &Properties) -> Option<&IndexEntry> {
        self.index().entries.get(self.matching_slot(props)?)
    }
    pub fn prune(&self) {
        if let Source::Database(store) = &self.source {
            store.prune();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn source_candidates_include_missing_user_and_install_directories() {
        let roots = Locations::default_candidates(
            Some(Path::new("/missing/blueman/bin")),
            PathBuf::from("/missing/user"),
        );
        assert_eq!(roots[0], Path::new("/missing/user/blueman-rs/profiles"));
        assert!(roots.contains(&PathBuf::from("/missing/blueman/share/blueman-rs/profiles")));
    }

    struct Directory(PathBuf);
    impl Directory {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "blueman-rs-catalogue-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn locations(&self) -> Locations {
            let source = self.0.join("source");
            std::fs::create_dir(&source).unwrap();
            std::fs::write(
                source.join("fixture.kdl"),
                include_str!("../../../tests/fixtures/extension-profile.kdl"),
            )
            .unwrap();
            Locations {
                source: Some(source),
                cache: self.0.join("cache"),
                compiler: "missing-compiler".into(),
            }
        }
    }
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const SERVICE: &str = "f00d0001-0000-4000-8000-000000000001";

    fn compile(locations: &Locations) -> std::io::Result<bool> {
        blueman_rs_profilec::update(locations.source.as_ref().unwrap(), &locations.cache).unwrap();
        Ok(true)
    }

    #[test]
    fn startup_compiles_only_stale_input_and_inspect_never_writes() {
        let directory = Directory::new();
        let locations = directory.locations();
        let inspected = load(&locations, true, |_| panic!("inspect invoked compiler"));
        assert!(!locations.cache.exists());
        assert!(!inspected.has_service(SERVICE));
        let catalogue = load(&locations, false, compile);
        assert_eq!(catalogue.service(SERVICE).unwrap().name, "Profile fixture");
        let fresh = load(&locations, false, |_| {
            panic!("fresh input invoked compiler")
        });
        assert!(fresh.has_service(SERVICE));
        let file = locations.source.as_ref().unwrap().join("fixture.kdl");
        let text = std::fs::read_to_string(&file)
            .unwrap()
            .replace("Profile fixture", "New profile name");
        std::fs::write(&file, text).unwrap();
        let inspected = load(&locations, true, |_| panic!("inspect invoked compiler"));
        assert_eq!(inspected.service(SERVICE).unwrap().name, "Profile fixture");
        let changed = load(&locations, false, compile);
        assert_eq!(changed.service(SERVICE).unwrap().name, "New profile name");
    }

    #[test]
    fn compiler_failures_use_cached_profiles_then_builtin_fallback() {
        let directory = Directory::new();
        let locations = directory.locations();
        compile(&locations).unwrap();
        std::fs::write(
            locations.source.as_ref().unwrap().join("fixture.kdl"),
            "device {",
        )
        .unwrap();
        for fail in [false, true] {
            let cached = load(&locations, false, |_| {
                if fail {
                    Err(std::io::ErrorKind::NotFound.into())
                } else {
                    Ok(false)
                }
            });
            assert_eq!(cached.service(SERVICE).unwrap().id, "fixture-headset");
        }
        let generation = database::current_generation(&locations.cache)
            .unwrap()
            .unwrap();
        std::fs::write(generation.join("index.bin"), "damaged").unwrap();
        let fallback = load(&locations, false, |_| Ok(false));
        assert!(!fallback.has_service(SERVICE));
        assert_eq!(
            fallback
                .service("48093801-1a48-11e9-ab14-d663bd873d93")
                .unwrap()
                .id,
            "edifier-w820nb"
        );
    }

    #[test]
    fn index_matching_does_not_open_profiles() {
        let directory = Directory::new();
        let locations = directory.locations();
        compile(&locations).unwrap();
        let generation = database::current_generation(&locations.cache)
            .unwrap()
            .unwrap();
        std::fs::remove_file(generation.join("profiles/fixture-headset.bin")).unwrap();
        let catalogue = Catalogue::compiled(Store::open(generation).unwrap());
        let props = Properties::from([(
            "UUIDs".into(),
            vec![SERVICE.to_ascii_uppercase()].to_variant(),
        )]);
        assert!(catalogue.has_service(SERVICE));
        assert_eq!(catalogue.profile_entry(&props).unwrap().plugin, "Edifier");
        assert!(catalogue.profile(&props).is_none());
    }
}

#[derive(Clone)]
pub(super) struct Locations {
    pub source: Option<PathBuf>,
    pub cache: PathBuf,
    compiler: PathBuf,
}

impl Locations {
    fn default_candidates(directory: Option<&Path>, user_data: PathBuf) -> Vec<PathBuf> {
        let mut candidates = vec![user_data.join("blueman-rs/profiles")];
        if let Some(prefix) = directory.and_then(Path::parent) {
            candidates.push(prefix.join("share/blueman-rs/profiles"));
        }
        candidates.push(PathBuf::from("/usr/share/blueman-rs/profiles"));
        #[cfg(debug_assertions)]
        candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("profiles"));
        candidates
    }

    pub fn source_candidates() -> Vec<PathBuf> {
        if let Some(source) = std::env::var_os("BLUEMAN_RS_PROFILE_SOURCE") {
            return vec![source.into()];
        }
        let executable = std::env::current_exe().ok();
        Self::default_candidates(
            executable.as_deref().and_then(Path::parent),
            glib::user_data_dir(),
        )
    }

    pub fn discover() -> Self {
        let executable = std::env::current_exe().ok();
        let directory = executable.as_deref().and_then(Path::parent);
        let source = std::env::var_os("BLUEMAN_RS_PROFILE_SOURCE")
            .map(PathBuf::from)
            .or_else(|| {
                Self::source_candidates()
                    .into_iter()
                    .find(|path| path.is_dir())
            });
        let compiler = std::env::var_os("BLUEMAN_RS_PROFILE_COMPILER")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                directory
                    .map(|p| p.join("blueman-rs-profilec"))
                    .filter(|p| p.is_file())
                    .unwrap_or_else(|| PathBuf::from("blueman-rs-profilec"))
            });
        let cache = std::env::var_os("BLUEMAN_RS_PROFILE_CACHE")
            .map(PathBuf::from)
            .unwrap_or_else(|| glib::user_cache_dir().join("blueman-rs/profiles"));
        Self {
            source,
            cache,
            compiler,
        }
    }
}

impl Locations {
    /// Runs on the reload worker, never the GTK thread. Failure leaves the live catalogue alone.
    pub fn refresh(&self) -> std::result::Result<PathBuf, String> {
        let generation = self.refresh_generation()?;
        if let Err(error) = database::collect_cache(&self.cache) {
            crate::logging::write(4, format!("Device profile cache cleanup failed: {error}"));
        }
        Ok(generation)
    }

    fn refresh_generation(&self) -> std::result::Result<PathBuf, String> {
        let Some(source) = &self.source else {
            return database::current_generation(&self.cache)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "No compiled device profile generation is available".into());
        };
        let fresh = || {
            let fingerprint = database::fingerprint_sources(source).map_err(|e| e.to_string())?;
            Ok::<_, String>(database::fresh_generation(&self.cache, fingerprint))
        };
        if let Some(path) = fresh()? {
            return Ok(path);
        }
        if !Process::new(&self.compiler)
            .arg(source)
            .arg(&self.cache)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status()
            .map_err(|e| format!("{}: {e}", self.compiler.display()))?
            .success()
        {
            return Err("Device profile compiler failed".into());
        }
        fresh()?.ok_or_else(|| "Device profile compiler did not produce a fresh database".into())
    }
}

pub(super) fn load_startup(inspect: bool) -> Catalogue {
    load(&Locations::discover(), inspect, |locations| {
        Process::new(&locations.compiler)
            .arg(locations.source.as_ref().unwrap())
            .arg(&locations.cache)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status()
            .map(|status| status.success())
    })
}

fn load(
    locations: &Locations,
    inspect: bool,
    mut compile: impl FnMut(&Locations) -> std::io::Result<bool>,
) -> Catalogue {
    if !inspect {
        if let Some(source) = &locations.source {
            let fresh = || {
                database::fingerprint_sources(source)
                    .ok()
                    .and_then(|hash| database::fresh_generation(&locations.cache, hash))
                    .and_then(|path| Store::open(path).ok())
            };
            if let Some(store) = fresh() {
                return Catalogue::compiled(store);
            }
            match compile(locations) {
                Ok(true) => {
                    if let Some(store) = fresh() {
                        return Catalogue::compiled(store);
                    }
                    crate::logging::write(4, "Device profile compiler did not produce a fresh database; trying cached profiles");
                }
                Ok(false) => crate::logging::write(
                    4,
                    "Device profile compiler failed; trying cached profiles",
                ),
                Err(error) => crate::logging::write(
                    4,
                    format!(
                        "Cannot run device profile compiler {}: {error}; trying cached profiles",
                        locations.compiler.display()
                    ),
                ),
            }
        }
    }
    match database::current_generation(&locations.cache)
        .and_then(|path| path.map(Store::open).transpose())
    {
        Ok(Some(store)) => return Catalogue::compiled(store),
        Ok(None) => {}
        Err(error) => {
            crate::logging::write(4, format!("Cannot open cached device profiles: {error}"))
        }
    }
    Catalogue::builtin(profiles::builtin_profiles())
}
