use blueman_rs_profile::{binary::*, *};
use blueman_rs_profilec::{compile, parse, MAX_SOURCE_BYTES};
use std::{
    fs,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

const FIXTURE: &str = include_str!("../../../tests/fixtures/extension-profile.kdl");

#[test]
fn hundreds_of_devices_compile_into_independent_records() {
    let source: String = (0..500).map(|n| format!(
        "device \"mouse-{n}\" name=Mouse plugin=Logitech backend=hidpp product={n} {{ match \"USB:V046DP{n:04X}\"; }}\n"
    )).collect();
    let database = compile([("mice.kdl".into(), source)]).unwrap();
    assert_eq!(database.profiles.len(), 500);
    assert_eq!(decode_index(&database.index).unwrap().entries.len(), 500);
    assert_eq!(
        decode_profile(&database.profiles["mouse-499"]).unwrap().id,
        "mouse-499"
    );
}

#[test]
fn compiler_is_deterministic_and_emits_separate_index_and_profiles() {
    let mouse = include_str!("../../../profiles/logitech-m650.kdl");
    let sources = vec![
        ("fixture.kdl".into(), FIXTURE.into()),
        ("mouse.kdl".into(), mouse.into()),
    ];
    let database = compile(sources.iter().cloned()).unwrap();
    let reversed = compile(sources.into_iter().rev()).unwrap();
    assert_eq!(database.index, reversed.index);
    assert_eq!(database.profiles, reversed.profiles);
    let index = decode_index(&database.index).unwrap();
    assert_eq!(index.entries.len(), 2);
    for entry in index.entries {
        let profile = decode_profile(&database.profiles[&entry.id]).unwrap();
        assert_eq!(IndexEntry::from_profile(&profile), entry);
    }
    let profile = decode_profile(&database.profiles["fixture-headset"]).unwrap();
    assert_eq!(profile.controls[0].expected.key, "game");
    assert_eq!(profile.controls[1].remember_nonzero, Some(3));
    assert_eq!(profile.refresh[0].cache, QueryCache::Once);
}

#[test]
fn typos_duplicates_bad_types_and_invalid_protocol_data_are_errors() {
    for (from, to, expected) in [
        ("getter=8", "geter=8", "missing getter"),
        ("getter=8", "getter=8 getter=9", "duplicate property"),
        ("getter=8", "getter=256", "invalid getter"),
        ("getter=8", "getter=-1", "invalid getter"),
        ("getter=8", "getter=8.0", "invalid getter"),
        ("getter=8", "getter=#true", "invalid getter"),
        ("getter=8", "getter=8 typo=1", "unknown property"),
        ("param", "param addd=1", "unknown property"),
        ("param", "param default=0", "unknown property"),
        (
            "param",
            "param fixed=1 cached=\"prompt\" default=0",
            "mutually exclusive",
        ),
        (
            "expected \"game\"",
            "expected \"game\"; expected \"game\"",
            "duplicate expected",
        ),
        ("bytes 9", "bytes 256", "invalid argument"),
        ("bytes 9", "bytes 9; ignored", "expected bytes or param"),
        ("bytes 9", "bytes 9 1; param add=99999", "packet parameter"),
        ("min=0 max=8", "min=9 max=8", "inverted control bounds"),
        (
            "toggle \"focus\"",
            "toggle \"missing\"",
            "unknown control reference",
        ),
        ("edifier-v1", "edifier-v3", "unknown backend"),
        (
            "device \"fixture-headset\"",
            "device \"../escape\"",
            "invalid profile",
        ),
        (
            "readback delay-ms=0",
            "readback delay-ms=999999",
            "delay exceeds",
        ),
        (
            "query 8 once=#true",
            "query 8 once=#true missing=\"game\"",
            "mutually exclusive",
        ),
        ("getter=8", "getter=(int)8", "type annotations"),
    ] {
        assert!(FIXTURE.contains(from), "test replacement missing: {from}");
        let text = FIXTURE.replacen(from, to, 1);
        let error = compile([("bad.kdl".into(), text)]).err().expect(to);
        assert!(
            error.contains("bad.kdl") && error.contains(expected),
            "{to}: {error}"
        );
    }
    let error = parse("device {").unwrap_err();
    assert!(error.contains("KDL at byte"), "{error}");
    assert!(parse(&" ".repeat(MAX_SOURCE_BYTES + 1)).is_err());
    assert!(compile([]).is_err());
}

#[test]
fn duplicate_ids_and_selectors_across_files_are_errors() {
    let error = compile([
        ("one.kdl".into(), FIXTURE.into()),
        ("two.kdl".into(), FIXTURE.into()),
    ])
    .err()
    .unwrap();
    assert!(error.contains("two.kdl: duplicate profile ID"));
    let changed = FIXTURE.replacen("fixture-headset", "second-device", 1);
    let error = compile([
        ("one.kdl".into(), FIXTURE.into()),
        ("two.kdl".into(), changed),
    ])
    .err()
    .unwrap();
    assert!(error.contains("duplicate device selector"));
}

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "blueman-rs-profilec-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn run(&self, output: &str) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_blueman-rs-profilec"))
            .arg(self.0.join("source"))
            .arg(self.0.join(output))
            .output()
            .unwrap()
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn cli_outputs_valid_records_and_preserves_existing_output() {
    let dir = Directory::new();
    fs::create_dir(dir.0.join("source")).unwrap();
    fs::write(dir.0.join("source/fixture.kdl"), FIXTURE).unwrap();
    fs::write(dir.0.join("source/ignored.txt"), "not KDL").unwrap();
    let output = dir.run("database");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let generation = blueman_rs_profile::database::current_generation(&dir.0.join("database"))
        .unwrap()
        .unwrap();
    let index_bytes = fs::read(generation.join("index.bin")).unwrap();
    let index = decode_index(&index_bytes).unwrap();
    assert_eq!(index.entries.len(), 1);
    let profile =
        read_profile(fs::File::open(generation.join("profiles/fixture-headset.bin")).unwrap())
            .unwrap();
    assert_eq!(IndexEntry::from_profile(&profile), index.entries[0]);
    let unchanged = dir.run("database");
    assert!(unchanged.status.success());
    assert!(String::from_utf8_lossy(&unchanged.stdout).contains("Unchanged"));
    assert_eq!(
        blueman_rs_profile::database::current_generation(&dir.0.join("database"))
            .unwrap()
            .unwrap(),
        generation
    );
    assert_eq!(fs::read(generation.join("index.bin")).unwrap(), index_bytes);
    fs::write(dir.0.join("source/bad.kdl"), "device {").unwrap();
    let failure = dir.run("bad-output");
    assert!(!failure.status.success());
    let error = String::from_utf8_lossy(&failure.stderr);
    assert!(
        error.contains("bad.kdl") && error.contains("byte"),
        "{error}"
    );
    assert!(!dir.0.join("bad-output/current").exists());
    assert!(!dir.0.join("bad-output/generations").exists());
    assert_eq!(
        blueman_rs_profile::database::current_generation(&dir.0.join("database"))
            .unwrap()
            .unwrap(),
        generation
    );
}

