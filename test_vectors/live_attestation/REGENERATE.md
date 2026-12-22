# `test_vectors/live_attestation/`

Frozen known-answer vectors for `hippius-types`, copied from `thenervelab/hippius-cvm`
(`test_vectors/live_attestation/`), which owns the crate and the full set (later schema versions live there).
`hippius-types/tests/*_kat.rs` checks this crate's encoder against them byte for byte, so a
drift from the other implementations fails CI.

Don't regenerate here. If an encoding changes on purpose, regenerate in `hippius-cvm` and copy
the files over.
