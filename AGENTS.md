# Agent and Contributor Guide

All local development and CI-parity checks run through the flake-pinned `dev` CLI (`nix develop` or `direnv`).

## Local CI-Parity Commands

Enter the Nix shell (`nix develop`) or invoke `dev` recipes directly:

| Command | What it checks |
| --- | --- |
| `dev fmt --check` | Rust (`cargo fmt --all --check`), Nix (`nixfmt --check`), and Proto (`buf format --diff --exit-code proto`). Run `dev fmt` to apply formatting. |
| `dev lint` | `statix`, `deadnix`, `lune-comments`, Cargo profile parity, the paths in `ci.toml`, embedded Markdown CI parity, Swift (`swift-format` / `swiftlint`), TypeScript extensions, workflows (`actionlint` / `shellcheck`), site checks, and `buf breaking` against `origin/main` (`dev lint --breaking` runs `buf breaking` alone). |
| `dev clippy` | `cargo clippy --locked` across Linux and macOS targets, default and `--no-default-features`, dev and release daemon profiles, with `-D warnings`. |
| `dev deny` | `cargo deny --locked check` over `Cargo.lock` (advisories, bans, licenses, sources). |
| `dev test` | Workspace tests on `cargo-nextest` (with leak checks for `lune-mux`) followed by doctests. Use `dev test -P quick` to skip slow tests while iterating. |
| `dev verify` | Model-checks the TLA+ specifications in `tla/` with `everystate`. |
| `dev hooks run` | Runs the Nix-built `pre-commit` hook on demand (`dev fmt --check` and `dev lint`). |

## Pre-Commit Hooks vs. Pre-Push Verification

Entering `nix develop` (or `direnv` via `.envrc`) automatically runs `dev hooks install`, setting local Git `core.hooksPath` to the Nix-built hooks directory so commits work across `wt` worktrees and outside `nix develop`.

- If a custom `core.hooksPath` is already configured, `shellHook` warns and leaves it untouched. Run `dev hooks install --force` to replace it.
- Client-side hooks already in the checkout's own `.git/hooks`, such as the `post-checkout` hook of `wt`, still run. An existing `pre-commit` hook there runs after lune's checks pass.
- All worktrees share one hook, built from the checkout whose shell was entered last. `dev hooks status` says `outdated` where that is not this checkout's build.
- `dev hooks uninstall` removes lune's local `core.hooksPath`. The next `nix develop` installs it again unless a custom `core.hooksPath` is set.
- The `pre-commit` hook runs fast checks only (`dev fmt --check` and `dev lint`) to keep commits quick.
- Before pushing or opening a pull request, run the full Rust and TLA+ checks as well:
  - `dev clippy`
  - `dev deny`
  - `dev test`
  - `dev verify`

## Static Site Validation

When modifying files under `site/` or `.github/workflows/site.yml`, run the local site checks. The `validate` job in `.github/workflows/site.yml` also checks the packaged ARM64 site.

```sh
node --check site/app.js
node site/validate.js
docker build site
```

- `node --check site/app.js` verifies JavaScript syntax in `site/app.js`.
- `node site/validate.js` uses Docker Buildx to build for `linux/arm64` and checks the exported Nginx document root. Docker verifies the build inputs. The validator checks the markup, the link-preview card, every local asset and font URL, text and focus contrast, and that all text shows without JavaScript. It then runs the app: with reduced motion, in short landscape windows, scrolling down and back up on wide and narrow screens, switching between the static and scrolling page, and with each copy button.
- To check a document root you already have, pass its path. For example, `node site/validate.js site` checks the working tree without building an image.
- `docker build site` validates the static site container image build without pushing.

## Garimpo Image Validation

When modifying `fuzz/`, `nix/garimpo.nix`, `garimpo.toml`, or inputs to the targets in that manifest, run the local Garimpo image smoke test on Linux. The `validate` job in `.github/workflows/garimpo.yml` runs only `fuzzSmoke` on matching pull requests. It runs the full check on `main` before publishing.

```sh
nix build -L -f nix/garimpo.nix smoke && ./result/bin/check-garimpo-images
```

## Repository Lint Rules

`nix build -L .#checks.x86_64-linux.lint` runs every check that only reads files, side by side: `advisories`, `cached`, `ci-cache`, `ci-paths`, `code-markdown`, `comments`, `deadnix`, `deny`, `fmt-nix`, `fmt-proto`, `fmt-rust`, `nextest-cleanup`, `profiles`, `release-eval`, `site`, `statix`, `swift`, `tla`, `typescript` and `workflows`. They all run even if one fails, and the last line of the log names the ones that failed. `nix build -L .#checks.x86_64-linux.lint.<name>` runs one alone. Add a new check of this kind to `nix/lint.nix`, with only the files it reads as its `src`.