#[test]
fn updates_recompile_the_full_catalogue_and_keep_last_good_generation_on_error() {
    use blueman_rs_profile::database::{current_generation, fingerprint_sources, fresh_generation};
    let dir = Directory::new();
    let source = dir.0.join("source");
    let cache = dir.0.join("database");
    fs::create_dir(&source).unwrap();
    let file = source.join("fixture.kdl");
    fs::write(&file, FIXTURE).unwrap();
    assert!(dir.run("database").status.success());
    let first = current_generation(&cache).unwrap().unwrap();
    let first_reader = blueman_rs_profile::database::Store::open(first.clone()).unwrap();
    let old_modified = fs::metadata(&file).unwrap().modified().unwrap();
    fs::write(&file, FIXTURE.replace("Profile fixture", "Profile changed")).unwrap();
    fs::File::open(&file)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(old_modified))
        .unwrap();
    assert!(fresh_generation(&cache, fingerprint_sources(&source).unwrap()).is_none());
    assert!(dir.run("database").status.success());
    let changed = current_generation(&cache).unwrap().unwrap();
    assert_ne!(changed, first);
    assert_eq!(
        read_profile(fs::File::open(changed.join("profiles/fixture-headset.bin")).unwrap())
            .unwrap()
            .name,
        "Profile changed"
    );
    fs::write(
        source.join("mouse.kdl"),
        include_str!("../../../profiles/logitech-m650.kdl"),
    )
    .unwrap();
    assert!(dir.run("database").status.success());
    let added = current_generation(&cache).unwrap().unwrap();
    let added_reader = blueman_rs_profile::database::Store::open(added.clone()).unwrap();
    assert!(!changed.exists(), "unleased generation was not collected");
    assert_eq!(
        read_index(fs::File::open(added.join("index.bin")).unwrap())
            .unwrap()
            .entries
            .len(),
        2
    );
    fs::remove_file(source.join("mouse.kdl")).unwrap();
    assert!(dir.run("database").status.success());
    let removed = current_generation(&cache).unwrap().unwrap();
    assert_eq!(
        read_index(fs::File::open(removed.join("index.bin")).unwrap())
            .unwrap()
            .entries
            .len(),
        1
    );
    assert!(!removed.join("profiles/logitech-m650.bin").exists());
    assert!(added.join("profiles/logitech-m650.bin").exists());
    fs::rename(&file, source.join("renamed.kdl")).unwrap();
    assert!(dir.run("database").status.success());
    let renamed = current_generation(&cache).unwrap().unwrap();
    assert_ne!(renamed, removed);
    fs::write(source.join("bad.kdl"), "device {").unwrap();
    assert!(!dir.run("database").status.success());
    assert_eq!(current_generation(&cache).unwrap().unwrap(), renamed);
    assert!(first.join("profiles/fixture-headset.bin").exists());
    fs::remove_file(source.join("bad.kdl")).unwrap();
    fs::write(renamed.join("profiles/fixture-headset.bin"), "damaged").unwrap();
    assert!(dir.run("database").status.success());
    let repaired = current_generation(&cache).unwrap().unwrap();
    assert_ne!(repaired, renamed);
    assert!(fresh_generation(&cache, fingerprint_sources(&source).unwrap()).is_some());
    drop(first_reader);
    drop(added_reader);
    assert!(dir.run("database").status.success());
    assert!(!first.exists() && !added.exists());
    assert_eq!(fs::read_dir(cache.join("generations")).unwrap().count(), 1);
}

