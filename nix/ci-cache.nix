{
  pkgs,
  root,
  system,
  rawGroups,
  rawSharedGroups ? { },
  cachedArtifactPaths,
  groupsBySystem,
  allSystemsCiCache,
  extraGroups ? [ ],
}:
let
  inherit (pkgs) lib;
  ciPath = ".github/workflows/ci.yml";
  groupPathsMax = 8;
  groupNamePattern = "[a-z][a-z0-9-]*";
  isStoreOutputPath =
    path:
    builtins.isString path
    && builtins.match "/nix/store/[0-9a-df-np-sv-z]{32}-[^/ \t\r\n]+" path != null
    && !(lib.hasSuffix ".drv" path);
  sharedGroupNames = builtins.attrNames rawSharedGroups;
  overlappingGroups = builtins.filter (name: rawGroups ? ${name}) sharedGroupNames;

  validateGroup =
    groupName: drvs:
    let
      paths = map (drv: drv.outPath) drvs;
      requiresArtifact = !(builtins.elem groupName extraGroups);
      missingArtifacts = builtins.filter (path: !(builtins.elem path cachedArtifactPaths)) paths;
      checks = [
        {
          ok = builtins.match groupNamePattern groupName != null;
          message = "ciCache.${system}.${groupName}: invalid group name";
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
          ok = builtins.all isStoreOutputPath paths;
          message = "ciCache.${system}.${groupName}: contains a non-output store path";
        }
        {
          ok = !requiresArtifact || missingArtifacts == [ ];
          message = "ciCache.${system}.${groupName}: paths missing from cachedArtifacts: ${lib.concatStringsSep ", " missingArtifacts}";
        }
      ];
    in
    lib.foldr (check: next: lib.throwIfNot check.ok check.message next) paths checks;

  validateSharedGroup =
    groupName: paths:
    let
      sharedArtifacts = builtins.filter (path: builtins.elem path cachedArtifactPaths) paths;
      checks = [
        {
          ok = builtins.match groupNamePattern groupName != null;
          message = "ciCache.${system}.${groupName}: invalid shared group name";
        }
        {
          ok = builtins.isList paths && builtins.all builtins.isString paths;
          message = "ciCache.${system}.${groupName}: shared entries must all be store path strings";
        }
        {
          ok = paths != [ ];
          message = "ciCache.${system}.${groupName}: shared group is empty";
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
          ok = builtins.all isStoreOutputPath paths;
          message = "ciCache.${system}.${groupName}: contains a non-output store path";
        }
        {
          ok = sharedArtifacts == [ ];
          message = "ciCache.${system}.${groupName}: shared paths must not be in cachedArtifacts: ${lib.concatStringsSep ", " sharedArtifacts}";
        }
      ];
    in
    lib.foldr (check: next: lib.throwIfNot check.ok check.message next) paths checks;

  groups =
    lib.throwIfNot (overlappingGroups == [ ])
      "ciCache.${system}: shared groups overlap per-system groups: ${lib.concatStringsSep ", " overlappingGroups}"
      (lib.mapAttrs validateGroup rawGroups // lib.mapAttrs validateSharedGroup rawSharedGroups);

  mkExportScript =
    {
      name,
      exportGroups,
      localOnlyGroups ? [ ],
      nixBin ? "nix",
    }:
    let
      groupCases = lib.concatStringsSep "\n" (
        lib.mapAttrsToList (groupName: paths: ''
          ${lib.escapeShellArg groupName})
            paths=(${lib.escapeShellArgs (map builtins.unsafeDiscardStringContext paths)})
            local_only=${if builtins.elem groupName localOnlyGroups then "true" else "false"}
            ;;
        '') exportGroups
      );
    in
    pkgs.writeShellApplication {
      inherit name;
      runtimeInputs = [ pkgs.coreutils ];
      text = ''
        group=""
        mode="local"

        if (( $# > 3 )); then
          echo "${name}: too many arguments ($#), expected at most 3" >&2
          exit 2
        fi

        args_steps=0
        while (( $# > 0 )); do
          args_steps=$((args_steps + 1))
          if (( args_steps > 2 )); then
            echo "${name}: argument parsing exceeded bound" >&2
            exit 2
          fi
          case "$1" in
            --group)
              if (( $# < 2 )); then
                echo "${name}: --group requires a value" >&2
                exit 2
              fi
              if [[ -n $group ]]; then
                echo "${name}: duplicate --group flag" >&2
                exit 2
              fi
              if [[ -z $2 ]]; then
                echo "${name}: --group must not be empty" >&2
                exit 2
              fi
              group="$2"
              shift 2
              ;;
            --substitute)
              if [[ $mode != local ]]; then
                echo "${name}: duplicate --substitute flag" >&2
                exit 2
              fi
              mode="substitute"
              shift
              ;;
            *)
              echo "${name}: unexpected argument $1" >&2
              exit 2
              ;;
          esac
        done

        if [[ -z $group ]]; then
          echo "usage: ${name} --group <group> [--substitute]" >&2
          exit 2
        fi
        if [[ -z ''${RUNNER_TEMP:-} || ! -d $RUNNER_TEMP ]]; then
          echo "${name}: RUNNER_TEMP must name an existing directory" >&2
          exit 1
        fi
        if [[ $RUNNER_TEMP == *[[:space:]?#]* ]]; then
          echo "${name}: RUNNER_TEMP must not contain whitespace, ? or #: $RUNNER_TEMP" >&2
          exit 1
        fi
        if [[ -z ''${GITHUB_OUTPUT:-} ]]; then
          echo "${name}: GITHUB_OUTPUT must be set" >&2
          exit 1
        fi

        paths=()
        local_only=false
        case "$group" in
          ${groupCases}
          *)
            echo "${name}: unknown cache group for ${system}: $group" >&2
            exit 2
            ;;
        esac

        if [[ $mode == substitute && $local_only == true ]]; then
          echo "${name}: --substitute is not allowed for local-only group $group" >&2
          exit 2
        fi

        if (( ''${#paths[@]} == 0 || ''${#paths[@]} > ${toString groupPathsMax} )); then
          echo "${name}: group $group has ''${#paths[@]} paths, expected 1..${toString groupPathsMax}" >&2
          exit 1
        fi

        for path in "''${paths[@]}"; do
          if [[ ! $path =~ ^/nix/store/[0-9a-df-np-sv-z]{32}-[^/[:space:]]+$ || $path == *.drv ]]; then
            echo "${name}: invalid store output path for $group: $path" >&2
            exit 1
          fi
        done

        runner_temp="''${RUNNER_TEMP%/}"
        target_dir="$runner_temp/nix-cache-$group"
        output_key="save_''${group//-/_}"

        missing=()
        for path in "''${paths[@]}"; do
          if [[ ! -e $path ]]; then
            missing+=("$path")
          fi
        done

        case "$mode" in
          local)
            if (( ''${#missing[@]} > 0 )); then
              printf '%s: skipping %s (%d of %d store paths not realized on this runner: %s)\n' \
                "${name}" "$group" "''${#missing[@]}" "''${#paths[@]}" "''${missing[*]}"
              exit 0
            fi
            ;;
          substitute)
            if (( ''${#missing[@]} > 0 )); then
              if ! ${nixBin} build --no-link --max-jobs 0 "''${missing[@]}"; then
                echo "::warning::${name}: could not substitute missing paths for $group"
                exit 0
              fi
              still_missing=()
              for path in "''${paths[@]}"; do
                if [[ ! -e $path ]]; then
                  still_missing+=("$path")
                fi
              done
              if (( ''${#still_missing[@]} > 0 )); then
                printf '%s: %s paths still missing after substituting: %s\n' \
                  "${name}" "$group" "''${still_missing[*]}" >&2
                exit 1
              fi
            fi
            ;;
          *)
            echo "${name}: unexpected export mode: $mode" >&2
            exit 1
            ;;
        esac

        stage="$(mktemp -d "$runner_temp/.nix-cache-stage.XXXXXX")"
        cleanup_stage() {
          if [[ -n ''${stage:-} && -d $stage ]]; then
            rm -rf -- "$stage"
          fi
        }
        trap cleanup_stage EXIT

        ${nixBin} copy --no-check-sigs --to "file://$stage?compression=none" "''${paths[@]}"
        if [[ ! -f $stage/nix-cache-info ]]; then
          echo "${name}: export did not create $stage/nix-cache-info" >&2
          exit 1
        fi
        for path in "''${paths[@]}"; do
          store_base="''${path#/nix/store/}"
          store_hash="''${store_base%%-*}"
          if [[ ! -f $stage/$store_hash.narinfo ]]; then
            echo "${name}: export did not create $stage/$store_hash.narinfo" >&2
            exit 1
          fi
        done

        rm -rf -- "$target_dir"
        mv -- "$stage" "$target_dir"
        stage=""
        trap - EXIT
        printf '%s=true\n' "$output_key" >> "$GITHUB_OUTPUT"
      '';
    };

  export = mkExportScript {
    name = "ci-cache-export";
    exportGroups = groups;
    localOnlyGroups = sharedGroupNames;
  };

  sampleExport = mkExportScript {
    name = "ci-cache-export-test";
    localOnlyGroups = [ "local-only" ];
    exportGroups = {
      sample = [ pkgs.coreutils.outPath ];
      local-only = [ pkgs.coreutils.outPath ];
      missing = [ "/nix/store/00000000000000000000000000000000-lune-ci-cache-missing" ];
      partial = [
        pkgs.coreutils.outPath
        "/nix/store/00000000000000000000000000000000-lune-ci-cache-missing"
      ];
    };
  };

  groupsBySystemJson = builtins.toJSON groupsBySystem;
  sharedGroupsJson = builtins.toJSON sharedGroupNames;

  sharedParityFailures = lib.concatMap (
    groupName:
    let
      values = map (sys: allSystemsCiCache.${sys}.${groupName} or null) (
        builtins.attrNames allSystemsCiCache
      );
    in
    if values == [ ] || builtins.length (lib.unique values) != 1 || builtins.head values == null then
      [ "ciCache shared group ${groupName} differs across systems" ]
    else
      [ ]
  ) sharedGroupNames;

  workflowAuditJq = pkgs.writeText "ci-cache-audit.jq" ''
    def key_re: "^nix-(?<group>${groupNamePattern})-v1-(?<system>[a-z0-9_-]+|\\$\\{\\{ matrix\\.system \\}\\})-(?<expr>\\$\\{\\{ hashFiles\\([^)]+\\) \\}\\})$";
    def output_key($g): "save_" + ($g | gsub("-"; "_"));
    def all_systems: ($groupsBySystem | keys);
    def all_groups: ($groupsBySystem | [.[] | .[]] | unique);
    def has_group($sys; $g): (($groupsBySystem[$sys] // []) | index($g) != null);
    def is_shared($g): (($sharedGroups | index($g)) != null);

    def job_systems($job):
      if ($job.strategy.matrix.include? // null | type) == "array" then
        [$job.strategy.matrix.include[] | .system | strings] | unique
      else
        null
      end;

    def guard_is($condition):
      . == $condition or . == "''${{ \($condition) }}";

    def cache_write_errors:
      "steps.cache-write-window.outputs.open == 'true'" as $open
      | .jobs | to_entries[] | .key as $job | .value as $config | ($config.steps // [])
      | (map(select(.id == "cache-write-window")) | first) as $window
      | map(select((.uses // "") | startswith("actions/cache/restore@"))) as $restores
      | map(select(((.uses // "") | test("^actions/cache(@|/save@)")) or ((.run // "") | contains("ci-cache-export")))) as $writes
      | select($writes | length > 0)
      | if $window.if != "github.event_name == 'push' && github.ref == 'refs/heads/main'" then
          "\($job): only pushes to main may open the cache write window"
        else
          ($writes | map(select(.uses)) | length) as $saves
          | (if $config.env.JOB_TIMEOUT_MINUTES != $config."timeout-minutes" then
               "\($job): cache deadline must use the job timeout"
             elif $saves > ($window.env.MAX_SAVES | tonumber) or ($writes | length) - $saves > 1 then
               "\($job): cache writes exceed the reserved time"
             else empty end),
            ($writes[]
             | (if .uses then $window.env.SAVE_MINUTES else $window.env.EXPORT_MINUTES end | tonumber) as $limit
             | if (.uses // "") | startswith("actions/cache@") then
                 "\($job) / \(.name): split cache restore and save so PRs only restore"
               elif ."continue-on-error" != true or (."timeout-minutes" | type) != "number"
                    or ."timeout-minutes" <= 0 or ."timeout-minutes" > $limit then
                 "\($job) / \(.name): cache writes must be bounded and tolerate failure"
               elif .run then
                 select(.if | guard_is($open) | not)
                 | "\($job) / \(.name): cache export must require an open window"
               elif (.with.key | startswith("nix-") | not) then
                 . as $save
                 | select(any($restores[]; .with.key == $save.with.key and .with.path == $save.with.path and
                     (.id as $id | $save.if | guard_is($open + " && steps.\($id).outputs.cache-hit != 'true'"))) | not)
                 | "\($job) / \(.name): cache save must require an open window and its restore miss"
               else empty end)
        end;

    . as $root
    | [
        $root.jobs | to_entries[]
        | .key as $job_name
        | .value as $job
        | (($job.steps // []) | to_entries[])
        | .key as $step_idx
        | .value as $step
        | ($step.uses // "") as $uses
        | select(
            ($uses | test("^actions/cache/(restore|save)@"))
            and (
              (($step.with.key // "") | startswith("nix-"))
              or (($step.with.path // "") | contains("nix-cache-"))
            )
          )
        | {
            job: $job_name,
            step_name: ($step.name // "step-\($step_idx)"),
            action: (if ($uses | test("^actions/cache/restore@")) then "restore" else "save" end),
            key: ($step.with.key // ""),
            path: ($step.with.path // ""),
            if_expr: ($step.if // ""),
            restore_keys: ($step.with."restore-keys" // null),
            matrix_systems: job_systems($job)
          }
      ] as $cache_steps
    | [
        $root.jobs | to_entries[]
        | .key as $job_name
        | .value as $job
        | (($job.steps // [])[])
        | select((.run // "") | contains("ci-cache-export"))
        | (.id // "") as $step_id
        | .run as $run
        | ($run | gsub("\\\\\n"; " ")) as $flat
        | [ $flat | scan("ci-cache-export[^\\n;&|]*") ]
        | .[]
        | {
            job: $job_name,
            step_id: $step_id,
            cmd: .
          }
      ] as $export_calls
    | (
        $cache_steps
        | map(
            . as $s
            | (($s.key | capture(key_re)) // null) as $m
            | $s + { parsed: $m }
          )
      ) as $parsed_steps
    | (
        $parsed_steps
        | map(select(.parsed != null) | . + { group: .parsed.group, system: .parsed.system, expr: .parsed.expr })
      ) as $valid_steps
    | (
        [
          $parsed_steps[]
          | . as $s
          | if $s.parsed == null then
              ["${ciPath}: \($s.job) / \($s.step_name): unparseable nix cache key: \($s.key)"]
            else
              ($s.parsed.group) as $g
              | ($s.parsed.system) as $sys
              | (
                  if $s.path != "''${{ runner.temp }}/nix-cache-\($g)" then
                    ["${ciPath}: \($s.job) / \($s.step_name): path \($s.path) does not match group \($g)"]
                  else
                    []
                  end
                )
                + (
                  if $sys == "shared" then
                    if is_shared($g) then
                      (all_systems | map(select(has_group(.; $g) | not) | "${ciPath}: \($s.job) / \($s.step_name): shared group \($g) missing from ciCache.\(.)"))
                    else
                      ["${ciPath}: \($s.job) / \($s.step_name): non-shared group \($g) cannot use system shared"]
                    end
                  elif is_shared($g) then
                    ["${ciPath}: \($s.job) / \($s.step_name): shared group \($g) must use system shared, not \($sys)"]
                  elif $sys == "''${{ matrix.system }}" then
                    (
                      if $s.matrix_systems == null or ($s.matrix_systems | length) == 0 then
                        (all_systems | map(select(has_group(.; $g) | not) | "${ciPath}: \($s.job) / \($s.step_name): matrix group \($g) missing from ciCache.\(.)"))
                      else
                        ($s.matrix_systems | map(select(has_group(.; $g) | not) | "${ciPath}: \($s.job) / \($s.step_name): group \($g) missing from ciCache.\(.)"))
                      end
                    )
                  elif ($groupsBySystem | has($sys)) then
                    if has_group($sys; $g) then
                      []
                    else
                      ["${ciPath}: \($s.job) / \($s.step_name): group \($g) missing from ciCache.\($sys)"]
                    end
                  else
                    ["${ciPath}: \($s.job) / \($s.step_name): unknown system \($sys) in cache key \($s.key)"]
                  end
                )
                + (
                  if any(($s.restore_keys // "" | split("\n")[] | trim | select(length > 0));
                         startswith($s.key | rtrimstr($s.parsed.expr)) | not) then
                    ["${ciPath}: \($s.job) / \($s.step_name): restore prefix must match the cache group, version and system"]
                  elif $s.action == "save" and ($s.if_expr | guard_is("steps.export-caches.outputs." + output_key($g) + " == 'true'") | not) then
                    ["${ciPath}: \($s.job) / \($s.step_name): save step if must guard on steps.export-caches.outputs.\(output_key($g)) == 'true'"]
                  else
                    []
                  end
                )
            end
        ] | flatten
      ) as $step_errors
    | (
        (if ($valid_steps | length) == 0 then ["${ciPath}: no nix-*-v1-* cache steps found"] else [] end)
        + (
          all_groups as $ag
          | ([$valid_steps[] | select(.action == "restore") | .group] | unique) as $restored
          | ([$valid_steps[] | select(.action == "save") | .group] | unique) as $saved
          | ($ag | map(. as $g | select(($restored | index($g)) == null) | "${ciPath}: ciCache group \($g) has no restore step"))
            + ($ag | map(. as $g | select(($saved | index($g)) == null) | "${ciPath}: ciCache group \($g) has no save step"))
        )
        + (
          [
            $valid_steps
            | group_by(.group)[]
            | (.[0].group) as $g
            | ([.[].expr] | unique) as $exprs
            | select(($exprs | length) > 1)
            | "${ciPath}: nix-\($g)-v1-* cache keys disagree across steps: \($exprs | join(" vs "))"
          ]
        )
      ) as $coverage_errors
    | (
        [
          $valid_steps
          | group_by(.job)[]
          | (.[0].job) as $job
          | ([.[] | select(.action == "restore")]) as $restores
          | ([.[] | select(.action == "save")]) as $saves
          | (
              [
                $restores[] as $r
                | select(($saves | any(.group == $r.group and .key == $r.key and .path == $r.path)) | not)
                | "${ciPath}: job \($job) restores group \($r.group) without a matching save step"
              ]
              + [
                $saves[] as $s
                | select(($restores | any(.group == $s.group and .key == $s.key and .path == $s.path)) | not)
                | "${ciPath}: job \($job) saves group \($s.group) without a matching restore step"
              ]
            )
        ] | flatten
      ) as $job_parity_errors
    | (
        (
          [
            $export_calls[]
            | . as $c
            | (
                if ($c.cmd | test("--target-dir|--output-key|--from-substituter")) then
                  ["${ciPath}: job \($c.job): ci-cache-export must derive target-dir and output-key from --group and use --substitute"]
                else
                  []
                end
              )
              + (
                (try ($c.cmd | capture("--group[[:space:]]+(?<group>${groupNamePattern})"; "")) catch null) as $m
                | if $m == null then
                    ["${ciPath}: job \($c.job): ci-cache-export invocation missing valid --group: \($c.cmd)"]
                  else
                    ($m.group) as $g
                    | (
                        if $c.step_id != "export-caches" then
                          ["${ciPath}: job \($c.job): ci-cache-export must run in step id export-caches"]
                        else
                          []
                        end
                      )
                      + (
                        if ([$valid_steps[] | select(.job == $c.job and .action == "save" and .group == $g)] | length) == 0 then
                          ["${ciPath}: job \($c.job): exports group \($g) without a matching save step"]
                        else
                          []
                        end
                      )
                      + (
                        if is_shared($g) and ($c.cmd | test("--substitute|export_args")) then
                          ["${ciPath}: job \($c.job): shared/local-only group \($g) must not pass --substitute"]
                        else
                          []
                        end
                      )
                  end
              )
          ] | flatten
        )
        + [
          $valid_steps[]
          | select(.action == "save")
          | . as $s
          | select(
              ([
                $export_calls[]
                | select(.job == $s.job)
                | (try (.cmd | capture("--group[[:space:]]+(?<group>${groupNamePattern})"; "")) catch null)
                | select(. != null and .group == $s.group)
              ] | length) == 0
            )
          | "${ciPath}: job \($s.job): save step for group \($s.group) has no ci-cache-export --group \($s.group) call"
        ]
      ) as $export_errors
    | (
        [
          $valid_steps[].expr
          | capture("\\$\\{\\{ hashFiles\\((?<inner>[^)]+)\\) \\}\\}")
          | .inner
          | split(",")[]
          | gsub("^[[:space:]]+|[[:space:]]+$"; "")
        ] | unique
      ) as $hash_file_tokens
    | (
        [
          $hash_file_tokens[]
          | select(test("^'[^']+'$") | not)
          | "${ciPath}: unparseable hashFiles(...) entry in nix cache key: \(.)"
        ]
      ) as $hash_token_errors
    | [
        $root.jobs | to_entries[]
        | .key as $job_name
        | .value as $job
        | (($job.steps // [])[])
        | select((.run // "") | contains("nix flake prefetch-inputs"))
        | {
            job: $job_name,
            run: (.run // "")
          }
      ] as $prefetch_steps
    | (
        (if ($prefetch_steps | length) == 0 then ["${ciPath}: no nix flake prefetch-inputs steps found"] else [] end)
        + [
          $prefetch_steps[]
          | select(((.run | contains("--option substituters")) and (.run | test("--option extra-substituters (\"\"|\\x27\\x27)"))) | not)
          | "${ciPath}: job \(.job): nix flake prefetch-inputs must override --option substituters and clear --option extra-substituters so the private cache is never queried"
        ]
        + (
          ([$valid_steps[] | select(.action == "restore" and is_shared(.group)) | .job] | unique) as $shared_restore_jobs
          | ([$prefetch_steps[].job] | unique) as $prefetch_jobs
          | [
              $shared_restore_jobs[]
              | . as $job
              | select(($prefetch_jobs | index($job)) == null)
              | "${ciPath}: job \($job) restores a shared cache without running nix flake prefetch-inputs"
            ]
        )
      ) as $prefetch_errors
    | [
        $root.jobs | to_entries[]
        | .key as $job_name
        | .value as $job
        | (($job.steps // []) | to_entries[])
        | .key as $step_idx
        | .value as $step
        | select((($step.uses // "") | startswith("tailscale/github-action@")) and (($step.with // {}) | has("ping")))
        | "${ciPath}: \($job_name) / \($step.name // "step-\($step_idx)"): tailscale/github-action must not set ping"
      ] as $tailscale_ping_errors
    | [
        $root.jobs | to_entries[]
        | .key as $job_name
        | .value as $job
        | (($job.steps // []) | to_entries[])
        | .key as $step_idx
        | .value as $step
        | (
            if $step.id == "nix-caches" and (($step.run // "") | test("garimpo-cache|\\.ts\\.net")) then
              ["${ciPath}: \($job_name) / \($step.name // "step-\($step_idx)"): collect-nix-caches must not inject private cache URLs before readiness verification"]
            else
              []
            end
          )
          + (
            if (($step.uses // "") | startswith("cachix/install-nix-action@")) and (($step.with.extra_nix_config // "") | test("garimpo-cache|\\.ts\\.net")) then
              ["${ciPath}: \($job_name) / \($step.name // "step-\($step_idx)"): install-nix must not inject private cache URLs before readiness verification"]
            else
              []
            end
          )
      ] | flatten as $early_private_cache_errors
    | [
        $root.jobs | to_entries[]
        | .key as $job_name
        | [(.value.steps // []) | to_entries[]] as $steps
        | [$steps[] | select((.value.uses // "") | startswith("tailscale/github-action@")) | .key] as $tailscale_idx
        | [$steps[] | select((.value.run // "") | contains("networksetup -setdnsservers")) | .key] as $dns_idx
        | [$steps[] | select(.value.id == "garimpo-probe") | .key] as $probe_idx
        | select(($tailscale_idx | length) > 0)
        | if ($probe_idx | length) != 1 then
            "${ciPath}: job \($job_name) must probe Garimpo exactly once after joining the tailnet"
          elif $probe_idx[0] < ($tailscale_idx + $dns_idx | max) then
            "${ciPath}: job \($job_name) must probe Garimpo after the Tailscale and macOS DNS steps"
          else
            empty
          end
      ] as $probe_errors
    | {
        errors: ([$root | cache_write_errors] + $step_errors + $coverage_errors + $job_parity_errors + $export_errors + $hash_token_errors + $prefetch_errors + $tailscale_ping_errors + $early_private_cache_errors + $probe_errors),
        hash_patterns: [$hash_file_tokens[] | select(test("^'[^']+'$")) | .[1:-1]]
      }
  '';

  workflowCacheWritesAuditJq = pkgs.writeText "ci-cache-workflows-audit.jq" ''
    def strip_expr:
      (. // "")
      | tostring
      | gsub("^[[:space:]]+|[[:space:]]+$"; "")
      | if startswith("''${{") and endswith("}}") then
          .[3:-2] | gsub("^[[:space:]]+|[[:space:]]+$"; "")
        else
          .
        end;

    def has_main_guard:
      strip_expr
      | if contains("||") or contains("''${{") or contains("}}") then
          false
        else
          split("&&") as $terms
          | any(
              range($terms | length) as $i
              | ($terms[$i] | test("^[[:space:]]*github\\.ref[[:space:]]*==[[:space:]]*'refs/heads/main'[[:space:]]*$"))
                and ($terms[:$i] | join("") | (split("(") | length) == (split(")") | length));
              .
            )
        end;

    def cache_to_uses_gha:
      (.with."cache-to" // "")
      | (if type == "array" then join("\n") else tostring end)
      | test("(^|[^[:alnum:]_-])type=gha([^[:alnum:]_-]|$)");

    [
      (.jobs // {}) | to_entries[]
      | .key as $job
      | .value as $config
      | ($config.if | has_main_guard) as $job_guarded
      | (($config.steps // []) | to_entries[])
      | .key as $step_idx
      | .value as $step
      | ($step.name // "step-\($step_idx)") as $step_name
      | ($step.uses // "") as $uses
      | ($job_guarded or ($step.if | has_main_guard)) as $guarded
      | (
          if ($uses | startswith("docker/build-push-action@")) and ($step | cache_to_uses_gha) and ($guarded | not) then
            ["\($path): \($job) / \($step_name): docker/build-push-action cache-to type=gha must require github.ref == 'refs/heads/main'"]
          else
            []
          end
        )
        + (
          if $path != $ciPath and ($uses | test("^actions/cache(@|/save@)")) and ($guarded | not) then
            ["\($path): \($job) / \($step_name): GitHub Actions cache write must require github.ref == 'refs/heads/main'"]
          else
            []
          end
        )
    ] | flatten
  '';

  check =
    pkgs.runCommand "lune-ci-cache"
      {
        allowedReferences = [ ];
        nativeBuildInputs = [
          pkgs.jq
          pkgs.remarshal
        ];
      }
      (
        builtins.seq
          (lib.throwIfNot (sharedParityFailures == [ ]) (lib.concatStringsSep "\n" sharedParityFailures) (
            builtins.deepSeq allSystemsCiCache null
          ))
          ''
            ${lib.getExe pkgs.bash} -euo pipefail <<'EOF'
            ci_json="$(remarshal -if yaml -of json ${lib.escapeShellArg "${root}/${ciPath}"})"
            audit_workflow() {
              jq -c --argjson groupsBySystem ${lib.escapeShellArg groupsBySystemJson} --argjson sharedGroups ${lib.escapeShellArg sharedGroupsJson} -f ${workflowAuditJq}
            }
            audit_workflow_cache_writes() {
              jq -c --arg path "$1" --arg ciPath ${lib.escapeShellArg ciPath} -f ${workflowCacheWritesAuditJq}
            }
            audit="$(audit_workflow <<<"$ci_json")"
            error_count="$(jq -r '.errors | length' <<<"$audit")"
            if (( error_count > 0 )); then
              jq -r '.errors[]' <<<"$audit" >&2
              exit 1
            fi

            shopt -s nullglob
            workflow_files=(${lib.escapeShellArg "${root}/.github/workflows"}/*.yml ${lib.escapeShellArg "${root}/.github/workflows"}/*.yaml)
            if (( ''${#workflow_files[@]} == 0 )); then
              echo ".github/workflows: no workflow files found" >&2
              exit 1
            fi
            for workflow_file in "''${workflow_files[@]}"; do
              rel_path=".github/workflows/$(basename "$workflow_file")"
              wf_json="$(remarshal -if yaml -of json "$workflow_file")"
              wf_errors="$(audit_workflow_cache_writes "$rel_path" <<<"$wf_json")"
              wf_error_count="$(jq -r 'length' <<<"$wf_errors")"
              if (( wf_error_count > 0 )); then
                jq -r '.[]' <<<"$wf_errors" >&2
                exit 1
              fi
            done

            invalid_writes="$(jq '
              (.jobs.ios.steps[] | select(.id == "export-caches").if) += " || true"
              | (.jobs.ios.steps[] | select(.with.path == "target") | select(.uses | startswith("actions/cache/save")).if) += " || true"
              | (.jobs.tested.steps[] | select(.uses // "" | startswith("actions/cache/save")).if) |= sub(" == "; " != ")
              | (.jobs.daemon.steps[] | select(.id == "cache-checks").with."restore-keys") = "nix-checks-v1-"
              | (.jobs."lint-linux".steps[] | select(.id == "tailscale").with.ping) = "garimpo-cache.tail174781.ts.net"
              | (.jobs."lint-linux".steps[] | select(.id == "nix-caches").run) += "\nurls+=(\"https://garimpo-cache.tail174781.ts.net/cache/main\")\n"
              | (.jobs."lint-linux".steps[] | select((.uses // "") | startswith("cachix/install-nix-action@")).with.extra_nix_config) += "\nextra-substituters = https://garimpo-cache.tail174781.ts.net/cache/main\n"
              | .jobs."lint-cross".steps |= map(select(.id != "garimpo-probe"))
              | .jobs.daemon.steps |= (map(select(.id == "garimpo-probe")) + map(select(.id != "garimpo-probe")))
            ' <<<"$ci_json" | audit_workflow)"
            jq -e '
              any(.errors[]; endswith("cache export must require an open window")) and
              any(.errors[]; endswith("cache save must require an open window and its restore miss")) and
              any(.errors[]; contains("save step if must guard on steps.export-caches.outputs.save_inputs")) and
              any(.errors[]; endswith("restore prefix must match the cache group, version and system")) and
              any(.errors[]; endswith("tailscale/github-action must not set ping")) and
              any(.errors[]; endswith("collect-nix-caches must not inject private cache URLs before readiness verification")) and
              any(.errors[]; endswith("install-nix must not inject private cache URLs before readiness verification")) and
              any(.errors[]; endswith("job lint-cross must probe Garimpo exactly once after joining the tailnet")) and
              any(.errors[]; endswith("job daemon must probe Garimpo after the Tailscale and macOS DNS steps"))
            ' <<<"$invalid_writes" >/dev/null

            site_json="$(remarshal -if yaml -of json ${lib.escapeShellArg "${root}/.github/workflows/site.yml"})"
            invalid_site_writes="$(jq '
              (.jobs.validate.steps[] | select((.uses // "") | startswith("docker/build-push-action@")).with."cache-to") = "type=gha,mode=max"
            ' <<<"$site_json" | audit_workflow_cache_writes ".github/workflows/site.yml")"
            jq -e '
              any(.[]; endswith("docker/build-push-action cache-to type=gha must require github.ref == \u0027refs/heads/main\u0027"))
            ' <<<"$invalid_site_writes" >/dev/null

            invalid_other_writes="$(audit_workflow_cache_writes ".github/workflows/other.yml" <<'JSON'
            {"jobs":{"check":{"steps":[{"name":"Save cache","uses":"actions/cache/save@55cc8345863c7cc4c66a329aec7e433d2d1c52a9","with":{"key":"other-v1","path":"tmp"}},{"name":"Combined cache","uses":"actions/cache@55cc8345863c7cc4c66a329aec7e433d2d1c52a9","with":{"key":"other-v2","path":"tmp2"}}]}}}
            JSON
            )"
            jq -e '
              length == 2 and
              any(.[]; contains("check / Save cache") and endswith("GitHub Actions cache write must require github.ref == \u0027refs/heads/main\u0027")) and
              any(.[]; contains("check / Combined cache") and endswith("GitHub Actions cache write must require github.ref == \u0027refs/heads/main\u0027"))
            ' <<<"$invalid_other_writes" >/dev/null

            docker_cache_errors() {
              jq -cn --arg if "$1" --arg cacheTo "$2" '
                {jobs: {build: {steps: [{name: "Build", if: $if, uses: "docker/build-push-action@v7", with: {"cache-to": $cacheTo}}]}}}
              ' | audit_workflow_cache_writes ".github/workflows/other.yml" | jq -r 'length'
            }
            main_ref="github.ref == 'refs/heads/main'"
            gha_cache="type=gha,mode=max"
            for guard in \
              "$main_ref" \
              "\''${{ $main_ref }}" \
              "always() && $main_ref" \
              "$main_ref && (github.actor == 'a')"
            do
              if [[ "$(docker_cache_errors "$guard" "$gha_cache")" != 0 ]]; then
                echo "cache write audit rejected a main guard: $guard" >&2
                exit 1
              fi
            done
            for guard in \
              "" \
              "github.ref != 'refs/heads/main'" \
              "$main_ref || always()" \
              "!(always() && $main_ref && success())" \
              "\''${{ always() }} && $main_ref" \
              "\''${{ always() }} && $main_ref && \''${{ success() }}"
            do
              if [[ "$(docker_cache_errors "$guard" "$gha_cache")" != 1 ]]; then
                echo "cache write audit accepted a condition that admits other refs: $guard" >&2
                exit 1
              fi
            done
            for cache_to in \
              "mode=max,type=gha" \
              '"type=gha",mode=max' \
              "\''${{ github.event_name == 'pull_request' && 'type=gha,mode=max' || ''' }}"
            do
              if [[ "$(docker_cache_errors "" "$cache_to")" != 1 ]]; then
                echo "cache write audit missed an unguarded cache-to: $cache_to" >&2
                exit 1
              fi
            done
            if [[ "$(docker_cache_errors "" "type=registry,ref=ghcr.io/a/b:cache")" != 0 ]]; then
              echo "cache write audit rejected a registry cache-to" >&2
              exit 1
            fi

            mapfile -t hash_patterns < <(jq -r '.hash_patterns[]' <<<"$audit")
            if (( ''${#hash_patterns[@]} == 0 )); then
              echo "${ciPath}: no hashFiles(...) patterns extracted from nix cache keys" >&2
              exit 1
            fi

            (
              cd ${lib.escapeShellArg "${root}"}
              shopt -s nullglob
              for pattern in "''${hash_patterns[@]}"; do
                if [[ -z $pattern || $pattern == /* || $pattern == *..* || $pattern == *[[:space:]]* ]]; then
                  echo "${ciPath}: invalid hashFiles(...) pattern: $pattern" >&2
                  exit 1
                fi
                matches=($pattern)
                if (( ''${#matches[@]} == 0 )); then
                  echo "${ciPath}: hashFiles(...) pattern matches no files: $pattern" >&2
                  exit 1
                fi
                for matched in "''${matches[@]}"; do
                  if [[ ! -f $matched ]]; then
                    echo "${ciPath}: hashFiles(...) pattern $pattern matched non-file $matched" >&2
                    exit 1
                  fi
                done
              done
            )

            runner_temp="$(mktemp -d)"
            fake_bin="$(mktemp -d)"
            trap 'rm -rf -- "$runner_temp" "$fake_bin"' EXIT
            export RUNNER_TEMP="$runner_temp"
            export GITHUB_OUTPUT="$runner_temp/github-output"
            : > "$GITHUB_OUTPUT"

            if ${lib.getExe export} --group unknown 2>/dev/null; then
              exit 1
            fi
            if ${lib.getExe export} 2>/dev/null; then
              exit 1
            fi
            if ${lib.getExe export} --group checks --target-dir "$RUNNER_TEMP/nix-cache-checks" 2>/dev/null; then
              exit 1
            fi
            if ${lib.getExe export} --group checks --output-key save_checks 2>/dev/null; then
              exit 1
            fi
            if ${lib.getExe export} --group checks --group checks 2>/dev/null; then
              exit 1
            fi
            if ${lib.getExe export} --group checks --from-substituter https://cache.example/cache/main 2>/dev/null; then
              exit 1
            fi
            if ${lib.getExe export} --group checks --substitute --substitute 2>/dev/null; then
              exit 1
            fi

            skip_out="$(${lib.getExe sampleExport} --group missing)"
            [[ $skip_out == *"skipping missing"* ]]
            [[ ! -s $GITHUB_OUTPUT ]]
            [[ ! -e $RUNNER_TEMP/nix-cache-missing ]]

            cat > "$fake_bin/nix" <<'NIX'
            #!${lib.getExe pkgs.bash}
            set -euo pipefail
            case "''${1:-}" in
              build)
                shift
                if [[ ''${1:-} != --no-link || ''${2:-} != --max-jobs || ''${3:-} != 0 ]]; then
                  exit 1
                fi
                shift 3
                if [[ ''${FAKE_NIX_SUB_FAIL:-0} == 1 ]]; then
                  exit 1
                fi
                printf '%s\n' "$*" > "$FAKE_NIX_LOG"
                exit 0
                ;;
              copy)
                shift
                if [[ ''${1:-} == --no-check-sigs && ''${2:-} == --to ]]; then
                  url="$3"
                  shift 3
                  target_path="''${url#file://}"
                  target_path="''${target_path%%\?*}"
                  mkdir -p "$target_path"
                  if [[ ''${FAKE_NIX_OMIT_INFO:-0} != 1 ]]; then
                    printf 'StoreDir: /nix/store\n' > "$target_path/nix-cache-info"
                  fi
                  if [[ ''${FAKE_NIX_OMIT_NARINFO:-0} != 1 ]]; then
                    for store_path in "$@"; do
                      base="''${store_path#/nix/store/}"
                      hash="''${base%%-*}"
                      printf 'StorePath: %s\n' "$store_path" > "$target_path/$hash.narinfo"
                    done
                  fi
                  exit 0
                fi
                exit 1
                ;;
              *)
                exit 1
                ;;
            esac
            NIX
            chmod 0700 "$fake_bin/nix"

            export PATH="$fake_bin:$PATH"
            export FAKE_NIX_LOG="$runner_temp/nix.log"
            sample_base="${pkgs.coreutils.outPath}"
            sample_base="''${sample_base#/nix/store/}"
            sample_hash="''${sample_base%%-*}"

            ${lib.getExe sampleExport} --group sample
            [[ "$(cat "$GITHUB_OUTPUT")" == "save_sample=true" ]]
            [[ -f $RUNNER_TEMP/nix-cache-sample/nix-cache-info ]]
            [[ -f $RUNNER_TEMP/nix-cache-sample/$sample_hash.narinfo ]]
            shopt -s nullglob
            leftovers=("$RUNNER_TEMP"/.nix-cache-stage.*)
            (( ''${#leftovers[@]} == 0 ))

            : > "$GITHUB_OUTPUT"
            rm -f -- "$FAKE_NIX_LOG"
            if ${lib.getExe sampleExport} --group local-only --substitute 2>/dev/null; then
              exit 1
            fi
            [[ ! -e $FAKE_NIX_LOG ]]
            [[ ! -s $GITHUB_OUTPUT ]]

            : > "$GITHUB_OUTPUT"
            rm -f -- "$FAKE_NIX_LOG"
            ${lib.getExe sampleExport} --group local-only
            [[ "$(cat "$GITHUB_OUTPUT")" == "save_local_only=true" ]]
            [[ -f $RUNNER_TEMP/nix-cache-local-only/nix-cache-info ]]

            : > "$GITHUB_OUTPUT"
            rm -f -- "$FAKE_NIX_LOG"
            ${lib.getExe sampleExport} --group sample --substitute
            [[ ! -e $FAKE_NIX_LOG ]]
            [[ "$(cat "$GITHUB_OUTPUT")" == "save_sample=true" ]]

            : > "$GITHUB_OUTPUT"
            rm -f -- "$FAKE_NIX_LOG"
            warn_out="$(FAKE_NIX_SUB_FAIL=1 ${lib.getExe sampleExport} --group partial --substitute)"
            [[ $warn_out == ::warning::* ]]
            [[ ! -s $GITHUB_OUTPUT ]]

            : > "$GITHUB_OUTPUT"
            rm -f -- "$FAKE_NIX_LOG"
            if ${lib.getExe sampleExport} --group partial --substitute 2>/dev/null; then
              exit 1
            fi
            [[ "$(cat "$FAKE_NIX_LOG")" == "/nix/store/00000000000000000000000000000000-lune-ci-cache-missing" ]]
            [[ ! -s $GITHUB_OUTPUT ]]

            rm -rf -- "$RUNNER_TEMP/nix-cache-sample"
            : > "$GITHUB_OUTPUT"
            if FAKE_NIX_OMIT_INFO=1 ${lib.getExe sampleExport} --group sample 2>/dev/null; then
              exit 1
            fi
            [[ ! -e $RUNNER_TEMP/nix-cache-sample ]]
            leftovers=("$RUNNER_TEMP"/.nix-cache-stage.*)
            (( ''${#leftovers[@]} == 0 ))

            : > "$GITHUB_OUTPUT"
            if FAKE_NIX_OMIT_NARINFO=1 ${lib.getExe sampleExport} --group sample 2>/dev/null; then
              exit 1
            fi
            [[ ! -e $RUNNER_TEMP/nix-cache-sample ]]
            leftovers=("$RUNNER_TEMP"/.nix-cache-stage.*)
            (( ''${#leftovers[@]} == 0 ))
            EOF
            touch "$out"
          ''
      );
in
{
  inherit
    groups
    export
    check
    ;
}
