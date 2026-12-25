{ pkgs }:
let
  checker = pkgs.writeText "lune-site.mjs" ''
    import fs from "node:fs";
    import path from "node:path";

    function fail(message) {
      throw new Error("lune-site: " + message);
    }

    function checkSource(siteDir, source) {
      if (typeof source !== "string" || source.trim() === "") {
        fail("invalid Dockerfile COPY source");
      }
      const target = path.resolve(siteDir, source.replace(/^\/+/, ""));
      if (target !== siteDir && !target.startsWith(siteDir + path.sep)) {
        fail("Dockerfile COPY escapes site directory: " + source);
      }
      const stat = fs.statSync(target, { throwIfNoEntry: false });
      if (!stat || !(stat.isDirectory() || stat.isFile())) {
        fail("missing Dockerfile COPY source: " + source);
      }
      const real = fs.realpathSync(target);
      if (real !== siteDir && !real.startsWith(siteDir + path.sep)) {
        fail("Dockerfile COPY outside site directory: " + source);
      }
      return path.relative(siteDir, target);
    }

    function verifyDockerfile(siteDir, dockerfileSource, required) {
      const rawLines = dockerfileSource.split(/\r?\n/);
      const logicalLines = [];
      let current = "";
      for (const rawLine of rawLines) {
        const trimmed = rawLine.trim();
        if (trimmed.startsWith("#")) continue;
        if (trimmed.length === 0) {
          if (current.length > 0) {
            logicalLines.push(current);
            current = "";
          }
          continue;
        }
        if (trimmed.endsWith("\\")) {
          current += trimmed.slice(0, -1) + " ";
        } else {
          current += trimmed;
          logicalLines.push(current);
          current = "";
        }
      }
      if (current.length > 0) {
        logicalLines.push(current);
      }

      const hasFrom = logicalLines.some((line) => /^FROM\s+\S+/i.test(line));
      if (!hasFrom) {
        fail("Dockerfile must contain a FROM instruction");
      }

      const missing = new Set(required);
      for (const line of logicalLines) {
        const copyMatch = /^COPY\s+(.+)$/i.exec(line);
        if (!copyMatch) {
          continue;
        }
        let rest = copyMatch[1].trim();
        let hasFromFlag = false;

        while (rest.startsWith("--")) {
          const spaceIdx = rest.search(/\s/);
          if (spaceIdx === -1) {
            fail("Dockerfile COPY instruction missing arguments: " + line);
          }
          const flag = rest.slice(0, spaceIdx);
          if (flag.startsWith("--from=")) {
            hasFromFlag = true;
          }
          rest = rest.slice(spaceIdx).trim();
        }

        if (hasFromFlag) {
          continue;
        }

        let args;
        if (rest.startsWith("[")) {
          args = JSON.parse(rest);
          if (!Array.isArray(args)) {
            fail("Dockerfile COPY JSON form must be an array: " + line);
          }
        } else {
          args = rest.split(/\s+/).filter(Boolean);
        }

        if (args.length < 2) {
          fail("Dockerfile COPY requires at least source and destination: " + line);
        }

        const sources = args.slice(0, -1);
        for (const src of sources) {
          const source = checkSource(siteDir, src);
          if (source === "") {
            missing.clear();
          } else {
            missing.delete(source);
          }
        }
      }

      if (missing.size > 0) {
        fail("Dockerfile does not copy: " + [...missing].join(", "));
      }
    }

    const siteDir = process.cwd();
    verifyDockerfile(siteDir, fs.readFileSync("Dockerfile", "utf8"), process.argv.slice(2));
  '';
in
pkgs.writeShellApplication {
  name = "lune-site";
  runtimeInputs = [
    pkgs.nodejs
    pkgs.coreutils
  ];
  text = ''
    if (( $# != 1 )); then
      echo "usage: lune-site <site-dir>" >&2
      exit 2
    fi
    site_dir="$1"
    if [[ ! -d $site_dir ]]; then
      echo "lune-site: $site_dir is not a directory" >&2
      exit 2
    fi
    cd -- "$site_dir"
    root="$(mktemp -d)"
    trap 'rm -rf "$root"' EXIT
    files=(index.html styles.css app.js share.png assets)
    node --check app.js
    node ${checker} "''${files[@]}"
    cp --recursive --no-preserve=mode -- "''${files[@]}" "$root/"
    timeout 30s node ${../site/validate.js} "$root"
  '';
}
