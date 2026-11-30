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
      pkgs.jq
    ];
    text = ''
      if (( $# < 1 || $# > 2 )); then
        echo "usage: lune-tla <folder of specs> [<Spec>.<Guard>]" >&2
        exit 2
      fi
      cd "$1"
      shopt -s nullglob

      derived="$(mktemp -d)"
      trap 'rm -rf "$derived"' EXIT

      status=0
      fail() {
        echo "lune-tla: $1" >&2
        status=1
      }

      parse() {
        awk -v file="$1" -v whole="$2" '
          /^$/ { next }
          whole && /^(SPECIFICATION Spec|CHECK_DEADLOCK FALSE)$/ { section = ""; next }
          whole && /^CONSTANTS$/ { section = "constants"; next }
          /^INVARIANTS$/ { section = "invariants"; next }
          section == "constants" && /^    [A-Za-z][A-Za-z0-9_]* = [^ ]/ { if (NF == 3 && $3 == "TRUE") print "guard\t" $1; next }
          section == "invariants" && /^    [A-Za-z][A-Za-z0-9_]*$/ { print "invariant\t" $1; next }
          { printf "lune-tla: %s:%d: cannot read \"%s\"\n", file, NR, $0 > "/dev/stderr"; bad = 1 }
          END { exit bad }
        ' "$1"
      }

      field() {
        awk -F '\t' -v kind="$1" '$1 == kind { print $2 }' <<<"$2"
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
        jq -rn --arg code "$code" 'input | [(.status // "-"), (.name // "-"), (.distinct // "-" | tostring), $code] | @tsv' <<<"$said" 2>/dev/null ||
          printf 'unreadable\t-\t-\t%s\n' "$code"
      }

      main_layout="lune-tla reads only SPECIFICATION Spec, CONSTANTS with one Name = Value a line, INVARIANTS with one name a line, and CHECK_DEADLOCK FALSE"
      broken_layout="a broken config holds only INVARIANTS with one name a line, as lune-tla copies the rest from <Spec>.cfg"

      declare -A read=() guards=() invariants=()
      read_spec() {
        local spec="$1" parsed
        read[$spec]=1
        if [[ ! -f $spec.cfg ]]; then
          fail "$spec.tla has no $spec.cfg to check it with every guard on"
          return 1
        fi
        if ! parsed="$(parse "$spec.cfg" 1)"; then
          fail "$spec.cfg: $main_layout"
          return 1
        fi
        guards[$spec]="$(field guard "$parsed")"
        invariants[$spec]="$(field invariant "$parsed")"
      }

      expected=()
      derive() {
        local name="$1" spec guard parsed guarded
        local config="broken/$name.cfg"
        spec="''${name%%.*}"
        guard="''${name#*.}"
        if [[ $name != *.* || $guard == *.* || ! -f $spec.tla ]]; then
          fail "$config: name it broken/<Spec>.<Guard>.cfg after a spec in $PWD"
          return 1
        fi
        if [[ -z ''${read[$spec]-} ]]; then
          read_spec "$spec" || return 1
        elif [[ -z ''${guards[$spec]+set} ]]; then
          return 1
        fi
        mapfile -t guarded <<<"''${guards[$spec]}"
        if ! listed "$guard" "''${guarded[@]}"; then
          fail "$config: $spec.cfg sets no guard $guard = TRUE"
          return 1
        fi
        if [[ ! -f $config ]]; then
          fail "$config: no such broken config"
          return 1
        fi
        if ! parsed="$(parse "$config" 0)"; then
          fail "$config: $broken_layout"
          return 1
        fi
        mapfile -t expected < <(field invariant "$parsed")
        if (( ''${#expected[@]} == 0 )); then
          fail "$config: names no invariant for $spec to break without $guard"
          return 1
        fi
        {
          awk -v guard="$guard" '
            /^INVARIANTS$/ { skip = 1; next }
            skip && /^    / { next }
            { skip = 0 }
            $1 == guard && $2 == "=" { $0 = "    " guard " = FALSE" }
            { print }
          ' "$spec.cfg"
          cat "$config"
        } >"$derived/$name.cfg"
      }

      if (( $# == 2 )); then
        derive "$2" || exit 1
        code=0
        everystate -workers auto -config "$derived/$2.cfg" "''${2%%.*}.tla" || code=$?
        exit "$code"
      fi

      specs=(*.tla)
      if (( ''${#specs[@]} == 0 )); then
        echo "lune-tla: $PWD holds no .tla spec" >&2
        exit 1
      fi

      for path in "''${specs[@]}"; do
        spec="''${path%.tla}"
        read_spec "$spec" || continue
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
        derive "$name" || continue
        spec="''${name%%.*}"
        guard="''${name#*.}"
        IFS=$'\t' read -r verdict invariant _ code < <(check "$spec" "$derived/$name.cfg")
        if [[ $verdict != invariant ]]; then
          fail "$config: expected ''${expected[*]} to break without $guard, everystate says $verdict (exit $code); run dev verify $name"
          continue
        fi
        if [[ $code != 12 ]]; then
          fail "$config: everystate reports $invariant broken but exits $code, not 12"
          continue
        fi
        if ! listed "$invariant" "''${expected[@]}"; then
          fail "$config: expected ''${expected[*]} to break without $guard, but $invariant broke; run dev verify $name"
          continue
        fi
        broken[$spec.$invariant]=1
        echo "$spec without $guard: $invariant breaks"
      done

      for spec in "''${!guards[@]}"; do
        while IFS= read -r guard; do
          [[ -z $guard || -f broken/$spec.$guard.cfg ]] ||
            fail "$spec.cfg: guard $guard has no broken/$spec.$guard.cfg to show what breaks without it"
        done <<<"''${guards[$spec]}"
        while IFS= read -r invariant; do
          [[ -z $invariant || $invariant == TypeOK || -n ''${broken[$spec.$invariant]-} ]] ||
            fail "$spec.cfg: no broken/$spec.*.cfg breaks $invariant, so nothing shows it can fail"
        done <<<"''${invariants[$spec]}"
      done

      exit "$status"
    '';
  };
}
