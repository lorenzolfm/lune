import { lstatSync, realpathSync } from "node:fs";
import { basename, dirname, isAbsolute, join, resolve, sep } from "node:path";

const WORKTREE_ROOTS: readonly string[] = ["LUNE_WORKTREE_ROOTS"];
const TOKENS_MAX = 4096;
const SEGMENTS_MAX = 256;
const NESTING_MAX = 8;

type BlockDecision = {
  readonly block: true;
  readonly reason: string;
};

type ToolCallEvent = {
  readonly toolName?: unknown;
  readonly input?: Readonly<Record<string, unknown>> | undefined;
};

type PiExtensionApi = {
  on(
    event: "tool_call",
    handler: (event: ToolCallEvent) => Promise<BlockDecision | undefined>,
  ): void;
};

type ShellToken =
  | { readonly kind: "word"; readonly value: string }
  | { readonly kind: "sep"; readonly value: string }
  | { readonly kind: "redir"; readonly value: string }
  | { readonly kind: "redir_dup"; readonly value: string };

type TokenizeResult =
  | { readonly ok: true; readonly tokens: readonly ShellToken[]; readonly nested: readonly string[] }
  | { readonly ok: false; readonly error: string };

const TRANSPARENT_WRAPPERS = new Set<string>([
  "builtin",
  "command",
  "env",
  "exec",
  "nice",
  "nohup",
  "sudo",
  "time",
  "timeout",
]);

const GIT_READONLY_SUBCOMMANDS = new Set<string>([
  "annotate",
  "blame",
  "cat-file",
  "check-attr",
  "check-ignore",
  "check-ref-format",
  "count-objects",
  "describe",
  "diff",
  "diff-files",
  "diff-index",
  "diff-tree",
  "for-each-ref",
  "grep",
  "help",
  "log",
  "ls-files",
  "ls-remote",
  "ls-tree",
  "merge-base",
  "name-rev",
  "rev-list",
  "rev-parse",
  "shortlog",
  "show",
  "show-ref",
  "status",
  "verify-commit",
  "verify-tag",
  "version",
]);

const GIT_GLOBAL_VALUE_FLAGS = new Set<string>([
  "-C",
  "-c",
  "--attr-source",
  "--config-env",
  "--git-dir",
  "--list-cmds",
  "--namespace",
  "--super-prefix",
  "--work-tree",
]);

const GIT_DANGEROUS_CONFIG_PREFIXES: readonly string[] = [
  "alias.",
  "core.editor",
  "core.fsmonitor",
  "core.hookspath",
  "core.pager",
  "core.sshcommand",
  "credential.",
  "diff.external",
  "pager.",
];

const GH_READONLY_SUBCOMMANDS: Readonly<Record<string, ReadonlySet<string>>> = {
  auth: new Set(["status"]),
  gist: new Set(["list", "view"]),
  issue: new Set(["list", "status", "view"]),
  label: new Set(["list"]),
  pr: new Set(["checks", "diff", "list", "status", "view"]),
  release: new Set(["list", "view"]),
  repo: new Set(["list", "view"]),
  run: new Set(["list", "view", "watch"]),
  search: new Set(["code", "commits", "issues", "prs", "repos"]),
  workflow: new Set(["list", "view"]),
};

const FILE_MUTATING_COMMANDS = new Set<string>([
  "chgrp",
  "chmod",
  "chown",
  "cp",
  "dd",
  "install",
  "ln",
  "mkdir",
  "mv",
  "patch",
  "rm",
  "rmdir",
  "shred",
  "tee",
  "touch",
  "truncate",
]);

function canonicalRoots(): string[] {
  const roots = new Set<string>();
  for (const raw of WORKTREE_ROOTS) {
    if (raw.length === 0) continue;
    const abs = resolve(raw);
    roots.add(abs);
    try {
      roots.add(realpathSync(abs));
    } catch {
      continue;
    }
  }
  return [...roots];
}

