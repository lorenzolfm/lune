# AGENTS.md

## Static Site Validation

When modifying files under `site/` or `.github/workflows/site.yml`, run the local site checks. The `validate` job in `.github/workflows/site.yml` also checks the packaged ARM64 site.

```sh
node --check site/app.js
node site/validate.js
docker build site
```

- `node --check site/app.js` verifies JavaScript syntax in `site/app.js`.
- `node site/validate.js` uses Docker Buildx to build for `linux/arm64` and checks the exported Nginx document root. Docker verifies the build inputs. The validator checks local asset URLs, runs the app’s startup assertions, and clicks each mode tab.
- To check a document root you already have, pass its path. For example, `node site/validate.js site` checks the working tree without building an image.
- `docker build site` validates the static site container image build without pushing.

## Repository Lint Rules

- Run `nix build .#checks.x86_64-linux.comments` to verify comment and script rules enforced by `nix/comments.nix`.
- Do not add comments to code or workflow YAML files (including inline `run:` blocks), and do not add standalone `.sh` or `.bash` scripts.

## Pull Request Platform Validation

Ready-for-review pull requests run `garimpo / all` (`x86_64-linux`) alongside `.github/workflows/ci.yml`, which runs `daemon` on `ubuntu-24.04-arm` (`aarch64-linux`) and `macos-latest` (`aarch64-darwin`), runs `ios` on `xcode-27` for in-repository pull requests touching iOS inputs, and reports the combined `platforms` check. Draft pull requests skip `daemon` and `ios` until marked ready for review, and docs-only pull requests pass `platforms` immediately.

- Run `nix build .#checks.<system>.luned` (for example `nix build .#checks.aarch64-darwin.luned` or `nix build .#checks.aarch64-linux.luned`) to verify daemon builds and tests locally for your platform.
- Run `dev ios` on macOS to verify the iOS simulator build locally.
- Run `dev ci` to inspect both `garimpo / all` and the GitHub Actions pull request run.
