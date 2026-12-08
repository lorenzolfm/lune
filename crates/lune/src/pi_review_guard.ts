import { lstatSync, readlinkSync, realpathSync } from "node:fs";
import { basename, dirname, isAbsolute, join, resolve, sep } from "node:path";

const WORKTREE_ROOTS: readonly string[] = ["LUNE_WORKTREE_ROOTS"];
const WORKTREE_ROOTS_PLACEHOLDER = "LUNE_WORKTREE_ROOTS";
const WORKTREE_ROOTS_MAX = 2;
const COMMAND_BYTES_MAX = 16 * 1024;
const TOKENS_MAX = 4096;
const SEGMENTS_MAX = 256;
const NESTED_MAX = 64;
const SUBCOMMANDS_MAX = 128;
const NESTING_MAX = 8;
const PATH_COMPONENTS_MAX = 256;
const SYMLINK_HOPS_MAX = 40;
const PATH_RESOLUTION_STEPS_MAX = PATH_COMPONENTS_MAX + SYMLINK_HOPS_MAX;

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

type SegmentSplitResult =
  | { readonly ok: true; readonly segments: readonly (readonly string[])[] }
  | { readonly ok: false; readonly error: string };

type ResolvedPath =
  | { readonly ok: true; readonly path: string }
  | { readonly ok: false };

function invariant(condition: boolean, message: string): asserts condition {
  if (!condition) {
    throw new Error(message);
  }
}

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

