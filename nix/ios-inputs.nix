{ root }:
let
  isCanonicalDir = rel: builtins.match "[A-Za-z0-9_-]+(/[A-Za-z0-9_-]+)*" rel != null;

  isCanonicalFile =
    rel:
    builtins.match "\\.?[A-Za-z0-9_-][A-Za-z0-9_.-]*(/\\.?[A-Za-z0-9_-][A-Za-z0-9_.-]*)*" rel != null;

  entryKind =
    rel:
    let
      parent = dirOf rel;
      base = baseNameOf rel;
      dir = if parent == "." then root else root + "/${parent}";
    in
    if builtins.pathExists (root + "/${rel}") then (builtins.readDir dir).${base} or null else null;

  crateEntries = builtins.readDir (root + "/crates");
  allCrateDirs = builtins.filter (name: crateEntries.${name} == "directory") (
    builtins.attrNames crateEntries
  );

  rootManifest = builtins.fromTOML (builtins.readFile (root + "/Cargo.toml"));
  workspaceDeps = rootManifest.workspace.dependencies or { };

  depTablesOf =
    manifest:
    let
      targets = builtins.attrValues (manifest.target or { });
    in
    [
      (manifest.dependencies or { })
      (manifest.build-dependencies or { })
    ]
    ++ map (target: target.dependencies or { }) targets
    ++ map (target: target.build-dependencies or { }) targets;

  depEntriesOf =
    manifest:
    builtins.concatLists (
      map (
        table:
        map (name: {
          inherit name;
          spec = table.${name};
        }) (builtins.attrNames table)
      ) (depTablesOf manifest)
    );

  pathRefsOf =
    dir:
    let
      manifest = builtins.fromTOML (builtins.readFile (root + "/crates/${dir}/Cargo.toml"));
      classify =
        entry:
        let
          inherit (entry) name spec;
        in
        if builtins.isAttrs spec && spec ? path then
          {
            kind = "crate";
            inherit (spec) path;
            error = null;
          }
        else if builtins.isAttrs spec && (spec.workspace or false) then
          let
            ws = workspaceDeps.${name} or null;
          in
          if ws == null then
            {
              kind = "error";
              path = null;
              error = "crates/${dir}/Cargo.toml: workspace dependency ${name} missing from Cargo.toml [workspace.dependencies]";
            }
          else if builtins.isAttrs ws && ws ? path then
            {
              kind = "workspace";
              inherit (ws) path;
              error = null;
            }
          else
            null
        else
          null;
    in
    builtins.filter (item: item != null) (map classify (depEntriesOf manifest));

  addUnique = list: item: if builtins.elem item list then list else list ++ [ item ];

  stepClosure =
    state: _:
    let
      refs = builtins.concatLists (map pathRefsOf state.dirs);
      parsed = map (
        ref:
        if ref.kind == "error" then
          {
            dir = null;
            inherit (ref) error;
          }
        else
          let
            pattern = if ref.kind == "workspace" then "crates/([A-Za-z0-9_-]+)" else "\\.\\./([A-Za-z0-9_-]+)";
            expected = if ref.kind == "workspace" then "crates/<crate>" else "../<crate>";
            matched = builtins.match pattern ref.path;
            dir = if matched == null then null else builtins.head matched;
          in
          if dir == null || !(builtins.elem dir allCrateDirs) then
            {
              dir = null;
              error = "Cargo.toml path dependency ${ref.path} is not ${expected}";
            }
          else
            {
              inherit dir;
              error = null;
            }
      ) refs;
      bad = map (item: item.error) (builtins.filter (item: item.error != null) parsed);
      found = map (item: item.dir) (builtins.filter (item: item.dir != null) parsed);
    in
    {
      dirs = builtins.foldl' addUnique state.dirs found;
      errors = builtins.foldl' addUnique state.errors bad;
    };

  closure = builtins.foldl' stepClosure {
    dirs = [
      "phone"
      "phone-bindgen"
    ];
    errors = [ ];
  } allCrateDirs;

  dirs = [
    "ios"
    "proto"
  ]
  ++ map (dir: "crates/${dir}") closure.dirs;

  files = [
    "Cargo.toml"
    "Cargo.lock"
    "clippy.toml"
    "rust-toolchain.toml"
    "flake.nix"
    "flake.lock"
    "ci.toml"
    "nix/ios.nix"
    "nix/dev/default.nix"
    "nix/dev/commands/ios.nix"
    "skills/correctness-review/SKILL.md"
    "skills/state-invariants-review/SKILL.md"
  ];

  expectedPaths =
    files
    ++ builtins.concatMap (dir: [
      "${dir}/**"
      "!${dir}/**/*.md"
    ]) dirs;

  ci = builtins.fromTOML (builtins.readFile (root + "/ci.toml"));
  iosSteps = builtins.filter (step: step.name == "ios") (ci.steps or [ ]);
  actualPaths = (builtins.head iosSteps).when.paths or [ ];
  without = excluded: builtins.filter (path: !(builtins.elem path excluded));
  ciErrors =
    if builtins.length iosSteps != 1 then
      [ "ci.toml: expected one step named ios, found ${toString (builtins.length iosSteps)}" ]
    else
      map (path: "ci.toml: add \"${path}\" to when.paths of the ios step") (
        without actualPaths expectedPaths
      )
      ++ map (path: "ci.toml: remove \"${path}\" from when.paths of the ios step") (
        without expectedPaths actualPaths
      );
in
{
  errors =
    closure.errors
    ++ ciErrors
    ++ map (dir: "nix/ios-inputs.nix: ${dir} is not a canonical relative path to a directory") (
      builtins.filter (dir: !(isCanonicalDir dir && entryKind dir == "directory")) dirs
    )
    ++ map (file: "nix/ios-inputs.nix: ${file} is not a canonical relative path to a regular file") (
      builtins.filter (file: !(isCanonicalFile file && entryKind file == "regular")) files
    );
}