- Run `nix build .#checks.x86_64-linux.lint.ci-cache` to verify GitHub Actions cache write policies across `.github/workflows/`.
- Run `nix build .#checks.x86_64-linux.lint.workflows` to validate workflow files with `actionlint` and `shellcheck`, and `install.sh` with `shellcheck`. It also checks that `.github/workflows/advisories.yml` extracts the pinned base image from `site/Dockerfile`, so run it or `dev lint` when modifying either file.
- Run `nix build .#checks.x86_64-linux.lint.comments` to verify comment and script rules enforced by `nix/comments.nix`.

## Platform Validation

Ready-for-review pull requests run `garimpo / all`, which covers `x86_64-linux`. Garimpo skips drafts. If a pull request or a push to `main` changes what the iOS app is built from, the `ios` step in `ci.toml` also builds the simulator app and runs its unit tests (`LuneTests`) in a simulator. Pushes to `main` also build the release dependencies (`packages.x86_64-linux.luned-deps`) in `package-linux-deps` and then `packages.x86_64-linux.luned` in `package-linux`, run every macOS test (`packages.aarch64-darwin.tests`) in `macos`, and build `packages.aarch64-darwin.luned` in `package-macos` once those tests pass. All three Mac steps run on one Mac that takes one job at a time, so a pull request that needs `ios` stays pending while that Mac is asleep or offline. `.github/workflows/ci.yml` runs on pushes to `main` alone, and builds, checksums and attests the release on all three systems.

No pull request check builds the daemon for macOS or runs the iOS UI tests (`ChatTests`), and no CI runs the `aarch64-linux` tests, so check those yourself when a change can affect them:

- Run `nix build .#packages.<system>.tests` (for example `nix build .#packages.aarch64-darwin.tests` or `nix build .#packages.aarch64-linux.tests`) to build and run every test for your platform. It holds two checks: `cargo-tests` runs every test, and its build runs the doctests, while `cargo-tests-voiceless` runs the `lune` library's tests without default features.
- Run `dev ios` on macOS to verify the iOS simulator build locally.
- Run `dev ios test` on macOS to build the app and run `LuneTests`, as the `ios` step does. It makes a simulator for the run, turns accessibility on in it so that SwiftUI builds the tree the accessibility tests read, and deletes it afterwards, also when the run fails or is stopped. The results are in `ios/build/LuneTests.xcresult`.
- Run `dev ci` to inspect `garimpo / all`, and on `main` the release build too.
- `when.paths` of the `ios` step in `ci.toml` lists what the app is built from. `nix/ios-inputs.nix` takes the crates from the Cargo manifests and holds the other inputs. `dev lint` and the `ci-paths` lint name each path to add to or remove from `ci.toml`. Add a new input that isn't a crate to both files by hand.
- `ci-paths` checks the paths of the `breaking` step the same way, against `nix/ci-paths.nix`. `dev lint` reads that file from the checkout it runs in, so the hook that all worktrees share holds each one to its own `ci.toml`.
- A pull request runs `clippy-release` and `clippy-cross-release` only if it changes one of their paths under `[nix.when]` in `ci.toml`: a manifest, a build file, or a file that mentions `debug_assertions`. No other code differs in a release build. `ci-paths` names a file that is missing there. A push to `main` always runs both, and `dev clippy` runs them locally.

## `lune-comments` Guardrails

`dev lint` and CI (`nix build .#checks.x86_64-linux.lint.comments`) enforce strict `ast-grep` rules defined in `nix/comments.nix` and `.config/ast-grep/`:

- **No comments in source files**: Comments are forbidden in Rust (including `#[doc = ...]`), Nix (including `#` comments inside indented `'' ... ''` bash strings), Swift, TypeScript, JavaScript, Proto, TOML, YAML (including workflow `run:` blocks), Dockerfile, Fish, TLA+, CSS, HTML, JSON, and VHS tapes. Express intent through names, types, and tests.
- **No standalone shell scripts**: Standalone `*.sh` and `*.bash` files are rejected, except the root `install.sh`, which must run without Nix. Other shell scripts must live inline in `.nix` files via `pkgs.writeShellApplication`.
- **No rule suppressions**: `ast-grep-ignore` directives anywhere in checked files fail the check.
- **Every tracked non-skipped file must have a matching rule**: Only `LICENSE`, `*.lock`, `*.md`, `*.png`, `*.svg`, `*.webp`, and `*.woff2` are skipped.
- **Flake input parity**: Do not add new inputs to `flake.nix` without keeping exact 1:1 parity between `flake.lock` nodes and direct `flake.nix` inputs.
