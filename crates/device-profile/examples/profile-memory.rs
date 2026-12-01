//! Isolated, single-threaded loader measurements; instrumentation is not linked into the daemon.
use blueman_rs_profile::database::{
    current_generation, fingerprint_sources, fresh_generation, Store,
};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    fs,
    path::PathBuf,
    rc::Rc,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
    time::Instant,
};

struct Allocator;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn allocated(size: usize) {
    let live = LIVE.fetch_add(size, Relaxed) + size;
    PEAK.fetch_max(live, Relaxed);
}

// Forward identical pointer/layout pairs to System; count only successful allocations.
unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = System.alloc(layout);
        if !pointer.is_null() {
            allocated(layout.size());
        }
        pointer
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let pointer = System.alloc_zeroed(layout);
        if !pointer.is_null() {
            allocated(layout.size());
        }
        pointer
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        System.dealloc(pointer, layout);
        LIVE.fetch_sub(layout.size(), Relaxed);
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let next = System.realloc(pointer, layout, size);
        if !next.is_null() {
            LIVE.fetch_sub(layout.size(), Relaxed);
            allocated(size);
        }
        next
    }
}

#[global_allocator]
static ALLOCATOR: Allocator = Allocator;

fn begin() -> Instant {
    PEAK.store(LIVE.load(Relaxed), Relaxed);
    Instant::now()
}

fn sample(phase: &str, started: Instant) -> usize {
    let elapsed = started.elapsed().as_nanos();
    let live = LIVE.load(Relaxed);
    let peak = PEAK.load(Relaxed);
    // Snapshot allocator counters before /proc parsing and output allocate temporary buffers.
    let status = fs::read_to_string("/proc/self/status").expect("Linux /proc/self/status");
    let kib = |key: &str| -> usize {
        status
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .and_then(|line| line.split_whitespace().next())
            .unwrap()
            .parse()
            .unwrap()
    };
    println!(
        "{phase}\t{live}\t{peak}\t{elapsed}\t{}\t{}\t{}",
        kib("VmRSS:"),
        kib("RssAnon:"),
        kib("VmHWM:")
    );
    live
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 2 {
        return Err("Usage: profile-memory SOURCE_DIRECTORY CACHE_DIRECTORY".into());
    }
    let source = PathBuf::from(&args[0]);
    let cache = PathBuf::from(&args[1]);
    // Initialize stdout before taking the heap baseline.
    println!("phase\tlive_bytes\tpeak_bytes\telapsed_ns\trss_kib\tanon_kib\thighwater_kib");
    let baseline = sample("baseline", begin());

    let started = begin();
    let fingerprint = fingerprint_sources(&source)?;
    let fresh = fresh_generation(&cache, fingerprint).ok_or("database is not fresh")?;
    drop(fresh);
    let after_check = sample("freshness", started);
    assert!(
        after_check <= baseline + 1024,
        "freshness check retained allocations"
    );

    let started = begin();
    let generation = current_generation(&cache)?.ok_or("missing generation")?;
    let store = Store::open(generation)?;
    let index_heap = sample("index", started);
    let count = store.index().entries.len();
    assert!(count >= 2);

    let started = begin();
    let active = [store.load(0)?, store.load(count / 2)?];
    std::hint::black_box(&active);
    let two_heap = sample("two_profiles", started);
    let started = begin();
    let shared = [store.load(0)?, store.load(count / 2)?];
    assert!(active.iter().zip(&shared).all(|(a, b)| Rc::ptr_eq(a, b)));
    assert_eq!(
        sample("shared_profiles", started),
        two_heap,
        "sharing allocated duplicate profiles"
    );

    let weak = active.each_ref().map(Rc::downgrade);
    let started = begin();
    drop(active);
    drop(shared);
    assert!(weak.iter().all(|profile| profile.upgrade().is_none()));
    drop(weak);
    store.prune();
    assert!(
        sample("released_two", started) <= index_heap + 1024,
        "profiles remained after session release"
    );

    let started = begin();
    let all: Vec<_> = (0..count)
        .map(|slot| store.load(slot))
        .collect::<Result<_, _>>()?;
    std::hint::black_box(&all);
    sample("all_profiles", started);
    let started = begin();
    drop(all);
    store.prune();
    assert!(
        sample("released_all", started) <= index_heap + 1024,
        "eager profiles remained after release"
    );
    let started = begin();
    drop(store);
    assert!(
        sample("closed", started) <= baseline + 1024,
        "store leaked allocations"
    );
    Ok(())
}
