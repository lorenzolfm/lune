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

- Run `nix build .#checks.x86_64-linux.ci-cache` to verify GitHub Actions cache write policies across `.github/workflows/`.
- Run `nix build .#checks.x86_64-linux.workflows` to validate workflow files with `actionlint` and `shellcheck`.
- Run `nix build .#checks.x86_64-linux.comments` to verify comment and script rules enforced by `nix/comments.nix`.
- Do not add comments to code or workflow YAML files (including inline `run:` blocks), and do not add standalone `.sh` or `.bash` scripts.
