# Seal the Autonomy settings

Accepted, 2026-12-08. Builds on [ADR 0025](0025-autonomy-modes.md), [ADR 0032](0032-user-displays-and-unrestricted-mode.md) and [ADR 0035](0035-one-sqlite-store-for-app-state.md).

The Autonomy Mode, Allow agents on your screens and No restrictions live in the `autonomy` record of the instance's store. Anything running as the user could write that row: an agent's shell with `sqlite3`, a script, a copy of an older database. One write gave the next launch Auto with No restrictions on, and no tool call ever crossed Agent Screen. ADR 0025 accepted that as the trust MCP config files already rest on. No restrictions (ADR 0032) raised the stakes: the row now lifts every block Agent Screen has.

Release builds could also be started with `AGENTSCREEN_DEBUG=1`, which turned on every debug control method, among them `debugAutonomy` and the `autonomy-*` and `input-queue-allow` surfaces of `debugShow`, which stand in for the user's own clicks.

## Seals

`crates/store` gains sealed records. A `Sealer` holds a key the store never sees:

- `seal(domain, payload)` advances the domain's counter, keeps it, and returns `alg | seq | HMAC-SHA256(key, "agent-screen/seal/v1\0" || domain || "\0" || seq || payload)`, 41 bytes. None without a key.
- `check` answers `Good` only for a seal of this sealer's alg, with a MAC that matches in constant time and a seq equal to the domain's counter. A valid MAC at another seq is `Stale`; anything else is `Forged`; a key that can't be read is `NoKey`.
- `retire` advances the counter, so no earlier seal checks again.

The domain is `<instance label>/<key>`: `default/autonomy` for the user's app, `named:<name>/autonomy` for an instance, so the user's app and an instance named `default` never share a seal.

`Store::put_sealed` seals inside the `BEGIN IMMEDIATE` transaction that writes the row, value and seal together. The counter is kept before the row is written, so a crash between them leaves the old row `Stale`: it fails closed. Without a key it writes nothing. `get_sealed` answers `Good(record)`, `Missing`, or `Rejected { why, raw }`; a row with no seal is `Unsealed`. `take_sealed` reads and deletes the row, checks it and retires the domain before it returns, so a record is consumed at most once, even across a crash. `put` and `update` clear a seal: an unsealed write reads `Unsealed`.

## Where the key lives

A release signed by a team (`SecCodeCopySigningInformation` names a team identifier) keeps the key in the user's login keychain: a generic password, service `<bundle id>.seal`, account the instance label, not synchronizable, holding `{"k": <base64 key>, "seq": {<domain>: n}}` (alg 2). The data-protection keychain needs a provisioning profile a Developer ID app doesn't have. Every call runs with keychain interaction off and `kSecUseAuthenticationUIFail`, so Agent Screen never shows a keychain dialog: a call that would need one answers `NoKey`. An item that exists but holds no key, or that this app can't see, is deleted and made anew, which voids every earlier seal.

A debug build, or one no team signed, keeps the key in `seal.key` (`seal-<instance>.key`) in the state folder, mode 0600, rewritten through a temp file and a rename under a `flock` on `<file>.lock` (alg 1). It stops a hand edit of the database, not a process that reads the file, and lets e2e scripts seal the e2e instance's setting as the app does. A debug build makes no Security.framework call; `debugAutonomy` counts them as `keychainCalls`.

The build alone picks the sealer, never an environment variable or the instance's name. The Keychain sealer rejects the file sealer's seals. No key is ever logged or dumped.

## Loading the setting

At launch the app reads the record with `get_sealed`:

- `Good`: the setting as saved.
- `Missing`: the default, Ask.
- `Rejected`: `Setting::unsealed`: Ask, both switches off, YOLO off, keeping only the apps the user added to the Protected Apps, which only ever protect more. Unless the key is missing, the reset is saved sealed at once. When the rejected row granted more than that, Settings' Autonomy pane says so this launch: "reset to Ask after this update" for a row from before seals, "couldn't be verified and were reset to Ask" for a forged or stale row or a missing key.

So the first launch after this change turns Auto, Allow agents on your screens and No restrictions off once: earlier versions wrote no seal, and an unsealed row can't be told from one an agent wrote.

## Debug methods

`crates/model/src/debug_gate.rs` lists every debug method with how far it reaches, and `control/debug.rs` asks it before any other check:

- A release build answers none without `AGENTSCREEN_DEBUG=1`, and with it only the methods that read state, plus `debugCheckForUpdates` for `selfupdate`.
- A debug build answers methods that play the user's consent or input, or move windows, only on an instance beside the user's (`AGENTSCREEN_INSTANCE` or the Dev bundle's `dev`), and those that change the Autonomy Mode, its grants, saved settings or the user's real screen only on `e2e`.

No CLI subcommand writes the setting; `state dump` only reads.

## Agent Screen's own windows

An agent must never answer Agent Screen's own controls, Settings' Turn On included. Direct input on a User Display, `act_on_element` and `place_window` already refuse its windows by pid, in every mode and with No restrictions on. Input Queue clicks and drags on an Agent Display checked a window list that leaves Agent Screen's windows out, so a real click could land on one of its windows covering the target. They now refuse a press or release where one of its windows is on top.

## Considered options

- A key in the data-protection keychain. It needs a provisioning profile and an application identifier entitlement a Developer ID app doesn't carry.
- Sealing every record. Only records that grant agents more need it; the rest stay plain.
- Reading an unsealed row once as it is, then sealing it. An agent that wrote the row before the update would keep its grant.
- A keychain item that asks the user to allow access. A dialog at launch, from a process they didn't start, teaches clicking Allow.

## Consequences

- A release build ignores an Autonomy setting changed outside Agent Screen. A process running as the user can still read the login keychain item only through a keychain dialog, which Agent Screen never shows for it.
- Debug and unsigned builds stay as trusting as before: their key is a file the user's processes can read.
- A locked login keychain at launch reads as no key: the setting is Ask for that launch and nothing is saved until the keychain answers.
- Restoring a backup of the state folder brings back a stale seal: the setting loads as Ask.
