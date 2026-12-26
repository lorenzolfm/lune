{ pkgs, ... }:
let
  comments = import ../../comments.nix { inherit pkgs; };
  site = import ../../site.nix { inherit pkgs; };
  swift = import ../../swift.nix { inherit pkgs; };
  typescript = import ../../typescript.nix { inherit pkgs; };
  workflows = import ../../workflows.nix { inherit pkgs; };
in
{
  name = "lint";
  usage = "[--breaking [BASE]]";
  help = "statix, deadnix, no comments, matching dev and release crate profiles, that the paths in ci.toml are the ones each check reads, embedded Markdown CI parity, swift-format and swiftlint over the app, typescript over extensions, site checks, actionlint and shellcheck over workflows, no clock waits in tests, no call past its wrapper, no shell script files and buf breaking, which a rise of PROTOCOL_MIN lets pass; --breaking runs that one alone";
  tools = [
    pkgs.buf
    pkgs.coreutils
    pkgs.deadnix
    pkgs.findutils
    pkgs.git
    pkgs.nix
    pkgs.statix
    comments
    site
    swift.check
    typescript
    workflows
  ];
  text = ''
    levels=crates/protocol/src/level.rs

    comments() {
      local bin_rules status=0
      bin_rules="$(mktemp -d)"
      if nix eval --impure --raw --expr \
        'import ${../../bin-test-rules.nix} { root = /. + builtins.getEnv "PWD"; }' \
        >"$bin_rules/bin-tests.yml"; then
        git ls-files -z --cached --others --exclude-standard |
          lune-comments --bin-rules "$bin_rules" || status=1
      else
        status=1
      fi
      rm -rf "$bin_rules"
      return "$status"
    }

    profiles() {
      local failures
      failures="$(
        nix eval --impure --raw --expr \
          'builtins.concatStringsSep "\n" (import ${../../profiles.nix} { root = /. + builtins.getEnv "PWD"; })'
      )" || return 1
      [ -z "$failures" ] || {
        printf '%s\n' "$failures" >&2
        return 1
      }
    }

    ci_paths() {
      local failures
      if [ ! -f nix/ci-paths.nix ]; then
        echo "dev lint: this checkout has no nix/ci-paths.nix, so the paths in its ci.toml go unchecked" >&2
        return 0
      fi
      failures="$(
        nix eval --impure --raw --expr \
          'let root = /. + builtins.getEnv "PWD"; in builtins.concatStringsSep "\n" (import (root + "/nix/ci-paths.nix") { inherit root; })'
      )" || return 1
      [ -z "$failures" ] || {
        printf '%s\n' "$failures" >&2
        return 1
      }
    }

    code_markdown() {
      local failures
      failures="$(
        nix eval --impure --raw --expr \
          'builtins.concatStringsSep "\n" (import ${../../code-markdown.nix} { root = /. + builtins.getEnv "PWD"; })'
      )" || return 1
      [ -z "$failures" ] || {
        printf '%s\n' "$failures" >&2
        return 1
      }
    }

    protocol_min() {
      local said
      said="$(cat)" || return 1
      [[ $said =~ pub\ const\ PROTOCOL_MIN:\ u32\ =\ ([0-9]+)\; ]] || return 1
      printf '%s\n' "''${BASH_REMATCH[1]}"
    }

    breaking() {
      local base was now status=0
      if (( $# )); then
        base="$(git rev-parse --verify --end-of-options "$1^{commit}")" || return 1
      else
        if ! git rev-parse --verify --quiet refs/remotes/origin/main >/dev/null; then
          echo "dev lint: origin/main ref is missing; fetch origin/main to run buf breaking" >&2
          return 1
        fi
        base="$(git merge-base HEAD origin/main)" || {
          echo "dev lint: HEAD has no merge base with origin/main (shallow clone? fetch history for origin/main)" >&2
          return 1
        }
      fi
      (
        cd proto &&
          buf breaking \
            --against "../.git#ref=$base,subdir=proto" \
            --config '{"version":"v2","breaking":{"use":["WIRE","RPC_NO_DELETE","PACKAGE_SERVICE_NO_DELETE"]}}'
      ) || status=$?
      [ "$status" -eq 100 ] || return "$status"
      now="$(protocol_min <"$levels")" || {
        echo "dev lint: $levels says no PROTOCOL_MIN" >&2
        return 1
      }
      was="$(git show "$base:$levels" 2>/dev/null | protocol_min)" || was=""
      if [ -n "$was" ] && [ "$now" -gt "$was" ]; then
        echo "dev lint: buf breaking finds a break, and PROTOCOL_MIN rises from $was to $now, so builds before it are refused" >&2
        return 0
      fi
      echo "dev lint: buf breaking finds a break, but PROTOCOL_MIN stays ''${was:-unset}: raise PROTOCOL and PROTOCOL_MIN in $levels, as builds before it can't read the change" >&2
      return 1
    }

    case "$#:''${1:-}" in
      0:)
        status=0
        statix check . || status=1
        git ls-files -z --cached --others --exclude-standard '*.nix' |
          xargs -0 deadnix --fail || status=1
        comments || status=1
        profiles || status=1
        ci_paths || status=1
        code_markdown || status=1
        git ls-files -z --cached --others --exclude-standard '*.swift' |
          xargs -0 -r swift-check || status=1
        git ls-files -z --cached --others --exclude-standard 'crates/*.ts' |
          xargs -0 -r lune-typescript || status=1
        lune-workflows || status=1
        lune-site site || status=1
        breaking || status=1
        exit "$status"
        ;;
      1:--breaking | 2:--breaking)
        shift
        breaking "$@"
        ;;
      *)
        echo "usage: dev lint [--breaking [BASE]]" >&2
        exit 2
        ;;
    esac
  '';
}
