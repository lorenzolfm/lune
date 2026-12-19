{ pkgs, iosInputs }:
let
  inherit (pkgs) lib;
  inherit (iosInputs) dirs files;

  command = pkgs.writeShellApplication {
    name = "ios-inputs-changed";
    runtimeInputs = [ pkgs.git ];
    text = ''
      if [ "$#" -ne 1 ] || [ -z "$1" ]; then
        echo "usage: ios-inputs-changed BASE" >&2
        exit 2
      fi
      base="$(git rev-parse --verify --end-of-options "$1^{commit}")"
      git diff --no-renames --name-only "$base" HEAD -- ${lib.escapeShellArgs files}
      git diff --no-renames --name-only "$base" HEAD -- ${lib.escapeShellArgs dirs} ':(exclude)*.md'
    '';
  };

  check = ''
    (
      export HOME="$TMPDIR/ios-changed-home"
      mkdir -p "$HOME" "$TMPDIR/ios-changed"
      cd "$TMPDIR/ios-changed"
      export PATH="${
        lib.makeBinPath [
          pkgs.git
          command
        ]
      }:$PATH"
      git init --quiet
      git config user.name lune
      git config user.email lune@example.invalid

      commit() {
        local path
        for path in "$@"; do
          mkdir -p "$(dirname "$path")"
          echo "$path" >>"$path"
        done
        git add --all
        git commit --quiet --message change
      }
      expect() {
        local said
        said="$(ios-inputs-changed HEAD^)"
        if [ "$said" != "$1" ]; then
          printf 'ios-inputs-changed: after %s, expected [%s], got [%s]\n' "$2" "$1" "$said" >&2
          exit 1
        fi
      }

      commit README.md
      for path in ${lib.escapeShellArgs files}; do
        commit "$path"
        expect "$path" "a change to $path"
      done
      for dir in ${lib.escapeShellArgs dirs}; do
        commit "$dir/nested/input"
        expect "$dir/nested/input" "a change in $dir"
        commit "$dir/nested/notes.md"
        expect "" "a change to Markdown in $dir"
        commit "$dir-other/input"
        expect "" "a change beside $dir"
      done
      commit crates/luned/src/main.rs nix/hooks.nix skills/lune/SKILL.md README.md
      expect "" "changes the app isn't built from"
      git mv ios/nested/input moved-away
      git commit --quiet --message move
      expect ios/nested/input "a move out of ios"
      if ios-inputs-changed 0123456789012345678901234567890123456789 2>/dev/null; then
        echo "ios-inputs-changed: passed on a base that isn't here" >&2
        exit 1
      fi
      if ios-inputs-changed "" 2>/dev/null; then
        echo "ios-inputs-changed: passed on an empty base" >&2
        exit 1
      fi
    )
  '';
in
{
  inherit command check;
}
