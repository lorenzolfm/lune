{
  pkgs,
  buildTools,
  compileEnv,
  devPackages,
  ...
}:
{
  name = "skills";
  usage = "[dir]";
  help = "check the menu's skill finder against what claude runs in dir";
  tools = buildTools ++ [
    pkgs.bash
    pkgs.findutils
    pkgs.gawk
    pkgs.git
    pkgs.gnused
  ];
  inheritPath = true;
  text = ''
    ${compileEnv}
    dir="$(cd "''${1:-$DEV_HERE}" && pwd -P)"
    test=skills::tests::the_finder_finds_what_claude_code_runs
    passed="$(
      LUNE_SKILLS_DIR="$dir" cargo test --locked ${devPackages} --lib "$test" -- --ignored --exact |
        tee /dev/stderr |
        awk '$1 == "test" && $2 == "result:" { sum += $4 } END { print sum + 0 }'
    )"
    if [ "$passed" != 1 ]; then
      echo "dev skills: $passed tests passed, not just luned's $test; was it renamed?" >&2
      exit 1
    fi
  '';
}
