#!/usr/bin/env python3
"""Linux release-build benchmark; writes machine-readable results to stdout."""
import argparse
import csv
import io
import json
import pathlib
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent


def measured(command):
    # GNU time's child provides per-command peak RSS without inheriting Python's high-water mark.
    with tempfile.NamedTemporaryFile(prefix="profile-scaling-time-") as timing:
        started = time.perf_counter_ns()
        result = subprocess.run(
            ["/usr/bin/time", "-f", "%M", "-o", timing.name, "--", *map(str, command)],
            capture_output=True, text=True, check=False)
        elapsed = time.perf_counter_ns() - started
        if result.returncode:
            raise RuntimeError(f"{command}: {result.stderr}")
        timing.seek(0)
        return result.stdout, {"wall_ms": elapsed / 1e6, "peak_rss_kib": int(timing.read())}


def catalogue(directory, count):
    directory.mkdir()
    template = (ROOT / "profiles/edifier-w830nb.kdl").read_text()
    for number in range(count):
        text = (template.replace('"edifier-w830nb"', f'"device-{number:04d}"', 1)
                .replace('name="Edifier W830NB"', f'name="Scale headset {number:04d}"', 1)
                .replace("4809e001-1a48-11e9-ab14-d663bd873d93",
                         f"{number:08x}-1a48-11e9-ab14-d663bd873d93", 1))
        (directory / f"device-{number:04d}.kdl").write_text(text)


def phases(stdout):
    rows = list(csv.DictReader(io.StringIO(stdout), delimiter="\t"))
    return {row.pop("phase"): {key: int(value) for key, value in row.items()} for row in rows}


def run_case(root, count, repeats, compiler, probe):
    source = root / "source"
    catalogue(source, count)
    result = {"devices": count, "source_bytes": sum(p.stat().st_size for p in source.iterdir()), "samples": []}
    for repeat in range(repeats):
        print(f"Measuring {count} devices, sample {repeat + 1}/{repeats}", file=sys.stderr, flush=True)
        cache = root / f"cache-{repeat}"
        output, initial = measured([compiler, source, cache])
        assert output.startswith(f"Compiled {count} profiles"), output
        generation = (cache / "current").readlink()
        output, unchanged = measured([compiler, source, cache])
        assert output.startswith("Unchanged:"), output
        assert (cache / "current").readlink() == generation
        changed = source / "device-0000.kdl"
        changed.write_text(changed.read_text() + f"\n// scaling sample {repeat}\n")
        output, rebuild = measured([compiler, source, cache])
        assert output.startswith(f"Compiled {count} profiles"), output
        assert (cache / "current").readlink() != generation
        assert len(list((cache / "generations").iterdir())) == 1
        output, runtime = measured([probe, source, cache])
        phase_data = phases(output)
        assert set(phase_data) == {"baseline", "freshness", "index", "two_profiles", "shared_profiles",
                                   "released_two", "all_profiles", "released_all", "closed"}
        base = phase_data["baseline"]["live_bytes"]
        for phase in phase_data.values():
            phase["heap_delta_bytes"] = phase["live_bytes"] - base
            phase["peak_delta_bytes"] = phase["peak_bytes"] - base
        result["samples"].append({"initial_compile": initial, "unchanged_check": unchanged,
                                  "changed_rebuild": rebuild, "runtime": runtime, "phases": phase_data})
        if repeat == 0:
            current = cache / "current"
            result["index_bytes"] = (current / "index.bin").stat().st_size
            result["manifest_bytes"] = (current / "manifest.bin").stat().st_size
            result["profiles_bytes"] = sum(p.stat().st_size for p in (current / "profiles").iterdir())
    return result


