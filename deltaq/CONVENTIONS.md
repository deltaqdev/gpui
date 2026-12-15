# Fork conventions

This repository is [zed-industries/gpui](https://github.com/zed-industries/gpui)
plus the changes DeltaQ products need before upstream ships them, or that
upstream will not take. It replaces
[deltaqdev/gpui-zed](https://github.com/deltaqdev/gpui-zed), which trimmed
`zed-industries/zed` down to GPUI.

Upstream now publishes GPUI as its own repository, so this fork no longer
strips paths, keeps a path list or regenerates the root `Cargo.toml`. Every
file is upstream's file. What remains from gpui-zed is the change tracking:
each diff from upstream is one recorded change, so it can be found, sent
upstream, or dropped once upstream ships an equivalent.

Everything specific to this fork lives under `deltaq/`, plus the
"This fork" section at the end of `AGENTS.md`. Upstream never has `deltaq/`,
so upstream merges never touch it.

## The one rule

**Every diff between `rexa` and upstream belongs to a change recorded in
`deltaq/changes.toml`, merged into `rexa` by pull request.**

A loose commit on `rexa` that edits an upstream file without an entry belongs
to no change. Nobody can tell whether it should go upstream, it cannot be
dropped when upstream ships the same fix, and it conflicts on every sync with
no record of why it exists.

## Branches

| Branch | Purpose |
|---|---|
| `main` | Mirror of upstream `main`. GitHub's default branch here. Never commit to it. |
| `rexa` | Upstream plus merged changes. Consumers pin commits of this branch. |
| `port/<name>` | A change brought over from deltaqdev/gpui-zed, based on `rexa`. |
| `change/<name>` | A new change, based on `rexa`. |
| `adopt/pr-<n>` | An open zed-industries/gpui pull request, merged before upstream merges it. |
| `sync/<tag>`, `sync/main-<sha>` | An upstream release, or upstream `main` at a commit, merged into `rexa`. |

Consumers pin a commit (`rev`), never the branch, so a merge into `rexa`
changes nobody's build until they bump the pin.

## Recording a change

Add the entry to the end of `deltaq/changes.toml` in the same pull request as
the change. The field reference is at the top of that file.

`RELEASE_NOTES.md` belongs to upstream and stays identical to it, so syncs
never conflict there. Write the line you would have put in `RELEASE_NOTES.md`
as the entry's `summary`. The pull request template's last checkbox asks for a
`RELEASE_NOTES.md` entry; on this fork it means the `changes.toml` entry.

`files` lists every upstream path the change touches. A sync conflicts only in
those paths, and the list says which change to blame.

Keep changes small and single-purpose, as upstream's
[CONTRIBUTING.md](../CONTRIBUTING.md) asks. One change per pull request, titled
by the same convention.

## Change lifecycle

1. `tracking`: carried on `rexa`. When `upstream_pr` is set, watch that pull
   request.
2. `merged-upstream`: upstream merged it, or an equivalent. The sync that
   brings it into `rexa` takes upstream's version of the change's `files` and
   sets the status to `done`. The entry stays, as the record of what the fork
   carried.
3. `closed-upstream`: upstream closed the pull request unmerged. Keep the
   change as `kind = "own"`, or revert it from `rexa` and set it to `done`.

A change upstream will not take is still tracked, with `upstream_pr = 0`.

## Syncing upstream

`rexa` follows upstream releases. Between releases, merging upstream `main` at
a commit is fine too, when `rexa` needs something upstream merged but has not
released yet.

```sh
git remote add upstream https://github.com/zed-industries/gpui   # once per clone
git fetch upstream --tags

git switch -c sync/v0.4.0 origin/rexa          # a release
git merge v0.4.0

git switch -c sync/main-129cd5f3 origin/rexa   # or upstream main at a commit
git merge 129cd5f3
```

Conflicts land only in paths listed in `changes.toml`. For a change upstream
merged, take upstream's side (`git checkout --theirs -- <files>`) and mark it
`done`. For the rest, keep the change and adapt it to the new upstream code.
Merge the result into `rexa` with a merge commit, never a squash, whether
through a pull request or by hand, so `rexa` keeps upstream's history and
later syncs find the common ancestor.

Change pull requests are squash-merged, so each change is one commit on
`rexa`. That commit is what gets cherry-picked when the change goes upstream.

## Adopting an upstream pull request early

```sh
git fetch upstream pull/<n>/head:adopt/pr-<n>-head
git switch -c adopt/pr-<n> origin/rexa
git merge --squash adopt/pr-<n>-head
```

Record it with `kind = "upstream-pr"`, `upstream_pr = <n>` and `head_sha` set to
the head you merged. When the upstream pull request moves, follow it in a new
pull request and update `head_sha`.

## Sending a change upstream

Upstream's [CONTRIBUTING.md](../CONTRIBUTING.md) applies in full: discuss
features before writing them, sign the CLA, and have a human who understands
the change write and own the pull request. Upstream does not accept pull
requests from autonomous agents.

Branch from upstream `main`, cherry-pick the change's commit without its
`deltaq/changes.toml` hunk, and open the pull request against
zed-industries/gpui. Then set `upstream_pr` on the entry.

## Working in this fork

- This repository is a GitHub fork of zed-industries/gpui, so `gh` can resolve
  to upstream. If `gh repo set-default --view` does not print
  `deltaqdev/gpui`, run `gh repo set-default deltaqdev/gpui` first; the setting
  lives in `.git/config`, so every clone needs it once.
- `main` is the default branch, so `gh pr create` targets it unless told
  otherwise. Pass `--repo deltaqdev/gpui --base rexa`.
- Upstream's workflows run on Namespace runners this fork does not have. On
  fork pull requests the `Run Tests` jobs never start and fail after 24 hours;
  only the docs checks run. Run the tests locally, list them in the pull
  request, and name the platforms and backends you did not build.
- Every change appends to the end of `changes.toml`, so two open pull requests
  conflict there once one merges. Keep both entries, and bring the branch up to
  date by merging `rexa` into it rather than rebasing, so the open pull request
  needs no force-push.

## Licensing

GPUI is Apache-2.0; see [LICENSE-APACHE](../LICENSE-APACHE).

- Apache-2.0 requires modified files to carry a notice that they changed.
  `deltaq/changes.toml` lists every file each change touches.
- "Zed" and "GPUI" are Zed Industries names. Do not publish these crates to
  crates.io under their upstream names.
