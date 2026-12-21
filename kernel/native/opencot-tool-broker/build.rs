// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors

//! Build script. `git2-sys` (via libgit2) references Windows system
//! libraries — advapi32 for the registry-based config lookup and
//! bcrypt for random-seed — that its bundled build.rs does not
//! always add to the link line on every Rust target. Adding them
//! explicitly here keeps the broker's `cargo test` link clean.

fn main() {
    #[cfg(windows)]
    {
        println!("cargo:rustc-link-lib=advapi32");
        println!("cargo:rustc-link-lib=bcrypt");
    }
}
