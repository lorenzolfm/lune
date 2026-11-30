{ pkgs }:
let
  inherit (pkgs) lib;
  version = "0.4.3";
  platforms = {
    x86_64-linux = "linux-x64";
    aarch64-linux = "linux-arm64";
    x86_64-darwin = "darwin-x64";
    aarch64-darwin = "darwin-arm64";
  };
  inherit (pkgs.stdenv.hostPlatform) system;
  platform =
    platforms.${system}
      or (throw "nix/tla.nix: everystate ${version} ships no binary for ${system}; it has ${builtins.toJSON (builtins.attrNames platforms)}");
  everystate = pkgs.stdenvNoCC.mkDerivation {
    pname = "everystate";
    inherit version;
    src = pkgs.fetchurl {
      url = "https://registry.npmjs.org/everystate/-/everystate-${version}.tgz";
      hash = "sha512-zG2jpVd194+ZAItfGB7wwMhJmUwHD32QBIZpa1rTS/hBhr1L+Do/69l+g4lu0VyPQ9rz6t4lSMF3G7tt+4SK8g==";
    };
    dontConfigure = true;
    dontBuild = true;
    dontFixup = true;
    installPhase = ''
      install -Dm755 native/${platform}/everystate "$out/bin/everystate"
    '';
    meta = {
      description = "TLA+ model checker with a TLC command line";
      homepage = "https://github.com/mattzcarey/everystate";
      license = lib.licenses.mit;
      mainProgram = "everystate";
      platforms = builtins.attrNames platforms;
    };
  };
in
{
  inherit everystate;
  check = pkgs.writeShellApplication {
    name = "lune-tla";
    runtimeInputs = [
      everystate
      pkgs.coreutils
      pkgs.gawk
      pkgs.gnugrep
      pkgs.jq
    ];
    text = ''
      if (( $# != 1 )); then
        echo "usage: lune-tla <folder of specs>" >&2
        exit 2
      fi
      cd "$1"
      shopt -s nullglob

      status=0
      fail() {
        echo "lune-tla: $1" >&2
        status=1
      }

      guards() {
        awk '/^CONSTANTS/ { on = 1; next } /^[A-Z_]+/ { on = 0 } on && $2 == "=" && $3 == "TRUE" { print $1 }' "$1"
      }

      invariants() {
        awk '/^INVARIANTS?$/ { on = 1; next } /^[A-Z_]+/ { on = 0 } on && NF == 1 { print $1 }' "$1"
      }

      listed() {
        local wanted="$1" item
        shift
        for item in "$@"; do
          if [[ $item == "$wanted" ]]; then
            return 0
          fi
        done
        return 1
      }

      check() {
        local spec="$1" config="$2" said code=0
        said="$(everystate -json -workers auto -config "$config" "$spec.tla")" || code=$?
        jq -r --arg code "$code" '[.status, (.name // "-"), (.distinct | tostring), $code] | @tsv' <<<"$said" 2>/dev/null ||
          printf 'unreadable\t-\t-\t%s\n' "$code"
      }

      specs=(*.tla)
      if (( ''${#specs[@]} == 0 )); then
        echo "lune-tla: $PWD holds no .tla spec" >&2
        exit 1
      fi

      declare -A known=()
      for path in "''${specs[@]}"; do
        spec="''${path%.tla}"
        known[$spec]=1
        if [[ ! -f $spec.cfg ]]; then
          fail "$spec.tla has no $spec.cfg to check it with every guard on"
          continue
        fi
        IFS=$'\t' read -r verdict _ distinct code < <(check "$spec" "$spec.cfg")
        if [[ $verdict == ok && $code == 0 ]]; then
          echo "$spec: every invariant holds over $distinct distinct states"
        else
          fail "$spec.cfg: expected every invariant to hold, everystate says $verdict (exit $code); run everystate -workers auto -config $spec.cfg $spec.tla"
        fi
      done

      declare -A broken=()
      for config in broken/*.cfg; do
        name="''${config#broken/}"
        name="''${name%.cfg}"
        spec="''${name%%.*}"
        guard="''${name#*.}"
        if [[ $name != *.* || $guard == *.* || -z ''${known[$spec]-} ]]; then
          fail "$config: name it broken/<Spec>.<Guard>.cfg after a spec in $PWD"
          continue
        fi
        mapfile -t guarded < <(guards "$spec.cfg")
        if ! listed "$guard" "''${guarded[@]}"; then
          fail "$config: $spec.cfg sets no guard $guard = TRUE"
          continue
        fi
        if ! grep -Eq "^[[:space:]]+$guard = FALSE$" "$config"; then
          fail "$config: sets no $guard = FALSE"
          continue
        fi
        mapfile -t expected < <(invariants "$config")
        IFS=$'\t' read -r verdict invariant _ code < <(check "$spec" "$config")
        if [[ $verdict != invariant ]]; then
          fail "$config: expected ''${expected[*]} to break without $guard, everystate says $verdict (exit $code)"
          continue
        fi
        if [[ $code != 12 ]]; then
          fail "$config: everystate reports $invariant broken but exits $code, not 12"
          continue
        fi
        if ! listed "$invariant" "''${expected[@]}"; then
          fail "$config: expected ''${expected[*]} to break without $guard, but $invariant broke"
          continue
        fi
        broken[$spec.$invariant]=1
        echo "$spec without $guard: $invariant breaks"
      done

      for spec in "''${!known[@]}"; do
        [[ -f $spec.cfg ]] || continue
        while IFS= read -r guard; do
          [[ -f broken/$spec.$guard.cfg ]] || fail "$spec.cfg: guard $guard has no broken/$spec.$guard.cfg to show what breaks without it"
        done < <(guards "$spec.cfg")
        while IFS= read -r invariant; do
          [[ $invariant == TypeOK || -n ''${broken[$spec.$invariant]-} ]] ||
            fail "$spec.cfg: no broken/$spec.*.cfg breaks $invariant, so nothing shows it can fail"
        done < <(invariants "$spec.cfg")
      done

      exit "$status"
    '';
  };
}
