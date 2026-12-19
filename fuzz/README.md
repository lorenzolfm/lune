# Scheduled mux checks

From the repository root on Linux, build both images with Nix and run the same offline check as the publisher. Docker loads the images as `lune-fuzz:local` and `lune-mutants:local`.

```sh
nix build -L -f nix/garimpo.nix smoke
./result/bin/check-garimpo-images
```

The check runs both fuzzers briefly, then runs the clean mux tests and one mutation shard. A mutant that survives or times out (cargo-mutants exit codes 2 and 3) does not stop the images from being published; any other failure does. The mutation image includes the Cargo sources, toolchain, Ghostty library, nextest and the repository's `.cargo/mutants.toml`. Both containers run as UID 65532 with a read-only root, writable `/tmp` and `/data`, and no network.

## Select a slot

The Garimpo images workflow pushes both the commit and `main` tags to GHCR after the checks pass on `main`. Before the first scheduled run, verify that workers can pull both packages anonymously. Sync the Lune project from `garimpo.toml`, then select a target in Garimpo.

| Target | What it checks | Default slot | CPU | Memory |
| --- | --- | --- | --- | --- |
| `screen_write` | Writes, resizes, scrolling, cell widths and cursor bounds | 30 min | 1 | 1 GiB |
| `frame_delta` | Applying changed rows to a prior frame gives the full frame, including for lagging and scrolled viewers | 30 min | 1 | 1 GiB |
| `lune-mux-mutants` | The mux tests catch changes to mux code | 60 min | 2 | 4 GiB |

The fuzz harness is excluded in `.cargo/mutants.toml`, so `dev mutants` skips it too. `garimpo.toml` also excludes `process/macos.rs`, because the Linux image never compiles it.

Use Garimpo's rotating shards for the mutation schedule. Start with 16 shards so a slot runs about 100 mutants. Garimpo enforces the slot deadline and stops mutations at the end of the slot. The fuzzers also have a 10-second timeout per input.

## Replay a fuzz finding

Use the image tagged with the finding's commit. For example, after downloading a `frame_delta` input to `case`, run the fuzzer directly with the saved bytes.

```sh
docker run --rm --network none --read-only --user "$(id -u):$(id -g)" -v "$PWD/case:/case:ro" \
  --entrypoint /targets/frame_delta "ghcr.io/lorenzolfm/lune-fuzz:$SHA" /case
```

Both targets read at most 4,096 bytes and execute at most 128 operations. Byte 0 draws; in `frame_delta`, every second draw also catches up a lagging viewer, and writes, resizes and scrolls between draws stay unread. Bytes 1, 2 and 3 consume one argument for a resize, scroll offset or dictionary index. For an opcode `n` above 3, the next `n - 3` bytes form a raw write, truncated at the end of the input. Consecutive writes can split a UTF-8 character or terminal escape.
