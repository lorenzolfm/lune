# Agent and Contributor Guide

All local development and CI-parity checks run through the flake-pinned `dev` CLI (`nix develop` or `direnv`).

## Local CI-Parity Commands

Enter the Nix shell (`nix develop`) or invoke `dev` recipes directly:

| Command | What it checks |
| --- | --- |
| `dev fmt --check` | Rust (`cargo fmt --all --check`), Nix (`nixfmt --check`), and Proto (`buf format --diff --exit-code proto`). Run `dev fmt` to apply formatting. |
| `dev lint` | `statix`, `deadnix`, `lune-comments`, Cargo profile parity, iOS CI input filter parity, Swift (`swift-format` / `swiftlint`), TypeScript extensions, and `buf breaking` against `origin/main` (`dev lint --breaking` runs `buf breaking` alone). |
| `dev clippy` | `cargo clippy --locked` across Linux and macOS targets, default and `--no-default-features`, dev and release daemon profiles, with `-D warnings`. |
| `dev deny` | `cargo deny --locked check` over `Cargo.lock` (advisories, bans, licenses, sources). |
| `dev test` | Workspace tests on `cargo-nextest` (with leak checks for `lune-mux`) followed by doctests. Use `dev test -P quick` to skip slow tests while iterating. |
| `dev verify` | Model-checks the TLA+ specifications in `tla/` with `everystate`. |
| `dev hooks run` | Runs the Nix-built `pre-commit` hook on demand (`dev fmt --check` and `dev lint`). |

## Pre-Commit Hooks vs. Pre-Push Verification

Entering `nix develop` (or `direnv` via `.envrc`) automatically runs `dev hooks install`, setting local Git `core.hooksPath` to the Nix-built hooks directory so commits work across `wt` worktrees and outside `nix develop`.

- If a custom `core.hooksPath` is already configured, `shellHook` warns and leaves it untouched. Run `dev hooks install --force` to replace it.
- Use `dev hooks status` to inspect the active hooks path and `dev hooks uninstall` to remove lune's local `core.hooksPath`.
- The `pre-commit` hook runs fast checks only (`dev fmt --check` and `dev lint`) to keep commits quick.
- Before pushing or opening a pull request, run the full Rust and TLA+ checks as well:
  - `dev clippy`
  - `dev deny`
  - `dev test`
  - `dev verify`

## `lune-comments` Guardrails

`dev lint` and CI (`checks.x86_64-linux.comments`) enforce strict `ast-grep` rules defined in `nix/comments.nix` and `.config/ast-grep/`:

- **No comments in source files**: Comments are forbidden in Rust (including `#[doc = ...]`), Nix (including `#` comments inside indented `'' ... ''` bash strings), Swift, TypeScript, JavaScript, Proto, TOML, YAML (including `run:` blocks), Dockerfile, Fish, TLA+, CSS, HTML, JSON, and VHS tapes. Express intent through names, types, and tests.
- **No standalone shell scripts**: Standalone `*.sh` and `*.bash` files are rejected. Shell scripts must live inline in `.nix` files via `pkgs.writeShellApplication`.
- **No rule suppressions**: `ast-grep-ignore` directives anywhere in checked files fail the check.
- **Every tracked non-skipped file must have a matching rule**: Only `LICENSE`, `*.lock`, `*.md`, `*.png`, and `*.svg` are skipped.
- **Flake input parity**: Do not add new inputs to `flake.nix` without keeping exact 1:1 parity between `flake.lock` nodes and direct `flake.nix` inputs.
