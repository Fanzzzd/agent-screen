# ADR 0037: iOS 27+ CoreDevice Control and Unified Phone Driver Seams

Status: Accepted (Phases 1–3 implemented; Phase 4 clean-customer verification pending)

## Context

ADR 0033 introduced connected phone screens across four backends (`Android`, `IosUsb`, `IphoneMirroring`, `IosSimulator`). Two problems emerged as physical USB iPhone support grew:

1. **First-time user friction and WDA latency:** Controlling a physical USB iPhone through WebDriverAgent required Xcode, Apple signing, and an on-device XCTest runner, while `XCTest` event synthesis (`XCSynthesizedEventRecord`) is atomic and cannot stream real-time `pointerDown` -> `pointerMove` -> `pointerUp` gestures.
2. **Backend fragmentation:** Capability checks, setup flows, streaming tiers, and `PhonePlatform` matches spread across `viewer.rs`, `shell.rs`, `stream.rs`, and `phone/mod.rs`, producing real drift bugs (for example, `PhoneKey::supported_on` disagreeing with `ios_usb.rs`).

## Decision

1. **Unified CoreDevice video + HID on iOS 27+ (`PhoneRoute::IosCoreDevice`):**
   - For USB iPhones running iOS/iPadOS 27 or later, Agent Screen uses Apple's CoreDevice services over stock macOS `/var/run/usbmuxd` and a pure-Rust userspace `CoreDeviceProxy` + `jktcp` tunnel (`mss = 1440`, zero `sudo`, zero Xcode, zero Camera TCC prompt).
   - Video uses `com.apple.coredevice.displayservice` plaintext RTP/HEVC with RTCP feedback (`frame_ack`, 50 ms `RCTL`, 1 s liveness, PLI/FIR), decoded by macOS `VideoToolbox` (`CMVideoFormatDescriptionCreateFromHEVCParameterSets`) directly into GPU `420f` `IOSurface` frames. CoreMediaIO is not used on `IosCoreDevice`.
   - Input uses `com.apple.coredevice.hid.universalhidservice` (`mainTouchscreen` 5-contact reports + `mainKeyboard`), `com.apple.coredevice.hid.indigo` (hardware buttons on Consumer page `0x0C`), and `com.apple.coredevice.pasteboardservice` + Cmd+V (restoring the phone pasteboard afterward; note that Universal Clipboard propagates phone pasteboard writes on devices sharing an Apple ID with Handoff enabled).
   - Standalone screenshots use `com.apple.coredevice.screencaptureservice` without taking the streaming lease.
   - The `27B52` Cryptex1 Developer Disk Image is never bundled or hosted by Agent Screen. It is reused from local Xcode 27+ when present, or downloaded on demand from pinned `doronz88/DeveloperDiskImage` commit `a1020f81` (SHA-384 verified), personalized via Apple's TSS (`gs.apple.com`), and mounted via `cryptexd` (unmounting any legacy `mobile_image_mounter` `/System/Developer` image or older cryptex first, guarded against remount loops, then opening a fresh tunnel for RSD discovery).
2. **Strict WebDriverAgent bypass on iOS 27+:**
   - Once Lockdown reports `ProductVersion` major `>= 27`, the route is fixed to `PhoneRoute::IosCoreDevice` for that plug-in. Agent Screen never probes, starts, or falls back to WDA on that route (enforced by a `WdaTarget` type built only from `IosWda` and `IosWdaEndpoint`).
   - On clean Macs without Xcode, iOS 18–26 personal iPhones use `IphoneMirroring`; iOS 17–26 USB phones with full Xcode keep the existing WDA flow.
3. **Element tree on iOS 27+ deferred behind its own spike:**
   - Initial `IosCoreDevice` delivery sets `PhoneCaps.element_tree = false` and returns `PhoneError::Unsupported` from `ui_tree()`. `axAuditDaemon` over RSD will ship in Phase 5 only if its live spike meets latency and completeness budgets.
4. **Three deep seams across all phone backends:**
   - `PhoneRoute` on `PhoneInfo` + `crates/model/src/phone_caps.rs` computing key/input capabilities from each backend's actual key map.
   - `PhoneDriver` + `phone::hub` owning discovery, capabilities, setup, capture, actions, live input, release, disconnect, and `debugPhones` assembly.
   - `StreamTransport` + `TierPolicy` under `phone/stream/` and data-driven `SetupPlan` under `phone/setup.rs`, eliminating `PhonePlatform` capability/setup branches in `ui/` and `phone/stream/`.

## Consequences

- Phase 1 hardware verification on iPhone 15 Pro Max (`iOS 27.2`) measured 245.7 ms first frame, 59.13 FPS median, 0 VideoToolbox decode errors across 1,740 frames, 0.046 ms p50 HID send, 15.0 ms p50 engaged drag latency, and 2.17% of one CPU core.
- ADR 0033's backend table gains a CoreDevice row, its `Phones::shown` rule reads `available` rather than assuming WDA, and its `ios-mirror:` prefix matches the code.
