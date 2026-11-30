{
  pkgs,
  buildTools,
  compileEnv,
  nextest,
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
    pkgs.cargo-nextest
    nextest
  ];
  inheritPath = true;
  text = ''
    ${compileEnv}
    dir="$(cd "''${1:-$DEV_HERE}" && pwd -P)"
    LUNE_SKILLS_DIR="$dir" lune-nextest --lib --run-ignored only \
      -E 'package(luned) & test(=skills::tests::the_finder_finds_what_claude_code_runs)'
  '';
}
