# Vendored `tinyasr`

`vendor/tinyasr/` contains an unmodified copy of `src/`, `Cargo.toml`, `LICENSE`,
and `README.md` from [`dkaraush/tinyasr`](https://github.com/dkaraush/tinyasr).

- **Commit**: `c2e03f26442ab2e4b9e14c3919a85eede2f86d84` (2026-12-29)
- **License**: Apache-2.0 (relicensed from GPL-3.0-or-later in commit `ded454fb883c967cbb970a866170ada4b7f85fc9`)
- **Reason**: `tinyasr` 0.1.0 on crates.io is GPL-3.0-or-later, and the upstream Git repository stores ~1.4 GB of model weights that a Git dependency would vendor into Nix builds.
