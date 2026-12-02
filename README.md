# Trinity

Private research prototype for VICE UniMemory Trinity.

- `docs/TRINITY-RND.md`: part 1, prior art, architecture, lending model.
- `docs/PROOF-CARRYING-LOANS.md`: part 2, recovery certificates, falsification, measurements.

- `crates/trinity-protocol`: shared types and the lending decision model.
- `crates/trinity-genesis`: read-only platform discovery; prints a JSON manifest.
- `crates/trinity-foundation`: read-only GPU and memory observer; bound calibration from recorded samples.
- `out/`: evidence produced on this PC.

Build and test (offline). If the checkout path is long, set a short build
directory first or the MSVC linker fails with LNK1104:

    $env:CARGO_TARGET_DIR = "C:\tt"
    cargo test --offline
    cargo run --offline --release -p trinity-genesis -- --out out\genesis-manifest.json
    cargo run --offline --release -p trinity-foundation -- --seconds 20 --out out\foundation-observe.jsonl
    cargo run --offline --release -p trinity-protocol --example falsify

Compatibility check against a real UniMemory DLL:

    $env:UNIMEMORY_DLL = "C:\path\to\UniMemory.dll"
    cargo test --offline -p trinity-protocol --test um_compat -- --nocapture
