# Device descriptions

Run `blueman-rs-profilec SOURCE_DIRECTORY CACHE_DIRECTORY` to update a compiled
catalogue. Repeat the command with the same cache: unchanged inputs skip KDL
parsing; changed inputs rebuild the complete catalogue. Files are UTF-8, at most
4 MiB each, with at most 4096 source files. Subdirectories are not scanned.

The cache's `current` symlink points to an immutable `generations/gen-...`
directory containing `index.bin`, `profiles/<id>.bin` and `manifest.bin`.
The manifest records SHA-256 source/output fingerprints and compiler revision.
Changes to source contents or filenames, incompatible formats/revisions and
missing or damaged outputs trigger recompilation. Writers hold an OS lock and
publish only after the generation is fully written and synced. Failed builds
leave the previous generation active. Source changes during compilation require
a retry. Each `Store` acquires a shared OS lease on its generation directory.
Helper updates and daemon reload workers remove recognized non-current
generations only when no reader holds a lease. Abandoned staging directories and
temporary publication symlinks are also collected under the writer lock; unknown
files are left alone. Reader exit releases its lease automatically. Cleanup runs
on updates/reload checks, including `SIGHUP`, without a periodic timer. A bare path
does not retain a generation; use `Store` for on-demand reads. Already loaded
session profiles remain valid after their retired files are removed.

The daemon runs the compiler on startup only when the cache is stale. It keeps
the index resident and loads individual profiles as devices need them. Set
`BLUEMAN_RS_PROFILE_SOURCE`, `BLUEMAN_RS_PROFILE_CACHE` or `BLUEMAN_RS_PROFILE_COMPILER`
to override its paths; see the main README for defaults and installation.
Source edits and external `current` publication are monitored automatically;
`SIGHUP` requests a check as well. Compilation runs off the GTK thread and failed
reloads keep the current catalogue. New sessions use the latest generation;
existing sessions retain their old profiles until reconnect (the audio connection
for Edifier, the mouse connection for Logitech). Disable/re-enable the extension
to apply new controls without restarting the daemon. `--inspect` never compiles
or writes the cache.

The language is KDL v2: strings may be quoted, integers accept decimal or hex,
booleans are `#true` / `#false`, and comments use `//` or `/* ... */`. Each file
contains one or more `device` nodes. Unknown nodes/properties, repeated properties
or singleton blocks, extra arguments, nulls, floats and type annotations are
rejected. Numeric fields are range checked without coercing strings.

A device using an existing codec needs only data. This example binds a public
`focus` control to the Edifier decoder's `game` field:

```kdl
device "example-headset" name="Example" plugin="Edifier" backend="edifier-v1" {
    match "f00d0001-0000-4000-8000-000000000001" notify="f00d0002-0000-4000-8000-000000000001" write="f00d0003-0000-4000-8000-000000000001"
    control "focus" label="Focus mode" kind="bool" getter=8 failure="Focus mode was not applied" {
        expected "game"
        write {
            bytes 9
            param
        }
    }
    refresh { query 8; }
    menu { toggle "focus"; }
}
```

Existing codecs define framing and reply decoding. A new framing or decoding
family still needs Rust code. Edifier decoders expose `noise`, `ambient`, `game`,
`prompt`, `address`, `firmware`, `battery`, `sleep`, `idle` and `equalizer` cache
keys. Public control IDs can differ from these keys. Setting literals and packet
sources support scalar booleans, signed 32-bit integers and text; control kinds
accept only booleans and integers. Structured firmware/EQ/details values are
produced by the backend.

## Identity and transport

`device "id"` requires `name`, `plugin` and `backend` properties. IDs and plugin
names contain ASCII letters, digits, `_` or `-`, begin with a letter/digit and
are at most 64 bytes. IDs and selectors must be unique across the catalogue.

| Property | Values / default |
| --- | --- |
| `backend` | `"edifier-v1"`, `"edifier-v2"`, `"hidpp"` |
| `product` | Required u16 product ID for HID++; invalid on Edifier |
| `icon` | Defaults to `"audio-headphones-symbolic"` |
| `query-timeout-ms` | Defaults to 3000; positive, at most 30000 |
| `query-error` | Timeout error text; defaults to `"Device did not answer the status query"` for Edifier, empty for HID++ |

Every device has one `match` node. Edifier uses a service UUID argument and
`notify` / `write` characteristic UUID properties. HID++ uses an uppercase
modalias prefix argument, e.g. `match "USB:V046DPB02A"`. UUIDs must be full
36-character UUIDs. HID++ remains read-only: controls, prepare/refresh queries and
power-off packets are rejected. `hid-features 0x2201 3 ...` sets its getter feature
order; the backend still enforces its getter allowlist.

