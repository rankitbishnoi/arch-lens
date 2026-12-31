//! The web API over TCP, on real repositories.

#![cfg(unix)]

mod support;

use std::fmt::Write as _;

use serde_json::{Value, json};
use support::client::{Reply, request};
use support::server::serve;
use support::{commit_all, fresh, git, repository};

fn body(reply: &Reply) -> Value {
    serde_json::from_slice(&reply.body).unwrap_or_else(|e| panic!("{e}: {}", reply.text()))
}

/// The commit `name` leads to.
fn commit(dir: &std::path::Path, name: &str) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", &format!("{name}^{{commit}}")])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

#[test]
fn refs_are_listed() {
    let dir = repository("api-refs", &["A.java"]);
    let first = commit(&dir, "HEAD");
    git(&dir, &["tag", "-a", "v1", "-m", "one"]);
    git(&dir, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    commit_all(&dir);
    let second = commit(&dir, "HEAD");
    let server = serve(&dir);

    let reply = server.get("/api/refs");
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("content-type"), Some("application/json"));
    assert_eq!(reply.header("cache-control"), Some("no-store"));
    let one = |name: &str, short: &str, commit: &str| {
        let item = json!({ "name": name, "shortName": short, "commit": commit });
        json!({ "items": [item], "total": 1 })
    };
    assert_eq!(
        body(&reply),
        json!({
            "head": { "kind": "branch", "name": "refs/heads/main", "commit": second },
            "local": one("refs/heads/main", "main", &second),
            "remote": one("refs/remotes/origin/main", "origin/main", &first),
            "tags": one("refs/tags/v1", "v1", &first),
            "skipped": 0,
        })
    );

    // Read anew each time.
    git(&dir, &["checkout", "-q", "--detach", &first]);
    git(&dir, &["branch", "later"]);
    let now = body(&server.get("/api/refs"));
    assert_eq!(now["head"], json!({ "kind": "detached", "commit": first }));
    assert_eq!(now["local"]["total"], 2);
}

#[test]
fn a_new_repository_has_an_unborn_head() {
    let dir = fresh("api-unborn");
    git(&dir, &["init", "-q", "--object-format=sha1", "-b", "main"]);
    let refs = body(&serve(&dir).get("/api/refs"));

    assert_eq!(
        refs["head"],
        json!({ "kind": "unborn", "name": "refs/heads/main" })
    );
    assert_eq!(refs["local"], json!({ "items": [], "total": 0 }));
}

#[test]
fn a_long_list_is_cut_and_says_so() {
    let dir = repository("api-many-refs", &["A.java"]);
    let head = commit(&dir, "HEAD");
    let mut packed = "# pack-refs with: peeled fully-peeled sorted \n".to_owned();
    writeln!(packed, "{head} refs/heads/{}", "x".repeat(1014)).unwrap();
    for n in 0..10_001 {
        writeln!(packed, "{head} refs/tags/t{n:05}").unwrap();
    }
    std::fs::write(dir.join(".git/packed-refs"), packed).unwrap();
    let refs = body(&serve(&dir).get("/api/refs"));

    assert_eq!(refs["tags"]["total"], 10_001);
    let tags = refs["tags"]["items"].as_array().unwrap();
    assert_eq!(tags.len(), 10_000);
    assert_eq!(tags[9_999]["shortName"], "t09999");
    assert_eq!(refs["local"]["total"], 1, "a name nobody can ask for");
    assert_eq!(refs["skipped"], 1);
}

#[test]
fn errors_are_json_and_name_no_local_path() {
    let dir = repository("api-errors", &["A.java"]);
    let server = serve(&dir);
    let origin = format!("http://{}", server.address);
    let own = [("Origin", origin.as_str())];
    let head = dir.join(".git/HEAD");
    let was = std::fs::read(&head).unwrap();
    let ask = |method, path| request(server.address, method, path, &own);

    let mut replies = vec![
        (400, "bad_request", ask("GET", "/api/refs?ref=:/x")),
        (400, "bad_request", ask("GET", "/api/refs?%ff")),
        (404, "not_found", ask("GET", "/api")),
        (404, "not_found", ask("GET", "/api/../refs")),
        (404, "not_found", ask("POST", "/api/refs/")),
        (405, "method_not_allowed", ask("POST", "/api/refs")),
    ];
    std::fs::write(&head, "nothing git would write").unwrap();
    replies.push((500, "internal", ask("GET", "/api/refs")));
    std::fs::write(&head, was).unwrap();

    for (status, code, reply) in &replies {
        assert_eq!(reply.status, *status, "{}", reply.text());
        let body = body(reply);
        assert_eq!(body["error"]["code"], *code);
        let message = body["error"]["message"].as_str().unwrap();
        assert!(!message.contains(['/', '\\']), "{message}");
        assert_eq!(reply.header("content-type"), Some("application/json"));
    }
    // Not always the first line: a build without the UI says so at the start.
    while !server.next_error().contains("reading the refs") {}
    assert_eq!(ask("GET", "/api/refs").status, 200, "it goes on");
}
