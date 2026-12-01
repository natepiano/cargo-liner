# tonnage

## Source

2026-12-01 18:37 EST

List 1120, producer dwight. nate (bob tab, 18:29 and 18:36 EST Dec 1): make a new tool in the cargo-liner workspace; tool name cargo-tonnage, unit name tonnage. The tool runs all the time on natedev, walks / and /build once at start (same filesystem, as du -x), keeps the folder tree sizes in memory, follows changes with one fanotify mark per drive, and walks a drive again on queue overflow. It needs a NixOS service with CAP_SYS_ADMIN (nixos repo; nate rebuilds). The builds Disks page (List 1099, report unit) reads its output; the read form (sizes.json, rewalk command) is with dwight for the answer. Reuse, do not copy: tui_pane::HardLinks; cargo-port scan/disk_usage.rs DirSizes and the size walk (move it to a shared place); the cargo-tile hook.rs Unix socket pattern if a socket is needed. No Codex workers now: write the code yourself. First step: write a phased plan for crates/cargo-tonnage, send it to me and to dwight with the plan time, then start phase 1. My estimate for a first version: 4 to 6 work days.
