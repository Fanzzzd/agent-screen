# Third-party notices

The background input recipe in `apps/macos/native/SkyLight.m` and `apps/macos/src/mac/input.rs` is ported from [trycua/cua](https://github.com/trycua/cua), used under the MIT License:

> MIT License
>
> Copyright (c) 2025 Cua AI, Inc.
>
> Permission is hereby granted, free of charge, to any person obtaining a copy
> of this software and associated documentation files (the "Software"), to deal
> in the Software without restriction, including without limitation the rights
> to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
> copies of the Software, and to permit persons to whom the Software is
> furnished to do so, subject to the following conditions:
>
> The above copyright notice and this permission notice shall be included in all
> copies or substantial portions of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
> IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
> FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
> AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
> LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
> OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
> SOFTWARE.

The app bundles `scrcpy-server` v5.0.1 from [Genymobile/scrcpy](https://github.com/Genymobile/scrcpy) unmodified, as `Contents/Resources/scrcpy-server` alongside the full Apache 2.0 license text (`Contents/Resources/scrcpy-LICENSE.txt`), and pushes it to connected Android phones to stream their screens and take their input. `crates/model/src/scrcpy.rs` follows its client's wire protocol. scrcpy is used under the Apache License, Version 2.0:

> Copyright (C) 2018 Genymobile
> Copyright (C) 2018-2026 Romain Vimont
>
> Licensed under the Apache License, Version 2.0 (the "License");
> you may not use this file except in compliance with the License.
> You may obtain a copy of the License at
>
>     http://www.apache.org/licenses/LICENSE-2.0
>
> Unless required by applicable law or agreed to in writing, software
> distributed under the License is distributed on an "AS IS" BASIS,
> WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
> See the License for the specific language governing permissions and
> limitations under the License.

The app bundles `adb` from Android SDK Platform-Tools r37.0.0 (`Contents/MacOS/adb`) alongside its full third-party notice file (`Contents/Resources/adb-NOTICE.txt`), so Android devices work over USB and wireless ADB without installing `android-platform-tools` separately. AOSP `adb` is licensed under the Apache License, Version 2.0 (with bundled third-party library notices in `adb-NOTICE.txt`).

TLS trust anchors from webpki-roots 1.0.12 use CDLA-Permissive-2.0. The app includes the agreement in `Contents/Resources/webpki-roots-LICENSE.txt`.

The app links [`idevice`](https://github.com/jkcoxson/idevice) for USB discovery, Developer Disk Image mounting, CoreDevice screen capture and HID input (`apps/macos/src/phone/ios_usb/` and `apps/macos/src/phone/ios_cd/`). `idevice` is used under the MIT License:

> MIT License
>
> Copyright (c) 2024 Jackson Coxson
>
> Permission is hereby granted, free of charge, to any person obtaining a copy
> of this software and associated documentation files (the "Software"), to deal
> in the Software without restriction, including without limitation the rights
> to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
> copies of the Software, and to permit persons to whom the Software is
> furnished to do so, subject to the following conditions:
>
> The above copyright notice and this permission notice shall be included in all
> copies or substantial portions of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
> IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
> FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
> AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
> LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
> OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
> SOFTWARE.

The app links [SQLite](https://sqlite.org), compiled from the amalgamation that [`libsqlite3-sys`](https://github.com/rusqlite/rusqlite) bundles, through [`rusqlite`](https://github.com/rusqlite/rusqlite), to keep its saved state (`crates/store`). SQLite is in the public domain:

> The author disclaims copyright to this source code. In place of a legal notice, here is a blessing:
>
> May you do good and not evil.
> May you find forgiveness for yourself and forgive others.
> May you share freely, never taking more than you give.

`rusqlite` and `libsqlite3-sys` are used under the MIT License:

> Copyright (c) 2014 The rusqlite developers
>
> Permission is hereby granted, free of charge, to any person obtaining a copy
> of this software and associated documentation files (the "Software"), to deal
> in the Software without restriction, including without limitation the rights
> to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
> copies of the Software, and to permit persons to whom the Software is
> furnished to do so, subject to the following conditions:
>
> The above copyright notice and this permission notice shall be included in
> all copies or substantial portions of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
> IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
> FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
> AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
> LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
> OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
> THE SOFTWARE.

For iPhones and iPads on iOS 27 and later, the app can mount the Developer Disk Image from [doronz88/DeveloperDiskImage](https://github.com/doronz88/DeveloperDiskImage), pinned to commit `a1020f81b6429f5ce40408cbe21c690512b613b5` (build `27B52`, the `Xcode_iOS_DDI_Cryptex` set of five files). The app neither bundles nor hosts these files. It reuses a compatible local Xcode image (build `27B52` or later) when one is installed, and otherwise downloads them on first use from GitHub (`raw.githubusercontent.com`) or its jsDelivr mirror into `~/Library/Application Support/Agent Screen/ddi/27B52/`. Each file is checked against a SHA-384 pinned in `crates/model/src/ios_coredevice/ddi.rs` before use, and a file that doesn't match is discarded. On each mount, the image is personalized for the connected device through Apple's signing service (`gs.apple.com`), which receives the device's chip identifiers (including its unique ECID) and a one-time nonce. The images are Apple's software, distributed to developers under Apple's own terms.
