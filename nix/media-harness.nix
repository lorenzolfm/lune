{ pkgs }:
pkgs.writeShellApplication {
  name = "lune-media-harness";
  runtimeInputs = [
    pkgs.bash
    pkgs.coreutils
    pkgs.git
  ];
  text = ''
        set -euo pipefail

        stop_demo() {
          local demo="$1"
          local plan status out
          local cmd=(
            env
            -u XDG_STATE_HOME
            -u LUNE_MUX_TERMINAL
            -u LUNE_MUX_TERMINAL_MADE
            -u LUNE_TURN
            -u LUNE_BEFORE
            "HOME=$demo/home"
            "XDG_RUNTIME_DIR=$demo/run"
            lune terminate
          )
          for _ in 1 2 3; do
            status=0
            out="$("''${cmd[@]}" 2>&1 >/dev/null)" || status=$?
            [ "$status" -eq 3 ] || return 1
            [[ $out =~ --yes\ ([0-9a-f]{16}) ]] || return 1
            plan="''${BASH_REMATCH[1]}"
            status=0
            "''${cmd[@]}" --yes "$plan" >/dev/null || status=$?
            if [ "$status" -ne 3 ]; then
              return "$status"
            fi
          done
          return 1
        }

        install_stub_agents() {
          local bin_dir="$1"
          mkdir -p "$bin_dir"

          cat >"$bin_dir/claude" <<'EOF'
    #!/usr/bin/env bash
    set -euo pipefail
    printf '\033]7501;state=working:app=claude-code\033\\'
    printf 'claude-code · session active\n'
    printf '  task: add hardware gauges and token sparklines to DashboardPane\n'
    printf '  edit: crates/lune/src/dashboard.rs (+42 -11)\n'
    printf '  test: dev test dashboard ... 14 passed\n'
    while true; do
      sleep 60
    done
    EOF

          cat >"$bin_dir/codex" <<'EOF'
    #!/usr/bin/env bash
    set -euo pipefail
    printf '\033]7501;state=blocked:app=codex:kind=permission:id=startup/trust\033\\'
    printf 'codex · awaiting approval\n'
    printf '  plan: clamp diff_panel width and return NonZeroU16\n'
    printf '  file: crates/lune/src/diff_panel.rs\n'
    printf '  prompt: Apply patch to crates/lune/src/diff_panel.rs? [y/n] '
    while true; do
      sleep 60
    done
    EOF

          cat >"$bin_dir/pi" <<'EOF'
    #!/usr/bin/env bash
    set -euo pipefail
    printf '\033]7501;state=idle:app=pi\033\\'
    printf 'pi · ready\n'
    printf '  last: verified ReviewReport fixture serialization\n'
    while true; do
      sleep 60
    done
    EOF

          chmod +x "$bin_dir/claude" "$bin_dir/codex" "$bin_dir/pi"
        }

        init_demo() {
          local repo="$1"
          local demo home run state bin_dir
          git -C "$repo" rev-parse --verify --quiet HEAD >/dev/null

          demo="$(mktemp -d)"
          demo="$(cd -- "$demo" && pwd -P)"
          home="$demo/home"
          run="$demo/run"
          state="$home/.local/state"
          bin_dir="$demo/bin"

          mkdir -m 700 "$run"
          mkdir -p "$home/code/notes" "$home/code/dotfiles" "$state/lune"

          cat >"$home/.bashrc" <<'EOF'
    export PS1='~/c/lune> '
    EOF

          install_stub_agents "$bin_dir"

          git clone --quiet --no-local "$repo" "$home/code/lune"
          git -C "$home/code/lune" remote set-url origin https://github.com/lorenzolfm/lune
          git -C "$home/code/lune" config user.name "Lune Contributor"
          git -C "$home/code/lune" config user.email "dev@lune.local"
          git -C "$home/code/lune" worktree add --quiet -b feat-dashboard "$home/code/lune-dashboard" HEAD

          git -C "$home/code/notes" init --quiet -b main
          git -C "$home/code/notes" config user.name "Lune Contributor"
          git -C "$home/code/notes" config user.email "dev@lune.local"
          printf 'Release checklist\n' >"$home/code/notes/release.md"
          git -C "$home/code/notes" add release.md
          git -C "$home/code/notes" commit --quiet -m "Initial notes"

          git -C "$home/code/dotfiles" init --quiet -b main
          git -C "$home/code/dotfiles" config user.name "Lune Contributor"
          git -C "$home/code/dotfiles" config user.email "dev@lune.local"
          printf 'set -o vi\n' >"$home/code/dotfiles/inputrc"
          git -C "$home/code/dotfiles" add inputrc
          git -C "$home/code/dotfiles" commit --quiet -m "Initial dotfiles"

          export HOME="$home"
          export XDG_RUNTIME_DIR="$run"
          export XDG_STATE_HOME="$state"
          export SHELL="${pkgs.bash}/bin/bash"
          export PATH="$bin_dir:$PATH"

          for project in lune lune-dashboard notes dotfiles; do
            lune start "$home/code/$project" >/dev/null
          done

          printf 'export LUNE_MEDIA_DEMO=%q\n' "$demo"
          printf 'export HOME=%q\n' "$home"
          printf 'export XDG_RUNTIME_DIR=%q\n' "$run"
          printf 'export XDG_STATE_HOME=%q\n' "$state"
          printf 'export SHELL=%q\n' "${pkgs.bash}/bin/bash"
          printf 'export PATH=%q\n' "$bin_dir:$PATH"
        }

        seed_diff_findings() {
          local demo="$1"
          local repo="$demo/home/code/lune"
          local state="$demo/home/.local/state/lune"
          local head_sha review_dir

          head_sha="$(git -C "$repo" rev-parse HEAD)"
          review_dir="$state/reviews/lorenzolfm/lune/1148/$head_sha"
          mkdir -p "$review_dir"

          printf '\n' >>"$repo/crates/lune/src/dashboard.rs"
          printf 'const _: () = assert!(GAUGE_CELLS <= 64);\n' >>"$repo/crates/lune/src/dashboard.rs"

          cat >"$review_dir/review.json" <<EOF
    {
      "head_sha": "$head_sha",
      "mode": "own-pr",
      "revision": 1,
      "summary": "Audit of dashboard telemetry bounds and diff panel width invariants",
      "findings": [
        {
          "id": "f-01",
          "tag": "fix",
          "skill": "tigerstyle",
          "path": "crates/lune/src/dashboard.rs",
          "line": 44,
          "side": "RIGHT",
          "summary": "Assert gauge cell width stays bounded on narrow panes",
          "body": "Clamp gauge width before dividing sample counts so narrow panes never panic on zero-width render frames.",
          "picked": true
        },
        {
          "id": "f-02",
          "tag": "comment",
          "skill": "make-illegal-states-unrepresentable",
          "path": "crates/lune/src/diff_panel.rs",
          "line": 65,
          "side": "RIGHT",
          "summary": "Encode non-zero panel width in a newtype instead of raw u16",
          "body": "Returning Option<NonZeroU16> from panel_width removes redundant zero checks at call sites.",
          "picked": true
        },
        {
          "id": "f-03",
          "tag": "follow-up",
          "skill": "tigerstyle",
          "path": "crates/lune/src/review_findings.rs",
          "line": 91,
          "side": "RIGHT",
          "summary": "Propagate lock timeout context when saving concurrent edits",
          "body": "Include the revision number in conflict diagnostics so operators can distinguish lock contention from stale revisions.",
          "picked": false
        }
      ]
    }
    EOF
        }

        cleanup_demo() {
          local demo="$1"
          local rc=0
          if [ -n "$demo" ] && [ -d "$demo/run/lune" ]; then
            stop_demo "$demo" || rc=1
          fi
          if [ -n "$demo" ] && [ -d "$demo" ]; then
            rm -rf "$demo" || rc=1
          fi
          return "$rc"
        }

        case "$#:''${1:-}" in
          2:init)
            init_demo "$2"
            ;;
          2:seed-diff-findings)
            seed_diff_findings "$2"
            ;;
          2:cleanup)
            cleanup_demo "$2"
            ;;
          *)
            echo "usage: lune-media-harness <init|seed-diff-findings|cleanup> <dir>" >&2
            exit 2
            ;;
        esac
  '';
}
