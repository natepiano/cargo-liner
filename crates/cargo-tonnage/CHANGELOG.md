# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- A compact inode index for roots with `follow = "index"`.
- A memory test for the `/build` index and rewalk.
- Tracked roots with a configured depth and a choice of index or measure mode.
- A time limit and a processor share limit for each tracked folder in measure mode.
- Exact folder sample paths and a list of refused reads in `sizes.json`.
- A per-root `attempt_id` in version 2 of `sizes.json`.

### Changed

- One fanotify mark serves all tracked roots on its filesystem.
- Version 2 of `sizes.json` reports roots and folder sample times.
- The `rewalk` command selects a root with `--root`.
- The `[measure]` table holds the required `interval_seconds` and `processor_share` settings.

### Fixed

- A write through an excluded hard-link name updates its indexed holder
  during an ownership rewalk.

- Root ownership follows bind mounts and updates when a root opens on rewalk.
- A rewalk reads a replacement root at its configured path in both modes.
- A change in ownership keeps the last published sizes in both modes until new reads complete.
- An index rewalk keeps complete samples and removes a missing folder after its parent read.
- A root without file handles leaves roots on other filesystems available.
- A refused rewalk keeps the current root layout.
- A refused folder read leaves other measure samples active and retries descendant discovery.
- An index read updates the sample time of a sibling when the read changes its hard-link charge.
- The first ready report includes changes that arrive during the first walk and its completion reads.
- The measure worker can accept a rewalk during continuous changes in the first walk.
- A failed containment probe reports an error.
