# Third-party notices

The [Source-Available Community License](LICENSE.md) governs the original Project material expressly released under it. Third-party software, documentation and game files remain subject to their own licenses, permissions and copyright notices. This file does not grant additional rights in those materials.

The project is an independent, unofficial Rust server reimplementation compatible with Project Zomboid. It is not affiliated with or endorsed by The Indie Stone. Project Zomboid and its original content belong to their respective rights holders. No trademark rights are granted by this project.

## 1. Project Zomboid game files

Rights holders: The Indie Stone and the respective owners of any third-party content incorporated into Project Zomboid. Preserve the original file-specific copyright and attribution notices where available.

Applicable terms:

- [Project Zomboid Terms and Conditions](https://projectzomboid.com/blog/support/terms-conditions/), in particular section 2.1.
- [Project Zomboid Modding Policy](https://projectzomboid.com/blog/modding-policy/), to the extent applicable.
- Any additional file-specific third-party notices or permissions.

The original game files are **not licensed under this project's source-available license**. They are not made open source merely by appearing in a public repository or release. Their use and redistribution remain subject to the applicable original rights and permissions.

Under the conditions described in section 2.1, redistribution must not make Project Zomboid itself available to play or download without legitimate acquisition, nor be for cheating, unauthorized hacking, exploits, griefing or malicious or illegal purposes. The Maintainer's written correspondence with The Indie Stone confirms that the game must not be made playable without purchasing it; it is not a blanket license to all third-party content or to commercial distribution.

### Bundled game data

The following groups contain 20,906 unmodified files from the Project Zomboid
42.23.0 client. The path after `assets/` is relative to the original `media/`
directory. The same files accompany the server downloads. See the [complete
path and SHA-256 inventory](notices/game-files.sha256). Original attribution
and terms continue to apply to these files, including content compiled into
the executable. Players need their own copy of the game.

| Group | Files | Use |
|---|---:|---|
| `assets/basement_access` | 107 | Basement access data |
| `assets/binmap` | 268 | Map data |
| `assets/clothing` | 1,797 | Outfits and clothing definitions |
| `assets/fileGuidTable.xml` | 1 | File identifiers |
| `assets/hairStyles` | 2 | Character appearance |
| `assets/lua` | 564 | Game data, presets, scripts and translations |
| `assets/maps` | 17,145 | World cells, map data, images and spawn regions |
| `assets/profanity` | 10 | Language filters |
| `assets/radio` | 1 | Radio data |
| `assets/scripts` | 1,004 | Items, recipes, characters, vehicles and other definitions |
| `assets/tile_definitions` | 7 | Map tile definitions |

## 2. Libraries and build dependencies

The table covers the external packages resolved by `Cargo.lock` for this
release. The platform columns include normal and build dependencies of
`nec-server` on x86-64 Windows MSVC and Linux GNU. A lockfile entry alone
does not mean its code is in either binary. The registry links identify
the exact upstream source. See [the full notices](notices/dependencies.txt)
for copyright credits and license terms, including Unicode data terms.

* [Lua 5.1.5 and SQLite 3.54.1](notices/native.txt) are compiled from the
  bundled C sources in `lua-src` and `libsqlite3-sys` respectively.
* [Rust standard library notices](notices/rust-stdlib.html) are from Rust 1.90.0.
* `clipper2-rust` is a port of Angus Johnson’s Clipper2, under the Boost Software License.
* `mlua-sys` and `rsqlite-vfs` use the notices from their respective upstream
  projects `mlua` and `sqlite-wasm-rs`. The latter is outside both release graphs.

| Package | In build graph | Declared license | Upstream |
|---|---|---|---|
| [adler2 2.0.1](https://crates.io/crates/adler2/2.0.1) | Windows, Linux | 0BSD OR MIT OR Apache-2.0 | https://github.com/oyvindln/adler2 |
| [android_system_properties 0.1.6](https://crates.io/crates/android_system_properties/0.1.6) | Other / lock only | MIT OR Apache-2.0 | https://github.com/nical/android_system_properties |
| [argon2 0.5.3](https://crates.io/crates/argon2/0.5.3) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/RustCrypto/password-hashes/tree/master/argon2 |
| [autocfg 1.5.1](https://crates.io/crates/autocfg/1.5.1) | Windows, Linux | Apache-2.0 OR MIT | https://github.com/cuviper/autocfg |
| [base64 0.22.1](https://crates.io/crates/base64/0.22.1) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/marshallpierce/rust-base64 |
| [base64ct 1.8.3](https://crates.io/crates/base64ct/1.8.3) | Windows, Linux | Apache-2.0 OR MIT | https://github.com/RustCrypto/formats |
| [bcrypt 0.17.1](https://crates.io/crates/bcrypt/0.17.1) | Windows, Linux | MIT | https://github.com/Keats/rust-bcrypt |
| [bitflags 2.13.2](https://crates.io/crates/bitflags/2.13.2) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/bitflags/bitflags |
| [blake2 0.10.6](https://crates.io/crates/blake2/0.10.6) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/RustCrypto/hashes |
| [block-buffer 0.10.4](https://crates.io/crates/block-buffer/0.10.4) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/RustCrypto/utils |
| [blowfish 0.9.1](https://crates.io/crates/blowfish/0.9.1) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/RustCrypto/block-ciphers |
| [bstr 1.14.0](https://crates.io/crates/bstr/1.14.0) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/BurntSushi/bstr |
| [bumpalo 3.20.4](https://crates.io/crates/bumpalo/3.20.4) | Other / lock only | MIT OR Apache-2.0 | https://github.com/fitzgen/bumpalo |
| [byteorder 1.5.0](https://crates.io/crates/byteorder/1.5.0) | Windows, Linux | Unlicense OR MIT | https://github.com/BurntSushi/byteorder |
| [cc 1.11.2](https://crates.io/crates/cc/1.11.2) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/rust-lang/cc-rs |
| [cfg-if 1.0.5](https://crates.io/crates/cfg-if/1.0.5) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/rust-lang/cfg-if |
| [chrono 0.4.45](https://crates.io/crates/chrono/0.4.45) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/chronotope/chrono |
| [cipher 0.4.4](https://crates.io/crates/cipher/0.4.4) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/RustCrypto/traits |
| [clipper2-rust 1.3.0](https://crates.io/crates/clipper2-rust/1.3.0) | Windows, Linux | BSL-1.0 | https://github.com/larsbrubaker/clipper2-rust |
| [core-foundation-sys 0.8.7](https://crates.io/crates/core-foundation-sys/0.8.7) | Other / lock only | MIT OR Apache-2.0 | https://github.com/servo/core-foundation-rs |
| [cpufeatures 0.2.17](https://crates.io/crates/cpufeatures/0.2.17) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/RustCrypto/utils |
| [crc32fast 1.5.6](https://crates.io/crates/crc32fast/1.5.6) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/srijs/rust-crc32fast |
| [crossbeam-deque 0.8.8](https://crates.io/crates/crossbeam-deque/0.8.8) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/crossbeam-rs/crossbeam |
| [crossbeam-epoch 0.9.21](https://crates.io/crates/crossbeam-epoch/0.9.21) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/crossbeam-rs/crossbeam |
| [crossbeam-utils 0.8.23](https://crates.io/crates/crossbeam-utils/0.8.23) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/crossbeam-rs/crossbeam |
| [crypto-common 0.1.7](https://crates.io/crates/crypto-common/0.1.7) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/RustCrypto/traits |
| [digest 0.10.7](https://crates.io/crates/digest/0.10.7) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/RustCrypto/traits |
| [either 1.19.0](https://crates.io/crates/either/1.19.0) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/rayon-rs/either |
| [fallible-iterator 0.3.0](https://crates.io/crates/fallible-iterator/0.3.0) | Windows, Linux | MIT/Apache-2.0 | https://github.com/sfackler/rust-fallible-iterator |
| [fallible-streaming-iterator 0.1.9](https://crates.io/crates/fallible-streaming-iterator/0.1.9) | Windows, Linux | MIT/Apache-2.0 | https://github.com/sfackler/fallible-streaming-iterator |
| [fdeflate 0.3.7](https://crates.io/crates/fdeflate/0.3.7) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/image-rs/fdeflate |
| [find-msvc-tools 0.1.15](https://crates.io/crates/find-msvc-tools/0.1.15) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/rust-lang/cc-rs |
| [flate2 1.1.11](https://crates.io/crates/flate2/1.1.11) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/rust-lang/flate2-rs |
| [foldhash 0.2.0](https://crates.io/crates/foldhash/0.2.0) | Windows, Linux | Zlib | https://github.com/orlp/foldhash |
| [futures-core 0.3.34](https://crates.io/crates/futures-core/0.3.34) | Other / lock only | MIT OR Apache-2.0 | https://github.com/rust-lang/futures-rs |
| [futures-task 0.3.34](https://crates.io/crates/futures-task/0.3.34) | Other / lock only | MIT OR Apache-2.0 | https://github.com/rust-lang/futures-rs |
| [futures-util 0.3.34](https://crates.io/crates/futures-util/0.3.34) | Other / lock only | MIT OR Apache-2.0 | https://github.com/rust-lang/futures-rs |
| [generic-array 0.14.7](https://crates.io/crates/generic-array/0.14.7) | Windows, Linux | MIT | https://github.com/fizyk20/generic-array.git |
| [getrandom 0.2.17](https://crates.io/crates/getrandom/0.2.17) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/rust-random/getrandom |
| [getrandom 0.3.4](https://crates.io/crates/getrandom/0.3.4) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/rust-random/getrandom |
| [hashbrown 0.17.1](https://crates.io/crates/hashbrown/0.17.1) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/rust-lang/hashbrown |
| [hashlink 0.12.2](https://crates.io/crates/hashlink/0.12.2) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/djc/hashlink |
| [iana-time-zone 0.1.65](https://crates.io/crates/iana-time-zone/0.1.65) | Linux | MIT OR Apache-2.0 | https://github.com/strawlab/iana-time-zone |
| [iana-time-zone-haiku 0.1.2](https://crates.io/crates/iana-time-zone-haiku/0.1.2) | Other / lock only | MIT OR Apache-2.0 | https://github.com/strawlab/iana-time-zone |
| [inout 0.1.4](https://crates.io/crates/inout/0.1.4) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/RustCrypto/utils |
| [itoa 1.0.19](https://crates.io/crates/itoa/1.0.19) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/dtolnay/itoa |
| [js-sys 0.3.107](https://crates.io/crates/js-sys/0.3.107) | Other / lock only | MIT OR Apache-2.0 | https://github.com/wasm-bindgen/wasm-bindgen/tree/master/crates/js-sys |
| [libc 0.2.191](https://crates.io/crates/libc/0.2.191) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/rust-lang/libc |
| [libsqlite3-sys 0.40.0](https://crates.io/crates/libsqlite3-sys/0.40.0) | Windows, Linux | MIT | https://github.com/rusqlite/rusqlite |
| [lock_api 0.4.14](https://crates.io/crates/lock_api/0.4.14) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/Amanieu/parking_lot |
| [log 0.4.35](https://crates.io/crates/log/0.4.35) | Other / lock only | MIT OR Apache-2.0 | https://github.com/rust-lang/log |
| [lua-src 550.0.0](https://crates.io/crates/lua-src/550.0.0) | Windows, Linux | MIT | https://github.com/mlua-rs/lua-src-rs |
| [luajit-src 210.6.6+707c12b](https://crates.io/crates/luajit-src/210.6.6+707c12b) | Windows, Linux | MIT | https://github.com/mlua-rs/luajit-src-rs |
| [md-5 0.10.6](https://crates.io/crates/md-5/0.10.6) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/RustCrypto/hashes |
| [memchr 2.8.3](https://crates.io/crates/memchr/2.8.3) | Windows, Linux | Unlicense OR MIT | https://github.com/BurntSushi/memchr |
| [miniz_oxide 0.8.9](https://crates.io/crates/miniz_oxide/0.8.9) | Windows, Linux | MIT OR Zlib OR Apache-2.0 | https://github.com/Frommi/miniz_oxide/tree/master/miniz_oxide |
| [miniz_oxide 0.9.1](https://crates.io/crates/miniz_oxide/0.9.1) | Windows, Linux | MIT OR Zlib OR Apache-2.0 | https://github.com/Frommi/miniz_oxide/tree/master/miniz_oxide |
| [mlua 0.11.6](https://crates.io/crates/mlua/0.11.6) | Windows, Linux | MIT | https://github.com/mlua-rs/mlua |
| [mlua-sys 0.10.0](https://crates.io/crates/mlua-sys/0.10.0) | Windows, Linux | MIT | https://github.com/mlua-rs/mlua |
| [num-traits 0.2.19](https://crates.io/crates/num-traits/0.2.19) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/rust-num/num-traits |
| [parking_lot 0.12.5](https://crates.io/crates/parking_lot/0.12.5) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/Amanieu/parking_lot |
| [parking_lot_core 0.9.12](https://crates.io/crates/parking_lot_core/0.9.12) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/Amanieu/parking_lot |
| [password-hash 0.5.0](https://crates.io/crates/password-hash/0.5.0) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/RustCrypto/traits/tree/master/password-hash |
| [pin-project-lite 0.2.18](https://crates.io/crates/pin-project-lite/0.2.18) | Other / lock only | Apache-2.0 OR MIT | https://github.com/taiki-e/pin-project-lite |
| [pkg-config 0.3.34](https://crates.io/crates/pkg-config/0.3.34) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/rust-lang/pkg-config-rs |
| [png 0.18.1](https://crates.io/crates/png/0.18.1) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/image-rs/image-png |
| [proc-macro2 1.0.107](https://crates.io/crates/proc-macro2/1.0.107) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/dtolnay/proc-macro2 |
| [quote 1.0.47](https://crates.io/crates/quote/1.0.47) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/dtolnay/quote |
| [r-efi 5.3.0](https://crates.io/crates/r-efi/5.3.0) | Other / lock only | MIT OR Apache-2.0 OR LGPL-2.1-or-later | https://github.com/r-efi/r-efi |
| [rand_core 0.6.4](https://crates.io/crates/rand_core/0.6.4) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/rust-random/rand |
| [rayon 1.12.0](https://crates.io/crates/rayon/1.12.0) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/rayon-rs/rayon |
| [rayon-core 1.13.0](https://crates.io/crates/rayon-core/1.13.0) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/rayon-rs/rayon |
| [redox_syscall 0.5.18](https://crates.io/crates/redox_syscall/0.5.18) | Other / lock only | MIT | https://gitlab.redox-os.org/redox-os/syscall |
| [roxmltree 0.21.2](https://crates.io/crates/roxmltree/0.21.2) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/RazrFalcon/roxmltree |
| [rsqlite-vfs 0.2.0](https://crates.io/crates/rsqlite-vfs/0.2.0) | Other / lock only | MIT | https://github.com/Spxg/sqlite-wasm-rs |
| [rusqlite 0.43.0](https://crates.io/crates/rusqlite/0.43.0) | Windows, Linux | MIT | https://github.com/rusqlite/rusqlite |
| [rustc-hash 2.1.3](https://crates.io/crates/rustc-hash/2.1.3) | Windows, Linux | Apache-2.0 OR MIT | https://github.com/rust-lang/rustc-hash |
| [rustversion 1.0.23](https://crates.io/crates/rustversion/1.0.23) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/dtolnay/rustversion |
| [scopeguard 1.2.0](https://crates.io/crates/scopeguard/1.2.0) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/bluss/scopeguard |
| [serde 1.0.229](https://crates.io/crates/serde/1.0.229) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/serde-rs/serde |
| [serde_core 1.0.229](https://crates.io/crates/serde_core/1.0.229) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/serde-rs/serde |
| [serde_derive 1.0.229](https://crates.io/crates/serde_derive/1.0.229) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/serde-rs/serde |
| [serde_json 1.0.154](https://crates.io/crates/serde_json/1.0.154) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/serde-rs/json |
| [shlex 2.0.1](https://crates.io/crates/shlex/2.0.1) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/comex/rust-shlex |
| [simd-adler32 0.3.10](https://crates.io/crates/simd-adler32/0.3.10) | Windows, Linux | MIT | https://github.com/mcountryman/simd-adler32 |
| [slab 0.4.12](https://crates.io/crates/slab/0.4.12) | Other / lock only | MIT | https://github.com/tokio-rs/slab |
| [smallvec 1.16.6](https://crates.io/crates/smallvec/1.16.6) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/smallvec/smallvec |
| [socket2 0.6.7](https://crates.io/crates/socket2/0.6.7) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/rust-lang/socket2 |
| [sqlite-wasm-rs 0.6.3](https://crates.io/crates/sqlite-wasm-rs/0.6.3) | Other / lock only | MIT | https://github.com/Spxg/sqlite-wasm-rs |
| [subtle 2.6.1](https://crates.io/crates/subtle/2.6.1) | Windows, Linux | BSD-3-Clause | https://github.com/dalek-cryptography/subtle |
| [syn 2.0.119](https://crates.io/crates/syn/2.0.119) | Other / lock only | MIT OR Apache-2.0 | https://github.com/dtolnay/syn |
| [syn 3.0.10](https://crates.io/crates/syn/3.0.10) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/dtolnay/syn |
| [thiserror 2.0.21](https://crates.io/crates/thiserror/2.0.21) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/dtolnay/thiserror |
| [thiserror-impl 2.0.21](https://crates.io/crates/thiserror-impl/2.0.21) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/dtolnay/thiserror |
| [typenum 1.20.1](https://crates.io/crates/typenum/1.20.1) | Windows, Linux | MIT OR Apache-2.0 | https://github.com/paholg/typenum |
| [unicode-ident 1.0.27](https://crates.io/crates/unicode-ident/1.0.27) | Windows, Linux | (MIT OR Apache-2.0) AND Unicode-3.0 | https://github.com/dtolnay/unicode-ident |
| [vcpkg 0.2.15](https://crates.io/crates/vcpkg/0.2.15) | Windows, Linux | MIT/Apache-2.0 | https://github.com/mcgoo/vcpkg-rs |
| [version_check 0.9.5](https://crates.io/crates/version_check/0.9.5) | Windows, Linux | MIT/Apache-2.0 | https://github.com/SergioBenitez/version_check |
| [wasi 0.11.1+wasi-snapshot-preview1](https://crates.io/crates/wasi/0.11.1+wasi-snapshot-preview1) | Other / lock only | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | https://github.com/bytecodealliance/wasi |
| [wasip2 1.0.4+wasi-0.2.12](https://crates.io/crates/wasip2/1.0.4+wasi-0.2.12) | Other / lock only | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | https://github.com/bytecodealliance/wasi-rs |
| [wasm-bindgen 0.2.130](https://crates.io/crates/wasm-bindgen/0.2.130) | Other / lock only | MIT OR Apache-2.0 | https://github.com/wasm-bindgen/wasm-bindgen |
| [wasm-bindgen-macro 0.2.130](https://crates.io/crates/wasm-bindgen-macro/0.2.130) | Other / lock only | MIT OR Apache-2.0 | https://github.com/wasm-bindgen/wasm-bindgen/tree/master/crates/macro |
| [wasm-bindgen-macro-support 0.2.130](https://crates.io/crates/wasm-bindgen-macro-support/0.2.130) | Other / lock only | MIT OR Apache-2.0 | https://github.com/wasm-bindgen/wasm-bindgen/tree/main/crates/macro-support |
| [wasm-bindgen-shared 0.2.130](https://crates.io/crates/wasm-bindgen-shared/0.2.130) | Other / lock only | MIT OR Apache-2.0 | https://github.com/wasm-bindgen/wasm-bindgen/tree/master/crates/shared |
| [which 8.0.6](https://crates.io/crates/which/8.0.6) | Windows, Linux | MIT | https://github.com/harryfei/which-rs.git |
| [windows-core 0.62.2](https://crates.io/crates/windows-core/0.62.2) | Other / lock only | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| [windows-implement 0.60.2](https://crates.io/crates/windows-implement/0.60.2) | Other / lock only | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| [windows-interface 0.59.3](https://crates.io/crates/windows-interface/0.59.3) | Other / lock only | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| [windows-link 0.2.1](https://crates.io/crates/windows-link/0.2.1) | Windows | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| [windows-result 0.4.1](https://crates.io/crates/windows-result/0.4.1) | Other / lock only | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| [windows-strings 0.5.1](https://crates.io/crates/windows-strings/0.5.1) | Other / lock only | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| [windows-sys 0.61.2](https://crates.io/crates/windows-sys/0.61.2) | Windows | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| [wit-bindgen 0.57.1](https://crates.io/crates/wit-bindgen/0.57.1) | Other / lock only | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | https://github.com/bytecodealliance/wit-bindgen |
| [zeroize 1.9.2](https://crates.io/crates/zeroize/1.9.2) | Windows, Linux | Apache-2.0 OR MIT | https://github.com/RustCrypto/utils |
| [zlib-rs 0.6.9](https://crates.io/crates/zlib-rs/0.6.9) | Other / lock only | Zlib | https://github.com/trifectatechfoundation/zlib-rs |
| [zmij 1.0.23](https://crates.io/crates/zmij/1.0.23) | Windows, Linux | MIT | https://github.com/dtolnay/zmij |

## 3. Compatibility data

The 42.23.0 checksum index, option names and role data in
`crates/nec-server/src/stock-42.23.0.checksums` and
`crates/nec-server/src/game/services/{public_options.txt,stock_roles.json}`
describe the game build and its service defaults. Protocol tests include
selected wire-format examples. These references to Project Zomboid are for
compatibility with the original game. Any underlying third-party material
remains subject to the terms in section 1. The standalone client, Workshop
mods and game recordings are not included.

Keep this file, the `notices/` folder and the original file-specific notices
with the release. Refresh the inventories when the data or dependencies change.
