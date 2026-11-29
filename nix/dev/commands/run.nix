{
  pkgs,
  buildTools,
  compileEnv,
  testRun,
  ...
}:
{
  name = "run";
  usage = "[args...]";
  help = "the daemon, luned built with the packages the tests build";
  tools = buildTools ++ [
    pkgs.git
    pkgs.jq
  ];
  inheritPath = true;
  text = ''
    ${compileEnv}
    cargo build --locked ${testRun}
    target="$(cargo metadata --locked --no-deps --format-version 1 | jq -r .target_directory)/debug"
    exec "$target/luned" "$@"
  '';
}
