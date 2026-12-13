{ pkgs }:
pkgs.writeShellApplication {
  name = "lune-workflows";
  runtimeInputs = [
    pkgs.actionlint
    pkgs.shellcheck
  ];
  text = ''
    exec actionlint -config-file .github/actionlint.yaml -shellcheck shellcheck "$@"
  '';
}
