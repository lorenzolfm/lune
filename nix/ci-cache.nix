{
  pkgs,
  root,
  system,
  rawGroups,
  allGroupNames,
}:
let
  inherit (pkgs) lib;
  ciPath = ".github/workflows/ci.yml";
  groupPathsMax = 8;

  validateGroup =
    groupName: drvs:
    let
      paths = map (drv: drv.outPath) drvs;
      checks = [
        {
          ok = builtins.match "[a-z][a-z0-9-]*" groupName != null;
          message = "ciCache.${system}.${groupName}: invalid group name";
        }
        {
          ok = builtins.elem groupName allGroupNames;
          message = "ciCache.${system}.${groupName}: group missing from allGroupNames";
        }
        {
          ok = builtins.isList drvs && builtins.all lib.isDerivation drvs;
          message = "ciCache.${system}.${groupName}: entries must all be derivations";
        }
        {
          ok = paths != [ ];
          message = "ciCache.${system}.${groupName}: group is empty";
        }
        {
          ok = builtins.length paths <= groupPathsMax;
          message = "ciCache.${system}.${groupName}: has ${toString (builtins.length paths)} paths, exceeding ${toString groupPathsMax}";
        }
        {
          ok = builtins.length paths == builtins.length (lib.unique paths);
          message = "ciCache.${system}.${groupName}: contains duplicate store paths";
        }
        {
          ok = builtins.all (path: lib.hasPrefix "/nix/store/" path && !(lib.hasSuffix ".drv" path)) paths;
          message = "ciCache.${system}.${groupName}: contains a non-output store path";
        }
      ];
    in
    lib.foldr (check: next: lib.throwIfNot check.ok check.message next) paths checks;

  groups = lib.mapAttrs validateGroup rawGroups;

  mkExportScript =
    {
      name,
      exportGroups,
      nixBin ? "nix",
    }:
    let
      groupCases = lib.concatStringsSep "\n" (
        lib.mapAttrsToList (groupName: paths: ''
          ${lib.escapeShellArg groupName})
            paths=(${lib.escapeShellArgs (map builtins.unsafeDiscardStringContext paths)})
            ;;
        '') exportGroups
      );
    in
    pkgs.writeShellApplication {
      inherit name;
      runtimeInputs = [ pkgs.coreutils ];
      text = ''
        group=""
        target_dir=""
        output_key=""
        from_substituter=""

        if (( $# > 8 )); then
          echo "${name}: too many arguments ($#), expected at most 8" >&2
          exit 2
        fi

        args_steps=0
        while (( $# > 0 )); do
          args_steps=$((args_steps + 1))
          if (( args_steps > 8 )); then
            echo "${name}: argument parsing exceeded bound" >&2
            exit 2
          fi
          case "$1" in
            --group)
              if (( $# < 2 )); then
                echo "${name}: --group requires a value" >&2
                exit 2
              fi
              group="$2"
              shift 2
              ;;
            --target-dir)
              if (( $# < 2 )); then
                echo "${name}: --target-dir requires a value" >&2
                exit 2
              fi
              target_dir="$2"
              shift 2
              ;;
            --output-key)
              if (( $# < 2 )); then
                echo "${name}: --output-key requires a value" >&2
                exit 2
              fi
              output_key="$2"
              shift 2
              ;;
            --from-substituter)
              if (( $# < 2 )); then
                echo "${name}: --from-substituter requires a value" >&2
                exit 2
              fi
              from_substituter="$2"
              shift 2
              ;;
            *)
              echo "${name}: unexpected argument $1" >&2
              exit 2
              ;;
          esac
        done

        if [[ -z $group || -z $target_dir || -z $output_key ]]; then
          echo "usage: ${name} --group <group> --target-dir <dir> --output-key <key> [--from-substituter <url>]" >&2
          exit 2
        fi
        if [[ ! $output_key =~ ^[a-z][a-z0-9_]*$ ]]; then
          echo "${name}: invalid output key: $output_key" >&2
          exit 2
        fi
        if [[ -z ''${RUNNER_TEMP:-} || ! -d $RUNNER_TEMP ]]; then
          echo "${name}: RUNNER_TEMP must name an existing directory" >&2
          exit 1
        fi
        if [[ $RUNNER_TEMP == *[[:space:]]* ]]; then
          echo "${name}: RUNNER_TEMP must not contain whitespace: $RUNNER_TEMP" >&2
          exit 1
        fi
        runner_temp="''${RUNNER_TEMP%/}"
        expected_prefix="$runner_temp/nix-cache-"
        if [[ $target_dir != "$expected_prefix"* ]]; then
          echo "${name}: refusing target outside $expected_prefix*: $target_dir" >&2
          exit 1
        fi
        cache_leaf="''${target_dir#"$expected_prefix"}"
        if [[ ! $cache_leaf =~ ^[a-z0-9-]+$ ]]; then
          echo "${name}: invalid cache target directory name: $target_dir" >&2
          exit 1
        fi
        if [[ -z ''${GITHUB_OUTPUT:-} ]]; then
          echo "${name}: GITHUB_OUTPUT must be set" >&2
          exit 1
        fi

        paths=()
        case "$group" in
          ${groupCases}
          *)
            echo "${name}: unknown cache group for ${system}: $group" >&2
            exit 2
            ;;
        esac

        if (( ''${#paths[@]} == 0 || ''${#paths[@]} > ${toString groupPathsMax} )); then
          echo "${name}: group $group has ''${#paths[@]} paths, expected 1..${toString groupPathsMax}" >&2
          exit 1
        fi

        for path in "''${paths[@]}"; do
          if [[ ! $path =~ ^/nix/store/[^[:space:]]+$ || $path == *.drv ]]; then
            echo "${name}: invalid store output path for $group: $path" >&2
            exit 1
          fi
        done

        if [[ -n $from_substituter ]]; then
          if ! ${nixBin} copy --from "$from_substituter" "''${paths[@]}"; then
            echo "::warning::${name}: could not fetch $group from $from_substituter"
            exit 0
          fi
        fi

        missing=()
        for path in "''${paths[@]}"; do
          if [[ ! -e $path ]]; then
            missing+=("$path")
          fi
        done

        if (( ''${#missing[@]} > 0 )); then
          if [[ -n $from_substituter ]]; then
            printf '%s: %s paths still missing after fetching from %s: %s\n' \
              "${name}" "$group" "$from_substituter" "''${missing[*]}" >&2
            exit 1
          fi
          printf '%s: skipping %s (%d of %d store paths not realized on this runner: %s)\n' \
            "${name}" "$group" "''${#missing[@]}" "''${#paths[@]}" "''${missing[*]}"
          exit 0
        fi

        rm -rf -- "$target_dir"
        ${nixBin} copy --no-check-sigs --to "file://$target_dir?compression=none" "''${paths[@]}"
        if [[ ! -f $target_dir/nix-cache-info ]]; then
          echo "${name}: export did not create $target_dir/nix-cache-info" >&2
          exit 1
        fi
        printf '%s=true\n' "$output_key" >> "$GITHUB_OUTPUT"
      '';
    };

  export = mkExportScript {
    name = "ci-cache-export";
    exportGroups = groups;
  };

  workflowKeyFailures =
    let
      ci = builtins.readFile (root + "/${ciPath}");
      lines = builtins.filter builtins.isString (builtins.split "\n" ci);
      parseKey =
        line:
        let
          matched = builtins.match "[ ]*key: nix-([a-z-]+)-v1-([a-z0-9_-]+|\\$[{][{] matrix\\.system [}][}])-(\\$[{][{] hashFiles\\([^)]+\\) [}][}])[ \r]*" line;
          isNixKey = builtins.match "[ ]*key: nix-.*" line != null;
        in
        if matched != null then
          {
            group = builtins.elemAt matched 0;
            expr = builtins.elemAt matched 2;
            error = null;
          }
        else if isNixKey then
          {
            group = null;
            expr = null;
            error = "${ciPath}: unparseable nix cache key line: ${line}";
          }
        else
          null;
      parsed = builtins.filter (item: item != null) (map parseKey lines);
      parseErrors = map (item: item.error) (builtins.filter (item: item.error != null) parsed);
      entries = builtins.filter (item: item.error == null) parsed;
      referencedGroups = lib.unique (map (item: item.group) entries);
      unknownGroups = builtins.filter (group: !(builtins.elem group allGroupNames)) referencedGroups;
      unusedGroups = builtins.filter (group: !(builtins.elem group referencedGroups)) allGroupNames;
      mismatchedGroups = builtins.concatLists (
        map (
          group:
          let
            exprs = lib.unique (map (item: item.expr) (builtins.filter (item: item.group == group) entries));
          in
          if builtins.length exprs > 1 then
            [
              "${ciPath}: nix-${group}-v1-* cache keys disagree across steps: ${lib.concatStringsSep " vs " exprs}"
            ]
          else
            [ ]
        ) referencedGroups
      );
    in
    parseErrors
    ++ (if entries == [ ] then [ "${ciPath}: no nix-*-v1-* cache keys found" ] else [ ])
    ++ map (
      group: "${ciPath}: nix-${group}-v1-* references unknown ciCache group ${group}"
    ) unknownGroups
    ++ map (
      group: "${ciPath}: ciCache group ${group} has no nix-${group}-v1-* cache key in ${ciPath}"
    ) unusedGroups
    ++ mismatchedGroups;

  sampleExport = mkExportScript {
    name = "ci-cache-export-test";
    exportGroups = {
      sample = [ pkgs.coreutils.outPath ];
    };
  };

  check =
    pkgs.runCommand "lune-ci-cache"
      {
        allowedReferences = [ ];
      }
      ''
        ${
          if workflowKeyFailures == [ ] then
            ""
          else
            ''
              printf '%s\n' ${lib.escapeShellArgs workflowKeyFailures} >&2
              exit 1
            ''
        }
        ${lib.getExe pkgs.bash} -euo pipefail <<'EOF'
        runner_temp="$(mktemp -d)"
        fake_bin="$(mktemp -d)"
        trap 'rm -rf -- "$runner_temp" "$fake_bin"' EXIT
        export RUNNER_TEMP="$runner_temp"
        export GITHUB_OUTPUT="$runner_temp/github-output"
        : > "$GITHUB_OUTPUT"

        if ${lib.getExe export} --group unknown --target-dir "$RUNNER_TEMP/nix-cache-unknown" --output-key save_unknown 2>/dev/null; then
          exit 1
        fi
        if ${lib.getExe export} --group checks --target-dir "/tmp/nix-cache-checks" --output-key save_checks 2>/dev/null; then
          exit 1
        fi
        if ${lib.getExe export} --group checks --target-dir "$RUNNER_TEMP/nix-cache-checks/../escape" --output-key save_checks 2>/dev/null; then
          exit 1
        fi
        if ${lib.getExe export} --group checks --target-dir "$RUNNER_TEMP/nix-cache-checks" --output-key BAD-KEY 2>/dev/null; then
          exit 1
        fi
        if ${lib.getExe export} --group checks --target-dir "$RUNNER_TEMP/nix-cache-checks" 2>/dev/null; then
          exit 1
        fi

        skip_out="$(${lib.getExe export} --group checks --target-dir "$RUNNER_TEMP/nix-cache-checks" --output-key save_checks)"
        [[ $skip_out == *"skipping checks"* ]]
        [[ ! -s $GITHUB_OUTPUT ]]

        cat > "$fake_bin/nix" <<'NIX'
        #!${lib.getExe pkgs.bash}
        set -euo pipefail
        if [[ ''${1:-} != copy ]]; then
          exit 1
        fi
        shift
        if [[ ''${1:-} == --from ]]; then
          if [[ ''${FAKE_NIX_FROM_FAIL:-0} == 1 ]]; then
            exit 1
          fi
          printf '%s\n' "$*" > "$FAKE_NIX_LOG"
          exit 0
        fi
        if [[ ''${1:-} == --no-check-sigs && ''${2:-} == --to ]]; then
          url="$3"
          target_path="''${url#file://}"
          target_path="''${target_path%%\?*}"
          mkdir -p "$target_path"
          if [[ ''${FAKE_NIX_OMIT_INFO:-0} != 1 ]]; then
            printf 'StoreDir: /nix/store\n' > "$target_path/nix-cache-info"
          fi
          exit 0
        fi
        exit 1
        NIX
        chmod 0700 "$fake_bin/nix"

        export PATH="$fake_bin:$PATH"
        export FAKE_NIX_LOG="$runner_temp/nix.log"

        ${lib.getExe sampleExport} --group sample --target-dir "$RUNNER_TEMP/nix-cache-sample" --output-key save_sample
        [[ "$(cat "$GITHUB_OUTPUT")" == "save_sample=true" ]]
        [[ -f $RUNNER_TEMP/nix-cache-sample/nix-cache-info ]]

        : > "$GITHUB_OUTPUT"
        ${lib.getExe sampleExport} --group sample --target-dir "$RUNNER_TEMP/nix-cache-sample" --output-key save_sample --from-substituter https://attic.example/main
        [[ "$(cat "$FAKE_NIX_LOG")" == "--from https://attic.example/main ${pkgs.coreutils.outPath}" ]]
        [[ "$(cat "$GITHUB_OUTPUT")" == "save_sample=true" ]]

        : > "$GITHUB_OUTPUT"
        warn_out="$(FAKE_NIX_FROM_FAIL=1 ${lib.getExe sampleExport} --group sample --target-dir "$RUNNER_TEMP/nix-cache-sample" --output-key save_sample --from-substituter https://attic.example/main)"
        [[ $warn_out == ::warning::* ]]
        [[ ! -s $GITHUB_OUTPUT ]]

        : > "$GITHUB_OUTPUT"
        if FAKE_NIX_OMIT_INFO=1 ${lib.getExe sampleExport} --group sample --target-dir "$RUNNER_TEMP/nix-cache-sample" --output-key save_sample 2>/dev/null; then
          exit 1
        fi
        EOF
        touch "$out"
      '';
in
{
  inherit
    groups
    export
    check
    ;
}