function resolveWithExistingAncestor(targetPath: string, cwd: string): string {
  const abs = isAbsolute(targetPath) ? resolve(targetPath) : resolve(cwd, targetPath);
  const trailing: string[] = [];
  let cursor = abs;
  for (let i = 0; i < 256; i += 1) {
    try {
      lstatSync(cursor);
      const real = realpathSync(cursor);
      return trailing.length === 0 ? real : join(real, ...trailing.reverse());
    } catch {
      const parent = dirname(cursor);
      if (parent === cursor) {
        return abs;
      }
      trailing.push(basename(cursor));
      cursor = parent;
    }
  }
  return abs;
}

function isInsideWorktree(targetPath: string, cwd: string, roots: readonly string[]): boolean {
  if (targetPath.length === 0) {
    return true;
  }
  const abs = isAbsolute(targetPath) ? resolve(targetPath) : resolve(cwd, targetPath);
  const real = resolveWithExistingAncestor(targetPath, cwd);
  for (const root of roots) {
    if (
      abs === root ||
      abs.startsWith(root + sep) ||
      real === root ||
      real.startsWith(root + sep)
    ) {
      return true;
    }
  }
  return false;
}

function isDangerousGitConfig(spec: string): boolean {
  const eq = spec.indexOf("=");
  const key = (eq >= 0 ? spec.slice(0, eq) : spec).trim().toLowerCase();
  if (key.length === 0) return true;
  return GIT_DANGEROUS_CONFIG_PREFIXES.some((prefix) =>
    prefix.endsWith(".") ? key.startsWith(prefix) : key === prefix,
  );
}