const GIT_BRANCH_FORBIDDEN_FLAGS = new Set<string>([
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

const GIT_BRANCH_VALUE_LIST_FLAGS = new Set<string>([
  "--contains",
  "--no-contains",
  "--merged",
  "--no-merged",
  "--points-at",
  "--format",
  "--sort",
]);

const GIT_BRANCH_BARE_LIST_FLAGS = new Set<string>([
  "-l",
  "--list",
  "-a",
  "--all",
  "-r",
  "--remotes",
  "-v",
  "-vv",
  "--verbose",
  "--show-current",
]);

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

function isNotFoundError(error: unknown): boolean {
  if (typeof error !== "object" || error === null) {
    return false;
  }
  const code = (error as { readonly code?: unknown }).code;
  return code === "ENOENT" || code === "ENOTDIR";
}

function resolveCanonicalRoots(rawRoots: readonly string[]): readonly string[] {
  invariant(rawRoots.length > 0, "worktree roots must not be empty");
  invariant(rawRoots.length <= WORKTREE_ROOTS_MAX, "worktree roots exceed limit");
  const roots = new Set<string>();
  for (const raw of rawRoots) {
    invariant(raw.length > 0, "worktree root must not be empty");
    invariant(
      raw !== WORKTREE_ROOTS_PLACEHOLDER,
      "worktree roots placeholder was not replaced",
    );
    const absolutePath = resolve(raw);
    roots.add(absolutePath);
    try {
      roots.add(realpathSync(absolutePath));
    } catch (error) {
      if (!isNotFoundError(error)) {
        throw error;
      }
    }
  }
  const resolved = [...roots];
  invariant(resolved.length > 0, "canonical worktree roots must not be empty");
  return resolved;
}

const CANONICAL_WORKTREE_ROOTS: readonly string[] = resolveCanonicalRoots(WORKTREE_ROOTS);

function resolveWithExistingAncestor(targetPath: string, cwd: string): ResolvedPath {
  invariant(targetPath.length > 0, "target path must not be empty");
  invariant(cwd.length > 0, "cwd must not be empty");
  let cursor = isAbsolute(targetPath) ? resolve(targetPath) : resolve(cwd, targetPath);
  const trailing: string[] = [];
  let symlinkHops = 0;

  for (let step = 0; step < PATH_RESOLUTION_STEPS_MAX; step += 1) {
    let stat;
    try {
      stat = lstatSync(cursor);
    } catch (error) {
      if (!isNotFoundError(error)) {
        return { ok: false };
      }
      const parent = dirname(cursor);
      if (parent === cursor) {
        return {
          ok: true,
          path: trailing.length === 0 ? cursor : join(cursor, ...trailing.reverse()),
        };
      }
      if (trailing.length >= PATH_COMPONENTS_MAX) {
        return { ok: false };
      }
      trailing.push(basename(cursor));
      cursor = parent;
      continue;
    }

    try {
      const canonicalPath = realpathSync(cursor);
      return {
        ok: true,
        path: trailing.length === 0 ? canonicalPath : join(canonicalPath, ...trailing.reverse()),
      };
    } catch (error) {
      if (stat.isSymbolicLink() && isNotFoundError(error)) {
        symlinkHops += 1;
        if (symlinkHops > SYMLINK_HOPS_MAX) {
          return { ok: false };
        }
        let linkTarget: string;
        try {
          linkTarget = readlinkSync(cursor);
        } catch {
          return { ok: false };
        }
        const resolvedTarget = isAbsolute(linkTarget)
          ? resolve(linkTarget)
          : resolve(dirname(cursor), linkTarget);
        cursor =
          trailing.length === 0 ? resolvedTarget : join(resolvedTarget, ...trailing.reverse());
        trailing.length = 0;
        continue;
      }
      return { ok: false };
    }
  }
  return { ok: false };
}

function isInsideWorktree(targetPath: string, cwd: string, roots: readonly string[]): boolean {
  invariant(roots.length > 0, "worktree roots must not be empty");
  invariant(cwd.length > 0, "cwd must not be empty");
  if (targetPath.length === 0) {
    return true;
  }
  const absolutePath = isAbsolute(targetPath) ? resolve(targetPath) : resolve(cwd, targetPath);
  const resolved = resolveWithExistingAncestor(targetPath, cwd);
  if (!resolved.ok) {
    return true;
  }
  const canonicalPath = resolved.path;
  for (const root of roots) {
    if (
      absolutePath === root ||
      absolutePath.startsWith(root + sep) ||
      canonicalPath === root ||
      canonicalPath.startsWith(root + sep)
    ) {
      return true;
    }
  }
  return false;
}

function isDangerousGitConfig(spec: string): boolean {
  const equalsIndex = spec.indexOf("=");
  const key = (equalsIndex >= 0 ? spec.slice(0, equalsIndex) : spec).trim().toLowerCase();
  if (key.length === 0) {
    return true;
  }
  return GIT_DANGEROUS_CONFIG_PREFIXES.some((prefix) =>
    prefix.endsWith(".") ? key.startsWith(prefix) : key === prefix,
  );
}

function isReadonlyHttpMethod(method: string): boolean {
  const upper = method.toUpperCase();
  return upper === "GET" || upper === "HEAD";
}

function isGhApiMutatingFlag(token: string): boolean {
  invariant(token.length > 0, "gh api token must not be empty");
  return (
    token === "-f" ||
    token === "-F" ||
    token === "--field" ||
    token === "--raw-field" ||
    token === "--input" ||
    token.startsWith("--field=") ||
    token.startsWith("--raw-field=") ||
    token.startsWith("--input=") ||
    (token.startsWith("-f") && token.length > 2) ||
    (token.startsWith("-F") && token.length > 2)
  );
}

function checkGitBranchArgs(rest: readonly string[]): string | undefined {
  invariant(rest.length <= TOKENS_MAX, "git branch args exceed token limit");
  let hasListFlag = false;
  let positionalCount = 0;
  let argIndex = 0;
  while (argIndex < rest.length) {
    const prevIndex = argIndex;
    const token = rest[argIndex];
    if (token === undefined) break;
    if (GIT_BRANCH_FORBIDDEN_FLAGS.has(token) || token.startsWith("--set-upstream-to=")) {
      return `review-only step: git branch ${token} is not allowed`;
    }
    if (GIT_BRANCH_VALUE_LIST_FLAGS.has(token)) {
      hasListFlag = true;
      argIndex += 1;
      const nextToken = rest[argIndex];
      if (nextToken !== undefined && !nextToken.startsWith("-")) {
        argIndex += 1;
      }
      invariant(argIndex > prevIndex, "git branch parser must advance");
      continue;
    }
    if (
      GIT_BRANCH_BARE_LIST_FLAGS.has(token) ||
      token.startsWith("--contains=") ||
      token.startsWith("--no-contains=") ||
      token.startsWith("--merged=") ||
      token.startsWith("--no-merged=") ||
      token.startsWith("--points-at=") ||
      token.startsWith("--format=") ||
      token.startsWith("--sort=")
    ) {
      hasListFlag = true;
      argIndex += 1;
      invariant(argIndex > prevIndex, "git branch parser must advance");
      continue;
    }
    if (!token.startsWith("-")) {
      positionalCount += 1;
    }
    argIndex += 1;
    invariant(argIndex > prevIndex, "git branch parser must advance");
  }
  invariant(positionalCount <= rest.length, "positional count cannot exceed args length");
  if (positionalCount > 0 && !hasListFlag) {
    return "review-only step: creating a git branch is not allowed";
  }
  return undefined;
}

function checkGitTagArgs(rest: readonly string[]): string | undefined {
  invariant(rest.length <= TOKENS_MAX, "git tag args exceed token limit");
  if (rest.length === 0) {
    return undefined;
  }
  let hasReadFlag = false;
  for (const token of rest) {
    if (
      token === "-l" ||
      token === "--list" ||
      token === "-v" ||
      token === "--verify" ||
      token === "--contains" ||
      token === "--points-at"
    ) {
      hasReadFlag = true;
    } else if (
      token.startsWith("-") &&
      !token.startsWith("--sort=") &&
      !token.startsWith("--format=")
    ) {
      return `review-only step: git tag ${token} is not allowed`;
    }
  }
  if (hasReadFlag) {
    return undefined;
  }
  return "review-only step: creating a git tag is not allowed";
}

function checkGitRemoteArgs(rest: readonly string[]): string | undefined {
  invariant(rest.length <= TOKENS_MAX, "git remote args exceed token limit");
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

function checkGitConfigArgs(rest: readonly string[]): string | undefined {
  invariant(rest.length <= TOKENS_MAX, "git config args exceed token limit");
  let hasRead = false;
  for (const token of rest) {
    if (
      token === "--unset" ||
      token === "--unset-all" ||
      token === "--add" ||
      token === "--replace-all" ||
      token === "--rename-section" ||
      token === "--remove-section" ||
      token === "-e" ||
      token === "--edit" ||
      token === "-f" ||
      token === "--file" ||
      token.startsWith("--file=") ||
      (token.startsWith("-f") && token.length > 2)
    ) {
      return `review-only step: git config ${token} is not allowed`;
    }
    if (
      token === "--get" ||
      token === "--get-all" ||
      token === "--get-regexp" ||
      token === "--get-urlmatch" ||
      token === "--list" ||
      token === "-l"
    ) {
      hasRead = true;
    }
  }
  if (hasRead) {
    return undefined;
  }
  return "review-only step: modifying git config is not allowed";
}

function checkGitArgs(args: readonly string[]): string | undefined {
  invariant(args.length <= TOKENS_MAX, "git args exceed token limit");
  let argIndex = 0;
  while (argIndex < args.length) {
    const prevIndex = argIndex;
    const arg = args[argIndex];
    if (arg === undefined) break;
    if (arg === "--") {
      argIndex += 1;
      break;
    }
    if (arg === "-v" || arg === "--version" || arg === "-h" || arg === "--help") {
      return undefined;
    }
    if (GIT_GLOBAL_VALUE_FLAGS.has(arg)) {
      const value = args[argIndex + 1];
      if (value === undefined) {
        return `review-only step: malformed git ${arg} option`;
      }
      if ((arg === "-c" || arg === "--config-env") && isDangerousGitConfig(value)) {
        return `review-only step: git ${arg} ${value} is not allowed`;
      }
      argIndex += 2;
      invariant(argIndex > prevIndex, "git global flag parser must advance");
      continue;
    }
    if (arg.startsWith("--config-env=")) {
      if (isDangerousGitConfig(arg.slice("--config-env=".length))) {
        return `review-only step: git ${arg} is not allowed`;
      }
      argIndex += 1;
      invariant(argIndex > prevIndex, "git global flag parser must advance");
      continue;
    }
    if (arg.startsWith("-c") && arg.length > 2) {
      if (isDangerousGitConfig(arg.slice(2))) {
        return `review-only step: git ${arg} is not allowed`;
      }
      argIndex += 1;
      invariant(argIndex > prevIndex, "git global flag parser must advance");
      continue;
    }
    if (arg.startsWith("-C") && arg.length > 2) {
      argIndex += 1;
      invariant(argIndex > prevIndex, "git global flag parser must advance");
      continue;
    }
    if (arg.startsWith("-")) {
      argIndex += 1;
      invariant(argIndex > prevIndex, "git global flag parser must advance");
      continue;
    }
    break;
  }
  const subcommand = args[argIndex];
  if (subcommand === undefined) {
    return undefined;
  }
  const rest = args.slice(argIndex + 1);
  invariant(rest.length < args.length, "git rest slice must be strictly shorter than args");

  if (GIT_READONLY_SUBCOMMANDS.has(subcommand)) {
    for (const token of rest) {
      if (token === "--output" || token.startsWith("--output=")) {
        return `review-only step: git ${subcommand} --output is not allowed`;
      }
    }
    return undefined;
  }

  switch (subcommand) {
    case "branch":
      return checkGitBranchArgs(rest);
    case "tag":
      return checkGitTagArgs(rest);
    case "remote":
      return checkGitRemoteArgs(rest);
    case "config":
      return checkGitConfigArgs(rest);
    case "stash":
      if (rest[0] === "list" || rest[0] === "show") return undefined;
      return "review-only step: modifying git stash is not allowed";
    case "worktree":
      if (rest[0] === "list") return undefined;
      return "review-only step: modifying git worktrees is not allowed";
    case "reflog":
      if (rest.length === 0 || rest[0] === "show" || rest[0] === "exists") return undefined;
      return "review-only step: modifying git reflog is not allowed";
    case "submodule":
      if (rest.length === 0 || rest[0] === "status" || rest[0] === "summary") return undefined;
      return "review-only step: modifying git submodules is not allowed";
    case "hash-object":
      if (rest.some((token) => token === "-w" || token === "--literally")) {
        return "review-only step: git hash-object -w is not allowed";
      }
      return undefined;
    default:
      return `review-only step: git ${subcommand} is not allowed`;
  }
}

function checkGhApiArgs(args: readonly string[]): string | undefined {
  invariant(args.length <= TOKENS_MAX, "gh api args exceed token limit");
  for (let argIndex = 0; argIndex < args.length; argIndex += 1) {
    const token = args[argIndex];
    if (token === undefined) break;
    if (token === "--") {
      for (let restIndex = argIndex + 1; restIndex < args.length; restIndex += 1) {
        if (args[restIndex]?.toLowerCase() === "graphql") {
          return "review-only step: gh api graphql is not allowed";
        }
      }
      break;
    }
    if (token.toLowerCase() === "graphql") {
      return "review-only step: gh api graphql is not allowed";
    }
    if (token === "-X" || token === "--method") {
      const method = args[argIndex + 1] ?? "";
      if (isReadonlyHttpMethod(method)) {
        argIndex += 1;
        continue;
      }
      return `review-only step: gh api --method ${method} is not allowed`;
    }
    if (token.startsWith("--method=")) {
      const method = token.slice("--method=".length);
      if (isReadonlyHttpMethod(method)) {
        continue;
      }
      return `review-only step: gh api ${token} is not allowed`;
    }
    if (token.startsWith("-X") && token.length > 2) {
      const method = token.startsWith("-X=") ? token.slice(3) : token.slice(2);
      if (isReadonlyHttpMethod(method)) {
        continue;
      }
      return `review-only step: gh api ${token} is not allowed`;
    }
    if (token.length > 0 && isGhApiMutatingFlag(token)) {
      return `review-only step: gh api ${token} sends a mutating request and is not allowed`;
    }
  }
  return undefined;
}

function checkGhArgs(args: readonly string[]): string | undefined {
  invariant(args.length <= TOKENS_MAX, "gh args exceed token limit");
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
  const subcommand = args[1];
  if (subcommand === "-h" || subcommand === "--help") {
    return undefined;
  }
  if (allowed !== undefined && subcommand !== undefined && allowed.has(subcommand)) {
    return undefined;
  }
  return `review-only step: gh ${first}${subcommand !== undefined ? ` ${subcommand}` : ""} is not allowed`;
}

function findMatchingParen(source: string, start: number): number {
  invariant(source.length <= COMMAND_BYTES_MAX, "command source exceeds byte limit");
  invariant(start >= 1 && start <= source.length, "paren scan start out of bounds");
  invariant(source[start - 1] === "(", "paren scan must begin right after '('");
  let depth = 1;
  let quote: "'" | '"' | null = null;
  for (let index = start; index < source.length; index += 1) {
    const character = source[index];
    if (quote === "'") {
      if (character === "'") quote = null;
      continue;
    }
    if (quote === '"') {
      if (character === "\\") {
        index += 1;
      } else if (character === '"') {
        quote = null;
      }
      continue;
    }
    if (character === "\\") {
      index += 1;
      continue;
    }
    if (character === "'" || character === '"') {
      quote = character;
      continue;
    }
    if (character === "(") {
      depth += 1;
    } else if (character === ")") {
      depth -= 1;
      if (depth === 0) return index;
    }
  }
  return -1;
}

function tokenizeShell(command: string): TokenizeResult {
  invariant(command.length <= COMMAND_BYTES_MAX, "shell command exceeds byte limit");
  const tokens: ShellToken[] = [];
  const nested: string[] = [];
  let current = "";
  let inWord = false;
  let quote: "'" | '"' | null = null;

  const pushToken = (token: ShellToken): boolean => {
    if (tokens.length >= TOKENS_MAX) {
      return false;
    }
    tokens.push(token);
    return true;
  };

  const pushWord = (): boolean => {
    if (!inWord) {
      return true;
    }
    const pushed = pushToken({ kind: "word", value: current });
    current = "";
    inWord = false;
    return pushed;
  };

  const pushNested = (subcommand: string): boolean => {
    if (nested.length >= NESTED_MAX) {
      return false;
    }
    nested.push(subcommand);
    return true;
  };

  for (let index = 0; index < command.length; index += 1) {
    const character = command[index];
    if (character === undefined) break;
    if (quote === "'") {
      if (character === "'") {
        quote = null;
      } else {
        current += character;
      }
      continue;
    }
    if (quote === '"') {
      const next = command[index + 1];
      if (character === "\\" && next !== undefined) {
        current += next;
        index += 1;
        continue;
      }
      if (character === '"') {
        quote = null;
        continue;
      }
      if (character === "$" && next === "(") {
        const end = findMatchingParen(command, index + 2);
        if (end < 0) {
          return { ok: false, error: "review-only step: unclosed command substitution" };
        }
        if (!pushNested(command.slice(index + 2, end))) {
          return { ok: false, error: "review-only step: shell command exceeds nested command limit" };
        }
        current += "$(...)";
        index = end;
        continue;
      }
      if (character === "`") {
        const end = command.indexOf("`", index + 1);
        if (end < 0) {
          return { ok: false, error: "review-only step: unclosed backtick command" };
        }
        if (!pushNested(command.slice(index + 1, end))) {
          return { ok: false, error: "review-only step: shell command exceeds nested command limit" };
        }
        current += "`...`";
        index = end;
        continue;
      }
      current += character;
      continue;
    }

    if (character === "\\") {
      const next = command[index + 1];
      if (next !== undefined) {
        current += next;
        inWord = true;
        index += 1;
      }
      continue;
    }
    if (character === "'" || character === '"') {
      quote = character;
      inWord = true;
      continue;
    }
    if (character === "#") {
      if (!inWord) {
        while (index < command.length && command[index] !== "\n") {
          index += 1;
        }
        if (!pushToken({ kind: "sep", value: "\n" })) {
          return { ok: false, error: "review-only step: shell command exceeds token limit" };
        }
        continue;
      }
      current += character;
      continue;
    }
    if (character === "$" && command[index + 1] === "(") {
      const end = findMatchingParen(command, index + 2);
      if (end < 0) {
        return { ok: false, error: "review-only step: unclosed command substitution" };
      }
      if (!pushNested(command.slice(index + 2, end))) {
        return { ok: false, error: "review-only step: shell command exceeds nested command limit" };
      }
      current += "$(...)";
      inWord = true;
      index = end;
      continue;
    }
    if ((character === "<" || character === ">") && command[index + 1] === "(") {
      const end = findMatchingParen(command, index + 2);
      if (end < 0) {
        return { ok: false, error: "review-only step: unclosed process substitution" };
      }
      if (!pushNested(command.slice(index + 2, end))) {
        return { ok: false, error: "review-only step: shell command exceeds nested command limit" };
      }
      current += `${character}(...)`;
      inWord = true;
      index = end;
      continue;
    }
    if (character === "`") {
      const end = command.indexOf("`", index + 1);
      if (end < 0) {
        return { ok: false, error: "review-only step: unclosed backtick command" };
      }
      if (!pushNested(command.slice(index + 1, end))) {
        return { ok: false, error: "review-only step: shell command exceeds nested command limit" };
      }
      current += "`...`";
      inWord = true;
      index = end;
      continue;
    }
    if (character === " " || character === "\t" || character === "\r") {
      if (!pushWord()) {
        return { ok: false, error: "review-only step: shell command exceeds token limit" };
      }
      continue;
    }
    if (character === "\n" || character === ";" || character === "(" || character === ")") {
      if (!pushWord() || !pushToken({ kind: "sep", value: character })) {
        return { ok: false, error: "review-only step: shell command exceeds token limit" };
      }
      continue;
    }
    if (character === "&" || character === "|") {
      const next = command[index + 1];
      if (character === "&" && next === ">") {
        const operator = command[index + 2] === ">" ? "&>>" : "&>";
        if (!pushWord() || !pushToken({ kind: "redir", value: operator })) {
          return { ok: false, error: "review-only step: shell command exceeds token limit" };
        }
        index += operator.length - 1;
        continue;
      }
      const separator = next === character ? character + next : character;
      if (!pushWord() || !pushToken({ kind: "sep", value: separator })) {
        return { ok: false, error: "review-only step: shell command exceeds token limit" };
      }
      if (next === character) {
        index += 1;
      }
      continue;
    }
    if (character === ">") {
      const isFdPrefix = inWord && /^\d+$/.test(current);
      if (isFdPrefix) {
        current = "";
        inWord = false;
      } else if (!pushWord()) {
        return { ok: false, error: "review-only step: shell command exceeds token limit" };
      }
      const next = command[index + 1];
      if (next === "&") {
        if (!pushToken({ kind: "redir_dup", value: ">&" })) {
          return { ok: false, error: "review-only step: shell command exceeds token limit" };
        }
        index += 1;
      } else if (next === ">" || next === "|") {
        if (!pushToken({ kind: "redir", value: character + next })) {
          return { ok: false, error: "review-only step: shell command exceeds token limit" };
        }
        index += 1;
      } else if (!pushToken({ kind: "redir", value: ">" })) {
        return { ok: false, error: "review-only step: shell command exceeds token limit" };
      }
      continue;
    }
    current += character;
    inWord = true;
  }

  if (quote !== null) {
    return { ok: false, error: "review-only step: unclosed quote in shell command" };
  }
  if (!pushWord()) {
    return { ok: false, error: "review-only step: shell command exceeds token limit" };
  }
  invariant(tokens.length <= TOKENS_MAX, "tokenized output exceeded token limit");
  invariant(nested.length <= NESTED_MAX, "tokenized output exceeded nested command limit");
  return { ok: true, tokens, nested };
}

function splitShellSegments(
  tokens: readonly ShellToken[],
  cwd: string,
  roots: readonly string[],
): SegmentSplitResult {
  invariant(tokens.length <= TOKENS_MAX, "tokens exceed limit");
  const segments: string[][] = [];
  let current: string[] = [];

  const pushSegment = (): boolean => {
    if (current.length === 0) {
      return true;
    }
    if (segments.length >= SEGMENTS_MAX) {
      return false;
    }
    segments.push(current);
    current = [];
    return true;
  };

  for (let tokenIndex = 0; tokenIndex < tokens.length; tokenIndex += 1) {
    const token = tokens[tokenIndex];
    if (token === undefined) break;
    if (token.kind === "sep") {
      if (!pushSegment()) {
        return { ok: false, error: "review-only step: shell command has too many segments" };
      }
      continue;
    }
    if (token.kind === "redir") {
      const next = tokens[tokenIndex + 1];
      if (next === undefined || next.kind !== "word") {
        return { ok: false, error: "review-only step: ambiguous output redirection is not allowed" };
      }
      const target = next.value;
      if (target !== "/dev/null" && isInsideWorktree(target, cwd, roots)) {
        return {
          ok: false,
          error: `review-only step: output redirection into the worktree (${target}) is not allowed`,
        };
      }
      tokenIndex += 1;
      continue;
    }
    if (token.kind === "redir_dup") {
      tokenIndex += 1;
      continue;
    }
    current.push(token.value);
  }
  if (!pushSegment()) {
    return { ok: false, error: "review-only step: shell command has too many segments" };
  }
  invariant(segments.length <= SEGMENTS_MAX, "split segments exceeded segment limit");
  return { ok: true, segments };
}

function unwrapSegment(words: readonly string[]): string[] {
  invariant(words.length <= TOKENS_MAX, "segment words exceed token limit");
  let wordIndex = 0;
  while (wordIndex < words.length) {
    const prevIndex = wordIndex;
    const word = words[wordIndex];
    if (word === undefined) break;
    if (/^[A-Za-z_][A-Za-z0-9_]*=/.test(word)) {
      wordIndex += 1;
      invariant(wordIndex > prevIndex, "wrapper unwrapper must advance");
      continue;
    }
    const base = basename(word);
    if (!TRANSPARENT_WRAPPERS.has(base)) {
      break;
    }
    wordIndex += 1;
    if (base === "env") {
      while (wordIndex < words.length) {
        const flag = words[wordIndex];
        if (flag === undefined) break;
        if (flag === "--") {
          wordIndex += 1;
          break;
        }
        if (flag === "-u" || flag === "-C" || flag === "--chdir" || flag === "--unset") {
          wordIndex += 2;
          continue;
        }
        if (flag.startsWith("-") || /^[A-Za-z_][A-Za-z0-9_]*=/.test(flag)) {
          wordIndex += 1;
          continue;
        }
        break;
      }
    } else if (base === "timeout") {
      while (wordIndex < words.length) {
        const flag = words[wordIndex];
        if (flag === undefined || !flag.startsWith("-")) break;
        if (flag === "-k" || flag === "-s" || flag === "--kill-after" || flag === "--signal") {
          wordIndex += 2;
        } else {
          wordIndex += 1;
        }
      }
      if (wordIndex < words.length) wordIndex += 1;
    } else if (base === "nice") {
      while (wordIndex < words.length) {
        const flag = words[wordIndex];
        if (flag === undefined || !flag.startsWith("-")) break;
        if (flag === "-n" || flag === "--adjustment") {
          wordIndex += 2;
        } else {
          wordIndex += 1;
        }
      }
    } else if (base === "sudo") {
      while (wordIndex < words.length) {
        const flag = words[wordIndex];
        if (flag === undefined || !flag.startsWith("-")) break;
        if (flag === "-u" || flag === "-g" || flag === "-C") {
          wordIndex += 2;
        } else {
          wordIndex += 1;
        }
      }
    } else if (base === "command") {
      while (wordIndex < words.length) {
        const flag = words[wordIndex];
        if (flag === undefined || !flag.startsWith("-")) break;
        wordIndex += 1;
      }
    }
    invariant(wordIndex > prevIndex, "wrapper unwrapper must advance");
  }
  return words.slice(wordIndex);
}

function checkWorktreeMutation(
  commandName: string,
  args: readonly string[],
  cwd: string,
  roots: readonly string[],
): string | undefined {
  invariant(commandName.length > 0, "command name must not be empty");
  invariant(roots.length > 0, "worktree roots must not be empty");
  if (commandName === "sed" || commandName === "perl" || commandName === "ruby") {
    const inPlace = args.some(
      (arg) =>
        arg === "-i" ||
        arg === "--in-place" ||
        arg.startsWith("-i") ||
        arg.startsWith("--in-place="),
    );
    if (inPlace) {
      return `review-only step: ${commandName} in-place edit is not allowed`;
    }
    return undefined;
  }

  if (commandName === "dd") {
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

  if (commandName === "tee") {
    const targets = args.filter((arg) => !arg.startsWith("-"));
    for (const target of targets) {
      if (target !== "/dev/null" && isInsideWorktree(target, cwd, roots)) {
        return `review-only step: writing ${target} inside the worktree is not allowed`;
      }
    }
    return undefined;
  }

  if (FILE_MUTATING_COMMANDS.has(commandName)) {
    const paths = args.filter((arg) => arg !== "--" && !arg.startsWith("-"));
    if (paths.length === 0) {
      return `review-only step: ${commandName} is not allowed in the worktree`;
    }
    for (const target of paths) {
      if (isInsideWorktree(target, cwd, roots)) {
        return `review-only step: ${commandName} targeting the worktree (${target}) is not allowed`;
      }
    }
  }
  return undefined;
}

function checkShellCommand(
  initialCommand: string,
  cwd: string,
  roots: readonly string[],
): string | undefined {
  invariant(roots.length > 0, "worktree roots must not be empty");
  invariant(cwd.length > 0, "cwd must not be empty");

  const pending: Array<{ readonly command: string; readonly depth: number }> = [
    { command: initialCommand, depth: 0 },
  ];

  const enqueueSubcommand = (subcommand: string, nextDepth: number): string | undefined => {
    if (nextDepth > NESTING_MAX) {
      return "review-only step: shell command nesting exceeds limit";
    }
    if (pending.length >= SUBCOMMANDS_MAX) {
      return "review-only step: shell command exceeds nested command limit";
    }
    pending.push({ command: subcommand, depth: nextDepth });
    return undefined;
  };

  for (let pendingIndex = 0; pendingIndex < pending.length; pendingIndex += 1) {
    invariant(pendingIndex < SUBCOMMANDS_MAX, "pending subcommand index exceeded limit");
    const entry = pending[pendingIndex];
    if (entry === undefined) break;

    if (entry.depth > NESTING_MAX) {
      return "review-only step: shell command nesting exceeds limit";
    }
    if (entry.command.trim().length === 0) {
      return "review-only step: empty shell command";
    }
    if (
      entry.command.length > COMMAND_BYTES_MAX ||
      Buffer.byteLength(entry.command, "utf8") > COMMAND_BYTES_MAX
    ) {
      return "review-only step: shell command exceeds byte limit";
    }

    const parsed = tokenizeShell(entry.command);
    if (!parsed.ok) {
      return parsed.error;
    }

    for (const nestedCommand of parsed.nested) {
      const enqueueError = enqueueSubcommand(nestedCommand, entry.depth + 1);
      if (enqueueError !== undefined) {
        return enqueueError;
      }
    }

    const split = splitShellSegments(parsed.tokens, cwd, roots);
    if (!split.ok) {
      return split.error;
    }

    for (const rawSegment of split.segments) {
      const words = unwrapSegment(rawSegment);
      const first = words[0];
      if (first === undefined) continue;
      const commandName = basename(first);
      const args = words.slice(1);

      if (commandName === "cd") {
        continue;
      }
      if (commandName === "git") {
        const gitError = checkGitArgs(args);
        if (gitError !== undefined) return gitError;
        continue;
      }
      if (commandName === "gh") {
        const ghError = checkGhArgs(args);
        if (ghError !== undefined) return ghError;
        continue;
      }
      if (
        commandName === "sh" ||
        commandName === "bash" ||
        commandName === "dash" ||
        commandName === "zsh"
      ) {
        const commandFlagIndex = args.findIndex(
          (arg) => arg === "-c" || arg === "-lc" || arg === "-ec",
        );
        const subcommand = commandFlagIndex >= 0 ? args[commandFlagIndex + 1] : undefined;
        if (subcommand !== undefined) {
          const enqueueError = enqueueSubcommand(subcommand, entry.depth + 1);
          if (enqueueError !== undefined) return enqueueError;
        }
        continue;
      }
      const mutationError = checkWorktreeMutation(commandName, args, cwd, roots);
      if (mutationError !== undefined) return mutationError;
    }
  }
  return undefined;
}

export function checkToolCall(
  event: ToolCallEvent | null | undefined,
  cwd: string = process.cwd(),
): BlockDecision | undefined {
  invariant(CANONICAL_WORKTREE_ROOTS.length > 0, "canonical worktree roots must not be empty");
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
    if (isInsideWorktree(targetPath, cwd, CANONICAL_WORKTREE_ROOTS)) {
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
    const reason = checkShellCommand(command, cwd, CANONICAL_WORKTREE_ROOTS);
    if (reason !== undefined) {
      return { block: true, reason };
    }
    return undefined;
  }
  return undefined;
}

export default function reviewOnlyGuard(pi: PiExtensionApi): void {
  invariant(CANONICAL_WORKTREE_ROOTS.length > 0, "canonical worktree roots must not be empty");
  pi.on("tool_call", async (event) => checkToolCall(event));
}
