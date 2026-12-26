{ root, iosInputs }:
let
  ci = builtins.fromTOML (builtins.readFile (root + "/ci.toml"));

  stepPaths = {
    breaking = [
      "proto/**"
      "crates/protocol/src/level.rs"
      "flake.nix"
      "flake.lock"
      "ci.toml"
      "nix/dev/default.nix"
      "nix/dev/commands/lint.nix"
    ];
    ios = iosInputs.paths;
  };

  without = excluded: builtins.filter (item: !(builtins.elem item excluded));
  differences =
    place: actual: expected:
    map (path: "ci.toml: add ${builtins.toJSON path} to ${place}") (without actual expected)
    ++ map (path: "ci.toml: remove ${builtins.toJSON path} from ${place}") (without expected actual);

  stepErrors =
    name:
    let
      steps = builtins.filter (step: step.name == name) (ci.steps or [ ]);
      actual = (builtins.head steps).when.paths or [ ];
    in
    if builtins.length steps != 1 then
      [ "ci.toml: expected one step named ${name}, found ${toString (builtins.length steps)}" ]
    else
      differences "when.paths of the ${name} step" actual stepPaths.${name};

  isPlain = path: builtins.match "[^*?!]*" path != null;
  missing = builtins.filter (
    path: isPlain path && !(builtins.pathExists (root + "/${path}"))
  ) stepPaths.breaking;
in
iosInputs.errors
++ map (path: "nix/ci-paths.nix: ${path} does not exist") missing
++ builtins.concatMap stepErrors (builtins.attrNames stepPaths)
