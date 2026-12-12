//! The `arch-lens` command-line tool.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};

mod web_server;

/// Where `arch-lens schema` writes unless told otherwise.
const DEFAULT_SCHEMA_PATH: &str = ".arch/schema.json";

#[derive(Parser)]
#[command(name = env!("CARGO_BIN_NAME"), version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Write the JSON Schema of the .arch files, for editor completion.
    ///
    /// Writes .arch/schema.json relative to the current directory: run it from the repository
    /// root, or it creates a stray .arch/ wherever it runs.
    Schema {
        /// Where to write the schema [default: .arch/schema.json]
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Serve the web UI on 127.0.0.1, on a free port, until stopped.
    ///
    /// Prints the URL as its first line of output.
    Ui,
}

fn main() -> ExitCode {
    match Cli::parse().command {
        None => ExitCode::SUCCESS,
        Some(Command::Schema { out }) => {
            let (out, default) = match out {
                Some(out) => (out, false),
                None => (PathBuf::from(DEFAULT_SCHEMA_PATH), true),
            };
            match write_schema(&out, default) {
                Ok(()) => {
                    println!("{}", out.display());
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("error: cannot write {}: {error}", out.display());
                    ExitCode::FAILURE
                }
            }
        }
        Some(Command::Ui) => match web_server::serve() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("error: cannot start the UI server: {error}");
                ExitCode::FAILURE
            }
        },
    }
}

/// Writes the schema to `out` through a temporary sibling and a rename, so a symlink at `out`
/// is replaced rather than followed. On the default path, a symlinked `.arch/` is refused: a
/// checkout could otherwise point it outside the repository.
fn write_schema(out: &Path, default: bool) -> io::Result<()> {
    let parent = out.parent().filter(|p| !p.as_os_str().is_empty());
    if default
        && let Some(dir) = parent
        && fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err(io::Error::other(format!(
            "{} is a symbolic link; refusing to follow it",
            dir.display()
        )));
    }
    if let Some(dir) = parent {
        fs::create_dir_all(dir)?;
    }
    let name = out
        .file_name()
        .ok_or_else(|| io::Error::other("the output path names no file"))?;
    let mut temporary = name.to_owned();
    temporary.push(format!(".tmp-{}", std::process::id()));
    let temporary = out.with_file_name(temporary);
    // `create_new` fails on any existing path, a symlink included, so it never writes through
    // one planted at the temporary name.
    let written = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .and_then(|mut file| {
            file.write_all(arch_core::schema::json_schema_string().as_bytes())?;
            fs::rename(&temporary, out)
        });
    if written.is_err() && fs::symlink_metadata(&temporary).is_ok_and(|m| m.is_file()) {
        let _ = fs::remove_file(&temporary);
    }
    written
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A fresh, empty directory for one test.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("arch-lens-cli-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_symlink_at_the_temporary_name_is_not_followed() {
        let dir = scratch("temp-link");
        let outside = dir.join("outside.txt");
        fs::write(&outside, "keep me").unwrap();
        let out = dir.join("schema.json");
        let temporary = dir.join(format!("schema.json.tmp-{}", std::process::id()));
        std::os::unix::fs::symlink(&outside, &temporary).unwrap();

        assert!(write_schema(&out, false).is_err());
        assert_eq!(fs::read_to_string(&outside).unwrap(), "keep me");
        assert!(!out.exists(), "nothing installed");
        assert!(
            fs::symlink_metadata(&temporary)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the planted link is left alone"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_rename_leaves_no_temporary_file() {
        let dir = scratch("rename-fails");
        let out = dir.join("taken");
        fs::create_dir(&out).unwrap();
        fs::write(
            out.join("inside"),
            "a non-empty directory cannot be replaced",
        )
        .unwrap();

        assert!(write_schema(&out, false).is_err());
        let left: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, vec![std::ffi::OsString::from("taken")]);
        fs::remove_dir_all(&dir).unwrap();
    }
}
