{
  pkgs,
  buildTools,
  compileEnv,
  hostBuildScriptsSkipped,
  cross,
  clippyRun,
  releaseClippyPackages,
  ...
}:
{
  name = "clippy";
  usage = "[args...]";
  help = "cargo clippy over every target, for Linux and the Mac from either, with lune's voice and without, warnings denied";
  tools = [ cross.toolchain ] ++ buildTools ++ [ pkgs.git ];
  text = ''
    ${compileEnv}
    status=0
    cargo clippy --locked ${clippyRun} "$@" -- -D warnings || status=$?
    cargo clippy --config ${hostBuildScriptsSkipped} --locked --no-deps ${releaseClippyPackages} --release -- -D warnings || status=$?
    if [ "$status" -eq 0 ]; then
      case " $* " in
        *" --allow-dirty "*) ;;
        *" --fix "*) set -- --allow-dirty "$@" ;;
      esac
    fi
    cargo clippy --locked ${clippyRun} --no-default-features "$@" -- -D warnings || status=$?
    echo "dev clippy: linting for ${cross.target}" >&2
    cargo clippy --config ${cross.buildScriptsSkipped} --locked ${clippyRun} --target ${cross.target} "$@" -- -D warnings || status=$?
    cargo clippy --config ${cross.buildScriptsSkipped} --locked ${clippyRun} --no-default-features --target ${cross.target} "$@" -- -D warnings || status=$?
    cargo clippy --config ${cross.buildScriptsSkipped} --locked --no-deps ${releaseClippyPackages} --target ${cross.target} --release -- -D warnings || status=$?
    exit "$status"
  '';
}
