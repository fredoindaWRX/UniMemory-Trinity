# Trinity

Private research prototype for VICE UniMemory Trinity.

**Separate from the UniMemory desktop app.** The UniMemory desktop app (`UniMemory.exe` / `UniMemory.dll`, repository `VICE-UniMemory-0.1.0-preview`) is its own project. This suite contains none of its code or binaries, builds without it, and is never installed into it. The one point of contact is optional: `crates/trinity-protocol/tests/um_compat.rs` checks that Trinity reads the app's off/shadow/on mode text the same way, and only when `UNIMEMORY_DLL` names that DLL; otherwise it skips.

- `docs/TRINITY-RND.md`: part 1, prior art, architecture, lending model.
- `docs/PROOF-CARRYING-LOANS.md`: part 2, recovery certificates, falsification, measurements.

- `crates/trinity-protocol`: shared types and the lending decision model.
- `crates/trinity-genesis`: read-only platform discovery; prints a JSON manifest.
- `crates/trinity-foundation`: read-only GPU and memory observer; bound calibration from recorded samples; shadow-mode lending replay.
- `crates/trinity-trial`: two test programs sharing the RTX 4080, for the lending trial.
- `crates/trinity-suite`: the suite, one program `trinity` with the three layers talking over one bus.
- `vm/noriOS/`: the same parts built into a copy of the Nori OS USB image and booted in the VM (report section 15).
- `vm/`: the real firmware part (UEFI program) and kernel part (Linux module), built and run in a virtual machine only.
- `out/`: evidence produced on this PC.

Build and test (offline). If the checkout path is long, set a short build
directory first or the MSVC linker fails with LNK1104:

    $env:CARGO_TARGET_DIR = "C:\tt"
    cargo test --offline
    cargo run --offline --release -p trinity-genesis -- --out out\genesis-manifest.json
    cargo run --offline --release -p trinity-foundation -- --seconds 20 --out out\foundation-observe.jsonl
    cargo run --offline --release -p trinity-protocol --example falsify

Shadow-mode lending against the renderer's recorded recovery timings
(decides and logs only; how the timings are recorded is in
`..\recovery-timings\README.md`):

    cargo run --offline --release -p trinity-foundation -- shadow ..\recovery-timings\timings.csv
    cargo run --offline --release -p trinity-foundation -- shadow ..\recovery-timings\timings.csv --quantile 0.999 --margin 1.25

The suite (default mode `shadow`: decides and logs, changes nothing). Panel at
http://127.0.0.1:9979, programs connect on 127.0.0.1:9978 with JSON lines:

    cargo run --offline --release -p trinity-suite -- run
    cargo run --offline --release -p trinity-suite -- run --mode on
    cargo run --offline --release -p trinity-suite -- status

The real firmware and kernel parts, in the VM (QEMU in the WSL distro NoriOSBuild):

    cd vm\genesis-efi; $env:CARGO_TARGET_DIR = "C:\tt-efi"; cargo build --release --target x86_64-unknown-uefi
    wsl -d NoriOSBuild -u root -- bash /mnt/c/Users/Studio/Desktop/INVENTIONS/UniMemory-Trinity/trinity/vm/build.sh
    wsl -d NoriOSBuild -u root -- bash /mnt/c/Users/Studio/Desktop/INVENTIONS/UniMemory-Trinity/trinity/vm/run.sh /root/trinity-vm/boot1.log fresh
    wsl -d NoriOSBuild -u root -- bash /mnt/c/Users/Studio/Desktop/INVENTIONS/UniMemory-Trinity/trinity/vm/run.sh /root/trinity-vm/boot2.log

Trinity inside a copy of the Nori OS image (the original is only read):

    wsl -d NoriOSBuild -u root -- bash /mnt/c/Users/Studio/Desktop/INVENTIONS/UniMemory-Trinity/trinity/vm/noriOS/make-image.sh
    wsl -d NoriOSBuild -u root -- bash /mnt/c/Users/Studio/Desktop/INVENTIONS/UniMemory-Trinity/trinity/vm/noriOS/run.sh /root/trinity-vm/noriOS/boot1.log fresh
    wsl -d NoriOSBuild -u root -- bash /mnt/c/Users/Studio/Desktop/INVENTIONS/UniMemory-Trinity/trinity/vm/noriOS/run.sh /root/trinity-vm/noriOS/boot2.log

Compatibility check against a real UniMemory DLL:

    $env:UNIMEMORY_DLL = "C:\path\to\UniMemory.dll"
    cargo test --offline -p trinity-protocol --test um_compat -- --nocapture