function checkGitArgs(args: readonly string[]): string | undefined {
  let i = 0;
  while (i < args.length) {
    const arg = args[i];
    if (arg === undefined) break;
    if (arg === "--") {
      i += 1;
      break;
    }
    if (arg === "-v" || arg === "--version" || arg === "-h" || arg === "--help") {
      return undefined;
    }
    if (GIT_GLOBAL_VALUE_FLAGS.has(arg)) {
      const next = args[i + 1];
      if (next === undefined) {
        return "review-only step: malformed git command";
      }
      if (arg === "-c" && isDangerousGitConfig(next)) {
        return `review-only step: git -c ${next} is not allowed`;
      }
      i += 2;
      continue;
    }
    if (arg.startsWith("-c") && arg.length > 2) {
      if (isDangerousGitConfig(arg.slice(2))) {
        return `review-only step: git ${arg} is not allowed`;
      }
      i += 1;
      continue;
    }
    if (arg.startsWith("-C") && arg.length > 2) {
      i += 1;
      continue;
    }
    if (arg.startsWith("-")) {
      i += 1;
      continue;
    }
    break;
  }
  const subcommand = args[i];
  if (subcommand === undefined) {
    return undefined;
  }
  const rest = args.slice(i + 1);

  if (GIT_READONLY_SUBCOMMANDS.has(subcommand)) {
    for (const token of rest) {
      if (token === "--output" || token.startsWith("--output=")) {
        return `review-only step: git ${subcommand} --output is not allowed`;
      }
    }
    return undefined;
  }

  if (subcommand === "branch") {
    const forbidden = new Set<string>([
      "-d",
      "-D",
      "--delete",
      "-m",
      "-M",
      "--move",
      "-c",
      "-C",
      "--copy",
      "-f",
      "--force",
      "-u",
      "--set-upstream-to",
      "--unset-upstream",
      "--edit-description",
      "--create-reflog",
      "-t",
      "--track",
      "--no-track",
    ]);
    let hasListFlag = false;
    let positional = 0;
    for (let j = 0; j < rest.length; j += 1) {
      const token = rest[j];
      if (token === undefined) break;
      if (forbidden.has(token) || token.startsWith("--set-upstream-to=")) {
        return `review-only step: git branch ${token} is not allowed`;
      }
      if (
        token === "-l" ||
        token === "--list" ||
        token === "-a" ||
        token === "--all" ||
        token === "-r" ||
        token === "--remotes" ||
        token === "-v" ||
        token === "-vv" ||
        token === "--verbose" ||
        token === "--show-current" ||
        token === "--contains" ||
        token === "--no-contains" ||
        token === "--merged" ||
        token === "--no-merged" ||
        token === "--points-at" ||
        token === "--format" ||
        token === "--sort" ||
        token.startsWith("--contains=") ||
        token.startsWith("--no-contains=") ||
        token.startsWith("--merged=") ||
        token.startsWith("--no-merged=") ||
        token.startsWith("--points-at=") ||
        token.startsWith("--format=") ||
        token.startsWith("--sort=")
      ) {
        hasListFlag = true;
        if (
          token === "--contains" ||
          token === "--no-contains" ||
          token === "--merged" ||
          token === "--no-merged" ||
          token === "--points-at" ||
          token === "--format" ||
          token === "--sort"
        ) {
          j += 1;
        }
        continue;
      }
      if (!token.startsWith("-")) {
        positional += 1;
      }
    }
    if (positional > 0 && !hasListFlag) {
      return "review-only step: creating a git branch is not allowed";
    }
    return undefined;
  }

  if (subcommand === "tag") {
    if (rest.length === 0) return undefined;
    const ok = rest.every(
      (token) =>
        token === "-l" ||
        token === "--list" ||
        token === "-v" ||
        token === "--verify" ||
        token.startsWith("--sort=") ||
        token.startsWith("--format=") ||
        token === "--contains" ||
        token === "--points-at" ||
        !token.startsWith("-"),
    );
    const hasReadFlag = rest.some(
      (token) =>
        token === "-l" ||
        token === "--list" ||
        token === "-v" ||
        token === "--verify" ||
        token === "--contains" ||
        token === "--points-at",
    );
    if (ok && hasReadFlag) return undefined;
    return "review-only step: modifying git tags is not allowed";
  }

  if (subcommand === "remote") {
    const first = rest[0];
    if (
      first === undefined ||
      first === "-v" ||
      first === "--verbose" ||
      first === "show" ||
      first === "get-url"
    ) {
      return undefined;
    }
    return `review-only step: git remote ${first} is not allowed`;
  }

  if (subcommand === "config") {
    const hasRead = rest.some(
      (token) =>
        token === "--get" ||
        token === "--get-all" ||
        token === "--get-regexp" ||
        token === "--get-urlmatch" ||
        token === "--list" ||
        token === "-l",
    );
    const hasWrite = rest.some(
      (token) =>
        token === "--unset" ||
        token === "--unset-all" ||
        token === "--add" ||
        token === "--replace-all" ||
        token === "--rename-section" ||
        token === "--remove-section" ||
        token === "-e" ||
        token === "--edit" ||
        token === "-f" ||
        token === "--file",
    );
    if (hasRead && !hasWrite) return undefined;
    return "review-only step: modifying git config is not allowed";
  }

  if (subcommand === "stash") {
    if (rest[0] === "list" || rest[0] === "show") return undefined;
    return "review-only step: modifying git stash is not allowed";
  }

  if (subcommand === "worktree") {
    if (rest[0] === "list") return undefined;
    return "review-only step: modifying git worktrees is not allowed";
  }

  if (subcommand === "reflog") {
    if (rest.length === 0 || rest[0] === "show" || rest[0] === "exists") return undefined;
    return "review-only step: modifying git reflog is not allowed";
  }

  if (subcommand === "submodule") {
    if (rest.length === 0 || rest[0] === "status" || rest[0] === "summary") return undefined;
    return "review-only step: modifying git submodules is not allowed";
  }

  if (subcommand === "hash-object") {
    if (rest.some((token) => token === "-w" || token === "--literally")) {
      return "review-only step: git hash-object -w is not allowed";
    }
    return undefined;
  }

  return `review-only step: git ${subcommand} is not allowed`;
}