## Controls and writes

`control "id"` requires `label`, `kind`, `getter` (u8) and `failure` properties.
Its optional `icon` defaults to `"audio-headphones-symbolic"`. Kinds are:

- `kind="bool"`
- `kind="number" min=-3 max=3`
- `kind="choice"` with child nodes `option 1 "Label"` (unique integer values)

Optional `unavailable="Message"` disables a control until its bound cache field
is known. `remember-nonzero=1` remembers the last positive valid value for mute
restoration; its default must be positive and within the control's range.

Each control has one or more `write` blocks, tried in order. A `when=#true` or
`when=4` property restricts a branch to that requested value. An unconditional
branch, if present, must be last. Inside the block, `bytes 0xc1 16` adds literal
bytes and `param` adds one computed byte; their order determines the payload.
The backend wraps the payload in the selected codec's frame.

`param` uses the requested setting by default. `fixed=4` selects a constant;
`cached="ambient" default=0` selects a cached value with a fallback. These source
forms are mutually exclusive. Optional `add=6` shifts a numeric source before
converting it to a byte. Requested ranges and fixed/default values must fit
0–255 after the shift; actual cached values are checked again at runtime.

## Verification and timing

A control's optional `expected "cache-key"` node binds its value and readback
verification to that key; the default is its control ID and requested value.
An individual write can override it with its own `expected` node and add checks
with repeated `also "cache-key"` nodes. All accept the same `fixed` / `cached`
source properties as `param`, plus:

| Property | Meaning / default |
| --- | --- |
| `early-by` | Nonnegative numeric tolerance below the target; 0 |
| `min-actual` | Optional minimum acceptable reported number |
| `unknown-error` | Optional error when a duration is active but unreported |

Verification uses correlated replies, so an old cache entry cannot confirm a
write. `readback` controls timing with properties `delay-ms=150`, `retries=0`,
`retry-ms=500`, `settle-ms=0`. Its repeated `settle "cache-key"` children use the
same check syntax and determine whether settling is necessary before readback.
See [W830NB](edifier-w830nb.kdl) for conditional writes and settling, and
[W820NB](edifier-w820nb.kdl) for timer verification.

## Queries and invalidation

`prepare` and `refresh` blocks contain `query 0xc8` nodes. Each query accepts:

- `missing="cache-key"`: skip if that value is already cached.
- `once=#true`: skip after the first successful query. Mutually exclusive with `missing`.
- `delay-ms=0` and `after-ms=0`: waits before and after querying.
- `optional-timeout=#true`: tolerate the device's configured `query-error` text.

The default policy always reads. `refresh-clear "equalizer" ...` lists cache
fields invalidated by manual refresh; `refresh-retry 0xd7 ...` lists query IDs to
retry. Repeated `invalidate 0xd6 0xd7` nodes invalidate a cached query when a
notification arrives. `power-off 0xce grace-ms=250` specifies the shutdown payload
and expected disconnect grace period.

## Menus and status

One `menu` block contains these nodes in display order. `tooltip` is optional
on all items except `separator`, `mute` and `details`.

| Node | Properties / children |
| --- | --- |
| `separator` | None |
| `toggle "control"` | Boolean control; optional `unknown-tip` |
| `choices "control"` | `option 1 "Label"` children; optional `unknown-tip 4 "cache-key" "Message"` child |
| `stepper "control"` | Numeric control; required `decrease`, `increase`; `unknown="unknown"`; value format below |
| `mute "control"` | Numeric control including zero; required `label`, `icon`, `muted-tip`, `unmuted-tip`; `{restore}` in the muted tip is replaced with the restore value |
| `info "cache-key"` | Required `label`, `icon`; `unknown="unknown"`, `optional=#false`; value format below |
| `details "cache-key"` | Required `loading`, `unavailable` messages |
| `action "Label"` | Required `icon`, `command="refresh"` / `"power-off"` / `"set"`; `set` requires `control` and `value` |

Value formats use `format="signed"` (default), `"fraction"` with required integer
`denominator`, `"version"`, `"frequencies"` or `"timer"`. Control references and
menu action values are validated; power-off actions require a power-off packet.

One optional `status` block contains `choice "control"` for a choice control and
`enabled "cache-key" label="Label"` for a boolean cache field.

The binary format also limits profiles to 64 controls, 16 write branches and
readback retries, 255 bytes per packet and 30 seconds per delay. Other sequences
have a 256-item limit; the index supports up to 4096 devices. See the main README
for record sizes and format versioning.