def report(data):
    lines = ["# Device database scaling measurements", "", data["method"], "",
             f"Environment: {data['environment']['platform']}; {data['environment']['cpu']}; "
             f"{data['environment']['rustc']}. {data['repeats']} samples per case, medians below.", "",
             f"Runtime/compiler source revision: `{data['environment']['source_revision']}`; "
             "the accompanying worktree adds benchmark instrumentation only.", "",
             "All devices are synthetic copies of the W830NB profile: six controls, conditional writes, "
             "readback policies, queries and menus. IDs, names and service UUIDs differ. "
             "Binary sizes include record headers. Live heap excludes the probe's baseline.", "",
             "| Devices | Index KiB | Profile data KiB | Index heap KiB | With two profiles KiB | All loaded KiB | After release KiB |",
             "| ---: | ---: | ---: | ---: | ---: | ---: | ---: |"]
    for case in data["cases"]:
        phase = lambda name, key="heap_delta_bytes": statistics.median(s["phases"][name][key] for s in case["samples"])
        lines.append(f"| {case['devices']} | {case['index_bytes']/1024:.1f} | {case['profiles_bytes']/1024:.1f} | "
                     f"{phase('index')/1024:.1f} | {phase('two_profiles')/1024:.1f} | "
                     f"{phase('all_profiles')/1024:.1f} | {phase('released_all')/1024:.1f} |")
    lines += ["", "| Devices | Initial compile ms | Changed rebuild ms | Unchanged helper ms | Daemon freshness ms | Index open ms | Load two ms |",
              "| ---: | ---: | ---: | ---: | ---: | ---: | ---: |"]
    for case in data["cases"]:
        helper = lambda name: statistics.median(s[name]["wall_ms"] for s in case["samples"])
        phase = lambda name: statistics.median(s["phases"][name]["elapsed_ns"] for s in case["samples"]) / 1e6
        lines.append(f"| {case['devices']} | {helper('initial_compile'):.2f} | {helper('changed_rebuild'):.2f} | "
                     f"{helper('unchanged_check'):.2f} | {phase('freshness'):.2f} | {phase('index'):.2f} | {phase('two_profiles'):.2f} |")
    lines += ["", "| Devices | Compiler peak RSS KiB | Unchanged helper peak RSS KiB | Probe index RSS KiB | With two RSS KiB | All loaded RSS KiB | After release RSS KiB |",
              "| ---: | ---: | ---: | ---: | ---: | ---: | ---: |"]
    for case in data["cases"]:
        rss = lambda name: statistics.median(s["phases"][name]["rss_kib"] for s in case["samples"])
        peak = lambda name: statistics.median(s[name]["peak_rss_kib"] for s in case["samples"])
        lines.append(f"| {case['devices']} | {peak('initial_compile'):.0f} | {peak('unchanged_check'):.0f} | "
                     f"{rss('index'):.0f} | {rss('two_profiles'):.0f} | {rss('all_profiles'):.0f} | {rss('released_all'):.0f} |")
    largest = data["cases"][-1]
    median_phase = lambda name, key="heap_delta_bytes": statistics.median(s["phases"][name][key] for s in largest["samples"])
    index_heap = median_phase("index")
    two_heap = median_phase("two_profiles")
    eager_heap = median_phase("all_profiles")
    lines += ["", f"At {largest['devices']} devices, index plus two profiles retains {two_heap/1024:.1f} KiB "
              f"versus {eager_heap/(1024*1024):.2f} MiB for eager loading ({100*(1-two_heap/eager_heap):.1f}% less live heap). "
              f"The two profiles add {(two_heap-index_heap)/1024:.1f} KiB beyond the index. "
              f"After release, {median_phase('released_all')-index_heap:.0f} bytes of empty weak-cache bookkeeping remain; "
              "closing the store releases that too. Sharing profiles between additional sessions adds no duplicate profile allocations.", "",
              "The memory objective is met by retaining the index plus only needed descriptions. "
              "Initial compilation and full rebuilds remain the expensive path: these timings include validating "
              "and durably publishing every per-device file. Unchanged daemon checks hash sources and outputs "
              "without parsing KDL. The first daemon startup with no usable cache still waits for compilation; "
              "later live rebuilds run on the helper/worker path without blocking GTK.", "",
              "The probe asserts that repeated loads share the same `Rc`, released profiles lose their "
              "strong owners, pruning returns live heap to within 1 KiB of the index-only value, "
              "and closing the store returns it to within 1 KiB of baseline. "
              "Successful benchmark completion includes those checks.", "",
              "Live heap counts requested allocation sizes through a System allocator wrapper, including "
              "collection capacity; it excludes allocator metadata and fragmentation. RSS includes code, "
              "libraries and allocator-retained pages. Releasing objects need not return pages to the OS. "
              "The eager phase runs after the two-profile measurement, so it cannot inflate the earlier RSS.", "",
              "These are loader-subsystem measurements, not total GTK daemon RSS, per-session value caches/transports or hardware Bluetooth latency. "
              "Runtime timings include file I/O and allocator-counter overhead, but not process launch; "
              "they are comparative probe timings, not production latency guarantees. Compiler timings include process launch, "
              "validation, synchronized publication and cleanup. Source creation and release builds are excluded. "
              "Sources are newly written and OS caches are not cleared: these are not cold-disk measurements. "
              "GNU time measures helper peak RSS; `/proc/self/status` measures probe phases. "
              "Timing and RSS vary across machines; raw samples are in the JSON output.", "",
              "Reproduce from the repository root:", "", "```sh",
              "cargo build --release --locked -p blueman-rs-profilec",
              "cargo build --release --locked -p blueman-rs-profile --features database --example profile-memory",
              "python3 tests/profile-scaling.py --report docs/profile-scaling.md | tee target/profile-scaling.json",
              "```", ""]
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--counts", type=int, nargs="+", default=[4, 100, 500, 1000])
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--compiler", type=pathlib.Path, default=ROOT / "target/release/blueman-rs-profilec")
    parser.add_argument("--probe", type=pathlib.Path, default=ROOT / "target/release/examples/profile-memory")
    parser.add_argument("--report", type=pathlib.Path)
    args = parser.parse_args()
    if args.repeats < 1 or any(count < 2 or count > 4096 for count in args.counts):
        parser.error("counts must be 2..4096 and repeats must be positive")
    args.counts = sorted(set(args.counts))
    if not all(path.is_file() for path in [args.compiler, args.probe]) or not shutil.which("/usr/bin/time"):
        parser.error("build both release binaries first; GNU time is required")
    cpu = next((line.split(":", 1)[1].strip() for line in pathlib.Path("/proc/cpuinfo").read_text().splitlines()
                if line.startswith("model name")), platform.machine())
    data = {"method": "Release builds on Linux; synthetic catalogues, two loaded profiles versus an eager-load comparison.",
            "repeats": args.repeats, "environment": {"platform": platform.platform(), "cpu": cpu,
                "rustc": subprocess.check_output(["rustc", "--version"], text=True).strip(),
                "source_revision": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()}, "cases": []}
    with tempfile.TemporaryDirectory(prefix="blueman-rs-scaling-") as temporary:
        for count in args.counts:
            directory = pathlib.Path(temporary) / str(count)
            directory.mkdir()
            data["cases"].append(run_case(directory, count, args.repeats, args.compiler.resolve(), args.probe.resolve()))
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(report(data))
    json.dump(data, sys.stdout, indent=2)
    print()


if __name__ == "__main__":
    main()