function checkGhApiArgs(args: readonly string[]): string | undefined {
  for (let i = 0; i < args.length; i += 1) {
    const token = args[i];
    if (token === undefined) break;
    if (token === "--") {
      for (let j = i + 1; j < args.length; j += 1) {
        if (args[j]?.toLowerCase() === "graphql") {
          return "review-only step: gh api graphql is not allowed";
        }
      }
      break;
    }
    if (token.toLowerCase() === "graphql") {
      return "review-only step: gh api graphql is not allowed";
    }
    if (token === "-X" || token === "--method") {
      const next = args[i + 1] ?? "";
      const method = next.toUpperCase();
      if (method !== "GET" && method !== "HEAD") {
        return `review-only step: gh api --method ${next} is not allowed`;
      }
      i += 1;
      continue;
    }
    if (token.startsWith("--method=")) {
      const method = token.slice("--method=".length).toUpperCase();
      if (method !== "GET" && method !== "HEAD") {
        return `review-only step: gh api ${token} is not allowed`;
      }
      continue;
    }
    if (token.startsWith("-X") && token.length > 2) {
      const raw = token.startsWith("-X=") ? token.slice(3) : token.slice(2);
      const method = raw.toUpperCase();
      if (method !== "GET" && method !== "HEAD") {
        return `review-only step: gh api ${token} is not allowed`;
      }
      continue;
    }
    if (
      token === "-f" ||
      token === "-F" ||
      token === "--field" ||
      token === "--raw-field" ||
      token === "--input" ||
      token.startsWith("-f=") ||
      token.startsWith("-F=") ||
      token.startsWith("--field=") ||
      token.startsWith("--raw-field=") ||
      token.startsWith("--input=") ||
      (token.startsWith("-f") && token.length > 2) ||
      (token.startsWith("-F") && token.length > 2)
    ) {
      return `review-only step: gh api ${token} sends a mutating request and is not allowed`;
    }
  }
  return undefined;
}

function checkGhArgs(args: readonly string[]): string | undefined {
  const first = args[0];
  if (first === undefined) return undefined;
  if (
    first === "-h" ||
    first === "--help" ||
    first === "-v" ||
    first === "--version" ||
    first === "help" ||
    first === "version" ||
    first === "status"
  ) {
    return undefined;
  }
  if (first === "api") {
    return checkGhApiArgs(args.slice(1));
  }
  const allowed = GH_READONLY_SUBCOMMANDS[first];
  const sub = args[1];
  if (sub === "-h" || sub === "--help") {
    return undefined;
  }
  if (allowed !== undefined && sub !== undefined && allowed.has(sub)) {
    return undefined;
  }
  return `review-only step: gh ${first}${sub !== undefined ? ` ${sub}` : ""} is not allowed`;
}

function findMatchingParen(source: string, start: number): number {
  let depth = 1;
  let quote: "'" | '"' | null = null;
  for (let i = start; i < source.length; i += 1) {
    const ch = source[i];
    if (quote === "'") {
      if (ch === "'") quote = null;
      continue;
    }
    if (quote === '"') {
      if (ch === "\\") {
        i += 1;
      } else if (ch === '"') {
        quote = null;
      }
      continue;
    }
    if (ch === "\\") {
      i += 1;
      continue;
    }
    if (ch === "'" || ch === '"') {
      quote = ch;
      continue;
    }
    if (ch === "(") {
      depth += 1;
    } else if (ch === ")") {
      depth -= 1;
      if (depth === 0) return i;
    }
  }
  return -1;
}

