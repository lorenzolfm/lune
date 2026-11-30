{ pkgs, ... }:
let
  tla = import ../../tla.nix { inherit pkgs; };
in
{
  name = "verify";
  usage = "";
  help = "model-check the TLA+ specs in tla/ with everystate: each holds with every guard on, and breaks without any one";
  tools = [ tla.check ];
  text = ''
    if (( $# != 0 )); then
      echo "usage: dev verify" >&2
      exit 2
    fi
    lune-tla tla
  '';
}
