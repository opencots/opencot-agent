# OpenCoT Rust kernel

This tree contains the Rust workspace used to build `opencot-host-core`. It was exported from OpenCoT revision `3ae06445ad95eae85b1b96aefec0cacc5013184a`, including the workspace manifests, lockfile, Rust sources, build script and compile-time fixture. The CLI crate is a workspace member and a development dependency of the host. No desktop checkout is required. The separate JavaScript supervisor communicates with the resulting executable over standard input and output.

The standalone export replaces example names and paths in three test fixtures with neutral values. Version 0.2 adds the Telegram owner check and scoped run/approval routing in `runtime/telegram.rs`, registers workspace tools, enforces remote tool restrictions, skips links during directory enumeration and makes new file creation exclusive. Modified upstream files are marked in their headers.

Version 0.3 reuses the existing five-field cron parser and the host run store through private stdio methods in `runtime/scheduled.rs`. The supervisor handles wall time, durable dispatch and delivery. Scheduled turns are restricted to workspace reads in the tool adapter. Standalone daily and manual memory maintenance preserve archives and leave approximate matches for review.

Version 0.9 adapts `opencot-host-core/src/cloud.rs` for separate interactive and Windows service identities, single-use browser callbacks and fixed-origin account and Token wallet reads. Account authorization and refresh credentials remain in the native host. These changes use the existing dependency lockfile.

Version 0.9.8 adds local work runs and model tools in `runtime/work.rs`. The tool adapter checks the host run ID. The authenticated local supervisor validates the run and session and presents one-time approval requests. The stdio dispatcher routes replies by their request ID prefix before the camera handler consumes them. No new Rust dependencies are required.

Version 0.9.12 adds a private `computer.infer` stdio request for a single model call with an optional PNG attachment. It requires the selected provider and model and runs without tools or conversation storage. The supervisor owns approvals and controller connections. The Rust dependency lockfile is unchanged.

## Rebuild and replace the executable

Windows service mode uses a private copy of the runtime. Run `opencot-agent service uninstall` before replacing it in the package, then `opencot-agent service install` with the required credentials. Disable automatic updates for a custom kernel. If `update status` shows a running version different from the launcher, use a fresh profile to test the rebuilt package without a cached update.

Use a stable Rust toolchain, Cargo and native build tools. On Windows x64 install the MSVC C++ build tools and Windows SDK. The v0.1.0 Windows build used `rustc 1.98.1` and the `x86_64-pc-windows-msvc` target. Cargo needs access to the locked crates or a local cache.

From the root of the repository or the extracted relink archive, edit any kernel source and run the following command.

```sh
cargo build --locked --release --manifest-path kernel/native/Cargo.toml --bin opencot-host-core
```

By default the result is in `kernel/native/target/release/`. Stop the agent with `opencot-agent stop`. Replace `runtime/opencot-host-core.exe` on Windows, or `runtime/opencot-host-core` on Unix, in the installed package directory with the rebuilt file. For a global install the package lives under `$(npm root -g)/opencot-agent`. Ensure the file is executable and restart the service.

Alternatively, from the repository root use `npm run build` to build and copy the executable, then `npm test` and `npm pack`. Install the resulting tarball with npm. This also works after extracting the corresponding source bundle. A change to dependency versions requires updating `kernel/native/Cargo.lock` before a locked build.

## Licensing and attribution

The OpenCoT kernel remains licensed under **LGPL-3.0-or-later**. The root MIT license applies to the standalone JavaScript application. See [LGPL v3](LICENSE), [GPL v3](LICENSE-GPL-3.0), [OpenCoT notices](NOTICE), [pi attribution](native/opencot-llm-rs/NOTICE) and the [Rust dependency report](THIRD-PARTY-RUST.html). The inherited OpenCoT notices also describe components of the upstream distribution. This package ships only the kernel portion.

Preserve SPDX headers and notices when making changes. From `kernel/native`, run `cargo deny check licenses` and generate the report using `cargo about generate about.hbs -o ../THIRD-PARTY-RUST.html`. For binary distribution, include the matching source archive built with `bash scripts/make-lgpl-relink-bundle.sh` from a clean repository root.
