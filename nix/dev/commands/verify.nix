{ pkgs, ... }:
let
  tla = import ../../tla.nix { inherit pkgs; };
in
{
  name = "verify";
  usage = "[<Spec>.<Guard>]";
  help = "model-check the TLA+ specs in tla/ with everystate: each holds with every guard on, and breaks without any one; with <Spec>.<Guard>, run that guard's broken config and print its counterexample";
  tools = [ tla.check ];
  text = ''
    if (( $# > 1 )); then
      echo "usage: dev verify [<Spec>.<Guard>]" >&2
      exit 2
    fi
    lune-tla tla "$@"
  '';
}