function tokenizeShell(command: string, depth: number): TokenizeResult {
  if (depth > NESTING_MAX) {
    return { ok: false, error: "review-only step: shell command nesting exceeds limit" };
  }
  const tokens: ShellToken[] = [];
  const nested: string[] = [];
  let current = "";
  let inWord = false;
  let quote: "'" | '"' | null = null;

  const pushWord = (): void => {
    if (inWord) {
      tokens.push({ kind: "word", value: current });
      current = "";
      inWord = false;
    }
  };

  for (let i = 0; i < command.length; i += 1) {
    if (tokens.length >= TOKENS_MAX) {
      return { ok: false, error: "review-only step: shell command exceeds token limit" };
    }
    const ch = command[i];
    if (ch === undefined) break;
    if (quote === "'") {
      if (ch === "'") {
        quote = null;
      } else {
        current += ch;
      }
      continue;
    }
    if (quote === '"') {
      const next = command[i + 1];
      if (ch === "\\" && next !== undefined) {
        current += next;
        i += 1;
        continue;
      }
      if (ch === '"') {
        quote = null;
        continue;
      }
      if (ch === "$" && next === "(") {
        const end = findMatchingParen(command, i + 2);
        if (end < 0) return { ok: false, error: "review-only step: unclosed command substitution" };
        nested.push(command.slice(i + 2, end));
        current += "$(...)";
        i = end;
        continue;
      }
      if (ch === "`") {
        const end = command.indexOf("`", i + 1);
        if (end < 0) return { ok: false, error: "review-only step: unclosed backtick command" };
        nested.push(command.slice(i + 1, end));
        current += "`...`";
        i = end;
        continue;
      }
      current += ch;
      continue;
    }

    if (ch === "\\") {
      const next = command[i + 1];
      if (next !== undefined) {
        current += next;
        inWord = true;
        i += 1;
      }
      continue;
    }
    if (ch === "'" || ch === '"') {
      quote = ch;
      inWord = true;
      continue;
    }
    if (ch === "#") {
      if (!inWord) {
        while (i < command.length && command[i] !== "\n") {
          i += 1;
        }
        tokens.push({ kind: "sep", value: "\n" });
        continue;
      }
      current += ch;
      continue;
    }
    if (ch === "$" && command[i + 1] === "(") {
      const end = findMatchingParen(command, i + 2);
      if (end < 0) return { ok: false, error: "review-only step: unclosed command substitution" };
      nested.push(command.slice(i + 2, end));
      current += "$(...)";
      inWord = true;
      i = end;
      continue;
    }
    if ((ch === "<" || ch === ">") && command[i + 1] === "(") {
      const end = findMatchingParen(command, i + 2);
      if (end < 0) return { ok: false, error: "review-only step: unclosed process substitution" };
      nested.push(command.slice(i + 2, end));
      current += `${ch}(...)`;
      inWord = true;
      i = end;
      continue;
    }
    if (ch === "`") {
      const end = command.indexOf("`", i + 1);
      if (end < 0) return { ok: false, error: "review-only step: unclosed backtick command" };
      nested.push(command.slice(i + 1, end));
      current += "`...`";
      inWord = true;
      i = end;
      continue;
    }
    if (ch === " " || ch === "\t" || ch === "\r") {
      pushWord();
      continue;
    }
    if (ch === "\n" || ch === ";") {
      pushWord();
      tokens.push({ kind: "sep", value: ch });
      continue;
    }
    if (ch === "(" || ch === ")") {
      pushWord();
      tokens.push({ kind: "sep", value: ch });
      continue;
    }
    if (ch === "&" || ch === "|") {
      const next = command[i + 1];
      if (ch === "&" && next === ">") {
        pushWord();
        const op = command[i + 2] === ">" ? "&>>" : "&>";
        tokens.push({ kind: "redir", value: op });
        i += op.length - 1;
        continue;
      }
      pushWord();
      if (next === ch) {
        tokens.push({ kind: "sep", value: ch + next });
        i += 1;
      } else {
        tokens.push({ kind: "sep", value: ch });
      }
      continue;
    }
    if (ch === ">") {
      const isFdPrefix = inWord && /^\d+$/.test(current);
      if (isFdPrefix) {
        current = "";
        inWord = false;
      } else {
        pushWord();
      }
      const next = command[i + 1];
      if (next === "&") {
        tokens.push({ kind: "redir_dup", value: ">&" });
        i += 1;
      } else if (next === ">" || next === "|") {
        tokens.push({ kind: "redir", value: ch + next });
        i += 1;
      } else {
        tokens.push({ kind: "redir", value: ">" });
      }
      continue;
    }
    current += ch;
    inWord = true;
  }

  if (quote !== null) {
    return { ok: false, error: "review-only step: unclosed quote in shell command" };
  }
  pushWord();
  return { ok: true, tokens, nested };
}