#[test]
fn concurrent_helpers_publish_once_and_recheck_freshness_under_the_lock() {
    use std::process::Stdio;
    let dir = Directory::new();
    fs::create_dir(dir.0.join("source")).unwrap();
    fs::write(dir.0.join("source/fixture.kdl"), FIXTURE).unwrap();
    let spawn = || {
        Command::new(env!("CARGO_BIN_EXE_blueman-rs-profilec"))
            .arg(dir.0.join("source"))
            .arg(dir.0.join("database"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let first = spawn();
    let second = spawn();
    let results = [
        first.wait_with_output().unwrap(),
        second.wait_with_output().unwrap(),
    ];
    for result in &results {
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    assert_eq!(
        results
            .iter()
            .filter(|r| String::from_utf8_lossy(&r.stdout).starts_with("Compiled"))
            .count(),
        1
    );
    assert_eq!(
        results
            .iter()
            .filter(|r| String::from_utf8_lossy(&r.stdout).starts_with("Unchanged"))
            .count(),
        1
    );
    assert_eq!(
        fs::read_dir(dir.0.join("database/generations"))
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn aap_profiles_round_trip_and_reject_overlapping_models() {
    let source = [
        include_str!("../../../profiles/airpods.kdl"),
        include_str!("../../../profiles/airpods-noise.kdl"),
        include_str!("../../../profiles/airpods-adaptive.kdl"),
    ]
    .join("\n");
    let database = compile([("airpods.kdl".into(), source)]).unwrap();
    let index = decode_index(&database.index).unwrap();
    assert_eq!(index.entries.len(), 3);
    for entry in index.entries {
        let profile = decode_profile(&database.profiles[&entry.id]).unwrap();
        assert_eq!(profile.backend, Backend::Aap);
        assert_eq!(IndexEntry::from_profile(&profile), entry);
    }
    let noise = include_str!("../../../profiles/airpods-noise.kdl");
    let overlapping = noise.replace("airpods-noise", "overlapping-model");
    assert!(
        compile([("one".into(), noise.into()), ("two".into(), overlapping)])
            .err()
            .unwrap()
            .contains("overlapping SDP")
    );
    assert!(parse(&noise.replace("backend=\"aap\"", "backend=\"hidpp\" product=1")).is_err());
    let mut legacy = database.index;
    legacy[4..6].copy_from_slice(&1u16.to_le_bytes());
    assert!(matches!(decode_index(&legacy), Err(Error::Version(1))));
}
