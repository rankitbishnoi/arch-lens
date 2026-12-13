# Security policy

## Supported versions

Until 1.0, only the latest release gets security fixes. Older releases don't: upgrade to the
latest one.

Before the first release, report problems against `main`; fixes land there.

## Scope

In scope:

- the `arch-lens` binary and the crates under `crates/`;
- the web UI built into the binary;
- the local web server that `arch-lens ui` starts, which listens on 127.0.0.1 only. Reaching it
  from another machine is in scope, and so is a page on another site reading its responses or
  making it change something;
- a crafted repository, file or ref that makes ArchLens itself misbehave when it reads it;
- this repository's CI workflows and build scripts, for example a way to get secrets out of CI.

Out of scope:

- another user on the same machine connecting to the local server. The server has no access
  checks yet, so any local user can reach it. This is out of scope until the server has access
  checks;
- vulnerabilities in the code of the repositories ArchLens reads. ArchLens shows that code but
  doesn't vouch for it;
- bugs in a dependency itself. Report those to the dependency's project. If ArchLens is exposed
  through one, tell us here as well.

## Reporting a vulnerability

Please don't open a public issue, pull request or discussion.

Report it privately through GitHub: open the repository's **Security** tab and choose **Report a
vulnerability**, or go straight to
<https://github.com/rankitbishnoi/arch-lens/security/advisories/new>.

It helps to include:

- the version or commit, and your operating system;
- the steps to reproduce it, or a proof of concept;
- what an attacker could do with it.

## What happens next

- You get a first response within 7 days.
- After that, you get an update at least every 14 days until the report is fixed or declined.
- If it is confirmed, we fix it on `main` and write a GitHub security advisory. Before the first
  release, the advisory is published when the fix lands. Once there are releases, the fix goes
  out in the next one and the advisory is published with it. You are credited in the advisory
  unless you'd rather not be.
- We aim to publish the advisory within 90 days of the report. Tell us if you plan to disclose
  sooner.

There is no bug bounty.
