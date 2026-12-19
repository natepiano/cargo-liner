# sccache_stats

Cargo Port and Cargo Tile use this crate to read sccache statistics.

`show_stats()` runs `sccache --show-stats` and returns the process output.
The command can start a server.
Cargo Tile checks for a running server before it calls `show_stats()`.

`split_aligned_stat()` separates a label from its value at a gap of two or more whitespace characters.
Each application selects the fields it displays.
