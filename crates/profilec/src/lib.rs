//! KDL device descriptions compiled separately from the daemon.

use blueman_rs_profile::database::{self, Publisher};
use blueman_rs_profile::{binary::*, DeviceIndex, IndexEntry, Profile};
use std::collections::BTreeMap;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

mod parse;

pub use blueman_rs_profile::database::MAX_SOURCE_BYTES;

/// Parses KDL v2 and validates every device. Catalogue-wide uniqueness is checked by compile.
pub fn parse(source: &str) -> Result<Vec<Profile>, String> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err("KDL source exceeds 4 MiB".into());
    }
    parse::document(source)
}

pub struct Database {
    pub index: Vec<u8>,
    pub profiles: BTreeMap<String, Vec<u8>>,
}

/// Compiles a complete catalogue in deterministic profile-ID order, before any output is written.
pub fn compile(sources: impl IntoIterator<Item = (String, String)>) -> Result<Database, String> {
    let mut profiles = BTreeMap::new();
    let mut entries = BTreeMap::new();
    for (name, source) in sources {
        for profile in parse(&source).map_err(|e| format!("{name}: {e}"))? {
            let id = profile.id.clone();
            if entries
                .insert(id.clone(), IndexEntry::from_profile(&profile))
                .is_some()
            {
                return Err(format!("{name}: duplicate profile ID {id}"));
            }
            if entries.len() > MAX_DEVICES {
                return Err("too many devices".into());
            }
            profiles.insert(
                id,
                encode_profile(&profile).map_err(|e| format!("{name}: {e}"))?,
            );
        }
    }
    if profiles.is_empty() {
        return Err("no devices found".into());
    }
    let index = encode_index(&DeviceIndex {
        entries: entries.into_values().collect(),
    })
    .map_err(|e| e.to_string())?;
    Ok(Database { index, profiles })
}

#[derive(Debug)]
pub enum Update {
    Fresh(PathBuf),
    Compiled {
        generation: PathBuf,
        profiles: usize,
    },
}

/// Rechecks freshness under the writer lock so concurrent helpers cannot publish older input.
pub fn update(source: &Path, cache: &Path) -> Result<Update, String> {
    let mut publisher = Publisher::lock(cache).map_err(|e| format!("{}: {e}", cache.display()))?;
    let result = update_locked(source, cache, &mut publisher);
    if let Err(error) = publisher.collect() {
        eprintln!("blueman-rs-profilec: cache cleanup failed: {error}");
    }
    result
}

fn update_locked(source: &Path, cache: &Path, publisher: &mut Publisher) -> Result<Update, String> {
    let fingerprint =
        database::fingerprint_sources(source).map_err(|e| format!("{}: {e}", source.display()))?;
    if let Some(generation) = database::fresh_generation(cache, fingerprint) {
        return Ok(Update::Fresh(generation));
    }
    let mut documents = Vec::new();
    for path in database::source_paths(source).map_err(|e| format!("{}: {e}", source.display()))? {
        let read = || -> std::io::Result<String> {
            let mut text = String::new();
            fs::File::open(&path)?
                .take(MAX_SOURCE_BYTES as u64 + 1)
                .read_to_string(&mut text)?;
            Ok(text)
        };
        let text = read().map_err(|e| format!("{}: {e}", path.display()))?;
        if text.len() > MAX_SOURCE_BYTES {
            return Err(format!("{}: KDL source exceeds 4 MiB", path.display()));
        }
        documents.push((path, text));
    }
    let fingerprint = database::fingerprint_documents(&documents);
    let database = compile(
        documents
            .into_iter()
            .map(|(p, text)| (p.display().to_string(), text)),
    )?;
    if database::fingerprint_sources(source).map_err(|e| e.to_string())? != fingerprint {
        return Err("KDL sources changed during compilation; retry the update".into());
    }
    let generation = publisher
        .publish(fingerprint, &database.index, &database.profiles)
        .map_err(|e| format!("{}: {e}", cache.display()))?;
    Ok(Update::Compiled {
        generation,
        profiles: database.profiles.len(),
    })
}
