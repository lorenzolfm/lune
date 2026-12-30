let
  lune = builtins.getFlake (toString ../.);
  inherit (lune.inputs) nixpkgs rust-overlay crane;
  system = builtins.currentSystem;
  pkgs = import nixpkgs {
    inherit system;
    overlays = [ rust-overlay.overlays.default ];
  };
  inherit (pkgs) lib;
  inherit (lune.packages.${system}.luned.compiled) src cargoVendorDir buildInputs;
  toolchain = pkgs.rust-bin.fromRustupToolchainFile ../rust-toolchain.toml;
  craneLib = (crane.mkLib pkgs).overrideToolchain toolchain;
  manifest = builtins.fromTOML (builtins.readFile ../garimpo.toml);
  fuzzName = "lune-fuzz";
  mutantsName = "lune-mutants";
  limits =
    target:
    "--cpus=${toString (target.cpu_millicores / 1000.0)} --memory=${toString target.memory_mib}m";
  runner =
    import
      (builtins.fetchurl {
        url = "https://raw.githubusercontent.com/lorenzolfm/garimpo/731b7c8955ed3842620431d48701220cb714591a/nix/runner-entrypoint.nix";
        sha256 = "84a2400da77ab907bc03d73b658af08e0f76bf08c826fb5b3d81ce7370f51c15";
      })
      {
        inherit pkgs;
        systems = lib.platforms.linux;
      };

  image =
    {
      name,
      commands,
      tools ? [ ],
      env ? [ ],
      workdir ? "/",
    }:
    pkgs.dockerTools.buildLayeredImage {
      inherit name;
      tag = "local";
      contents = [
        runner.package
        pkgs.dockerTools.binSh
        pkgs.dockerTools.fakeNss
      ];
      extraCommands = ''
        mkdir data tmp
        chmod 1777 tmp
        ${commands}
      '';
      config = {
        Entrypoint = [ "garimpo-job-run" ];
        User = "65532:65532";
        WorkingDir = workdir;
        Env = [
          "PATH=${lib.makeBinPath (tools ++ [ runner.package ])}:/bin"
          "RUST_BACKTRACE=1"
        ]
        ++ env;
        Labels = {
          "org.opencontainers.image.source" = manifest.project.repo_url;
          "org.opencontainers.image.revision" = lune.rev or "dirty";
        };
      };
    };

  host = pkgs.stdenv.hostPlatform.rust.rustcTarget;
  installTarget =
    target:
    let
      inherit (target) name;
    in
    assert target.image == "ghcr.io/lorenzolfm/${fuzzName}:main";
    assert target.binary == "/targets/${name}";
    assert target.seed_corpus_dir == "/corpus/${name}";
    ''
      mkdir -p "$out/corpus/${name}"
      printf '\x06abc\x00\x01\x19\x03\x0d\x00' > "$out/corpus/${name}/resize"
      printf '\x0b1\n2\n3\n4\n\x02\x00\x00' > "$out/corpus/${name}/scroll"
      printf '\x05\e[\x09?2004h\x03\x02\x00' > "$out/corpus/${name}/split"
      install -Dm755 target/${host}/release/${name} "$out/targets/${name}"
      remove-references-to -t ${toolchain} -t ${fuzzVendor} "$out/targets/${name}"
      "$out/targets/${name}" -runs=0 "$out/corpus/${name}"
    '';

  fuzzVendor = craneLib.vendorCargoDeps {
    cargoLock = ../fuzz/Cargo.lock;
    outputHashes = {
      "git+https://github.com/uzaaft/libghostty-rs?rev=cd4d497e8c698b27054a677ce19d1bd1a1a4d8bf#cd4d497e8c698b27054a677ce19d1bd1a1a4d8bf" =
        "sha256-VkLyG0Y3V8ugEl2emA7Zpe0StQnwqu8Ay2xMQWr8Kn8=";
    };
  };
  fuzzSrc = lib.fileset.toSource {
    root = ../fuzz;
    fileset = lib.fileset.unions [
      ../fuzz/Cargo.toml
      ../fuzz/Cargo.lock
      ../fuzz/fuzz_targets
    ];
  };
  fuzzCommonArgs = {
    inherit buildInputs;
    pname = "lune-mux-fuzz";
    version = "0.0.0";
    cargoVendorDir = fuzzVendor;
    nativeBuildInputs = [
      pkgs.protobuf
      pkgs.pkg-config
      pkgs.removeReferencesTo
    ];
    doCheck = false;
    strictDeps = true;
    RUSTFLAGS = lib.concatStringsSep " " [
      "-C passes=sancov-module"
      "-C llvm-args=-sanitizer-coverage-level=4"
      "-C llvm-args=-sanitizer-coverage-inline-8bit-counters"
      "-C llvm-args=-sanitizer-coverage-pc-table"
      "-C llvm-args=-sanitizer-coverage-trace-compares"
      "-C debug-assertions=on"
      "-C overflow-checks=on"
      "--cfg fuzzing"
    ];
    buildPhaseCargoCommand = ''
      cargo build --manifest-path fuzz/Cargo.toml --release --locked --bins \
        --target ${host} --target-dir target
    '';
  };
  fuzzDeps = craneLib.buildDepsOnly (
    fuzzCommonArgs
    // {
      dummySrc = craneLib.mkDummySrc {
        src = lib.fileset.toSource {
          root = ../.;
          fileset = lib.fileset.unions [
            ../Cargo.toml
            ../Cargo.lock
            (lib.fileset.fileFilter (file: file.name == "Cargo.toml") ../crates)
            ../fuzz/Cargo.toml
            ../fuzz/Cargo.lock
          ];
        };
        cargoLock = ../fuzz/Cargo.lock;
        extraDummyScript = ''
          cp ${../fuzz/Cargo.lock} "$out/fuzz/Cargo.lock"
          for target in "$out"/fuzz/fuzz_targets/*.rs; do
            rm -f "$target"
            printf '#![no_main]\nlibfuzzer_sys::fuzz_target!(|_data: &[u8]| {});\n' > "$target"
          done
        '';
      };
    }
  );
  fuzz = craneLib.mkCargoDerivation (
    fuzzCommonArgs
    // {
      inherit src;
      postUnpack = ''
        cp -r ${fuzzSrc} "$sourceRoot/fuzz"
      '';
      cargoArtifacts = fuzzDeps;
      doInstallCargoArtifacts = false;
      installPhaseCommand = lib.concatMapStrings installTarget manifest.fuzz_targets;
    }
  );

  tools = [
    toolchain
    pkgs.cmake
    pkgs.gnumake
    pkgs.cargo-mutants
    pkgs.cargo-nextest
    pkgs.protobuf
    pkgs.pkg-config
    pkgs.stdenv.cc
    pkgs.coreutils
    pkgs.procps
    pkgs.bash
  ];
  workspace = pkgs.runCommand "lune-mutants-workspace" { nativeBuildInputs = tools; } ''
    cp -r --no-preserve=mode ${src} "$out"
    cd "$out"
    mkdir -p .cargo .config
    printf 'sharding = "round-robin"\n' > .cargo/mutants.toml
    cat ${../.cargo/mutants.toml} >> .cargo/mutants.toml
    cp ${../.config/nextest.toml} .config/nextest.toml
    cp ${cargoVendorDir}/config.toml .cargo/config.toml
    export HOME="$TMPDIR" CARGO_NET_OFFLINE=true
    cargo metadata --offline --locked --format-version 1 > /dev/null
    ${lib.concatMapStrings (
      target:
      assert target.image == "ghcr.io/lorenzolfm/${mutantsName}:main";
      assert target.tool == "cargo_mutants";
      ''
        cargo mutants --list ${lib.escapeShellArgs target.scope} > "$TMPDIR/list"
        test -s "$TMPDIR/list"
      ''
    ) manifest.mutation_targets}
  '';

  fuzzImage = image {
    name = fuzzName;
    commands = ''
      cp -r ${fuzz}/targets ${fuzz}/corpus .
    '';
  };

  mutantsImage = image {
    name = mutantsName;
    inherit tools;
    workdir = "/workspace";
    commands = ''
      cp -r --no-preserve=mode ${workspace} workspace
    '';
    env = [
      "CARGO_NET_OFFLINE=true"
      "CARGO_PROFILE_TEST_DEBUG=0"
      "CARGO_INCREMENTAL=0"
      "CARGO_BUILD_JOBS=4"
      "NEXTEST_TEST_THREADS=4"
      "PKG_CONFIG_PATH=${lib.makeSearchPath "lib/pkgconfig" (map lib.getDev buildInputs)}"
      "GARIMPO_CARGO_VENDOR=${cargoVendorDir}"
    ];
  };
  smoke =
    includeMutants:
    pkgs.writeShellApplication {
      name = "check-garimpo-images";
      text = ''
        docker load --input ${fuzzImage}
        options=(
          --rm --pull never --read-only --network none --cap-drop ALL --init
          --tmpfs "/data:rw,nosuid,nodev,size=64m,mode=1777"
          -e HOME=/tmp -e TMPDIR=/tmp -e GARIMPO_PROJECT=${manifest.project.slug}
          -e GARIMPO_COMMIT_REF=${lune.rev or "0000000"} -e GARIMPO_RUN_ID=smoke
        )
        docker run "''${options[@]}" --tmpfs /tmp:rw,noexec,nosuid,nodev,size=256m \
          -e GARIMPO_TARGET=acl -e GARIMPO_KIND=fuzz -e GARIMPO_TIME_BUDGET_SECONDS=10 \
          -e GARIMPO_WORKER_UID=65531 -e MOCK_MODE=panic \
          --mount type=bind,src=${runner.package.mockFuzz},dst=/mock-fuzz,readonly \
          --entrypoint /bin/sh ${fuzzName}:local -ec '
            status=0
            garimpo-job-run /mock-fuzz > /dev/null || status=$?
            test "$status" -eq 77
            crashes="/data/projects/$GARIMPO_PROJECT/crashes/$GARIMPO_RUN_ID"
            ${lib.getExe' pkgs.acl "getfacl"} -cnp "$crashes"/acl-*-panic-*
          ' | grep -Fx 'user:65531:r--'
        ${lib.concatMapStrings (target: ''
          docker run "''${options[@]}" ${limits target} --tmpfs /tmp:rw,noexec,nosuid,nodev,size=256m \
            -e GARIMPO_TARGET=${target.name} -e GARIMPO_KIND=fuzz -e GARIMPO_TIME_BUDGET_SECONDS=2 \
            -e GARIMPO_SEED_CORPUS_DIR=${target.seed_corpus_dir} \
            ${fuzzName}:local ${target.binary} -max_len=${toString target.max_len} -timeout=${toString target.timeout_seconds}
        '') manifest.fuzz_targets}
        ${lib.optionalString includeMutants ''
          docker load --input ${mutantsImage}
          ${lib.concatMapStrings (target: ''
            status=0
            docker run "''${options[@]}" --cpus=4 --memory=8g --tmpfs /tmp:rw,exec,nosuid,nodev,size=8g \
              -e GARIMPO_TARGET=${target.name} -e GARIMPO_KIND=mutation -e GARIMPO_TIME_BUDGET_SECONDS=1140 \
              ${mutantsName}:local cargo mutants ${lib.escapeShellArgs target.scope} --shard 0/520 || status=$?
            case "$status" in
              0 | 2 | 3) ;;
              *) exit "$status" ;;
            esac
          '') manifest.mutation_targets}
        ''}
      '';
    };
in
assert pkgs.stdenv.hostPlatform.isLinux;
{
  inherit fuzzDeps fuzzImage mutantsImage;
  smoke = smoke true;
  fuzzSmoke = smoke false;
}
