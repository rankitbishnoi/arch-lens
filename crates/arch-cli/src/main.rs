//! The `arch-lens` command-line tool.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use arch_cli::web_server;
use arch_core::git_reader;
use arch_core::scope::{self, RepoScope};
use clap::{Parser, Subcommand};

mod browser;

/// Where `arch-lens schema` writes unless told otherwise.
const DEFAULT_SCHEMA_PATH: &str = ".arch/schema.json";

/// Where `arch-lens ui` listens unless told otherwise. It stays the same, because links and what the
/// browser stores belong to one port.
const DEFAULT_PORT: u16 = 7317;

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
    /// Serve the web UI for the current folder's repository, and open it in the browser.
    ///
    /// Listens on 127.0.0.1 only, until stopped with Ctrl-C. Prints the URL as its first line of
    /// output.
    Ui {
        /// The port to listen on; 0 takes a free one.
        #[arg(long, default_value_t = DEFAULT_PORT)]
        port: u16,
        /// Do not open the browser.
        #[arg(long)]
        no_open: bool,
    },
    /// Manage the index ArchLens keeps in the user's cache folder.
    Cache {
        #[command(subcommand)]
        command: CacheCommand,
    },
}

#[derive(Subcommand)]
enum CacheCommand {
    /// Remove the current repository's index, except files another ArchLens process has open.
    ///
    /// Lists what it removed and what was in use. Run it again once those processes have
    /// stopped to remove the rest.
    Clean {
        /// Remove every repository's index, not only the current one's.
        #[arg(long)]
        all: bool,
    },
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
        Some(Command::Cache {
            command: CacheCommand::Clean { all },
        }) => match cache_clean(all) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("error: {error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Ui { port, no_open }) => match ui(port, !no_open) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("error: {error}");
                ExitCode::FAILURE
            }
        },
    }
}

/// Serves the current folder's repository until told to stop.
fn ui(port: u16, open: bool) -> Result<(), String> {
    let scope = RepoScope::open(".").map_err(not_served)?;
    scope.worktree().map_err(not_served)?;
    let started = |url: &str| {
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "{url}")?;
        stdout.flush()?;
        if open {
            browser::open(url);
        }
        Ok(())
    };
    web_server::serve(&scope, port, started).map_err(|e| e.to_string())
}

/// Why a repository is not served, for the person who started the server in it.
fn not_served(error: scope::Error) -> String {
    match error {
        scope::Error::Reader(git_reader::Error::NotARepository { .. }) => {
            "not in a git repository; start arch-lens ui inside one".to_owned()
        }
        // It can name a folder that came out of an archive.
        other => arch_cli::plain(&other.to_string()),
    }
}

/// Removes the current repository's index, or with `all` every repository's, and prints what
/// was removed, in use and left.
fn cache_clean(all: bool) -> Result<(), String> {
    use arch_core::index::{clean, clean_all, default_cache_root, repo_folder};

    let root = default_cache_root()
        .ok_or("cannot tell where the user's cache folder is (HOME is not set or not absolute)")?;
    let results = if all {
        let results = clean_all(&root).map_err(|e| e.to_string())?;
        if results.is_empty() {
            println!("nothing to remove in {}", root.display());
            return Ok(());
        }
        results
    } else {
        let reader = git_reader::GitReader::discover(".").map_err(|e| match e {
            git_reader::Error::NotARepository { .. } => {
                "not in a git repository; use --all".to_owned()
            }
            other => other.to_string(),
        })?;
        let folder = repo_folder(&root, &reader.handle()).map_err(|e| e.to_string())?;
        vec![clean(&folder)]
    };
    let (mut files, mut bytes, mut in_use) = (0, 0, 0);
    let mut failed = Vec::new();
    for result in &results {
        let report = match result {
            Ok(report) => report,
            Err(error) => {
                failed.push(error.to_string());
                continue;
            }
        };
        if report.removed.is_empty() && report.in_use.is_empty() && report.left.is_empty() {
            println!("nothing to remove in {}", report.folder.display());
            continue;
        }
        for (path, size) in &report.removed {
            println!("removed {} ({})", path.display(), human_size(*size));
        }
        for path in &report.in_use {
            println!("in use: {}", path.display());
        }
        for path in &report.left {
            println!("left: {} (not an ArchLens v5 file)", path.display());
        }
        files += report.removed.len();
        bytes += report.removed.iter().map(|(_, size)| size).sum::<u64>();
        in_use += report.in_use.len();
    }
    println!(
        "removed {files} file{} ({}); {in_use} in use",
        if files == 1 { "" } else { "s" },
        human_size(bytes)
    );
    if failed.is_empty() {
        Ok(())
    } else {
        Err(failed.join("\nerror: "))
    }
}

/// `bytes` for people: `512 B`, `4.0 KiB`, `1.5 MiB`, `2.0 GiB`.
fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 3] = ["KiB", "MiB", "GiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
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
    fn the_default_port() {
        let Some(Command::Ui { port, no_open }) = Cli::parse_from(["arch-lens", "ui"]).command
        else {
            panic!("not the ui command");
        };
        assert_eq!((port, no_open), (7317, false));
    }

    #[test]
    fn a_repository_of_another_owner_is_not_served() {
        let path = PathBuf::from("/srv/their\u{1b}[31ms");
        let said = not_served(scope::Error::Untrusted { path });
        assert!(
            said.contains("/srv/their\u{fffd}[31ms is owned by another user"),
            "{said}"
        );
    }

    #[test]
    fn sizes_read_as_people_write_them() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(4096), "4.0 KiB");
        assert_eq!(human_size(3 << 19), "1.5 MiB");
        assert_eq!(human_size(5 << 30), "5.0 GiB");
        assert_eq!(human_size(5 << 40), "5120.0 GiB");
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
