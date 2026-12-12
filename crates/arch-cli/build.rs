//! Keeps the UI bundled into release builds in step with `ui/dist`.
//!
//! Release builds embed `ui/dist` at compile time, but cargo does not know the folder is an
//! input, so without this a build made before the UI existed would never pick it up. Debug
//! builds read the folder at run time and need no tracking.
//!
//! `make` sets `ARCH_LENS_REQUIRE_UI=1` so a release build without the UI fails instead of
//! producing a binary that cannot serve it.

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    println!("cargo::rerun-if-env-changed=ARCH_LENS_REQUIRE_UI");
    if env::var("PROFILE").as_deref() != Ok("release") {
        println!("cargo::rerun-if-changed=build.rs");
        return ExitCode::SUCCESS;
    }
    println!("cargo::rerun-if-changed=../../ui/dist");

    let index =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("../../ui/dist/index.html");
    if env::var_os("ARCH_LENS_REQUIRE_UI").is_some_and(|v| v == "1") && !index.is_file() {
        eprintln!(
            "error: ARCH_LENS_REQUIRE_UI=1 but {} does not exist: run the UI build first",
            index.display()
        );
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
