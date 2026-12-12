use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// A fresh, empty directory for one test.
fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("schema-{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(dir: &PathBuf, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_arch-lens"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("the arch-lens binary runs")
}

fn arch_lens(dir: &PathBuf, args: &[&str]) -> std::process::Output {
    let output = run(dir, args);
    assert!(
        output.status.success(),
        "exit status: {}, stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

#[test]
fn schema_writes_arch_schema_json() {
    let dir = scratch("default");
    let output = arch_lens(&dir, &["schema"]);

    let written =
        fs::read_to_string(dir.join(".arch/schema.json")).expect(".arch/schema.json exists");
    assert_eq!(written, arch_core::schema::json_schema_string());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        ".arch/schema.json\n"
    );
}

#[test]
fn schema_out_overwrites_existing_file() {
    let dir = scratch("out");
    fs::write(dir.join("old.json"), "stale").unwrap();
    arch_lens(&dir, &["schema", "--out", "old.json"]);

    let written = fs::read_to_string(dir.join("old.json")).unwrap();
    assert_eq!(written, arch_core::schema::json_schema_string());
    assert!(
        !dir.join(".arch").exists(),
        "--out writes only the named file"
    );
}

#[test]
fn schema_reports_a_failed_write() {
    let dir = scratch("blocked");
    fs::write(dir.join("blocker"), "a file, not a directory").unwrap();
    let output = run(&dir, &["schema", "--out", "blocker/schema.json"]);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with("error: cannot write blocker/schema.json: "),
        "{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn schema_replaces_a_symlink_instead_of_following_it() {
    let dir = scratch("symlink-file");
    let outside = dir.join("outside.txt");
    fs::write(&outside, "keep me").unwrap();
    fs::create_dir(dir.join(".arch")).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join(".arch/schema.json")).unwrap();
    arch_lens(&dir, &["schema"]);

    assert_eq!(fs::read_to_string(&outside).unwrap(), "keep me");
    let written = dir.join(".arch/schema.json");
    assert!(
        !fs::symlink_metadata(&written)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_to_string(written).unwrap(),
        arch_core::schema::json_schema_string()
    );
}

#[cfg(unix)]
#[test]
fn schema_refuses_a_symlinked_arch_directory() {
    let dir = scratch("symlink-dir");
    fs::create_dir(dir.join("elsewhere")).unwrap();
    std::os::unix::fs::symlink(dir.join("elsewhere"), dir.join(".arch")).unwrap();
    let output = run(&dir, &["schema"]);

    assert_eq!(output.status.code(), Some(1));
    assert!(
        fs::read_dir(dir.join("elsewhere"))
            .unwrap()
            .next()
            .is_none(),
        "wrote through the link"
    );
}
