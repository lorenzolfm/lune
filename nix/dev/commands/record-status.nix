{
  pkgs,
  buildTools,
  compileEnv,
  devPackages,
  ...
}:
{
  name = "record-status";
  usage = "<claude|pi|agy|codex> [-- <launcher> [args...]]";
  help = "drive the installed agent, or the launcher that starts it for the turns that reach a model (it then picks the model), through each step of the status ladder in a terminal that answers OSC 7501, and write its rungs' recordings for luned's scenario suite; it spends model tokens, so CI never runs it";
  tools = buildTools ++ [
    pkgs.coreutils
    pkgs.jq
  ];
  inheritPath = true;
  text = ''
    ${compileEnv}
    if (( $# < 1 )); then
      echo "usage: dev record-status <claude|pi|agy|codex> [-- <launcher> [args...]]" >&2
      exit 2
    fi
    cargo build --locked --quiet ${devPackages} --example record_status
    target="$(cargo metadata --locked --no-deps --format-version 1 | jq -r .target_directory)/debug"
    exec "$target/examples/record_status" "$@"
  '';
}
