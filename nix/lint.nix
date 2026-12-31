{
  pkgs,
  toolchain,
  rustfmtWrapper,
  cargoVendorDir,
  denySrc,
  advisoryDb,
  ciCacheCheck,
  nextestCheck,
  evaluated,
}:
let
  inherit (pkgs) lib;
  inherit (lib) fileset;
  root = ../.;

  comments = import ./comments.nix { inherit pkgs; };
  site = import ./site.nix { inherit pkgs; };
  swift = import ./swift.nix { inherit pkgs; };
  tla = import ./tla.nix { inherit pkgs; };
  typescript = import ./typescript.nix { inherit pkgs; };
  workflows = import ./workflows.nix { inherit pkgs; };

  filesIn = directory: matches: fileset.fileFilter matches directory;
  typed = extension: directory: filesIn directory (file: file.hasExt extension);
  manifests = filesIn (root + "/crates") (file: file.name == "Cargo.toml");
  sourceOf =
    files:
    fileset.toSource {
      inherit root;
      fileset = fileset.unions files;
    };
  nixFiles = sourceOf [ (typed "nix" root) ];

  offlineCargo = ''
    export CARGO_HOME="$HOME/cargo"
    mkdir -p "$CARGO_HOME"
    cp ${cargoVendorDir}/config.toml "$CARGO_HOME/config.toml"
  '';
  denyTools = [
    pkgs.cargo-deny
    pkgs.coreutils
    toolchain
  ];

  sourceChecks = {
    advisories = {
      src = denySrc;
      tools = denyTools;
      text = ''
        ${offlineCargo}
        db="$CARGO_HOME/advisory-dbs/${advisoryDb.directory}"
        mkdir -p "$db/.git"
        cp -r --no-preserve=mode ${advisoryDb.source}/crates "$db/crates"
        touch "$db/.git/FETCH_HEAD"
        cargo --offline deny --offline --locked check advisories --allow index-failure
      '';
    };

    ci-cache = {
      inherit (ciCacheCheck) text tools;
    };

    comments = {
      src = fileset.toSource {
        inherit root;
        fileset = fileset.difference (filesIn root (file: comments.reads file.name)) ../vendor/tinyasr;
      };
      tools = [
        comments
        pkgs.findutils
      ];
      text = "find . -type f -print0 | lune-comments";
    };

    deadnix = {
      src = nixFiles;
      tools = [ pkgs.deadnix ];
      text = "deadnix --hidden --fail .";
    };

    deny = {
      src = denySrc;
      tools = denyTools;
      text = ''
        ${offlineCargo}
        cargo --offline deny --offline --locked check bans licenses sources
      '';
    };

    fmt-nix = {
      src = nixFiles;
      tools = [
        pkgs.findutils
        pkgs.nixfmt
      ];
      text = ''
        if [[ -z "$(find . -name '*.nix' -print -quit)" ]]; then
          echo "fmt-nix: no .nix files found" >&2
          exit 1
        fi
        find . -name '*.nix' -print0 | xargs -0 nixfmt --check
      '';
    };

    fmt-proto = {
      src = sourceOf [ ../proto ];
      tools = [
        pkgs.buf
        pkgs.diffutils
      ];
      text = "buf format --diff --exit-code proto";
    };

    fmt-rust = {
      src = sourceOf [
        ../Cargo.toml
        manifests
        ../vendor/tinyasr/Cargo.toml
        ../vendor/tinyasr/src/lib.rs
        (typed "rs" (root + "/crates"))
      ];
      tools = [
        toolchain.availableComponents.cargo
        toolchain.availableComponents.rustfmt
      ];
      text = "RUSTFMT=${rustfmtWrapper} cargo fmt --all --check";
    };

    nextest-cleanup = {
      inherit (nextestCheck) text tools;
    };

    site = {
      src = sourceOf [ ../site ];
      tools = [ site ];
      text = "lune-site site";
    };

    statix = {
      src = nixFiles;
      tools = [ pkgs.statix ];
      text = "statix check .";
    };

    swift = {
      src = sourceOf [
        (typed "swift" (root + "/ios"))
        ../ios/.swiftlint.yml
      ];
      tools = [
        pkgs.findutils
        swift.check
      ];
      text = "find . -name '*.swift' -print0 | xargs -0 -r swift-check";
    };

    tla = {
      src = sourceOf [ ../tla ];
      tools = [ tla.check ];
      text = "lune-tla tla";
    };

    typescript = {
      src = sourceOf [ (typed "ts" (root + "/crates")) ];
      tools = [
        pkgs.findutils
        typescript
      ];
      text = "find . -name '*.ts' -print0 | xargs -0 -r lune-typescript";
    };

    workflows = {
      src = sourceOf [
        ../.github/workflows
        ../install.sh
        ../site/Dockerfile
        (filesIn root (file: file.name == "action.yml" || file.name == "action.yaml"))
      ];
      tools = [
        pkgs.coreutils
        pkgs.git
        workflows
      ];
      text = ''
        cp -R ./. "$HOME"
        cd "$HOME"
        git init --quiet
        git add --force .
        lune-workflows
      '';
    };
  };

  evaluatedChecks = lib.mapAttrs (name: failures: {
    tools = [ pkgs.coreutils ];
    text =
      if failures == [ ] then
        "true"
      else
        ''
          cat ${pkgs.writeText "lune-lint-${name}-failures" (lib.concatLines failures)} >&2
          exit 1
        '';
  }) evaluated;

  checks = lib.attrsets.unionOfDisjoint sourceChecks evaluatedChecks;

  program =
    name: check:
    lib.getExe (
      pkgs.writeShellApplication {
        inherit name;
        inherit (check) text;
        runtimeInputs = check.tools;
        inheritPath = false;
      }
    );

  sideBySide =
    name: passthru: checks:
    pkgs.runCommand name
      {
        inherit passthru;
        allowedReferences = [ ];
      }
      ''
        ${import ./side-by-side.nix}

        alone() {
          export HOME="$NIX_BUILD_TOP/$1" TMPDIR="$NIX_BUILD_TOP/$1"
          mkdir "$HOME"
          cd "''${3:-$HOME}"
          exec "$2"
        }

        ${lib.concatMapAttrsStringSep "\n" (
          check: definition:
          "start ${check} alone ${check} ${program check definition} ${definition.src or ""}"
        ) checks}
        finish
        touch "$out"
      '';
in
sideBySide "lune-lint" (lib.mapAttrs (
  name: check: sideBySide "lune-lint-${name}" { } { ${name} = check; }
) checks) checks
