#![cfg(feature = "database")]

use blueman_rs_profile::{binary::*, database::*, *};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Barrier,
    },
};

include!("../../../tests/fixtures/extension-profile.rs");

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "blueman-rs-database-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn records(id: &str) -> (Vec<u8>, BTreeMap<String, Vec<u8>>) {
    let mut profile = fixture_profile().as_ref().clone();
    profile.id = id.into();
    (
        encode_index(&DeviceIndex {
            entries: vec![IndexEntry::from_profile(&profile)],
        })
        .unwrap(),
        BTreeMap::from([(id.into(), encode_profile(&profile).unwrap())]),
    )
}

#[test]
fn source_hashes_cover_content_and_filenames_without_parsing() {
    let dir = Directory::new();
    fs::write(dir.0.join("one.kdl"), "not even valid KDL").unwrap();
    let first = fingerprint_sources(&dir.0).unwrap();
    assert_eq!(
        first,
        fingerprint_documents(&[(dir.0.join("one.kdl"), "not even valid KDL".into())])
    );
    fs::write(dir.0.join("ignored.txt"), "ignored").unwrap();
    assert_eq!(first, fingerprint_sources(&dir.0).unwrap());
    let file = fs::File::open(dir.0.join("one.kdl")).unwrap();
    let modified = file.metadata().unwrap().modified().unwrap();
    fs::write(dir.0.join("one.kdl"), "but even invalid KDL").unwrap();
    file.set_times(fs::FileTimes::new().set_modified(modified))
        .unwrap();
    assert_eq!(modified, file.metadata().unwrap().modified().unwrap());
    let second = fingerprint_sources(&dir.0).unwrap();
    assert_ne!(first, second);
    fs::rename(dir.0.join("one.kdl"), dir.0.join("two.kdl")).unwrap();
    let third = fingerprint_sources(&dir.0).unwrap();
    assert_ne!(second, third);
    fs::remove_file(dir.0.join("two.kdl")).unwrap();
    assert_ne!(third, fingerprint_sources(&dir.0).unwrap());
}

#[test]
fn damaged_records_old_versions_and_old_compiler_revisions_are_stale() {
    let dir = Directory::new();
    let mut writer = Publisher::lock(&dir.0).unwrap();
    let (index, profiles) = records("fixture-headset");
    let generation = writer.publish([7; 32], &index, &profiles).unwrap();
    assert_eq!(fresh_generation(&dir.0, [7; 32]), Some(generation.clone()));
    assert!(fresh_generation(&dir.0, [8; 32]).is_none());
    for name in ["index.bin", "manifest.bin", "profiles/fixture-headset.bin"] {
        let path = generation.join(name);
        let original = fs::read(&path).unwrap();
        let mut damaged = original.clone();
        *damaged.last_mut().unwrap() ^= 1;
        fs::write(&path, damaged).unwrap();
        assert!(fresh_generation(&dir.0, [7; 32]).is_none(), "{name}");
        fs::write(&path, &original).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(
            fresh_generation(&dir.0, [7; 32]).is_none(),
            "missing {name}"
        );
        fs::write(&path, original).unwrap();
    }
    let path = generation.join("manifest.bin");
    let original = fs::read(&path).unwrap();
    let mut old = original.clone();
    old[4] = 0; // Unsupported binary format.
    fs::write(&path, old).unwrap();
    assert!(fresh_generation(&dir.0, [7; 32]).is_none());
    let mut old = original.clone();
    assert_eq!(old[16], COMPILER_REVISION as u8);
    old[16] = 0;
    let mut crc = crc32fast::Hasher::new();
    crc.update(&old[..12]);
    crc.update(&old[16..]);
    old[12..16].copy_from_slice(&crc.finalize().to_le_bytes());
    fs::write(&path, old).unwrap();
    assert!(fresh_generation(&dir.0, [7; 32]).is_none());
    fs::write(&path, original).unwrap();
    assert!(fresh_generation(&dir.0, [7; 32]).is_some());
}

fn read_generation(cache: &Path) {
    for _ in 0..100 {
        let opened = current_generation(cache).and_then(|path| Store::open(path.unwrap()));
        match opened {
            Ok(store) => {
                for (slot, entry) in store.index().entries.iter().enumerate() {
                    assert_eq!(IndexEntry::from_profile(&store.load(slot).unwrap()), *entry);
                }
                return;
            }
            // Publication/collection may win the race before we acquire the generation lease.
            Err(Error::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::WouldBlock
                ) => {}
            Err(error) => panic!("cannot open current generation: {error}"),
        }
    }
    panic!("could not acquire a generation lease");
}

