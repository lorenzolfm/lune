{
  pkgs,
  hooks,
  ...
}:
let
  inherit (pkgs) lib;
  qHooksDir = lib.escapeShellArg "${hooks.hooksDir}";
in
{
  name = "hooks";
  usage = "<install [--force]|run|status|uninstall>";
  help = "manage Nix-built git pre-commit hooks (dev fmt --check and dev lint)";
  tools = [ pkgs.git ];
  text = ''
    hooks_dir=${qHooksDir}

    usage() {
      echo "usage: dev hooks <install [--force]|run|status|uninstall>" >&2
      exit 2
    }

    is_lune_hooks_path() {
      case "$1" in
        /nix/store/*-lune-git-hooks) return 0 ;;
        *) return 1 ;;
      esac
    }

    require_git() {
      if ! git rev-parse --git-dir >/dev/null 2>&1; then
        echo "dev hooks: not inside a git checkout" >&2
        exit 1
      fi
    }

    install_hooks() {
      local force="$1" current
      require_git
      current="$(git config --get core.hooksPath 2>/dev/null || true)"
      if [ "$current" = "$hooks_dir" ]; then
        return 0
      fi
      if [ -n "$current" ] && ! is_lune_hooks_path "$current" && [ "$force" != true ]; then
        printf 'dev hooks: keeping custom core.hooksPath %s (run "dev hooks install --force" to replace it)\n' "$current" >&2
        return 1
      fi
      git config --local core.hooksPath "$hooks_dir"
    }

    show_status() {
      local effective local_path
      require_git
      effective="$(git config --get core.hooksPath 2>/dev/null || true)"
      local_path="$(git config --local --get core.hooksPath 2>/dev/null || true)"
      if [ "$effective" = "$hooks_dir" ]; then
        printf 'installed: %s\n' "$effective"
      elif [ -n "$effective" ] && is_lune_hooks_path "$effective"; then
        printf 'outdated: %s\n' "$effective"
        printf 'expected: %s\n' "$hooks_dir"
      elif [ -n "$effective" ]; then
        printf 'custom: %s\n' "$effective"
        printf 'lune: %s\n' "$hooks_dir"
      else
        printf 'not installed\n'
        printf 'lune: %s\n' "$hooks_dir"
      fi
      if [ -n "$local_path" ] && [ "$local_path" != "$effective" ]; then
        printf 'local: %s\n' "$local_path"
      fi
    }

    uninstall_hooks() {
      local local_path
      require_git
      local_path="$(git config --local --get core.hooksPath 2>/dev/null || true)"
      if [ -z "$local_path" ]; then
        echo "dev hooks: no local core.hooksPath is set"
        return 0
      fi
      if ! is_lune_hooks_path "$local_path"; then
        printf 'dev hooks: local core.hooksPath %s is not managed by lune; unset it manually if intended\n' "$local_path" >&2
        return 1
      fi
      git config --local --unset core.hooksPath
      echo "dev hooks: uninstalled pre-commit hooks"
    }

    case "$#:$*" in
      1:install)
        install_hooks false
        ;;
      2:"install --force")
        install_hooks true
        ;;
      1:run)
        exec ${lib.getExe hooks.preCommit}
        ;;
      1:status)
        show_status
        ;;
      1:uninstall)
        uninstall_hooks
        ;;
      *)
        usage
        ;;
    esac
  '';
}
