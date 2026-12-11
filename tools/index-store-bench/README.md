# index-store-bench

The benchmark behind the "Index store" section of
[09-tech-stack-and-budget](../../docs/design/09-tech-stack-and-budget.md). It builds the same
synthetic, Java-shaped index of 1,000,000 definitions in bundled SQLite (`rusqlite`, FTS5) and in
`redb`, and compares them. It is a measurement tool, not part of ArchLens, and it is its own Cargo
workspace.

## Run it

```sh
bash run.sh all        # builds, runs every phase, writes results.txt, fails on a broken assertion
bash run.sh queries    # 5 interleaved query rounds -> results-queries.txt
bash run.sh focused    # shared-mode queries, cache sizes, repeated cold index -> results-focused.txt
```

`all` takes 30–45 minutes and needs about 3 GB of free disk under `data/` at its peak.

The script uses macOS tools (`stat -f`, `sysctl`, `sw_vers`, `/usr/bin/time -l`), so on Linux
those lines need porting. The audit step in `focused` needs `cargo-audit`.

## What each phase does

| Phase | What it measures |
|---|---|
| `check` | Every query type against the generator's ground truth on refs A, B and C, with keys from the changed files and a negative control |
| `bench` | Cold index (3 runs), single-process queries, multi-process readers beside a writer, a second writer, delete and reclaim |
| `incr` | Commits of 1, 10 and 100 changed files: relaxed, synced, and with a reader process attached |
| `crash` | 20 SIGKILLs per store and durability setting, each checked in a fresh process; 7 corruption trials per store |
| `claims` | Library behaviours the page states: SQLite deferred against immediate writes, redb's refused modes |
| `size` | Stripped binary size added, crates added, and whether C is compiled |

## Layout

- `src/model.rs`: the corpus generator, the tokenizer and the `Store` trait.
- `src/sqlite.rs`, `src/redbs.rs`: one implementation per store.
- `src/main.rs`: the commands `run.sh` calls.

The environment variables `SYNC=1`, `MULTI=1` and `CACHE_MB=<n>` select the synced durability
setting, the shared-file mode and the page cache size.