#[test]
fn readers_never_observe_mixed_generations_and_old_paths_stay_readable() {
    let dir = Directory::new();
    let mut writer = Publisher::lock(&dir.0).unwrap();
    let (index, profiles) = records("first");
    let first = writer.publish([1; 32], &index, &profiles).unwrap();
    let first_reader = Store::open(first.clone()).unwrap();
    let ready = Arc::new(Barrier::new(2));
    let done = Arc::new(AtomicBool::new(false));
    let cache = dir.0.clone();
    let reader_ready = ready.clone();
    let reader_done = done.clone();
    let reader = std::thread::spawn(move || {
        read_generation(&cache);
        reader_ready.wait();
        while !reader_done.load(Ordering::Acquire) {
            read_generation(&cache);
        }
    });
    ready.wait();
    for n in 0..10 {
        let (index, profiles) = records(&format!("next-{n}"));
        writer.publish([2; 32], &index, &profiles).unwrap();
        writer.collect().unwrap();
    }
    done.store(true, Ordering::Release);
    reader.join().unwrap();
    let old = read_index(fs::File::open(first.join("index.bin")).unwrap()).unwrap();
    assert_eq!(old.entries[0].id, "first");
    assert!(first.join("profiles/first.bin").exists());
    drop(first_reader);
    writer.collect().unwrap();
    assert!(!first.exists());
    let current = current_generation(&dir.0).unwrap();
    assert!(writer.publish([3; 32], &index, &BTreeMap::new()).is_err());
    assert_eq!(current_generation(&dir.0).unwrap(), current);
    assert!(fs::read_dir(dir.0.join("generations")).unwrap().all(|e| !e
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(".staging")));
}

#[test]
fn current_pointer_cannot_escape_the_generation_directory() {
    let dir = Directory::new();
    for target in [
        "/tmp",
        "generations/../outside",
        "generations/.staging-x",
        "generations/gen-safe/extra",
    ] {
        std::os::unix::fs::symlink(target, dir.0.join("current")).unwrap();
        assert!(current_generation(&dir.0).is_err());
        assert!(fresh_generation(&dir.0, [0; 32]).is_none());
        fs::remove_file(dir.0.join("current")).unwrap();
    }
}

#[test]
fn large_catalogue_loads_only_selected_profiles_and_releases_them() {
    let dir = Directory::new();
    let mut writer = Publisher::lock(&dir.0).unwrap();
    let mut index = DeviceIndex { entries: vec![] };
    let mut profiles = BTreeMap::new();
    for n in 0..500 {
        let mut profile = fixture_profile().as_ref().clone();
        profile.id = format!("device-{n}");
        if let Match::Gatt { service, .. } = &mut profile.matching {
            *service = format!("{n:08x}-0000-4000-8000-000000000001");
        }
        index.entries.push(IndexEntry::from_profile(&profile));
        profiles.insert(profile.id.clone(), encode_profile(&profile).unwrap());
    }
    let generation = writer
        .publish([0; 32], &encode_index(&index).unwrap(), &profiles)
        .unwrap();
    // Opening the catalogue must succeed with an unreadable, unselected profile.
    fs::remove_file(generation.join("profiles/device-499.bin")).unwrap();
    let store = Store::open(generation.clone()).unwrap();
    assert_eq!(store.index().entries.len(), 500);
    let first = store.load(0).unwrap();
    let shared = store.load(0).unwrap();
    assert!(Rc::ptr_eq(&first, &shared));
    let other = store.load(250).unwrap();
    assert_eq!(other.id, "device-250");
    assert!(store.load(499).is_err());
    assert!(store.load(500).is_err());
    let first_weak = Rc::downgrade(&first);
    drop(first);
    drop(shared);
    store.prune();
    assert!(first_weak.upgrade().is_none());
    // A different, valid profile at the selected path must still be rejected.
    fs::write(
        generation.join("profiles/device-0.bin"),
        &profiles["device-250"],
    )
    .unwrap();
    assert!(store.load(0).is_err());
    assert!(Rc::ptr_eq(&other, &store.load(250).unwrap()));
    let other_weak = Rc::downgrade(&other);
    drop(other);
    store.prune();
    assert!(other_weak.upgrade().is_none());
}

#[test]
fn stores_keep_their_generation_when_current_changes() {
    let dir = Directory::new();
    let mut writer = Publisher::lock(&dir.0).unwrap();
    let (index, mut profiles) = records("fixture-headset");
    let old = Store::open(writer.publish([0; 32], &index, &profiles).unwrap()).unwrap();
    let mut profile = fixture_profile().as_ref().clone();
    profile.name = "Updated device".into();
    profiles.insert(profile.id.clone(), encode_profile(&profile).unwrap());
    let new = Store::open(writer.publish([1; 32], &index, &profiles).unwrap()).unwrap();
    assert_eq!(old.load(0).unwrap().name, "Profile fixture");
    assert_eq!(new.load(0).unwrap().name, "Updated device");
    old.prune();
    assert_eq!(old.load(0).unwrap().name, "Profile fixture");
}