function unwrapSegment(words: readonly string[]): string[] {
  let i = 0;
  while (i < words.length) {
    const word = words[i];
    if (word === undefined) break;
    if (/^[A-Za-z_][A-Za-z0-9_]*=/.test(word)) {
      i += 1;
      continue;
    }
    const base = basename(word);
    if (!TRANSPARENT_WRAPPERS.has(base)) {
      break;
    }
    i += 1;
    if (base === "env") {
      while (i < words.length) {
        const w = words[i];
        if (w === undefined) break;
        if (w === "--") {
          i += 1;
          break;
        }
        if (w === "-u" || w === "-C" || w === "--chdir" || w === "--unset") {
          i += 2;
          continue;
        }
        if (w.startsWith("-") || /^[A-Za-z_][A-Za-z0-9_]*=/.test(w)) {
          i += 1;
          continue;
        }
        break;
      }
    } else if (base === "timeout") {
      while (i < words.length) {
        const w = words[i];
        if (w === undefined || !w.startsWith("-")) break;
        if (w === "-k" || w === "-s" || w === "--kill-after" || w === "--signal") {
          i += 2;
        } else {
          i += 1;
        }
      }
      if (i < words.length) i += 1;
    } else if (base === "nice") {
      while (i < words.length) {
        const w = words[i];
        if (w === undefined || !w.startsWith("-")) break;
        if (w === "-n" || w === "--adjustment") {
          i += 2;
        } else {
          i += 1;
        }
      }
    } else if (base === "sudo") {
      while (i < words.length) {
        const w = words[i];
        if (w === undefined || !w.startsWith("-")) break;
        if (w === "-u" || w === "-g" || w === "-C") {
          i += 2;
        } else {
          i += 1;
        }
      }
    } else if (base === "command") {
      while (i < words.length) {
        const w = words[i];
        if (w === undefined || !w.startsWith("-")) break;
        i += 1;
      }
    }
  }
  return words.slice(i);
}

function checkWorktreeMutation(
  cmd: string,
  args: readonly string[],
  cwd: string,
  roots: readonly string[],
): string | undefined {
  if (cmd === "sed" || cmd === "perl" || cmd === "ruby") {
    const inPlace = args.some(
      (arg) =>
        arg === "-i" ||
        arg === "--in-place" ||
        arg.startsWith("-i") ||
        arg.startsWith("--in-place="),
    );
    if (inPlace) {
      return `review-only step: ${cmd} in-place edit is not allowed`;
    }
    return undefined;
  }

  if (cmd === "dd") {
    for (const arg of args) {
      if (arg.startsWith("of=")) {
        const target = arg.slice(3);
        if (target !== "/dev/null" && isInsideWorktree(target, cwd, roots)) {
          return "review-only step: writing inside the worktree via dd is not allowed";
        }
      }
    }
    return undefined;
  }

  if (cmd === "tee") {
    const targets = args.filter((arg) => !arg.startsWith("-"));
    for (const target of targets) {
      if (target !== "/dev/null" && isInsideWorktree(target, cwd, roots)) {
        return `review-only step: writing ${target} inside the worktree is not allowed`;
      }
    }
    return undefined;
  }

  if (FILE_MUTATING_COMMANDS.has(cmd)) {
    const paths = args.filter((arg) => arg !== "--" && !arg.startsWith("-"));
    if (paths.length === 0) {
      return `review-only step: ${cmd} is not allowed in the worktree`;
    }
    for (const target of paths) {
      if (isInsideWorktree(target, cwd, roots)) {
        return `review-only step: ${cmd} targeting the worktree (${target}) is not allowed`;
      }
    }
  }
  return undefined;
}

