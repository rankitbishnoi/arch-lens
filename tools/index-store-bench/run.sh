#!/usr/bin/env bash
# Index-store spike harness: bundled SQLite (FTS5) vs redb on the same 1M-definition corpus.
# Usage: run.sh build|check|bench|incr|crash|claims|size|all
# `all` writes results.txt and fails if a correctness assertion fails.
set -euo pipefail
cd "$(dirname "$0")"
D=data
mkdir -p "$D"
STORES=(sqlite redb)
bin() { echo "target/$1/release/index-store-bench"; }
rss() { awk '/maximum resident/ {printf "peak_rss_mb=%.1f", $1/1e6}' "$1"; }

build() {
  for s in "${STORES[@]}"; do cargo build --release -q --features "$s" --target-dir "target/$s"; done
  cargo build --release -q --target-dir target/none
}

check() {
  echo "## check (ground truth, refs A B C)"
  for s in "${STORES[@]}"; do
    b=$(bin $s)
    $b load $D/$s-chk.db A 1000 >/dev/null
    $b addref $D/$s-chk.db B 1000 >/dev/null
    $b addref $D/$s-chk.db C 1000 >/dev/null
    $b check $D/$s-chk.db A B C 2>/dev/null
    rm -f $D/$s-chk.db*
  done
}

bench() {
  echo "## bench (macOS arm64 $(sw_vers -productVersion), $(sysctl -n machdep.cpu.brand_string), cache 64 MiB both, relaxed durability unless sync=true)"
  for s in "${STORES[@]}"; do
    b=$(bin $s)
    for rep in 1 2 3; do
      /usr/bin/time -l $b load $D/$s.db A 1000 2>$D/t; echo "  $(rss $D/t) rep=$rep"
      /usr/bin/time -l $b query $D/$s.db A 1000 1 2>$D/t; echo "  reader_$(rss $D/t) rep=$rep"
    done
    $b addref $D/$s.db B 1000
    $b query $D/$s.db B 1000 2
    /usr/bin/time -l env CACHE_MB=8 $b query $D/$s.db A 1000 3 2>$D/t | sed 's/^query /query cache_mb=8 /'; echo "  reader_cache8_$(rss $D/t)"
    $b integrity $D/$s.db
    cp $D/$s.db $D/$s-mp.db
    for x in -wal -shm; do [ -f $D/$s.db$x ] && cp $D/$s.db$x $D/$s-mp.db$x; done
    $b mp $D/$s-mp.db 4 C
    $b mp $D/$s-mp.db 4 D
    MULTI=1 $b check $D/$s-mp.db C D 2>/dev/null
    $b delete $D/$s-mp.db B
    $b delete $D/$s-mp.db A C D WT W2
    rm -f $D/$s-mp.db*
  done
}

incr() {
  echo "## incr (WORKTREE-style commits of 1, 10, 100 changed files; fresh blobs every commit)"
  for s in "${STORES[@]}"; do
    b=$(bin $s)
    $b load $D/$s-i.db A 1000 >/dev/null
    for k in 1 10 100; do
      reps=$((k == 100 ? 30 : 200))
      $b incr $D/$s-i.db $k $reps
      SYNC=1 $b incr $D/$s-i.db $k $reps
      # shared file: a reader process holds the file open and queries throughout
      rm -f $D/$s-i.stop
      MULTI=1 $b query $D/$s-i.db A 50 9 $D/$s-i.stop >$D/$s-i.reader 2>&1 &
      rp=$!
      sleep 0.5
      MULTI=1 $b incr $D/$s-i.db $k $reps | sed 's/^incr /incr shared_with_reader=true /'
      touch $D/$s-i.stop; wait $rp
      echo "  reader during shared incr: $(cut -c1-90 $D/$s-i.reader)"
    done
    rm -f $D/$s-i.db*
  done
}

crash() {
  echo "## crash (20 SIGKILLs per store and durability; 100-file batches)"
  for s in "${STORES[@]}"; do
    b=$(bin $s)
    $b crash $D/$s-crash.db 20 7
    SYNC=1 $b crash $D/$s-crash.db 20 8 | sed 's/^crash /crash sync=true /'
    $b load $D/$s-c.db A 1000 >/dev/null
    for how in truncate flip:1 flip:2 flip:3 flip:4 flip:5 payload; do
      $b corrupt $D/$s-c.db $D/$s-cw.db $how 2>/dev/null || echo "corrupt store=$s how=$how process_exit=$?"
    done
    rm -f $D/$s-c*.db*
  done
}

size() {
  echo "## size (stripped release, lto=thin, opt-level=3)"
  base=$(stat -f %z target/none/release/index-store-bench)
  echo "baseline_bytes=$base"
  for s in "${STORES[@]}"; do
    sz=$(stat -f %z target/$s/release/index-store-bench)
    n=$(cargo tree -q -e normal --prefix none --features "$s" | sort -u | wc -l | tr -d ' ')
    n0=$(cargo tree -q -e normal --prefix none | sort -u | wc -l | tr -d ' ')
    nb=$(cargo tree -q -e normal,build --prefix none --features "$s" | sort -u | wc -l | tr -d ' ')
    nb0=$(cargo tree -q -e normal,build --prefix none | sort -u | wc -l | tr -d ' ')
    cc=$(cargo tree -q -e normal,build --features "$s" -i cc 2>/dev/null | head -1 || true)
    echo "size store=$s bytes=$sz added_bytes=$((sz - base)) added_mib=$(echo "scale=2; ($sz - $base)/1048576" | bc) linked_crates_added=$((n - n0)) with_build_crates_added=$((nb - nb0)) cc=[${cc:-none}]"
  done
}

