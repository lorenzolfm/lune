{ pkgs }:
pkgs.writeShellApplication {
  name = "lune-workflows";
  inheritPath = false;
  runtimeInputs = [
    pkgs.actionlint
    pkgs.findutils
    pkgs.git
    pkgs.shellcheck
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
  '';
}
