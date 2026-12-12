#!/bin/sh
# Builds the Spring sample's git history in <dest>: `main` is one commit holding base/, and
# `ticket` is one commit on top of it with ticket/ copied over. `main` is left checked out.
#
# Hermetic: the script re-runs itself with an empty environment (only PATH kept), so no
# exported variable reaches git or the shell; git reads no global or system config; names and
# dates are fixed; a ceiling stops git walking up into another repository; and only pom.xml and
# .java files are committed, so a stray file in base/ or ticket/ cannot change the result.
# Every run on every machine gives the same commit ids.
#
# Usage: sh build-history.sh <dest>   (dest must not exist, or be empty)
set -eu
[ -n "${BUILD_HISTORY_CLEAN:-}" ] || exec env -i BUILD_HISTORY_CLEAN=1 PATH="$PATH" sh "$0" "$@"

if [ "$#" -ne 1 ]; then
    echo "usage: sh build-history.sh <dest>" >&2
    exit 2
fi

here=$(cd "$(dirname "$0")" && pwd)
dest=$1
if [ -e "$dest" ] && [ -n "$(ls -A "$dest")" ]; then
    echo "build-history.sh: $dest exists and is not empty" >&2
    exit 1
fi
mkdir -p "$dest"
dest=$(cd "$dest" && pwd)
parent=$(dirname "$dest")

unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES
GIT_CONFIG_GLOBAL=/dev/null
GIT_CONFIG_NOSYSTEM=1
GIT_CEILING_DIRECTORIES=$parent
# Not the destination's parent: for a hand run that can be the real home, whose
# .config/git/ignore and attributes git would still read.
HOME=/nonexistent
GIT_AUTHOR_NAME=Fixture
GIT_AUTHOR_EMAIL=fixture@example.com
GIT_COMMITTER_NAME=Fixture
GIT_COMMITTER_EMAIL=fixture@example.com
export GIT_CONFIG_GLOBAL GIT_CONFIG_NOSYSTEM GIT_CEILING_DIRECTORIES HOME
export GIT_AUTHOR_NAME GIT_AUTHOR_EMAIL GIT_COMMITTER_NAME GIT_COMMITTER_EMAIL

# Copies one version's files in, stages them and commits at a fixed date.
commit_version() {
    cp -R "$here/$1/." "$dest/"
    git -C "$dest" add -- pom.xml ':(glob)src/**/*.java'
    GIT_AUTHOR_DATE=$2 GIT_COMMITTER_DATE=$2 git -C "$dest" commit -q -m "$3"
}

git -C "$dest" init -q -b main --object-format=sha1
commit_version base 2026-01-01T00:00:00Z "Add the article service"

git -C "$dest" checkout -q -b ticket
commit_version ticket 2026-01-02T00:00:00Z "Normalise slugs on lookup and drop the unused count"

git -C "$dest" checkout -q main
