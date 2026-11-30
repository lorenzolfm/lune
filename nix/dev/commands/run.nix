{
  pkgs,
  buildTools,
  compileEnv,
  devPackages,
  ...
}:
{
  name = "run";
  usage = "[args...]";
  help = "the daemon, luned built with every package dev install and the tests build, so they share dependencies";
  tools = buildTools ++ [
    pkgs.git
    pkgs.jq
  ];
  inheritPath = true;
  text = ''
    ${compileEnv}
    cargo build --locked ${devPackages}
    target="$(cargo metadata --locked --no-deps --format-version 1 | jq -r .target_directory)/debug"
    exec "$target/luned" "$@"
  '';
}
