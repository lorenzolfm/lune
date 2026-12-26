{ root }:
let
  iosInputs = import ./ios-inputs.nix { inherit root; };
  ci = builtins.fromTOML (builtins.readFile (root + "/ci.toml"));

  buildInputs = [
    "Cargo.toml"
    "Cargo.lock"
    "clippy.toml"
    "rust-toolchain.toml"
    "flake.nix"
    "flake.lock"
    "ci.toml"
  ];

  rustFilesIn =
    directory:
    let
      entries = builtins.readDir (root + "/${directory}");
    in
    builtins.concatMap (
      name:
      let
        path = "${directory}/${name}";
      in
      if entries.${name} == "directory" then
        rustFilesIn path
      else if builtins.match ".*\\.rs" name != null then
        [ path ]
      else
        [ ]
    ) (builtins.attrNames entries);

  mentions =
    word: path:
    let
      text = builtins.readFile (root + "/${path}");
    in
    builtins.replaceStrings [ word ] [ "" ] text != text;

  crates = builtins.attrNames (builtins.readDir (root + "/crates"));
  programFolders = builtins.filter (folder: builtins.pathExists (root + "/${folder}")) (
    map (crate: "crates/${crate}/src") crates
  );
  releaseOnlyCode = builtins.filter (mentions "debug_assertions") (
    builtins.concatMap rustFilesIn programFolders
  );
  releaseLint.paths =
    buildInputs
    ++ [
      "crates/*/Cargo.toml"
      "crates/*/build.rs"
    ]
    ++ releaseOnlyCode;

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

  checkConditions = {
    "checks.{system}.clippy-cross-release" = releaseLint;
    "checks.{system}.clippy-release" = releaseLint;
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

  conditions = ci.nix.when or { };
  conditionErrors =
    name:
    let
      place = "[nix.when.${builtins.toJSON name}]";
    in
    differences place (builtins.attrNames (conditions.${name} or { })) (
      builtins.attrNames checkConditions.${name}
    )
    ++ differences "paths of ${place}" (conditions.${name}.paths or [ ]) checkConditions.${name}.paths;

  isPlain = path: builtins.match "[^*?!]*" path != null;
  missing = builtins.filter (path: isPlain path && !(builtins.pathExists (root + "/${path}"))) (
    buildInputs ++ stepPaths.breaking
  );
in
iosInputs.errors
++ map (path: "nix/ci-paths.nix: ${path} does not exist") missing
++ builtins.concatMap stepErrors (builtins.attrNames stepPaths)
++ builtins.concatMap conditionErrors (builtins.attrNames checkConditions)
++ differences "[nix.when]" (builtins.attrNames conditions) (builtins.attrNames checkConditions)
