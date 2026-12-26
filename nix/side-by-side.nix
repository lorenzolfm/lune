''
  logs="$(mktemp --directory)"
  names=()
  pids=()

  stop_the_rest() {
    local pid
    for pid in "''${pids[@]}"; do
      kill -- "-$pid" 2>/dev/null || true
    done
    rm -rf -- "$logs"
  }
  trap stop_the_rest EXIT

  start() {
    local name="$1" index="''${#names[@]}"
    local log="$logs/$index"
    shift
    set -o monitor
    (
      set +o errexit +o monitor
      SECONDS=0
      (
        set -o errexit
        "$@"
      )
      status=$?
      echo "$SECONDS" >"$log.seconds"
      exit "$status"
    ) </dev/null >"$log" 2>&1 &
    pids[index]="$!"
    set +o monitor
    names[index]="$name"
  }

  finish() {
    local failed=() titles=() index status seconds
    if (( ''${#pids[@]} == 0 )); then
      echo "nothing was started, so nothing was checked" >&2
      return 1
    fi
    for index in "''${!pids[@]}"; do
      status=0
      wait "''${pids[index]}" || status=$?
      unset "pids[$index]"
      seconds="?"
      if [[ -s $logs/$index.seconds ]]; then
        seconds="$(<"$logs/$index.seconds")"
      fi
      if (( status == 0 )); then
        echo "''${names[index]} passed in ''${seconds}s" >&2
      else
        failed+=("$index")
        titles[index]="''${names[index]} failed with exit code $status in ''${seconds}s"
      fi
    done
    if (( ''${#failed[@]} == 0 )); then
      return 0
    fi
    for index in "''${failed[@]}"; do
      printf '\n%s:\n' "''${titles[index]}" >&2
      cat -- "$logs/$index" >&2
    done
    printf '\nfailed:' >&2
    for index in "''${failed[@]}"; do
      printf ' %s' "''${names[index]}" >&2
    done
    printf '\n' >&2
    return 1
  }
''
