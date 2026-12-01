//! Content freshness and immutable generations, independent of the text parser.

use crate::{
    binary::{self, Error, MAX_DEVICES, MAX_INDEX_BYTES, MAX_PROFILE_BYTES},
    DeviceIndex, IndexEntry, Profile,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs::{self, File, OpenOptions, TryLockError},
    io::{Read, Write as _},
    path::{Component, Path, PathBuf},
    rc::{Rc, Weak},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

/// Bump when compiler interpretation/defaults change without a binary schema change.
pub const COMPILER_REVISION: u32 = 1;
pub const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;
pub type Fingerprint = [u8; 32];

#[derive(Serialize, Deserialize)]
struct Manifest {
    compiler: u32,
    sources: Fingerprint,
    index: Fingerprint,
    #[serde(with = "crate::binary::entries")]
    profiles: Vec<(String, Fingerprint)>,
}

/// The source set includes filenames, so additions, removals and renames invalidate it.
pub fn source_paths(directory: &Path) -> Result<Vec<PathBuf>, Error> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "kdl") {
            if paths.len() == MAX_DEVICES {
                return Err(Error::Invalid("too many source files"));
            }
            if !fs::metadata(&path)?.is_file() {
                return Err(Error::Invalid("KDL source is not a regular file"));
            }
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

fn digest_file(path: &Path, limit: usize) -> Result<Fingerprint, Error> {
    let mut file = File::open(path)?.take(limit as u64 + 1);
    let mut hash = Sha256::new();
    let mut buffer = [0; 8192];
    let mut length = 0;
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        length += count;
        if length > limit {
            return Err(Error::TooLarge);
        }
        hash.update(&buffer[..count]);
    }
    Ok(hash.finalize().into())
}

fn combine(mut sources: Vec<(PathBuf, Fingerprint)>) -> Fingerprint {
    sources.sort_by(|a, b| a.0.file_name().cmp(&b.0.file_name()));
    let mut hash = Sha256::new();
    // Separate catalogue fingerprints from individual file fingerprints.
    hash.update(b"blueman-rs sources v1\0");
    for (path, digest) in sources {
        let name = path.file_name().unwrap_or_default().as_encoded_bytes();
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name);
        hash.update(digest);
    }
    hash.finalize().into()
}

/// Streams source bytes through a fixed buffer; never parses KDL or retains source text.
pub fn fingerprint_sources(directory: &Path) -> Result<Fingerprint, Error> {
    let files = source_paths(directory)?
        .into_iter()
        .map(|path| {
            let digest = digest_file(&path, MAX_SOURCE_BYTES)?;
            Ok((path, digest))
        })
        .collect::<Result<_, Error>>()?;
    Ok(combine(files))
}

/// Fingerprints the exact bytes handed to the compiler, rather than rereading them.
pub fn fingerprint_documents(documents: &[(PathBuf, String)]) -> Fingerprint {
    combine(
        documents
            .iter()
            .map(|(path, text)| (path.clone(), Sha256::digest(text.as_bytes()).into()))
            .collect(),
    )
}

