# Fork conventions

This repository is [zed-industries/gpui](https://github.com/zed-industries/gpui)
plus the changes DeltaQ products need before upstream ships them, or that
upstream won't take.

Fork-specific files live under `deltaq/` and `.agents/skills/deltaq-*`, which
upstream never has, and in the "This fork" section at the end of `AGENTS.md`.

## The one rule

**Every difference between `rexa` and upstream is a change recorded in
`deltaq/changes.toml` and merged by pull request.**

A commit without an entry belongs to no change. Nobody can tell whether to send
it upstream or drop it once upstream ships the same fix, and it conflicts on
every sync with no record of why it exists.

## Branches

| Branch | Purpose |
|---|---|
| `rexa` | GitHub's default branch. Upstream plus merged changes. Consumers pin commits of it, never the branch. |
| `main` | Mirror of upstream `main`. Never commit to it. |
| `change/<name>`, `port/<name>` | One change, based on `rexa`. |
| `adopt/pr-<n>` | An open upstream pull request, merged early. |
| `sync/<tag>`, `sync/main-<sha>` | Upstream merged into `rexa`. |

## Recording a change

Append an entry to `deltaq/changes.toml` in the same pull request as the
change. The fields are described at the top of that file.

- `summary` is the line `RELEASE_NOTES.md` would get. Leave `RELEASE_NOTES.md`
  and `release_notes/`, where newer upstream versions keep their notes,
  identical to upstream, so syncs never conflict there. The pull request
  template's release-notes checkbox means this entry.
- `files` lists every upstream path the change touches. Syncs conflict only
  there.

Keep each change small and single-purpose, titled as upstream's
[CONTRIBUTING.md](../CONTRIBUTING.md) describes. Change pull requests are
squash-merged, so each change is one commit on `rexa`.

## Change lifecycle

| Status | Meaning |
|---|---|
| `tracking` | Carried on `rexa`. If `upstream_pr` is set, watch that pull request. |
| `merged-upstream` | Upstream merged it or an equivalent. The next sync takes upstream's version of its `files` and sets `done`. |
| `closed-upstream` | Upstream closed it unmerged. Keep it as `kind = "own"`, or revert it and set `done`. |
| `done` | No longer carried. The entry stays as a record. |

A change upstream won't take is tracked with `upstream_pr = 0`.

## Syncing upstream

`rexa` follows upstream releases. Between releases, upstream `main` at a
commit can be merged too, when `rexa` needs something not yet released.

```sh
git remote add upstream https://github.com/zed-industries/gpui   # once per clone
git fetch upstream --tags
git switch -c sync/v0.4.0 origin/rexa   # or sync/main-<sha>
git merge v0.4.0                        # or <sha>
```

For a change upstream merged, take upstream's side
(`git checkout --theirs -- <files>`) and set it to `done`. Otherwise adapt the
change to the new code. Merge into `rexa` with a merge commit, never a squash,
through a pull request or by hand.

## Adopting an upstream pull request early

```sh
git fetch upstream pull/<n>/head:adopt/pr-<n>-head
git switch -c adopt/pr-<n> origin/rexa
git merge --squash adopt/pr-<n>-head
```

Record it with `kind = "upstream-pr"`, `upstream_pr = <n>` and the merged
`head_sha`. When the upstream pull request moves, follow it in a new pull
request.

## Sending a change upstream

Upstream's [CONTRIBUTING.md](../CONTRIBUTING.md) applies: discuss features
first, sign the CLA, and have a human who understands the change write and own
the pull request. Upstream doesn't accept pull requests from autonomous agents.

Branch from upstream `main`, cherry-pick the change's commit without its
`deltaq/changes.toml` hunk, and open the pull request against
zed-industries/gpui. Then set `upstream_pr`.

## Traps

- This is a GitHub fork, so `gh` can resolve to upstream. Check that
  `gh repo set-default --view` prints `deltaqdev/gpui`, or pass
  `--repo deltaqdev/gpui`.
- GitHub cancels CI's macOS jobs after 15 minutes when it has no Mac runner
  free ("The job was not acquired by Runner"), which also fails `tests_pass`.
  Run their commands from `.github/workflows/native.yml` locally and list them
  in the pull request.
- Pull requests never run the iOS, FreeBSD or Intel Mac jobs. Say so when a
  change touches those platforms.
- Open pull requests all append to `changes.toml`, so they conflict once one
  merges. Keep both entries, and merge `rexa` into the branch rather than
  rebasing.

## Licensing

GPUI is Apache-2.0 ([LICENSE-APACHE](../LICENSE-APACHE)), and
`deltaq/changes.toml` lists the files each change modifies. "Zed" and "GPUI"
are Zed Industries names: don't publish these crates to crates.io under their
upstream names.
