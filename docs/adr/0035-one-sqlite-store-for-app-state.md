# One SQLite store for the app's state

Accepted, 2026-12-08. Builds on [ADR 0021](0021-mcp-pipe-into-the-app.md), [ADR 0025](0025-autonomy-modes.md) and [ADR 0009](0009-colorsync-registry-reclaim.md).

The app kept its state in about fifteen JSON files in the state folder, each with its own path rule, its own error handling, and for the shared ones a `flock` on a `.lock` sibling (`with_shared` in `mac/display.rs`, a copy in `mac/colorsync.rs`). Some wrote in place, some through a temp file and a rename, none with fsync. A torn write lost the setting with no trace, and every new record meant another file, another path helper and another place to get locking wrong.

## The store

`crates/store` keeps the state in two SQLite databases in the state folder:

- `state.sqlite3` for the user's app and `state-<instance>.sqlite3` for a named instance, as `control.sock` and `control-<instance>.sock`: this instance's records. An instance named `default` is not the user's app and gets `state-default.sqlite3`. The e2e instance never writes the user's.
- `machine.sqlite3`: what every instance shares because WindowServer and ColorSync keep it for the whole Mac: `arrangements` and `identities`.

Each holds one table, `record (key TEXT PRIMARY KEY, value TEXT NOT NULL, seal BLOB, updated_ms INTEGER NOT NULL) WITHOUT ROWID`, at `PRAGMA user_version = 1`. `seal` holds the seal of a sealed record (ADR 0036), today only `autonomy`, and is NULL for every other record. The state folder, when the store makes it, gets mode 0700. Each database is made with mode 0600, and one found readable by others, with its `-wal` and `-shm`, is set back to 0600 when opened. They run in WAL mode with `synchronous=FULL`. Opening waits 200 ms at a time for another process's lock and gives up after 2 s in all; once open, a write waits up to 5 s.

The interface is a concrete `Store` and a `Record` trait. A record type names its key and scope and how it turns into text and back. `get` returns None for a missing or unreadable record, `put` replaces it, and `update` runs a pure closure on the record under `BEGIN IMMEDIATE`, so the write lock holds from the read to the write across processes, as the `.lock` files did. A closure that uses the store panics in a debug build. `update_later` queues an `update` on the store's own thread, which runs them in order, and `settle` waits for the queue: the main thread uses it for the instance's `serials`, kept in memory since only its instance writes it, and the display worker for a new display's entry in the machine's `identities`, since a write may wait seconds for another process's lock or a stalled disk. Reclaim settles the queue, takes `machine.sqlite3.identities.lock` exclusively, which each identity not written yet holds shared from before its display comes online (`hold_identity`, `update_later_holding`, ADR 0009), and reads `identities` with `get_shared`, which refuses a database living in memory. There is no trait over `Store`: tests use a temp folder or `Store::open_in_memory`.

The store never fails its caller. `get` is None, `put` is false and `update` runs on the default and drops its write, as `with_shared` did when it couldn't read.

`apps/macos/src/state.rs` holds the app's one `Store`, opened on first use for the current instance. Panic hooks never use it, since a panic may come while a thread holds its lock.

## Migration

The first time a database is made, inside the transaction that sets `user_version` to 1, every legacy file of its scope is copied verbatim into its key with `INSERT OR IGNORE`, without decoding, so the record types read the old text as they read the files:

| Key | Scope | File |
| --- | --- | --- |
| `autonomy` | instance | `autonomy-<i>.json` |
| `transit` | instance | `transit-<i>.json` |
| `reports` | instance | `reports-<i>.json` |
| `update-channel` | instance | `update-channel-<i>.json` |
| `update-told` | instance | `update-<i>.json` |
| `dismissed-phones` | instance | `dismissed-phones-<i>.json` |
| `desktop-picture` | instance | `desktop-picture-<i>.txt` |
| `serials` | instance | `serials-<i>.json`, `serials.json` for the user's app |
| `bad-units` | instance | `bad-units-<i>.json`, `bad-units.json` |
| `mirrors` | instance | `mirrors-<i>.json`, `mirrors.json` |
| `ledger` | instance | `ledger-<i>.json`, `ledger.json` |
| `arrangements` | machine | `arrangements.json` |
| `identities` | machine | `identities.json` |