/// Resolve current once, then open a Store to acquire a reader lease before reading profiles.
/// A path alone does not retain a generation against collection.
pub fn current_generation(cache: &Path) -> Result<Option<PathBuf>, Error> {
    let target = match fs::read_link(cache.join("current")) {
        Ok(target) => target,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mut parts = target.components();
    let valid = parts.next() == Some(Component::Normal("generations".as_ref()))
        && matches!(parts.next(), Some(Component::Normal(name)) if name.to_str().is_some_and(|s| {
            s.starts_with("gen-") && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        }))
        && parts.next().is_none();
    if !valid {
        return Err(Error::Invalid("invalid current generation target"));
    }
    let path = cache.join(target);
    if !fs::symlink_metadata(&path)?.file_type().is_dir() {
        return Err(Error::Invalid("generation is not a directory"));
    }
    Ok(Some(path))
}

fn check_generation(path: &Path, sources: Fingerprint) -> Result<(), Error> {
    let manifest: Manifest =
        binary::read(File::open(path.join("manifest.bin"))?, 3, MAX_INDEX_BYTES)?;
    if manifest.compiler != COMPILER_REVISION || manifest.sources != sources {
        return Err(Error::Invalid("stale source or compiler fingerprint"));
    }
    let index_path = path.join("index.bin");
    if digest_file(&index_path, MAX_INDEX_BYTES + 16)? != manifest.index {
        return Err(Error::Checksum);
    }
    let index = binary::read_index(File::open(index_path)?)?;
    if index.entries.len() != manifest.profiles.len() {
        return Err(Error::Invalid("incomplete profile manifest"));
    }
    for (entry, (id, digest)) in index.entries.iter().zip(&manifest.profiles) {
        // Use the validated index ID for paths, never an unchecked manifest string.
        if entry.id != *id
            || digest_file(
                &path.join("profiles").join(format!("{}.bin", entry.id)),
                MAX_PROFILE_BYTES + 16,
            )? != *digest
        {
            return Err(Error::Checksum);
        }
    }
    Ok(())
}

/// Missing, incompatible or damaged cache records are stale and may be rebuilt.
pub fn fresh_generation(cache: &Path, sources: Fingerprint) -> Option<PathBuf> {
    let path = current_generation(cache).ok()??;
    check_generation(&path, sources).ok()?;
    Some(path)
}

/// Keeps the small index resident and opens only selected profiles from a pinned generation.
pub struct Store {
    _lease: File,
    generation: PathBuf,
    index: DeviceIndex,
    loaded: RefCell<BTreeMap<usize, Weak<Profile>>>,
}

impl Store {
    pub fn open(generation: PathBuf) -> Result<Self, Error> {
        let lease = File::open(&generation)?;
        lease.try_lock_shared().map_err(std::io::Error::from)?;
        let index = binary::read_index(File::open(generation.join("index.bin"))?)?;
        Ok(Self {
            _lease: lease,
            generation,
            index,
            loaded: RefCell::new(BTreeMap::new()),
        })
    }

    pub fn generation(&self) -> &Path {
        &self.generation
    }

    pub fn index(&self) -> &DeviceIndex {
        &self.index
    }

    pub fn load(&self, slot: usize) -> Result<Rc<Profile>, Error> {
        let entry = self
            .index
            .entries
            .get(slot)
            .ok_or(Error::Invalid("unknown profile index slot"))?;
        if let Some(profile) = self.loaded.borrow().get(&slot).and_then(Weak::upgrade) {
            return Ok(profile);
        }
        let profile = binary::read_profile(File::open(
            self.generation
                .join("profiles")
                .join(format!("{}.bin", entry.id)),
        )?)?;
        if IndexEntry::from_profile(&profile) != *entry {
            return Err(Error::Invalid("profile identity disagrees with index"));
        }
        let profile = Rc::new(profile);
        self.loaded
            .borrow_mut()
            .insert(slot, Rc::downgrade(&profile));
        Ok(profile)
    }

    /// Removes expired weak entries as sessions go away, including their Rc allocation headers.
    pub fn prune(&self) {
        self.loaded
            .borrow_mut()
            .retain(|_, profile| profile.strong_count() != 0);
    }
}

/// The OS releases this advisory writer lock even if the helper crashes.
pub struct Publisher {
    cache: PathBuf,
    _lock: File,
}

impl Publisher {
    pub fn lock(cache: &Path) -> Result<Self, Error> {
        let lock = Self::lock_file(cache)?;
        lock.lock()?;
        Ok(Self {
            cache: cache.to_owned(),
            _lock: lock,
        })
    }

    pub fn try_lock(cache: &Path) -> Result<Option<Self>, Error> {
        let lock = Self::lock_file(cache)?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(Self {
                cache: cache.to_owned(),
                _lock: lock,
            })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    fn lock_file(cache: &Path) -> Result<File, Error> {
        fs::create_dir_all(cache)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(cache.join(".lock"))?;
        Ok(lock)
    }

    /// Requires the writer lock. Reader-held generations and unknown files are untouched.
    pub fn collect(&mut self) -> Result<usize, Error> {
        // A malformed pointer is ambiguous: fail closed instead of guessing which data is live.
        let current = current_generation(&self.cache)?;
        let generations = self.cache.join("generations");
        let mut removed = 0;
        match fs::symlink_metadata(&generations) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
            Ok(metadata) => {
                if !metadata.file_type().is_dir() {
                    return Err(Error::Invalid("generations is not a directory"));
                }
                for entry in fs::read_dir(&generations)? {
                    let entry = entry?;
                    let path = entry.path();
                    let name = entry.file_name();
                    let Some(name) = name.to_str() else {
                        continue;
                    };
                    let staging = generated_name(name, ".staging-");
                    let retired = current.is_some()
                        && generated_name(name, "gen-")
                        && Some(&path) != current.as_ref();
                    if !(staging || retired) || !entry.file_type()?.is_dir() {
                        continue;
                    }
                    let lease = File::open(&path)?;
                    match lease.try_lock() {
                        Ok(()) => {
                            fs::remove_dir_all(&path)?;
                            removed += 1;
                        }
                        Err(TryLockError::WouldBlock) => {}
                        Err(TryLockError::Error(error)) => return Err(error.into()),
                    }
                }
                File::open(&generations)?.sync_all()?;
            }
        }
        for entry in fs::read_dir(&self.cache)? {
            let entry = entry?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| generated_name(name, ".current-"))
                && entry.file_type()?.is_symlink()
            {
                fs::remove_file(entry.path())?;
                removed += 1;
            }
        }
        File::open(&self.cache)?.sync_all()?;
        Ok(removed)
    }

    /// Writes, syncs and publishes a complete generation. Earlier generations remain readable.
    pub fn publish(
        &mut self,
        sources: Fingerprint,
        index: &[u8],
        profiles: &BTreeMap<String, Vec<u8>>,
    ) -> Result<PathBuf, Error> {
        self.publish_with(sources, index, profiles, write_file)
    }

    fn publish_with(
        &mut self,
        sources: Fingerprint,
        index: &[u8],
        profiles: &BTreeMap<String, Vec<u8>>,
        mut write: impl FnMut(&Path, &[u8]) -> Result<(), Error>,
    ) -> Result<PathBuf, Error> {
        let decoded = binary::decode_index(index)?;
        if decoded.entries.len() != profiles.len() {
            return Err(Error::Invalid("index/profile set mismatch"));
        }
        let mut hashes = Vec::new();
        for entry in &decoded.entries {
            let bytes = profiles
                .get(&entry.id)
                .ok_or(Error::Invalid("missing compiled profile"))?;
            if IndexEntry::from_profile(&binary::decode_profile(bytes)?) != *entry {
                return Err(Error::Invalid("profile identity disagrees with index"));
            }
            hashes.push((entry.id.clone(), Sha256::digest(bytes).into()));
        }
        let manifest = binary::encode(
            &Manifest {
                compiler: COMPILER_REVISION,
                sources,
                index: Sha256::digest(index).into(),
                profiles: hashes,
            },
            3,
            MAX_INDEX_BYTES,
        )?;
        let generations = self.cache.join("generations");
        fs::create_dir_all(&generations)?;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let token = format!(
            "{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let staging = generations.join(format!(".staging-{token}"));
        let generation = generations.join(format!("gen-{token}"));
        let link = self.cache.join(format!(".current-{token}"));
        fs::create_dir(&staging)?;
        let mut pending = Pending {
            directory: Some(staging.clone()),
            link: link.clone(),
        };
        fs::create_dir(staging.join("profiles"))?;
        for (id, bytes) in profiles {
            write(&staging.join("profiles").join(format!("{id}.bin")), bytes)?;
        }
        write(&staging.join("index.bin"), index)?;
        write(&staging.join("manifest.bin"), &manifest)?;
        File::open(staging.join("profiles"))?.sync_all()?;
        File::open(&staging)?.sync_all()?;
        fs::rename(&staging, &generation)?;
        pending.directory = Some(generation.clone());
        File::open(&generations)?.sync_all()?;
        std::os::unix::fs::symlink(
            Path::new("generations").join(generation.file_name().unwrap()),
            &link,
        )?;
        fs::rename(&link, self.cache.join("current"))?;
        pending.directory = None; // current now owns this complete generation, even if fsync fails.
        File::open(&self.cache)?.sync_all()?;
        Ok(generation)
    }
}

fn generated_name(name: &str, prefix: &str) -> bool {
    let Some(token) = name.strip_prefix(prefix) else {
        return false;
    };
    let parts: Vec<_> = token.split('-').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Nonblocking maintenance for reload workers. An active publisher will do its own cleanup.
pub fn collect_cache(cache: &Path) -> Result<usize, Error> {
    match Publisher::try_lock(cache)? {
        Some(mut publisher) => publisher.collect(),
        None => Ok(0),
    }
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

struct Pending {
    directory: Option<PathBuf>,
    link: PathBuf,
}
impl Drop for Pending {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.link);
        if let Some(path) = &self.directory {
            let _ = fs::remove_dir_all(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::*;
    use std::rc::Rc;

    include!("../../../tests/fixtures/extension-profile.rs");

    #[test]
    fn partial_write_failure_keeps_current_and_removes_staging() {
        let cache = std::env::temp_dir().join(format!(
            "blueman-rs-write-failure-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut writer = Publisher::lock(&cache).unwrap();
        let profile = fixture_profile();
        let index = binary::encode_index(&DeviceIndex {
            entries: vec![IndexEntry::from_profile(&profile)],
        })
        .unwrap();
        let profiles = BTreeMap::from([(
            profile.id.clone(),
            binary::encode_profile(&profile).unwrap(),
        )]);
        let first = writer.publish([1; 32], &index, &profiles).unwrap();
        for fail_after in 0..3 {
            let mut calls = 0;
            let result = writer.publish_with([2; 32], &index, &profiles, |path, bytes| {
                if calls == fail_after {
                    // Leave a partial file, like an interrupted or out-of-space write.
                    fs::write(path, &bytes[..bytes.len() / 2])?;
                    return Err(std::io::Error::other("injected write failure").into());
                }
                calls += 1;
                write_file(path, bytes)
            });
            assert!(result.is_err());
            assert_eq!(fresh_generation(&cache, [1; 32]), Some(first.clone()));
            assert_eq!(fs::read_dir(cache.join("generations")).unwrap().count(), 1);
        }
        drop(writer);
        fs::remove_dir_all(cache).unwrap();
    }
}
