# Scheduled fuzz and mutation checks

From the repository root on Linux, build both images with Nix and run the same offline check as the publisher. Docker loads the images as `lune-fuzz:local` and `lune-mutants:local`.

```sh
nix build -L -f nix/garimpo.nix smoke
./result/bin/check-garimpo-images
```

Pull requests run only the fuzz checks (`fuzzSmoke`). On `main`, `smoke` also runs a small mutation shard through the Garimpo entrypoint before publishing. A surviving mutant or timeout (cargo-mutants exit code 2 or 3) does not block publication. A failed clean baseline does. The images run as UID 65532 with a read-only root, writable `/tmp` and `/data`, and no network.

## Select a slot

The Garimpo images workflow pushes both the commit and `main` tags to GHCR after the checks pass on `main`. Before the first scheduled run, verify that workers can pull both packages anonymously. Sync the Lune project from `garimpo.toml`, then select a target in Garimpo.

| Target | What it checks | Default slot | CPU | Memory |
| --- | --- | --- | --- | --- |
| `screen_write` | Writes, resizes, scrolling, cell widths and cursor bounds | 30 min | 1 | 1 GiB |
| `frame_delta` | Applying changed rows to a prior frame gives the full frame, including for lagging and scrolled viewers | 30 min | 1 | 1 GiB |
| `lune-mux-mutants` | Each crate’s own tests against changes to that crate | 60 min | 12 | 16 GiB |

The fuzzers have a 10-second timeout per input.

## Nightly mutation rotation

Keep the existing target name when syncing `garimpo.toml`. On the desktop batch lane, select **31 rotating shards**, one per idle night. After shard `30/31`, start again at `0/31`. Garimpo supplies the zero-based `--shard` argument for scheduled runs. The image sets `sharding = "round-robin"` in its cargo-mutants configuration to spread the larger crates across nights. Ad hoc runs can omit `--shard`. The slot ends at its deadline (`kill_at_end`). No schedule is enabled here.

On 2026-12-30, cargo-mutants 27.1.0 listed **13,038 mutants** against the sources at `f2c17ab6` with this scope. That gives 420 or 421 per night. Shard `0/31` ran from a cold build on the x86_64 Linux desktop in **37m 26s**, with a cgroup `memory.peak` of **8.84 GiB**. The run used the Nix-built image and Garimpo entrypoint under rootless Podman with the worker’s confinement, outside the scheduler while other builds were running.

| Shard | Clean build | Clean tests | Caught | Survived | Did not compile | Timed out |
| --- | --- | --- | --- | --- | --- | --- |
| `0/31` | 126 s | 15 s | 238 | 103 | 79 | 1 |

Three parallel mutants with four build jobs or test threads each fit 12 CPUs. Keep 16 GiB for the three build trees on executable `/tmp` and compiler peaks, with swap disabled. The hour leaves about 22 minutes for variation in compilation and test timeouts. Only one full shard was measured.

To recount, run `cargo mutants --list --shard 0/1` with the target’s `scope` arguments in `/workspace`. For a run, the entrypoint takes `cargo mutants --shard 0/31` followed by the same arguments. Mount a writable report directory at `/data/projects/lune/reports/$GARIMPO_RUN_ID`. Match `mutants.json` against `outcomes.json` and check `missed.txt` and `diff/` for each survivor’s file, line and change.

The image carries the pinned Rust toolchain, vendored Cargo sources, nextest, Protobuf, Ghostty, CMake, Make and ALSA development files. The target covers `lune-diff`, `lune-domain`, `lune-mux`, `lune-phone`, `lune-protocol`, `lune-voice` and `lune-waits`. The phone crate is the Rust client and its tests run on Linux. The mux and protocol fuzz harnesses and macOS-specific process, terminal and audio code are excluded. The terminal helpers have the same names on both platforms, so the filter also skips their Linux implementations.

| Crate left out | Reason |
| --- | --- |
| `lune` | The CLI integration tests invoke Git and Node.js, neither installed in the image. |
| `luned` | Daemon tests use Git worktrees and read `nix/dev/installed.nix`, which is outside the packaged sources. |
| `lune-macos-proc` | The whole crate is gated on macOS. |
| `lune-phone-bindgen` | The Swift binding generator has no tests and is excluded from the vendored test set. |

## Replay a fuzz finding

Use the image tagged with the finding's commit. For example, after downloading a `frame_delta` input to `case`, run the fuzzer directly with the saved bytes.

```sh
docker run --rm --network none --read-only --user "$(id -u):$(id -g)" -v "$PWD/case:/case:ro" \
  --entrypoint /targets/frame_delta "ghcr.io/lorenzolfm/lune-fuzz:$SHA" /case
```

Both targets read at most 4,096 bytes and execute at most 128 operations. Byte 0 draws; in `frame_delta`, every second draw also catches up a lagging viewer, and writes, resizes and scrolls between draws stay unread. Bytes 1, 2 and 3 consume one argument for a resize, scroll offset or dictionary index. For an opcode `n` above 3, the next `n - 3` bytes form a raw write, truncated at the end of the input. Consecutive writes can split a UTF-8 character or terminal escape.
