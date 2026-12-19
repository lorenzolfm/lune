{
  pkgs,
  fmt,
  lint,
}:
let
  inherit (pkgs) lib;

  clientHooks = [
    "applypatch-msg"
    "commit-msg"
    "post-applypatch"
    "post-checkout"
    "post-commit"
    "post-merge"
    "post-rewrite"
    "pre-applypatch"
    "pre-auto-gc"
    "pre-merge-commit"
    "pre-push"
    "pre-rebase"
    "prepare-commit-msg"
    "sendemail-validate"
  ];

  checkoutHook =
    name:
    pkgs.writeShellApplication {
      inherit name;
      text = ''
        hook="$(${lib.getExe pkgs.git} rev-parse --git-common-dir)/hooks/${name}"
        if [ -x "$hook" ]; then
          exec "$hook" "$@"
        fi
      '';
    };

  preCommit = pkgs.writeShellApplication {
    name = "pre-commit";
    text = ''
      status=0
      ${lib.getExe fmt} --check || status=1
      ${lib.getExe lint} || status=1
      exit "$status"
    '';
  };

  preCommitThenCheckoutHook = pkgs.writeShellApplication {
    name = "pre-commit";
    text = ''
      ${lib.getExe preCommit}
      exec ${lib.getExe (checkoutHook "pre-commit")} "$@"
    '';
  };

  hooksDir = pkgs.linkFarm "lune-git-hooks" (
    lib.genAttrs clientHooks (name: lib.getExe (checkoutHook name))
    // {
      pre-commit = lib.getExe preCommitThenCheckoutHook;
    }
  );
in
{
  inherit preCommit hooksDir;
}
