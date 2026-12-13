{
  pkgs,
  fmt,
  lint,
}:
let
  inherit (pkgs) lib;
  preCommit = pkgs.writeShellApplication {
    name = "pre-commit";
    text = ''
      status=0
      ${lib.getExe fmt} --check || status=1
      ${lib.getExe lint} || status=1
      exit "$status"
    '';
  };
  hooksDir = pkgs.linkFarm "lune-git-hooks" [
    {
      name = "pre-commit";
      path = lib.getExe preCommit;
    }
  ];
in
{
  inherit preCommit hooksDir;
}
