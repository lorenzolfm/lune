# AGENTS.md

## Static Site Validation

When modifying files under `site/` or `.github/workflows/site.yml`, run the same validation checks executed by the `validate` job in `.github/workflows/site.yml`:

```sh
node --check site/app.js
node site/validate.js
docker build site
```

- `node --check site/app.js` verifies JavaScript syntax in `site/app.js`.
- `node site/validate.js` executes `site/app.js` DOM assertions against `site/index.html` and verifies all `COPY` sources in `site/Dockerfile` and local assets referenced by `site/index.html`.
- `docker build site` validates the static site container image build without pushing.

## Repository Lint Rules

- Run `nix build .#checks.x86_64-linux.comments` to verify comment and script rules enforced by `nix/comments.nix`.
- Do not add comments to code or workflow YAML files (including inline `run:` blocks), and do not add standalone `.sh` or `.bash` scripts.