queries() {
  echo "## queries (interleaved: each round runs SQLite then redb, so both see the same machine load)"
  for s in "${STORES[@]}"; do $(bin $s) load $D/$s-q.db A 1000 >/dev/null; done
  for round in 1 2 3 4 5; do
    uptime | sed 's/^/  load: /'
    for s in "${STORES[@]}"; do
      /usr/bin/time -l $(bin $s) query $D/$s-q.db A 1000 $round 2>$D/t; echo "  reader_$(rss $D/t) round=$round"
    done
  done
  for s in "${STORES[@]}"; do rm -f $D/$s-q.db*; done
}

focused() {
  echo "## focused (round-2 review): redb in shared mode, alternating order, matched cache sizes, repeated cold index beside readers"
  uptime | sed 's/^/  load: /'
  echo "### audit"
  cargo audit --file Cargo.lock 2>&1 | grep -E "Fetching|Loaded|Scanning|Crate|ID|Title|warning|error" | sed 's/^ */  /'; echo "  audit_exit=${PIPESTATUS[0]}"
  echo "### crash, redb shared mode (MultiWriter, always synced)"
  MULTI=1 SYNC=1 $(bin redb) crash $D/redb-crash.db 20 11 | sed 's/^crash /crash multi=true /'
  rm -f $D/redb-crash.db*
  uptime | sed 's/^/  load: /'
  echo "### queries, both stores opened in shared mode, order alternating per round"
  for s in "${STORES[@]}"; do $(bin $s) load $D/$s-q.db A 1000 >/dev/null; done
  for round in 1 2 3 4 5 6; do
    uptime | sed 's/^/  load: /'
    if [ $((round % 2)) -eq 1 ]; then order="sqlite redb"; else order="redb sqlite"; fi
    for s in $order; do
      /usr/bin/time -l env MULTI=1 $(bin $s) query $D/$s-q.db A 1000 $round 2>$D/t | sed "s/^query /query round=$round /"; echo "  reader_$(rss $D/t) store=$s round=$round"
    done
  done
  echo "### cache 64 vs 8 MiB, same seed, same file, alternating"
  for seed in 21 22; do
    for s in "${STORES[@]}"; do
      for mb in 64 8; do
        uptime | sed 's/^/  load: /'
        /usr/bin/time -l env MULTI=1 CACHE_MB=$mb $(bin $s) query $D/$s-q.db A 1000 $seed 2>$D/t | sed "s/^query /query cache_mb=$mb seed=$seed /"; echo "  reader_$(rss $D/t) store=$s cache_mb=$mb seed=$seed"
      done
    done
  done
  for s in "${STORES[@]}"; do rm -f $D/$s-q.db*; done
  echo "### cold index beside 4 readers, 3 repeats, fresh file each time"
  for rep in 1 2 3; do
    for s in "${STORES[@]}"; do
      uptime | sed 's/^/  load: /'
      $(bin $s) load $D/$s-mp.db A 1000 >/dev/null
      $(bin $s) mp $D/$s-mp.db 4 D | grep -E "^mp store=|^mp writer:|^mp sizes" | sed "s/^mp /mp rep=$rep /"
      rm -f $D/$s-mp.db*
    done
  done
}

claims() {
  echo "## claims (library behaviours run, not cited)"
  for s in "${STORES[@]}"; do $(bin $s) claims $D/$s-claims.db; rm -f $D/$s-claims.db*; done
}

asserts() {
  f=results.txt
  fail=0
  grep -q "mismatches=0 negative_control=ref_B_vs_truth_A_mismatches=[1-9]" $f || { echo "ASSERT: check/negative control"; fail=1; }
  [ "$(grep -c '^check .*mismatches=0' $f)" -ge 4 ] || { echo "ASSERT: a ground-truth check failed"; fail=1; }
  ! grep -q "atomic_ok=false" $f || { echo "ASSERT: a crash run broke atomicity"; fail=1; }
  ! grep -q "VERIFY_FAILED" $f || { echo "ASSERT: a crash verify process failed"; fail=1; }
  [ "$(grep -c 'crashverify' $f)" -eq 80 ] || { echo "ASSERT: expected 80 crash runs"; fail=1; }
  grep -q "cc=\[cc v" $f || { echo "ASSERT: cc check found nothing for sqlite"; fail=1; }
  return $fail
}

case "${1:-all}" in
  build) build ;;
  check) check ;;
  bench) bench ;;
  crash) crash ;;
  size) size ;;
  incr) incr ;;
  claims) claims ;;
  focused) focused > results-focused.txt 2> results-focused.err ;;
  queries) queries > results-queries.txt ;;
  all) build; { check; bench; incr; crash; claims; size; } > results.txt 2> results.err; asserts ;;
esac