`<i>` is the instance, `default` for the user's app. Those `-default` files were the user's app's, so an instance named `default`, in any case since macOS folders ignore it, imports only the files with its name that the user's app never used, such as `ledger-default.json`. The files stay on disk, untouched, so a downgraded app finds its state, and the store never reads them again. The version is read again after the write lock is taken, so two processes opening a new database import once. A database at a higher version is used as it is: later versions only add to the schema.

The ledger record adds `savedMs`, the time it was written, which replaces the file's modification time for dropping a ledger from before the Mac booted. The bare list of `ledger.json` is the one file not imported verbatim: it is kept as `{"savedMs": <the file's modification time>, "displays": <list>}`, so a ledger written before the Mac booted is still dropped on the first launch after an upgrade.

`autonomy` grants agents permissions, so it is imported only into a database made for the first time. A database made again after corruption, or kept in memory beside a file that exists, never takes it from `autonomy-<i>.json`: that file may hold a mode, `unrestricted` or `allowUserDisplays` the user turned off since. With no record the setting reads as Ask with every block on. A `*.corrupt-<unix>` copy or marker beside the database marks that one existed, so the next launch doesn't import it either.

## Corruption

Every ordinary open holds a shared `flock` on `<name>.recover.lock`, so openers never wait for each other, and none opens the file or makes its `-wal` and `-shm` again while a process sets it aside. When SQLite says a database is not one or is damaged, or `PRAGMA quick_check` fails, the process drops its shared lock, takes the exclusive one (waiting up to 5 s) and opens the database again. When another process made it anew meanwhile, it uses that database and touches no file. Otherwise it writes the marker `<name>.corrupt-<unix>.marker`, renames the `-wal`, `-shm` and the file to `*.corrupt-<unix>`, in that order, and makes the database again from the legacy files, without `autonomy`. The marker goes once the file is set aside, and stays when the file can't be renamed and is deleted. Earlier copies go only after the new database opens, so a recovery that fails midway still leaves a mark. Any other failure, such as permissions or a lock held past the deadline, leaves the file alone. When neither works, the scope lives in memory for this launch, with the legacy files imported (without `autonomy` when a database file exists), and reports `Health::Volatile`.

Stop takes effect in memory before it is saved: the Autonomy Mode is published to every thread first, and the save runs off the main thread, which waits for it at most 100 ms. Reads use their own connection, and in WAL a reader never waits for a writer, so a read after Stop never waits behind that save. The app waits for such a save when it quits, and saves the latest setting again when the save failed.

`AgentScreen state dump [--instance <name>]` prints every record and each database's health as JSON. `--instance default` reads the instance named `default`, as `AGENTSCREEN_INSTANCE=default` names it; without `--instance` it reads the user's app. It opens the databases read-only and never makes or migrates one.

## What stays a file

- `connect-policy.json`: it is written from a panic hook, and `with_policy`'s `flock` with `LOCK_NB` is the only `flock` on a state file outside `crates/store`, which locks `seal.key`'s `.lock`, `<name>.recover.lock`, and `machine.sqlite3.identities.lock` with its `identities-turn.lock`, which order ColorSync reclaim against new displays (ADR 0009) where SQLite's write lock can't: an identity is held before its display exists.
- `park-side-<i>.json`: AeroSpace's closet reads it. `park_side::save` now writes it through a temp file and a rename.
- `crash-*.json`, `running-*.json`, `web-*.json`, `iproxy-*.pids`, `control-*.sock`, AeroSpace's claims, `NSUserDefaults`, `Browser Profiles/`, `Display Pictures/` and `Wallpapers*/`: other processes read them, a panic hook writes them, or they are not records.
- `seal.key` (`seal-<instance>.key`) and its `.lock`, in debug and unsigned builds (ADR 0036): the key must stay out of the database it seals.

## Consequences

- A record is a type with a key; adding one is a `Record` impl, with no path helper or lock.
- Writes are durable and atomic, and the shared records keep their cross-process write lock in SQLite. The one `.lock` pair left beside them, `machine.sqlite3.identities.lock` and its turn, orders ColorSync reclaim, not writes.
- `crates/model` stays free of SQLite: the record impls for its types live in `crates/store`.
- The app links SQLite, bundled through `rusqlite` and built with the app's `MACOSX_DEPLOYMENT_TARGET`.
- E2e scripts that wrote an instance's JSON file to set up a test write the e2e instance's store instead.