function checkShellCommand(
  command: string,
  cwd: string,
  roots: readonly string[],
  depth = 0,
): string | undefined {
  if (command.trim().length === 0) {
    return "review-only step: empty shell command";
  }
  const parsed = tokenizeShell(command, depth);
  if (!parsed.ok) return parsed.error;

  for (const sub of parsed.nested) {
    const nestedErr = checkShellCommand(sub, cwd, roots, depth + 1);
    if (nestedErr !== undefined) return nestedErr;
  }

  const segments: string[][] = [];
  let current: string[] = [];
  for (let i = 0; i < parsed.tokens.length; i += 1) {
    const tok = parsed.tokens[i];
    if (tok === undefined) break;
    if (tok.kind === "sep") {
      if (current.length > 0) {
        segments.push(current);
        current = [];
        if (segments.length >= SEGMENTS_MAX) {
          return "review-only step: shell command has too many segments";
        }
      }
      continue;
    }
    if (tok.kind === "redir") {
      const next = parsed.tokens[i + 1];
      if (next === undefined || next.kind !== "word") {
        return "review-only step: ambiguous output redirection is not allowed";
      }
      const target = next.value;
      if (target !== "/dev/null" && isInsideWorktree(target, cwd, roots)) {
        return `review-only step: output redirection into the worktree (${target}) is not allowed`;
      }
      i += 1;
      continue;
    }
    if (tok.kind === "redir_dup") {
      i += 1;
      continue;
    }
    current.push(tok.value);
  }
  if (current.length > 0) {
    segments.push(current);
  }

  for (const rawSegment of segments) {
    const words = unwrapSegment(rawSegment);
    const first = words[0];
    if (first === undefined) continue;
    const cmd = basename(first);
    const args = words.slice(1);

    if (cmd === "cd") {
      continue;
    }
    if (cmd === "git") {
      const err = checkGitArgs(args);
      if (err !== undefined) return err;
      continue;
    }
    if (cmd === "gh") {
      const err = checkGhArgs(args);
      if (err !== undefined) return err;
      continue;
    }
    if (cmd === "sh" || cmd === "bash" || cmd === "dash" || cmd === "zsh") {
      const cIdx = args.findIndex((a) => a === "-c" || a === "-lc" || a === "-ec");
      const subCmd = cIdx >= 0 ? args[cIdx + 1] : undefined;
      if (subCmd !== undefined) {
        const subErr = checkShellCommand(subCmd, cwd, roots, depth + 1);
        if (subErr !== undefined) return subErr;
      }
      continue;
    }
    const mutErr = checkWorktreeMutation(cmd, args, cwd, roots);
    if (mutErr !== undefined) return mutErr;
  }
  return undefined;
}

export function checkToolCall(
  event: ToolCallEvent | null | undefined,
  cwd: string = process.cwd(),
): BlockDecision | undefined {
  const roots = canonicalRoots();
  if (event === null || event === undefined || typeof event.toolName !== "string") {
    return { block: true, reason: "review-only step: unrecognized tool call" };
  }
  if (event.toolName === "edit") {
    return { block: true, reason: "review-only step: editing files is not allowed" };
  }
  if (event.toolName === "write") {
    const targetPath = event.input?.["path"];
    if (typeof targetPath !== "string" || targetPath.trim().length === 0) {
      return { block: true, reason: "review-only step: write path is missing" };
    }
    if (isInsideWorktree(targetPath, cwd, roots)) {
      return {
        block: true,
        reason: `review-only step: writing inside the worktree (${targetPath}) is not allowed`,
      };
    }
    return undefined;
  }
  if (event.toolName === "bash") {
    const command = event.input?.["command"];
    if (typeof command !== "string") {
      return { block: true, reason: "review-only step: bash command is missing" };
    }
    const reason = checkShellCommand(command, cwd, roots);
    if (reason !== undefined) {
      return { block: true, reason };
    }
    return undefined;
  }
  return undefined;
}

export default function reviewOnlyGuard(pi: PiExtensionApi): void {
  pi.on("tool_call", async (event) => checkToolCall(event));
}
