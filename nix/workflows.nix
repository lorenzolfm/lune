{ pkgs }:
pkgs.writeShellApplication {
  name = "lune-workflows";
  inheritPath = false;
  runtimeInputs = [
    pkgs.actionlint
    pkgs.bash
    pkgs.coreutils
    pkgs.findutils
    pkgs.gawk
    pkgs.git
    pkgs.shellcheck
    pkgs.yq-go
  ];
  text = ''
    git ls-files -z --cached --others --exclude-standard -- \
      ':(glob).github/workflows/*.yml' ':(glob).github/workflows/*.yaml' |
      while IFS= read -r -d "" path; do
        if [[ -e $path || -L $path ]]; then
          printf '%s\0' "$path"
        fi
      done |
      xargs -0 -r actionlint -config-file .github/actionlint.yaml -shellcheck shellcheck

    platform="$(yq eval '.jobs.container.env.TRIVY_PLATFORM // ""' .github/workflows/advisories.yml)"
    extract_step="$(yq eval '.jobs.container.steps[] | select(.name == "Extract pinned base image from site/Dockerfile") | .run // ""' .github/workflows/advisories.yml)"
    if [[ -z $platform ]]; then
      echo "lune-workflows: missing jobs.container.env.TRIVY_PLATFORM in .github/workflows/advisories.yml" >&2
      exit 1
    fi
    if [[ -z $extract_step ]]; then
      echo "lune-workflows: missing Extract pinned base image from site/Dockerfile step in .github/workflows/advisories.yml" >&2
      exit 1
    fi
    output="$(mktemp)"
    trap 'rm -f "$output"' EXIT
    GITHUB_OUTPUT="$output" TRIVY_PLATFORM="$platform" bash -c "$extract_step"
    if ! IFS= read -r line <"$output" || [[ ! $line =~ ^image=[[:alnum:]][[:alnum:]._:/-]*@sha256:[0-9a-f]{64}$ ]]; then
      echo "lune-workflows: advisories image extraction produced invalid GITHUB_OUTPUT: ''${line:-<empty>}" >&2
      exit 1
    fi
  '';
}
