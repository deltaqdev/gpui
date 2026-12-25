---
name: deltaq-pr
description: >-
  Prepare a pull request on deltaqdev/gpui, DeltaQ's GPUI fork: port a change
  from the old fork, make or edit a change on `rexa`, answer review comments,
  update the description, or say whether the pull request is ready to merge.
---

# DeltaQ pull requests

`deltaq/CONVENTIONS.md`, on `rexa`, holds the fork's rules: branches,
`changes.toml`, syncing. Read it first. This skill covers what review keeps sending back.

## Edit

- **Stay inside upstream's functions.** Add a branch where upstream makes the
  decision. No new helper with one caller, no moved checks: each one is a
  conflict on the next sync.
- **Keep upstream's error behaviour.** If it returns an error, return it. A bad
  input is the caller's bug.
- **Ask first** before changing behaviour the task didn't name, or naming
  anything public, examples included.
- **Check the diff after each edit:** `git diff -w origin/rexa -- <file>`.
  Every changed line must serve the change.

## Before saying "ready"

1. Read the whole diff, `git diff origin/rexa...HEAD`, against the code around
   it. Examples and tests get the same scrutiny as the crate, ported ones most
   of all: check locking and what happens when a call fails.
2. A new example is listed in both `crates/gpui/examples/README.md` and
   `docs/src/examples.md`.
3. `files` in the `changes.toml` entry matches the upstream paths in
   `git diff --name-only origin/rexa...HEAD`.
4. Rerun every check the Testing section lists, manual ones included, after the
   last code edit. Otherwise the section describes older code.

## Screenshots

Capture only an on-screen window; a GPUI process also owns a hidden one.

```sh
target/debug/examples/<name> & pid=$!
sleep 4
swift <this skill>/window-id.swift $pid      # <window id> <width>x<height>
screencapture -x -o -l<window id> shot.png
kill $pid
```

Look at the image, then attach it. The repository is public.

```sh
gh pr edit <n> --repo deltaqdev/gpui --attach './shot.png#<alt text>'
```