#[test]
fn collection_respects_all_readers_and_reclaims_abandoned_output_only() {
    let dir = Directory::new();
    let outside = Directory::new();
    fs::write(outside.0.join("sentinel"), "keep").unwrap();
    let mut writer = Publisher::lock(&dir.0).unwrap();
    let (index, profiles) = records("fixture-headset");
    let old = writer.publish([0; 32], &index, &profiles).unwrap();
    let collector_lease = fs::File::open(&old).unwrap();
    collector_lease.try_lock().unwrap();
    assert!(
        matches!(Store::open(old.clone()), Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock)
    );
    drop(collector_lease);
    let first = Store::open(old.clone()).unwrap();
    let second = Store::open(old.clone()).unwrap();
    let current = writer.publish([1; 32], &index, &profiles).unwrap();
    let staging = dir.0.join("generations/.staging-1-2-3");
    fs::create_dir(&staging).unwrap();
    std::os::unix::fs::symlink(&outside.0, staging.join("profiles")).unwrap();
    std::os::unix::fs::symlink(&outside.0, dir.0.join(".current-1-2-3")).unwrap();
    std::os::unix::fs::symlink(&outside.0, dir.0.join("generations/gen-9-8-7")).unwrap();
    for name in ["gen-backup", ".staging-mine", "gen-1-2-3-4"] {
        fs::create_dir(dir.0.join("generations").join(name)).unwrap();
    }
    // Another writer cannot collect an in-progress staging directory.
    assert_eq!(collect_cache(&dir.0).unwrap(), 0);
    assert!(staging.exists());
    assert_eq!(writer.collect().unwrap(), 2);
    assert!(!staging.exists());
    assert!(fs::symlink_metadata(dir.0.join(".current-1-2-3")).is_err());
    assert!(old.exists() && current.exists());
    assert_eq!(first.load(0).unwrap().id, "fixture-headset");
    drop(first);
    assert_eq!(writer.collect().unwrap(), 0);
    assert!(old.exists());
    drop(second);
    assert_eq!(writer.collect().unwrap(), 1);
    assert!(!old.exists());
    assert!(current.exists());
    assert_eq!(
        fs::read_to_string(outside.0.join("sentinel")).unwrap(),
        "keep"
    );
    for name in ["gen-backup", ".staging-mine", "gen-1-2-3-4", "gen-9-8-7"] {
        assert!(dir.0.join("generations").join(name).exists());
    }
    assert_eq!(writer.collect().unwrap(), 0);
}

#[test]
fn ambiguous_cache_layouts_fail_closed() {
    let dir = Directory::new();
    let outside = Directory::new();
    fs::write(outside.0.join("sentinel"), "keep").unwrap();
    let mut writer = Publisher::lock(&dir.0).unwrap();
    std::os::unix::fs::symlink(&outside.0, dir.0.join("generations")).unwrap();
    assert!(writer.collect().is_err());
    fs::remove_file(dir.0.join("generations")).unwrap();
    let (index, profiles) = records("fixture-headset");
    let old = writer.publish([0; 32], &index, &profiles).unwrap();
    writer.publish([1; 32], &index, &profiles).unwrap();
    fs::remove_file(dir.0.join("current")).unwrap();
    std::os::unix::fs::symlink("generations/../outside", dir.0.join("current")).unwrap();
    assert!(writer.collect().is_err());
    assert!(old.exists());
    assert_eq!(
        fs::read_to_string(outside.0.join("sentinel")).unwrap(),
        "keep"
    );
}

// Run by the parent test in a separate process to exercise actual OS lease lifetime.
#[test]
fn generation_lease_child() {
    use std::io::{BufRead, Write};
    let Some(path) = std::env::var_os("BLUEMAN_RS_TEST_GENERATION_LEASE") else {
        return;
    };
    let store = Store::open(path.into()).unwrap();
    println!("LEASE_READY");
    std::io::stdout().flush().unwrap();
    for line in std::io::stdin().lock().lines() {
        assert_eq!(line.unwrap(), "load");
        assert_eq!(store.load(0).unwrap().id, "fixture-headset");
        println!("PROFILE_LOADED");
        std::io::stdout().flush().unwrap();
    }
}

#[test]
fn another_process_can_load_retired_profiles_and_crash_releases_its_lease() {
    use std::{
        io::{BufRead, BufReader, Write},
        process::{Command, Stdio},
    };
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let dir = Directory::new();
    let mut writer = Publisher::lock(&dir.0).unwrap();
    let (index, profiles) = records("fixture-headset");
    let old = writer.publish([0; 32], &index, &profiles).unwrap();
    let mut child = Child(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "generation_lease_child", "--nocapture"])
            .env("BLUEMAN_RS_TEST_GENERATION_LEASE", &old)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut output = BufReader::new(child.0.stdout.take().unwrap());
    let wait_for = |output: &mut BufReader<std::process::ChildStdout>, expected: &str| loop {
        let mut line = String::new();
        assert_ne!(
            output.read_line(&mut line).unwrap(),
            0,
            "child exited before {expected}"
        );
        if line.trim() == expected {
            break;
        }
    };
    wait_for(&mut output, "LEASE_READY");
    let current = writer.publish([1; 32], &index, &profiles).unwrap();
    assert_eq!(writer.collect().unwrap(), 0);
    assert!(old.exists());
    writeln!(child.0.stdin.as_mut().unwrap(), "load").unwrap();
    wait_for(&mut output, "PROFILE_LOADED");
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    assert_eq!(writer.collect().unwrap(), 1);
    assert!(!old.exists());
    assert!(current.exists());
}
