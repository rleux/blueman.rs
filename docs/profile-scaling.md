# Device database scaling measurements

Release builds on Linux; synthetic catalogues, two loaded profiles versus an eager-load comparison.

Environment: Linux-7.3.3-070303-generic-x86_64-with-glibc2.39; 13th Gen Intel(R) Core(TM) i5-1340P; rustc 1.100.0 (0ef1bc386 2026-11-09). 3 samples per case, medians below.

Runtime/compiler source revision: `97a00c0d90f0f759ca34defa069cb5478c0d3a0e`; the accompanying worktree adds benchmark instrumentation only.

All devices are synthetic copies of the W830NB profile: six controls, conditional writes, readback policies, queries and menus. IDs, names and service UUIDs differ. Binary sizes include record headers. Live heap excludes the probe's baseline.

| Devices | Index KiB | Profile data KiB | Index heap KiB | With two profiles KiB | All loaded KiB | After release KiB |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 4 | 0.2 | 10.2 | 0.7 | 41.3 | 81.9 | 0.9 |
| 100 | 5.7 | 255.9 | 15.4 | 56.0 | 2043.8 | 15.5 |
| 500 | 28.3 | 1279.3 | 66.4 | 107.1 | 10207.0 | 66.6 |
| 1000 | 56.7 | 2558.6 | 132.8 | 173.5 | 20414.6 | 133.0 |

| Devices | Initial compile ms | Changed rebuild ms | Unchanged helper ms | Daemon freshness ms | Index open ms | Load two ms |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 4 | 83.19 | 92.94 | 13.35 | 0.27 | 0.04 | 0.16 |
| 100 | 1179.31 | 1203.28 | 19.13 | 2.96 | 0.15 | 0.15 |
| 500 | 5502.41 | 5437.46 | 26.96 | 12.11 | 0.49 | 0.11 |
| 1000 | 10323.89 | 10596.06 | 34.16 | 22.54 | 0.47 | 0.06 |

| Devices | Compiler peak RSS KiB | Unchanged helper peak RSS KiB | Probe index RSS KiB | With two RSS KiB | All loaded RSS KiB | After release RSS KiB |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 4 | 3136 | 2372 | 2256 | 2296 | 2348 | 2348 |
| 100 | 3932 | 2496 | 2304 | 2340 | 4600 | 4600 |
| 500 | 7260 | 2548 | 2476 | 2476 | 13876 | 13876 |
| 1000 | 11340 | 2884 | 2732 | 2732 | 25488 | 25488 |

At 1000 devices, index plus two profiles retains 173.5 KiB versus 19.94 MiB for eager loading (99.2% less live heap). The two profiles add 40.7 KiB beyond the index. After release, 192 bytes of empty weak-cache bookkeeping remain; closing the store releases that too. Sharing profiles between additional sessions adds no duplicate profile allocations.

The memory objective is met by retaining the index plus only needed descriptions. Initial compilation and full rebuilds remain the expensive path: these timings include validating and durably publishing every per-device file. Unchanged daemon checks hash sources and outputs without parsing KDL. The first daemon startup with no usable cache still waits for compilation; later live rebuilds run on the helper/worker path without blocking GTK.

The probe asserts that repeated loads share the same `Rc`, released profiles lose their strong owners, pruning returns live heap to within 1 KiB of the index-only value, and closing the store returns it to within 1 KiB of baseline. Successful benchmark completion includes those checks.

Live heap counts requested allocation sizes through a System allocator wrapper, including collection capacity; it excludes allocator metadata and fragmentation. RSS includes code, libraries and allocator-retained pages. Releasing objects need not return pages to the OS. The eager phase runs after the two-profile measurement, so it cannot inflate the earlier RSS.

These are loader-subsystem measurements, not total GTK daemon RSS, per-session value caches/transports or hardware Bluetooth latency. Runtime timings include file I/O and allocator-counter overhead, but not process launch; they are comparative probe timings, not production latency guarantees. Compiler timings include process launch, validation, synchronized publication and cleanup. Source creation and release builds are excluded. Sources are newly written and OS caches are not cleared: these are not cold-disk measurements. GNU time measures helper peak RSS; `/proc/self/status` measures probe phases. Timing and RSS vary across machines; raw samples are in the JSON output.

Reproduce from the repository root:

```sh
cargo build --release --locked -p blueman-rs-profilec
cargo build --release --locked -p blueman-rs-profile --features database --example profile-memory
python3 tests/profile-scaling.py --report docs/profile-scaling.md | tee target/profile-scaling.json
```
